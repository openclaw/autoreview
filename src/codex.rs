use process_wrap::std::*;
use serde_json::{Value, json};
use std::env;
use std::fs::{self, File};
use std::io::{self, Read, Seek, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant};
use tempfile::TempDir;

use crate::commit::{Repository, executable};

pub struct Failure {
    pub reason: &'static str,
    pub code: Option<i32>,
    pub signal: usize,
}
impl Failure {
    pub fn new(reason: &'static str) -> Self {
        Self {
            reason,
            code: None,
            signal: 0,
        }
    }
}
pub fn signals() -> io::Result<Arc<AtomicUsize>> {
    let signal = Arc::new(AtomicUsize::new(0));
    #[cfg(unix)]
    for s in [
        signal_hook::consts::SIGINT,
        signal_hook::consts::SIGTERM,
        signal_hook::consts::SIGHUP,
    ] {
        signal_hook::flag::register_usize(s, signal.clone(), s as usize)?;
    }
    #[cfg(windows)]
    {
        let copy = signal.clone();
        ctrlc::set_handler(move || copy.store(2, Ordering::Release)).map_err(io::Error::other)?;
    }
    Ok(signal)
}
pub fn interrupted(signal: &AtomicUsize) -> Result<(), Failure> {
    let s = signal.load(Ordering::Acquire);
    if s == 0 {
        Ok(())
    } else {
        Err(Failure {
            reason: "interrupted",
            code: None,
            signal: s,
        })
    }
}
fn usage(event: Option<&Value>, completed: bool) -> Value {
    let keys = [
        "input_tokens",
        "cached_input_tokens",
        "output_tokens",
        "reasoning_output_tokens",
    ];
    let tokens = event
        .filter(|v| {
            keys.iter().all(|k| v[k].is_u64()) && keys.iter().any(|k| v[k].as_u64() != Some(0))
        })
        .map(|v| {
            Value::Object(
                keys.into_iter()
                    .map(|k| (k.to_owned(), v[k].clone()))
                    .collect(),
            )
        });
    let known = usize::from(tokens.is_some());
    json!({"attempts":1,"reported_attempts":known,"unknown_attempts":1-known,"partial_attempts":usize::from(known==1 && !completed),"complete":known==1 && completed,"tokens":tokens})
}

pub fn add_usage(total: &mut Value, next: &Value) -> Result<(), Failure> {
    if total.is_null() {
        *total = next.clone();
        return Ok(());
    }
    let add = |v: &Value, n: &Value| {
        v.as_u64()
            .unwrap_or(0)
            .checked_add(n.as_u64().unwrap_or(0))
            .map(Value::from)
            .ok_or_else(|| Failure::new("invalid_report"))
    };
    for key in [
        "attempts",
        "reported_attempts",
        "unknown_attempts",
        "partial_attempts",
    ] {
        total[key] = add(&total[key], &next[key])?;
    }
    total["complete"] = Value::from(total["complete"] == true && next["complete"] == true);
    if let Some(tokens) = next["tokens"].as_object() {
        for (key, n) in tokens {
            total["tokens"][key] = add(&total["tokens"][key], n)?;
        }
    }
    Ok(())
}

pub struct Runner {
    runtime: TempDir,
    workspace: PathBuf,
    binary: PathBuf,
    path: std::ffi::OsString,
}
const SCHEMA: &[u8] = include_bytes!("provider-schema.json");
impl Runner {
    pub fn new(repo: &Repository, bin: &Path) -> io::Result<Self> {
        let temp = env::temp_dir().canonicalize()?;
        if temp.starts_with(&repo.root)
            || (cfg!(target_os = "macos")
                && ["/tmp", "/private/tmp", "/var/tmp", "/private/var/tmp"]
                    .iter()
                    .any(|s| temp.starts_with(s)))
        {
            return Err(io::Error::other(
                "Codex needs a private temporary root outside the repository and macOS shared scratch",
            ));
        }
        let mut builder = tempfile::Builder::new();
        builder.prefix("autoreview-codex-");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            builder.permissions(fs::Permissions::from_mode(0o700));
        }
        let runtime = builder.tempdir_in(temp)?;
        let workspace = runtime.path().join("workspace");
        for name in [
            "workspace",
            "home",
            "codex",
            "state",
            "log",
            "config",
            "cache",
            "data",
            "tmp",
        ] {
            fs::create_dir(runtime.path().join(name))?;
        }
        fs::write(runtime.path().join("schema.json"), SCHEMA)?;
        let binary = executable(bin, &repo.path, &repo.root)?;
        Ok(Self {
            runtime,
            workspace,
            binary,
            path: repo.path.clone(),
        })
    }

    fn command(&self) -> Command {
        let r = self.runtime.path();
        let mut cmd = Command::new(&self.binary);
        cmd.env_clear()
            .current_dir(&self.workspace)
            .env("PATH", &self.path);
        for (key, dir) in [
            ("HOME", "home"),
            ("USERPROFILE", "home"),
            ("CODEX_HOME", "codex"),
            ("XDG_CONFIG_HOME", "config"),
            ("XDG_DATA_HOME", "data"),
            ("XDG_STATE_HOME", "state"),
            ("XDG_CACHE_HOME", "cache"),
            ("TMPDIR", "tmp"),
            ("TMP", "tmp"),
            ("TEMP", "tmp"),
        ] {
            cmd.env(key, r.join(dir));
        }
        for key in ["SystemRoot", "WINDIR", "LANG"] {
            if let Some(v) = env::var_os(key) {
                cmd.env(key, v);
            }
        }
        cmd.stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        cmd
    }
    fn isolation(&self, cmd: &mut Command) {
        let mut access = r#"{":minimal"="read",":workspace_roots"="read""#.to_owned();
        if cfg!(target_os = "macos") {
            for path in ["/tmp", "/private/tmp", "/var/tmp", "/private/var/tmp"] {
                access.push_str(&format!(",\"{path}{{,/**}}\"=\"deny\""));
            }
        }
        access.push('}');
        for value in [
            "project_doc_max_bytes=0",
            "features.shell_snapshot=false",
            "features.hooks=false",
            "features.plugins=false",
            "skills.include_instructions=false",
            "skills.config=[]",
            "allow_login_shell=false",
            // The Linux sandbox re-exec needs PATH and the isolated HOME.
            // Codex's core allowlist excludes the reviewer's API credential.
            "shell_environment_policy.inherit=\"core\"",
            "shell_environment_policy.experimental_use_profile=false",
            "web_search=\"disabled\"",
            "default_permissions=\"autoreview\"",
        ] {
            cmd.args(["-c", value]);
        }
        cmd.args(["-c", &format!("permissions.autoreview.filesystem={access}")]);
        let quote = |p: &Path| serde_json::to_string(&p.to_string_lossy()).unwrap();
        cmd.args([
            "-c",
            &format!(
                "projects={{{}={{trust_level=\"untrusted\"}}}}",
                quote(&self.workspace)
            ),
        ]);
        for (key, dir) in [("sqlite_home", "state"), ("log_dir", "log")] {
            cmd.args([
                "-c",
                &format!("{key}={}", quote(&self.runtime.path().join(dir))),
            ]);
        }
    }

    pub fn spool(&self) -> io::Result<File> {
        tempfile::tempfile_in(self.runtime.path())
    }

    pub fn preflight(&self, signal: &AtomicUsize) -> Result<(), Failure> {
        let mut cmd = self.command();
        cmd.arg("--version");
        supervise(
            cmd,
            self.runtime.path(),
            Duration::from_secs(15),
            signal,
            None,
        )?;
        if cfg!(target_os = "linux") {
            let mut cmd = self.command();
            cmd.args([
                "sandbox",
                "--include-managed-config",
                "--permission-profile",
                "autoreview",
            ]);
            self.isolation(&mut cmd);
            cmd.arg("-C")
                .arg(&self.workspace)
                .arg("--")
                .arg(&self.binary)
                .arg("--version");
            supervise(
                cmd,
                self.runtime.path(),
                Duration::from_secs(20),
                signal,
                None,
            )?;
        }
        Ok(())
    }

    pub fn run(
        &self,
        prompt: &str,
        model: &str,
        timeout: Duration,
        signal: &AtomicUsize,
        observed_usage: &mut Option<Value>,
    ) -> Result<Vec<u8>, Failure> {
        let key = env::var_os("CODEX_API_KEY")
            .filter(|k| !k.is_empty())
            .ok_or_else(|| Failure::new("authentication"))?;
        let r = self.runtime.path();
        // A later successful turn that omitted its last message must fail.
        // Each invocation gets an empty directory for its terminal payload.
        let result_dir = tempfile::tempdir_in(r).map_err(|_| Failure::new("runtime_error"))?;
        let out = result_dir.path().join("last.json");
        let mut stdin = tempfile::tempfile_in(r).map_err(|_| Failure::new("runtime_error"))?;
        stdin
            .write_all(prompt.as_bytes())
            .and_then(|_| stdin.rewind())
            .map_err(|_| Failure::new("runtime_error"))?;
        let mut cmd = self.command();
        cmd.env("CODEX_API_KEY", key);
        cmd.args([
            "--ask-for-approval",
            "never",
            "--model",
            model,
            "-c",
            "model_reasoning_effort=\"medium\"",
        ]);
        self.isolation(&mut cmd);
        cmd.args([
            "exec",
            "--json",
            "--ignore-user-config",
            "--ignore-rules",
            "--skip-git-repo-check",
            "--ephemeral",
            "-C",
        ])
        .arg(&self.workspace)
        .arg("--output-schema")
        .arg(r.join("schema.json"))
        .arg("--output-last-message")
        .arg(&out)
        .arg("-")
        .stdin(stdin);
        let events = supervise(
            cmd,
            self.runtime.path(),
            timeout,
            signal,
            Some(observed_usage),
        )?;
        let mut terminal = None;
        for line in events.split(|b| *b == b'\n').filter(|v| !v.is_empty()) {
            let event: Value =
                serde_json::from_slice(line).map_err(|_| Failure::new("invalid_report"))?;
            match event["type"].as_str() {
                Some("turn.completed") => {
                    let sample = usage(Some(&event["usage"]), false);
                    if !sample["tokens"].is_null() {
                        *observed_usage = Some(sample);
                    }
                    terminal = Some(event["usage"].clone());
                }
                // Codex emits an error event during a recoverable transport retry.
                // Only the subsequently completed turn can authorize its last message.
                Some("turn.started" | "error") => terminal = None,
                Some("turn.failed") => return Err(Failure::new("engine_error")),
                Some(_) => (),
                None => return Err(Failure::new("invalid_report")),
            }
        }
        let event = terminal.ok_or_else(|| Failure::new("invalid_report"))?;
        let complete = usage(Some(&event), true);
        if !complete["tokens"].is_null() {
            *observed_usage = Some(complete);
        }
        if !fs::symlink_metadata(&out).is_ok_and(|m| m.file_type().is_file()) {
            return Err(Failure::new("invalid_report"));
        }
        let mut bytes = vec![];
        File::open(out)
            .and_then(|f| f.take(2_000_001).read_to_end(&mut bytes))
            .map_err(|_| Failure::new("invalid_report"))?;
        if bytes.len() > 2_000_000 {
            return Err(Failure::new("invalid_report"));
        }
        Ok(bytes)
    }
}

#[cfg(unix)]
fn exited_without_reaping(id: u32) -> io::Result<bool> {
    use rustix::process::{Pid, WaitId, WaitIdOptions, waitid};
    let pid = Pid::from_raw(id as i32).expect("child PID");
    waitid(
        WaitId::Pid(pid),
        WaitIdOptions::EXITED | WaitIdOptions::NOHANG | WaitIdOptions::NOWAIT,
    )
    .map(|status| status.is_some())
    .map_err(io::Error::from)
}

#[cfg(target_os = "macos")]
fn only_exited_leader(id: u32) -> bool {
    // Darwin returns EPERM for killpg on a group containing only a zombie.
    // Verify both the unreaped exit and group membership before accepting it.
    if !exited_without_reaping(id).unwrap_or(false) {
        return false;
    }
    let mut members = [0_i32; 2];
    // SAFETY: libproc writes at most the supplied size into this live array.
    let count = unsafe {
        libc::proc_listpgrppids(
            id as i32,
            members.as_mut_ptr().cast(),
            std::mem::size_of_val(&members) as i32,
        )
    };
    count == 1 && members[0] == id as i32
}

fn supervise(
    mut cmd: Command,
    runtime: &Path,
    timeout: Duration,
    signal: &AtomicUsize,
    mut observed_usage: Option<&mut Option<Value>>,
) -> Result<Vec<u8>, Failure> {
    interrupted(signal)?;
    let problem = |error: io::Error| {
        eprintln!("Codex process supervision: {error}");
        Failure::new("engine_error")
    };
    // File-backed stdout cannot keep the caller waiting for EOF if a vendor
    // helper retains a duplicated descriptor after its launcher exits.
    let mut output = tempfile::tempfile_in(runtime).map_err(problem)?;
    cmd.stdout(output.try_clone().map_err(problem)?);
    let mut wrapped = StdCommandWrap::from(cmd);
    #[cfg(unix)]
    wrapped.wrap(ProcessGroup::leader());
    #[cfg(windows)]
    wrapped.wrap(JobObject);
    let mut child = wrapped.spawn().map_err(problem)?;
    if let Some(out) = observed_usage.as_deref_mut() {
        *out = Some(usage(None, false));
    }
    let start = Instant::now();
    let observed = loop {
        if let Err(e) = interrupted(signal) {
            break Err(e);
        }
        if start.elapsed() >= timeout {
            break Err(Failure::new("timeout"));
        }
        match output.metadata() {
            Ok(m) if m.len() > 8_000_000 => break Err(Failure::new("invalid_report")),
            Err(e) => break Err(problem(e)),
            _ => (),
        }
        #[cfg(unix)]
        let done = exited_without_reaping(child.id());
        #[cfg(windows)]
        let done = child.inner_mut().try_wait().map(|s| s.is_some());
        match done {
            Ok(true) => break Ok(()),
            Ok(false) => thread::sleep(Duration::from_millis(20)),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => {
                eprintln!("Codex process wait: {e}");
                break Err(Failure::new("process_wait"));
            }
        }
    };
    #[cfg(unix)]
    if observed.is_err() {
        let _ = child.signal(signal_hook::consts::SIGTERM);
        thread::sleep(Duration::from_millis(150));
    }
    // The group has an unreaped leader on POSIX; Windows retains the job
    // handle across process exit. Neither cleanup targets a reused PID.
    let cleanup = child.start_kill();
    if let Err(err) = cleanup {
        let gone = err.raw_os_error() == Some(3);
        #[cfg(target_os = "macos")]
        let gone = gone
            || (err.kind() == io::ErrorKind::PermissionDenied && only_exited_leader(child.id()));
        if !gone {
            eprintln!("Codex process cleanup: {err}");
            let _ = child.inner_mut().kill();
            let _ = child.inner_mut().wait();
            return Err(Failure::new("process_cleanup"));
        }
    }
    let status = child.inner_mut().wait().map_err(problem)?;
    let outcome = interrupted(signal).and(observed).and_then(|()| {
        if status.success() {
            Ok(())
        } else {
            eprintln!("Codex process exited with {status}");
            Err(Failure {
                reason: "engine_error",
                code: status.code(),
                signal: 0,
            })
        }
    });
    let mut bytes = Vec::new();
    let read = output
        .rewind()
        .and_then(|()| output.take(8_000_001).read_to_end(&mut bytes));
    if let Err(failure) = outcome {
        // A CLI can emit billable usage before failing or being interrupted.
        // Keep the last valid sample without authorizing its terminal result.
        if let Some(out) = observed_usage {
            if read.is_ok() && bytes.len() <= 8_000_000 {
                for line in bytes.split(|&b| b == b'\n').rev().filter(|l| !l.is_empty()) {
                    if let Ok(event) = serde_json::from_slice::<Value>(line) {
                        if event["type"] == "turn.completed" {
                            let sample = usage(Some(&event["usage"]), false);
                            if !sample["tokens"].is_null() {
                                *out = Some(sample);
                                break;
                            }
                        }
                    }
                }
            }
        }
        return Err(failure);
    }
    read.map_err(problem)?;
    if bytes.len() > 8_000_000 {
        return Err(Failure::new("invalid_report"));
    }
    Ok(bytes)
}
