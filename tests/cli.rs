use sha2::{Digest, Sha256};
use std::fs;
use std::path::Path;
use std::process::{Command, Output};
use tempfile::{TempDir, tempdir};

fn autoreview(repo: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_autoreview"))
        .current_dir(repo)
        .args(args)
        .output()
        .unwrap()
}

fn git(repo: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .current_dir(repo)
        .args([
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.invalid",
            "-c",
            "commit.gpgSign=false",
            "-c",
            "core.autocrlf=false",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout)
        .unwrap()
        .trim_end()
        .to_owned()
}

fn fixture(contents: &[u8], format: &str) -> TempDir {
    let directory = tempdir().unwrap();
    let repo = directory.path();
    git(
        repo,
        &["init", "--quiet", &format!("--object-format={format}")],
    );
    fs::create_dir(repo.join("nested")).unwrap();
    fs::write(repo.join("nested/report [draft].txt"), contents).unwrap();
    git(repo, &["add", "--all"]);
    git(repo, &["commit", "-qm", "fixture"]);
    directory
}

fn manifest(repo: &Path, revision: &str, file: &str) -> serde_json::Value {
    let out = autoreview(repo, &["capture", "--commit", revision, "--path", file]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).unwrap()
}

#[test]
fn version_hashes_the_executing_file_outside_a_repository() {
    let directory = tempdir().unwrap();
    let output = autoreview(directory.path(), &["--version"]);
    let bytes = fs::read(env!("CARGO_BIN_EXE_autoreview")).unwrap();
    let digest = hex::encode(Sha256::digest(bytes));
    assert!(output.status.success());
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        format!("autoreview source-sha256:{digest}\n")
    );
    let info: serde_json::Value =
        serde_json::from_slice(&autoreview(directory.path(), &["--build-info"]).stdout).unwrap();
    assert_eq!(info["executable_sha256"], digest);
    assert_eq!(info["version"], env!("CARGO_PKG_VERSION"));
}

#[test]
fn help_and_missing_values_stop_before_repository_or_reviewer_access() {
    let dir = tempdir().unwrap();
    for args in [
        vec!["--help"],
        vec!["-h"],
        vec!["--engine", "claude", "--help"],
    ] {
        let out = autoreview(dir.path(), &args);
        assert!(out.status.success());
        let usage = String::from_utf8(out.stdout).unwrap();
        for control in [
            "--model",
            "--no-tools",
            "--max-priority",
            "--engine-timeout-seconds",
            "harness --fixture benign",
        ] {
            assert!(usage.contains(control), "missing {control} in help");
        }
    }
    for args in [
        ["--prompt", "--dry-run"],
        ["--dataset", "--no-web-search"],
        ["--prompt", "-h"],
        ["--prompt", "--"],
    ] {
        let out = autoreview(dir.path(), &args);
        assert_eq!(out.status.code(), Some(2));
        assert!(
            String::from_utf8(out.stderr)
                .unwrap()
                .contains(&format!("missing value for {}", args[0]))
        );
    }
    for value in ["-", "-1", "-.5", "-one literal phrase"] {
        assert!(
            autoreview(dir.path(), &["--prompt", value, "--help"])
                .status
                .success()
        );
    }
    for budget in ["0", "-1", "_1", "1_", "1__2", "①", "18446744073709551616x"] {
        let out = autoreview(dir.path(), &["--max-prompt-bytes", budget, "--help"]);
        assert_eq!(out.status.code(), Some(2));
        assert!(
            String::from_utf8(out.stderr)
                .unwrap()
                .contains("positive integer")
        );
    }
    assert!(
        autoreview(dir.path(), &["--prompt=--dry-run", "--help"])
            .status
            .success()
    );
    let first = autoreview(dir.path(), &["--version"]);
    let last = autoreview(dir.path(), &["--mode", "local", "--version"]);
    assert!(last.status.success());
    assert_eq!(first.stdout, last.stdout);
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
}

#[test]
fn timeout_and_pass_arguments_preserve_release_error_and_override_order() {
    let dir = tempdir().unwrap();
    for (key, flag, valid, diagnostic) in [
        (
            "AUTOREVIEW_ENGINE_TIMEOUT_SECONDS",
            "--engine-timeout-seconds",
            "2.5",
            "positive number",
        ),
        (
            "AUTOREVIEW_MAX_REVIEW_PASSES",
            "--max-review-passes",
            "2",
            "positive integer",
        ),
    ] {
        let run = |default: &str, args: &[&str]| {
            Command::new(env!("CARGO_BIN_EXE_autoreview"))
                .current_dir(dir.path())
                .env("PATH", dir.path())
                .env(key, default)
                .args(args)
                .output()
                .unwrap()
        };
        for (default, args) in [
            ("0", vec!["--dry-run"]),
            (
                "0",
                vec!["guest", "stream-v1", "--mode", "commit", "--commit", "HEAD"],
            ),
            (valid, vec![flag, "0", "--help"]),
            (
                valid,
                vec![flag, "fixture-invalid-value", flag, valid, "--version"],
            ),
        ] {
            let out = run(default, &args);
            assert_eq!(out.status.code(), Some(2), "{args:?}");
            let message = String::from_utf8(out.stderr).unwrap();
            assert!(
                message.contains(flag) && message.contains(diagnostic),
                "{message}"
            );
            assert!(!message.contains("fixture-invalid-value"));
        }
        assert!(run("0", &["--version"]).status.success());
        let out = run("0", &[flag, valid, "--help"]);
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

#[test]
fn captures_pinned_bytes_in_both_git_object_formats() {
    let original: Vec<u8> = (0_u8..=255).cycle().take(1024 * 1024 + 7).collect();
    let name = "nested/report [draft].txt";
    for format in ["sha1", "sha256"] {
        let directory = fixture(&original, format);
        let repo = directory.path();
        let commit = git(repo, &["rev-parse", "HEAD"]);
        let blob = git(repo, &["rev-parse", &format!("HEAD:{name}")]);
        fs::write(repo.join(name), "different staged bytes\n").unwrap();
        git(repo, &["add", "--all"]);
        fs::write(repo.join(name), "different working bytes\n").unwrap();
        let actual = manifest(&repo.join("nested"), &commit, name);
        assert_eq!(
            actual,
            serde_json::json!({
                "commit":commit, "blob":blob, "path":name, "mode":"100644",
                "bytes":original.len(), "sha256":hex::encode(Sha256::digest(&original))
            })
        );
    }
}

#[test]
fn empty_committed_file_and_failure_paths_are_distinct() {
    let directory = fixture(b"", "sha1");
    let repo = directory.path();
    let file = "nested/report [draft].txt";
    let actual = manifest(repo, "HEAD", file);
    assert_eq!(actual["bytes"], 0);
    assert_eq!(actual["sha256"], hex::encode(Sha256::digest([])));
    for (revision, path) in [
        ("HEAD", "nested"),
        ("HEAD", "absent"),
        ("missing-ref", file),
        ("HEAD", "../outside"),
        ("HEAD", "/outside"),
        ("HEAD", "nested/*.txt"),
    ] {
        let result = autoreview(repo, &["capture", "--path", path, "--commit", revision]);
        assert!(!result.status.success(), "{revision} {path}");
        assert!(result.stdout.is_empty());
    }
    let review = autoreview(repo, &["--mode", "local"]);
    assert!(!review.status.success());
    assert!(review.stdout.is_empty());
}

#[test]
fn symlink_tree_entry_is_rejected_even_when_checkout_materializes_it_as_text() {
    let directory = fixture(b"target\n", "sha1");
    let repo = directory.path();
    let blob = git(repo, &["rev-parse", "HEAD:nested/report [draft].txt"]);
    git(
        repo,
        &[
            "update-index",
            "--add",
            "--cacheinfo",
            &format!("120000,{blob},alias"),
        ],
    );
    git(repo, &["commit", "-qm", "link fixture"]);
    let result = autoreview(repo, &["capture", "--commit", "HEAD", "--path", "alias"]);
    assert!(!result.status.success());
    assert!(result.stdout.is_empty());
}

#[test]
fn native_commit_refuses_unsupported_input_before_launch() {
    let directory = tempdir().unwrap();
    let repo = directory.path().join("repo");
    fs::create_dir(&repo).unwrap();
    git(&repo, &["init", "--template="]);
    let status = directory.path().join("status.json");
    for (name, body) in [
        ("settings.secret.txt", "SECRET_FIXTURE\0"),
        ("binary.js", "\0\u{0001}"),
    ] {
        fs::write(repo.join(name), body).unwrap();
        git(&repo, &["add", "--", name]);
        git(&repo, &["commit", "-qm", "unsupported input"]);
        fs::write(&status, "old clean status").unwrap();
        let out = autoreview(
            &repo,
            &[
                "--mode",
                "commit",
                "--codex-bin",
                "missing-reviewer",
                "--status-output",
                status.to_str().unwrap(),
            ],
        );
        assert!(!out.status.success());
        let err = String::from_utf8(out.stderr).unwrap();
        assert!(err.contains("binary"), "{err}");
        assert!(!err.contains("SECRET_FIXTURE"));
        assert!(!status.exists());
    }
}

#[cfg(unix)]
#[test]
fn incomplete_cli_status_distinguishes_coverage_and_validation() {
    use serde_json::{Value, json};
    use std::os::unix::fs::PermissionsExt;

    let root = tempdir().unwrap();
    let repo = fixture(b"changed line\n", "sha1");
    let engine = root.path().join("reviewer");
    let status = root.path().join("status.json");
    let report = root.path().join("report.json");
    let clean = json!({"findings":[],"overall_correctness":"patch is correct",
        "overall_explanation":"synthetic provider text","overall_confidence":1,"review_completion":"complete"});
    let mut incomplete = clean.clone();
    incomplete["review_completion"] = json!("incomplete");
    let mut rejected = clean.clone();
    rejected["findings"] = json!([{"title":"synthetic finding","body":"synthetic finding text",
        "priority":"P0","confidence":1,"category":"bug","code_location":{"file_path":"outside.txt","line":1},
        "source_attribution":null}]);
    let mut invalid = rejected.clone();
    invalid["findings"][0]["code_location"]["line"] = json!(0);
    let mut combined = rejected.clone();
    combined["review_completion"] = json!("incomplete");
    let run = |provider: &Value, mode: &str, required: bool| {
        fs::write(&engine, format!(
            "#!/bin/sh\ncase \"$1\" in\n--version) echo 0.79.0;;\n--help) echo '--print --no-approve --no-session --no-context-files --no-extensions --no-skills --no-prompt-templates --no-themes --no-tools --thinking';;\n*) printf '%s\\n' '{provider}';;\nesac\n",
        )).unwrap();
        fs::set_permissions(&engine, fs::Permissions::from_mode(0o700)).unwrap();
        let mut command = Command::new(env!("CARGO_BIN_EXE_autoreview"));
        command
            .env_clear()
            .env("HOME", root.path())
            .env("TMPDIR", root.path())
            .env("PATH", std::env::var_os("PATH").unwrap())
            .current_dir(repo.path())
            .args(["--mode", mode, "--engine", "pi", "--pi-bin"])
            .arg(&engine)
            .arg("--json-output")
            .arg(&report)
            .arg("--status-output")
            .arg(&status);
        if required {
            command.args(["--require-finding", "synthetic missing requirement"]);
        }
        let out = command.output().unwrap();
        let bytes = fs::read(&status)
            .unwrap_or_else(|err| panic!("{err}: {}", String::from_utf8_lossy(&out.stderr)));
        (
            out.status.code().unwrap(),
            serde_json::from_slice::<Value>(&bytes).unwrap(),
        )
    };
    for (provider, required, code, label, reasons) in [
        (&clean, false, 0, "scoped-clean", &[][..]),
        (
            &incomplete,
            false,
            2,
            "incomplete",
            &["provider_incomplete"][..],
        ),
        (
            &rejected,
            false,
            2,
            "incomplete",
            &["scope_rejected_findings"][..],
        ),
        (
            &clean,
            true,
            2,
            "incomplete",
            &["missing_required_findings"][..],
        ),
        (
            &combined,
            true,
            2,
            "incomplete",
            &[
                "provider_incomplete",
                "scope_rejected_findings",
                "missing_required_findings",
            ][..],
        ),
    ] {
        let (actual_code, mut sidecar) = run(provider, "commit", required);
        assert_eq!(actual_code, code);
        let fields = sidecar.as_object_mut().unwrap();
        assert_eq!(
            fields.remove("incomplete_reasons"),
            (!reasons.is_empty()).then(|| json!(reasons))
        );
        assert!(fields.remove("build").is_some());
        assert!(fields.remove("reviewed_scope").is_some());
        assert_eq!(
            sidecar,
            json!({"schema_version":1,"status":label,"exit_code":code,"engine":"pi",
            "report_produced":true,"reason":null,"reviewer_exit_code":null,"timed_out":false})
        );
        let published: Value = serde_json::from_slice(&fs::read(&report).unwrap()).unwrap();
        assert_eq!(published["review_status"], label);
        assert!(published.get("incomplete_reasons").is_none());
        assert!(
            published["provider_report"]
                .get("review_completion")
                .is_none()
        );
        assert_eq!(
            published["provider_report"]["findings"],
            provider["findings"]
        );
    }
    let prior = fs::read(&report).unwrap();
    let (code, failure) = run(&invalid, "commit", false);
    assert_eq!(code, 1);
    assert_eq!(failure["status"], "reviewer_unavailable");
    assert_eq!(failure["reason"], "invalid_report");
    assert_eq!(failure["report_produced"], false);
    assert!(failure.get("incomplete_reasons").is_none());
    assert_eq!(fs::read(&report).unwrap(), prior);

    let mixed_path = "nested/report [draft].txt";
    let tracked = repo.path().join(mixed_path);
    fs::write(&tracked, b"staged change\n").unwrap();
    git(repo.path(), &["add", "--", mixed_path]);
    fs::write(&tracked, b"unstaged change\n").unwrap();
    rejected["findings"][0]["code_location"]["file_path"] = json!(mixed_path);
    let (code, sidecar) = run(&rejected, "local", false);
    assert_eq!(code, 2);
    assert_eq!(
        sidecar["incomplete_reasons"],
        json!(["attribution_rejected_findings"])
    );
    let published: Value = serde_json::from_slice(&fs::read(&report).unwrap()).unwrap();
    assert_eq!(published["findings"], json!([]));
    assert_eq!(
        published["attribution_rejected_findings"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn native_commit_refuses_output_aliases_before_clearing_status() {
    let directory = tempdir().unwrap();
    let repo = directory.path().join("repo");
    fs::create_dir(&repo).unwrap();
    git(&repo, &["init", "--template="]);
    let json = directory.path().join("report.json");
    let status = directory.path().join("status.json");
    fs::write(&json, "prior report").unwrap();
    fs::hard_link(&json, &status).unwrap();
    let out = autoreview(
        &repo,
        &[
            "--mode",
            "commit",
            "--json-output",
            json.to_str().unwrap(),
            "--status-output",
            status.to_str().unwrap(),
        ],
    );
    assert!(!out.status.success());
    assert!(String::from_utf8(out.stderr).unwrap().contains("distinct"));
    assert_eq!(fs::read(&status).unwrap(), b"prior report");
}

#[test]
fn native_commit_serializes_writers_and_rejects_filesystem_aliases() {
    let base = tempdir().unwrap();
    let repo = base.path().join("repo");
    fs::create_dir(&repo).unwrap();
    git(&repo, &["init", "--template="]);
    let status = base.path().join("status.json");
    fs::write(&status, b"prior").unwrap();
    let lock = fs::File::create(base.path().join(".status.json.autoreview.lock")).unwrap();
    fs2::FileExt::try_lock_exclusive(&lock).unwrap();
    let out = autoreview(
        &repo,
        &[
            "--mode",
            "commit",
            "--status-output",
            status.to_str().unwrap(),
        ],
    );
    assert!(String::from_utf8(out.stderr).unwrap().contains("in use"));
    assert_eq!(fs::read(&status).unwrap(), b"prior");
    let a = base.path().join("é.json");
    let b = base.path().join("e\u{301}.json");
    fs::write(&a, "probe").unwrap();
    let aliases = b.exists();
    fs::remove_file(&a).unwrap();
    if aliases {
        let out = autoreview(
            &repo,
            &[
                "--mode",
                "commit",
                "--json-output",
                a.to_str().unwrap(),
                "--status-output",
                b.to_str().unwrap(),
            ],
        );
        assert!(String::from_utf8(out.stderr).unwrap().contains("distinct"));
    }
}

#[test]
fn installed_skill_is_bound_to_its_binary_and_is_never_overwritten() {
    let root = tempdir().unwrap();
    let dest = root.path().join("selected skill");
    let dir = dest.to_str().unwrap();
    let export = || autoreview(root.path(), &["skill", "export", "--dir", dir]);
    let verify = || autoreview(root.path(), &["skill", "verify", "--dir", dir]);
    assert!(export().status.success());
    assert_eq!(export().stdout, verify().stdout);
    #[cfg(unix)]
    {
        let verified = autoreview(root.path(), &["guest", "verify", dir]);
        assert!(verified.status.success());
        assert_eq!(verified.stdout, b"autoreview-exec-v1");
    }
    let saved = fs::read(dest.join("SKILL.md")).unwrap();
    fs::write(dest.join("SKILL.md"), b"obsolete instructions").unwrap();
    assert!(!verify().status.success());
    #[cfg(unix)]
    assert!(
        !autoreview(root.path(), &["guest", "verify", dir])
            .status
            .success()
    );
    assert!(!export().status.success());
    assert_eq!(
        fs::read(dest.join("SKILL.md")).unwrap(),
        b"obsolete instructions"
    );
    fs::write(dest.join("SKILL.md"), saved).unwrap();
    let info: serde_json::Value = serde_json::from_slice(&verify().stdout).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let exe = dest.join(info["entrypoint"].as_str().unwrap());
        fs::set_permissions(&exe, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(!verify().status.success());
        assert!(!export().status.success());
        fs::set_permissions(exe, fs::Permissions::from_mode(0o755)).unwrap();
    }
    fs::remove_file(dest.join(info["entrypoint"].as_str().unwrap())).unwrap();
    assert!(!verify().status.success());
    #[cfg(unix)]
    {
        let link = root.path().join("linked skill");
        let path = link.to_str().unwrap();
        let original = root.path().join("cargo-install");
        fs::copy(env!("CARGO_BIN_EXE_autoreview"), &original).unwrap();
        assert!(
            Command::new(&original)
                .args(["skill", "export", "--dir", path, "--symlink"])
                .output()
                .unwrap()
                .status
                .success()
        );
        assert!(link.symlink_metadata().unwrap().is_symlink());
        fs::write(original, b"reinstalled in place").unwrap();
        assert!(
            Command::new(link.join("scripts/autoreview"))
                .arg("--version")
                .output()
                .unwrap()
                .status
                .success()
        );
        assert!(
            autoreview(root.path(), &["skill", "verify", "--dir", path])
                .status
                .success()
        );
    }
}
