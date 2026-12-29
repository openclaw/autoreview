use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Child, ChildStdout, Command, Stdio};
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::Duration;
use tempfile::TempDir;

const BIN: &str = env!("CARGO_BIN_EXE_autoreview");
const CLEAN: &str = r#"{"findings":[],"overall_correctness":"patch is correct","overall_explanation":"The changes are correct.","overall_confidence":1,"review_completion":"complete"}"#;
const BASE: &str =
    "export function discount(total) {\n  // Include the boundary.\n  return total >= 100;\n}\n";

fn command(program: &str, root: &Path) -> Command {
    let mut cmd = Command::new(program);
    cmd.env_clear().current_dir(root.join("repo"));
    for key in ["PATH", "SystemRoot", "WINDIR", "ComSpec", "PATHEXT"] {
        if let Some(value) = std::env::var_os(key) {
            cmd.env(key, value);
        }
    }
    for key in ["HOME", "USERPROFILE", "TMPDIR", "TMP", "TEMP"] {
        cmd.env(key, root);
    }
    if cfg!(windows) && program == BIN {
        // The guest has per-command TEMP but no admitted operator profile.
        // Reject any accidental use of caller config rooted in the checkout.
        cmd.env_remove("HOME")
            .env_remove("USERPROFILE")
            .env("GIT_CONFIG_GLOBAL", root.join("repo/.git/operator-config"))
            .env("XDG_CONFIG_HOME", root.join("repo/.git/operator-xdg"));
    }
    cmd.env("GIT_CONFIG_NOSYSTEM", "1").env("LC_ALL", "C");
    cmd
}

fn git(root: &Path, args: &[&str]) {
    let result = command("git", root)
        .args([
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=test@example.invalid",
            "-c",
            "core.autocrlf=false",
            "-c",
            "commit.gpgSign=false",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
}

fn fixture() -> TempDir {
    let root = tempfile::tempdir().unwrap();
    fs::create_dir(root.path().join("repo")).unwrap();
    git(root.path(), &["init", "--template=", "-b", "main"]);
    fs::write(root.path().join("repo/discount.js"), BASE).unwrap();
    git(root.path(), &["add", "discount.js"]);
    git(root.path(), &["commit", "-qm", "Add boundary discount"]);
    root
}

struct Guest {
    child: Child,
    records: Receiver<String>,
}

impl Guest {
    fn start(root: &Path, args: &[&str]) -> Self {
        Self::with_reader(root, args, |mut reader, records| {
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap() == 0 || records.send(line).is_err() {
                    break;
                }
            }
        })
    }

    fn with_reader(
        root: &Path,
        args: &[&str],
        read: impl FnOnce(BufReader<ChildStdout>, Sender<String>) + Send + 'static,
    ) -> Self {
        let mut child = command(BIN, root)
            .args(["guest", "stream-v1"])
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let stdout = child.stdout.take().unwrap();
        let (tx, records) = mpsc::channel();
        std::thread::spawn(move || read(BufReader::new(stdout), tx));
        Self { child, records }
    }
    fn record(&self) -> Value {
        let line = self
            .records
            .recv_timeout(Duration::from_secs(40))
            .expect("timely guest record");
        assert!(line.ends_with('\n') && line.len() <= 8 * 1024 * 1024 + 1);
        serde_json::from_str(&line).unwrap()
    }
    fn pass(&self, ordinal: u64) -> Value {
        let pass = self.record();
        assert_eq!(pass["protocol"], "autoreview-exec-v1");
        assert_eq!(pass["pass"], ordinal);
        assert_eq!(pass["admitted_model"], true);
        assert_eq!(pass["timeout_owner"], "host");
        assert_eq!(pass["max_result_bytes"], 2_000_000);
        let prompt = pass["prompt"].as_str().unwrap();
        assert!(prompt.contains("Auto Review verifies Git scope"));
        assert!(prompt.contains("Assess this pass from supplied evidence without a checkout"));
        assert_eq!(pass["prompt_bytes"], prompt.len());
        assert_eq!(pass["prompt_sha256"], hex::encode(Sha256::digest(prompt)));
        pass
    }
    fn send(&mut self, value: &Value) {
        let input = self.child.stdin.as_mut().unwrap();
        writeln!(input, "{value}").unwrap();
        input.flush().unwrap();
    }
    fn finish(&mut self, code: i32) -> Value {
        let terminal = self.record();
        assert_eq!(terminal["code"], code, "{terminal}");
        assert_eq!(terminal.as_object().unwrap().len(), 3);
        // A complete exchange exits while the caller still holds stdin open.
        assert_eq!(
            self.records
                .recv_timeout(Duration::from_secs(10))
                .unwrap_err(),
            mpsc::RecvTimeoutError::Disconnected
        );
        assert_eq!(self.child.wait().unwrap().code(), Some(code));
        terminal
    }
}
impl Drop for Guest {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn response(pass: &Value, model: &str, final_report: &str) -> Value {
    json!({"run_id":pass["run_id"],"pass":pass["pass"],"prompt_sha256":pass["prompt_sha256"],
        "status":"done","model":format!("fixture/{model}"),
        "output":json!({"ok":true,"status":"ok","provider":"fixture","model":model,"final":final_report}).to_string()})
}

#[test]
fn guest_keeps_the_callers_timeout_in_seconds() {
    let root = fixture();
    for (argument, expected) in [("١_٠.٢٥e+١", 102.5), ("1e-12", 1e-12), ("1e20", 1e20)] {
        let mut guest = Guest::start(
            root.path(),
            &[
                "--mode",
                "commit",
                "--commit",
                "HEAD",
                "--engine-timeout-seconds",
                argument,
            ],
        );
        let pass = guest.pass(1);
        assert_eq!(pass["engine_timeout_seconds"].as_f64(), Some(expected));
        guest.send(&response(&pass, "selected", CLEAN));
        guest.finish(0);
    }
}

#[test]
fn reviews_an_explicit_non_main_branch_base() {
    let root = fixture();
    git(root.path(), &["branch", "maintenance-base"]);
    git(root.path(), &["checkout", "--detach", "-q"]);
    fs::write(
        root.path().join("repo/change.js"),
        "export const changed = true;\n",
    )
    .unwrap();
    git(root.path(), &["add", "change.js"]);
    git(root.path(), &["commit", "-qm", "Add maintenance change"]);
    let mut guest = Guest::start(
        root.path(),
        &["--mode", "branch", "--base", "maintenance-base"],
    );
    let pass = guest.pass(1);
    let prompt = pass["prompt"].as_str().unwrap();
    assert!(prompt.contains("Branch: detached HEAD\n"));
    assert!(prompt.contains("Unsupported/unfinished: incomplete"));
    assert!(prompt.contains("+export const changed = true;"));
    let incomplete = CLEAN.replace("\"complete\"", "\"incomplete\"");
    guest.send(&response(&pass, "selected", &incomplete));
    let terminal = guest.finish(2);
    let status = &terminal["status"];
    assert_eq!(status["status"], "incomplete");
    assert_eq!(status["report_produced"], true);
    let build = command(BIN, root.path())
        .arg("--build-info")
        .output()
        .unwrap();
    assert!(build.status.success());
    assert_eq!(
        status["build"],
        serde_json::from_slice::<Value>(&build.stdout).unwrap()
    );

    let scope = &status["reviewed_scope"];
    assert_eq!(scope["mode"], "branch");
    for (field, revision) in [("head", "HEAD"), ("base", "maintenance-base")] {
        let oid = command("git", root.path())
            .args(["rev-parse", revision])
            .output()
            .unwrap();
        assert!(oid.status.success());
        assert_eq!(
            scope[field],
            std::str::from_utf8(&oid.stdout).unwrap().trim()
        );
    }
    assert_eq!(scope["source_evidence_sha256"].as_str().unwrap().len(), 64);
}

#[test]
fn local_patch_honors_repository_path_quoting() {
    let root = fixture();
    let file = root.path().join("repo/☃.js");
    fs::write(&file, "export default 1;\n").unwrap();
    git(root.path(), &["add", "--", "☃.js"]);
    git(root.path(), &["commit", "-qm", "Track Unicode filename"]);
    fs::write(file, "export default 2;\n").unwrap();

    for (setting, header) in [
        ("false", "diff --git a/☃.js b/☃.js"),
        (
            "true",
            r#"diff --git "a/\342\230\203.js" "b/\342\230\203.js""#,
        ),
    ] {
        git(root.path(), &["config", "core.quotePath", setting]);
        let mut guest = Guest::start(root.path(), &["--mode", "local"]);
        let pass = guest.pass(1);
        assert!(
            pass["prompt"]
                .as_str()
                .unwrap()
                .lines()
                .any(|line| line == header)
        );
        guest.send(&response(&pass, "selected", CLEAN));
        let terminal = guest.finish(0);
        let status = &terminal["status"];
        assert_eq!(status["report_produced"], true);
        assert_eq!(status["reviewed_scope"]["mode"], "local");
        assert_eq!(status["reviewed_scope"]["head"], Value::Null);
        assert_eq!(
            status["reviewed_scope"]["source_evidence_sha256"]
                .as_str()
                .unwrap()
                .len(),
            64
        );
    }
}

#[test]
fn reviews_the_staged_defect_after_the_working_file_is_fixed() {
    let root = fixture();
    let file = root.path().join("repo/discount.js");
    fs::write(&file, BASE.replace(">= 100", "> 100")).unwrap();
    git(root.path(), &["add", "discount.js"]);
    fs::write(&file, BASE).unwrap();
    let mut guest = Guest::start(root.path(), &["--mode", "local", "--max-priority", "P3"]);
    let pass = guest.pass(1);
    let prompt = pass["prompt"].as_str().unwrap();
    assert!(prompt.contains("1 staged, 1 unstaged, 0 untracked"));
    assert!(prompt.contains("+  return total > 100;"));
    let id = |prefix| {
        prompt
            .split_once(prefix)
            .unwrap()
            .1
            .split_whitespace()
            .next()
            .unwrap()
    };
    let finding = json!({"title":"Restore the inclusive threshold","body":"An order of exactly 100 loses its discount.",
        "confidence":1,"category":"regression","priority":"P2","code_location":{"file_path":"discount.js","line":3},
        "source_attribution":{"record_id":id("record_id="),"target":"index","source_id":id("index source_id="),
        "side":"present","column":3,"excerpt":"return total > 100;"}});
    let mut report: Value = serde_json::from_str(CLEAN).unwrap();
    report["findings"] = json!([finding]);
    report["overall_correctness"] = json!("patch is incorrect");
    guest.send(&response(&pass, "selected", &report.to_string()));
    let terminal = guest.finish(1);
    assert_eq!(terminal["status"]["report_produced"], true);
    assert_eq!(
        terminal["status"]["effective_models"],
        json!(["fixture/selected"])
    );
    assert_eq!(
        terminal["report"]["findings"][0]["code_location"],
        json!({"file_path":"discount.js","line":3})
    );
}

#[test]
fn refuses_invalid_responses_and_changed_source_without_a_verdict() {
    let root = fixture();
    for case in [
        "wrong-run",
        "wrong-pass",
        "wrong-digest",
        "wrong-model",
        "missing-model",
        "malformed",
        "oversize",
        "truncated",
        "eof",
        "failed",
        "unknown-status",
        "failed-with-output",
        "mutated",
    ] {
        let mut guest = Guest::start(root.path(), &["--mode", "commit", "--commit", "HEAD"]);
        let pass = guest.pass(1);
        let mut reply = response(&pass, "selected", CLEAN);
        match case {
            "wrong-run" => reply["run_id"] = json!("other"),
            "wrong-pass" => reply["pass"] = json!(2),
            "wrong-digest" => reply["prompt_sha256"] = json!("other"),
            "wrong-model" => reply["model"] = json!("fixture/different"),
            "unknown-status" => reply["status"] = json!("unknown"),
            "failed-with-output" => reply["status"] = json!("failed"),
            "missing-model" => {
                reply.as_object_mut().unwrap().remove("model");
            }
            "failed" => {
                reply["status"] = json!("failed");
                reply["output"] = Value::Null;
                reply["model"] = Value::Null;
            }
            "mutated" => git(
                root.path(),
                &["commit", "--allow-empty", "-qm", "Move HEAD"],
            ),
            _ => (),
        }
        match case {
            "oversize" => guest
                .child
                .stdin
                .as_mut()
                .unwrap()
                .write_all(&vec![b'x'; 2_000_001])
                .unwrap(),
            "malformed" => guest
                .child
                .stdin
                .as_mut()
                .unwrap()
                .write_all(b"{bad}\n")
                .unwrap(),
            "truncated" => {
                guest
                    .child
                    .stdin
                    .as_mut()
                    .unwrap()
                    .write_all(reply.to_string().as_bytes())
                    .unwrap();
                drop(guest.child.stdin.take());
            }
            "eof" => drop(guest.child.stdin.take()),
            _ => guest.send(&reply),
        }
        let terminal = guest.finish(1);
        assert_eq!(terminal["report"], Value::Null, "{case}");
        assert_eq!(terminal["status"]["report_produced"], false, "{case}");
        let reason = match case {
            "mutated" => "source_changed",
            "eof" => "guest_disconnected",
            "failed" => "execution_failed",
            _ => "invalid_report",
        };
        assert_eq!(terminal["status"]["reason"], reason, "{case}");
    }
}

#[test]
fn discovers_only_a_complete_matching_installation() {
    let root = fixture();
    let skill = root.path().join("installed");
    assert!(
        command(BIN, root.path())
            .args(["skill", "export", "--dir"])
            .arg(&skill)
            .output()
            .unwrap()
            .status
            .success()
    );
    let verify = || {
        command(BIN, root.path())
            .args(["guest", "verify-stream-v1"])
            .arg(&skill)
            .output()
            .unwrap()
    };
    assert_eq!(verify().stdout, b"autoreview-stdio-v1");
    fs::write(skill.join("SKILL.md"), "modified").unwrap();
    let rejected = verify();
    assert!(!rejected.status.success() && rejected.stdout.is_empty());
    let mut guest = Guest::start(root.path(), &["--json-output", "outside"]);
    assert_eq!(guest.finish(1)["report"], Value::Null);
    let mut clean_main = Guest::start(root.path(), &[]);
    let terminal = clean_main.finish(1);
    assert_eq!(terminal["report"], Value::Null);
}

#[test]
fn binds_consecutive_passes_to_one_run_and_one_admitted_model() {
    let root = fixture();
    git(root.path(), &["switch", "-c", "scope/note-☃"]);
    for name in ["first.txt", "second.txt"] {
        let content = format!("{name}: {}\n", "x".repeat(70)).repeat(4200);
        fs::write(root.path().join("repo").join(name), content).unwrap();
    }
    git(root.path(), &["add", "first.txt", "second.txt"]);
    git(
        root.path(),
        &["commit", "-qm", "Changes requiring two passes"],
    );
    for changed in [false, true] {
        let mut guest = Guest::start(
            root.path(),
            &[
                "--mode",
                "commit",
                "--commit",
                "HEAD",
                "--prompt",
                "Check both files.",
            ],
        );
        let first = guest.pass(1);
        assert_eq!(first["passes"], 2);
        guest.send(&response(&first, "selected", CLEAN));
        let second = guest.pass(2);
        for (ordinal, pass) in [1, 2].into_iter().zip([&first, &second]) {
            let prompt = pass["prompt"].as_str().unwrap();
            assert!(prompt.contains(&format!("Pass {ordinal:04}/0002.\n")));
            for instruction in [
                r#"Branch: "scope/note-\u2603""#,
                "likelihood/impact vs fix cost",
                "Smallest changed repo file:line",
                "Only commit/author blame needs a verified raw-parent patch",
                "No project runs or nested reviews",
                "No questions",
                "Read-only. Check external contracts",
                "Unsupported/unfinished: incomplete",
                "Uncertainty in overall_explanation",
                "Check both files.",
            ] {
                assert!(prompt.contains(instruction), "{instruction}");
            }
        }
        assert_eq!(first["run_id"], second["run_id"]);
        assert_ne!(first["prompt_sha256"], second["prompt_sha256"]);
        guest.send(&response(
            &second,
            if changed { "different" } else { "selected" },
            CLEAN,
        ));
        let terminal = guest.finish(i32::from(changed));
        assert_eq!(terminal["status"]["report_produced"], !changed);
        if changed {
            assert_eq!(terminal["report"], Value::Null);
        } else {
            assert_eq!(
                terminal["report"]["pass_reports"].as_array().unwrap().len(),
                2
            );
        }
    }
}

#[cfg(unix)]
#[test]
fn signal_interrupts_an_open_pipe_while_the_host_withholds_its_reply() {
    let root = fixture();
    let mut guest = Guest::start(root.path(), &["--mode", "commit", "--commit", "HEAD"]);
    guest.pass(1);
    rustix::process::kill_process(
        rustix::process::Pid::from_child(&guest.child),
        rustix::process::Signal::TERM,
    )
    .unwrap();
    let result = guest.finish(143);
    assert_eq!(result["status"]["status"], "interrupted");
    assert_eq!(result["report"], Value::Null);
}

#[cfg(windows)]
#[test]
fn direct_openclaw_and_file_handoff_still_require_posix() {
    let root = fixture();
    for args in [
        &[
            "--engine", "openclaw", "--mode", "commit", "--commit", "HEAD",
        ][..],
        &["guest", "run", "unused-directory"],
    ] {
        let result = command(BIN, root.path()).args(args).output().unwrap();
        assert_eq!(result.status.code(), Some(2));
        assert!(String::from_utf8_lossy(&result.stderr).contains("POSIX"));
        assert!(result.stdout.is_empty());
    }
}

#[cfg(unix)]
#[test]
fn signal_interrupts_partial_request_and_terminal_with_stdout_held_open() {
    use std::io::Read;
    use std::time::Instant;

    let root = fixture();
    fs::write(
        root.path().join("repo/large.txt"),
        "hello world\n".repeat(26_000),
    )
    .unwrap();
    git(root.path(), &["add", "large.txt"]);
    git(
        root.path(),
        &["commit", "-qm", "Large enough to fill the pipe"],
    );
    for terminal in [false, true] {
        let (hold, paused) = mpsc::channel();
        let mut guest = Guest::with_reader(
            root.path(),
            &[
                "--mode",
                "commit",
                "--commit",
                if terminal { "HEAD^" } else { "HEAD" },
            ],
            move |mut reader, records| {
                if terminal {
                    let mut request = String::new();
                    reader.read_line(&mut request).unwrap();
                    records.send(request).unwrap();
                }
                let mut prefix = [0; 1];
                reader.read_exact(&mut prefix).unwrap();
                hold.send((prefix, reader)).unwrap();
            },
        );
        if terminal {
            let request = guest.pass(1);
            assert_eq!(request["passes"], 1);
            let mut report: Value = serde_json::from_str(CLEAN).unwrap();
            report["findings"] = Value::Array(
                (0..160)
                    .map(|i| {
                        json!({
                            "title":format!("Finding {i}"),
                            "body":"x".repeat(1900),
                            "confidence":1,"category":"regression","priority":"P0",
                            "code_location":{"file_path":"discount.js","line":3}
                        })
                    })
                    .collect(),
            );
            report["overall_correctness"] = json!("patch is incorrect");
            guest.send(&response(&request, "selected", &report.to_string()));
        }
        let (prefix, mut reader) = paused.recv_timeout(Duration::from_secs(40)).unwrap();
        assert_eq!(prefix, *b"{");
        rustix::process::kill_process(
            rustix::process::Pid::from_child(&guest.child),
            rustix::process::Signal::TERM,
        )
        .unwrap();
        // Both pipes remain open and undrained until the process exits. A
        // cancellation implemented solely through EOF or EPIPE fails here.
        let deadline = Instant::now() + Duration::from_secs(5);
        let exit = loop {
            if let Some(exit) = guest.child.try_wait().unwrap() {
                break exit;
            }
            assert!(
                Instant::now() < deadline,
                "stdout backpressure held the guest alive"
            );
            std::thread::sleep(Duration::from_millis(20));
        };
        assert_eq!(exit.code(), Some(143));
        let mut tail = Vec::new();
        reader.read_to_end(&mut tail).unwrap();
        assert!(
            !tail.contains(&b'\n'),
            "published a full record after revocation"
        );
    }
}
