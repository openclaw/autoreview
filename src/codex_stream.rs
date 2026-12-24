use crate::display::{Redactor, escaped};
use crate::reviewer::Failure;
use serde_json::{Value, json};
use std::io::{self, Write};
#[cfg(unix)]
use std::path::Path;
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    mpsc,
};
use std::time::{Duration, Instant};

// The supervised thread must never enter an unbounded write to an operator
// pipe. Duplicate the handles so a blocked writer holds no Rust stdio locks.
// There is at most one in-flight line. Deadline/interruption ends the CLI
// even when the operator keeps an unread pipe open.
struct Sink {
    send: mpsc::SyncSender<(bool, String)>,
    done: mpsc::Receiver<io::Result<()>>,
}
impl Sink {
    fn new() -> io::Result<Self> {
        #[cfg(unix)]
        let (mut stdout, mut stderr) = {
            use std::os::fd::AsFd;
            (
                std::fs::File::from(io::stdout().as_fd().try_clone_to_owned()?),
                std::fs::File::from(io::stderr().as_fd().try_clone_to_owned()?),
            )
        };
        #[cfg(windows)]
        let (mut stdout, mut stderr) = {
            use std::os::windows::io::AsHandle;
            (
                std::fs::File::from(io::stdout().as_handle().try_clone_to_owned()?),
                std::fs::File::from(io::stderr().as_handle().try_clone_to_owned()?),
            )
        };
        let (send, lines) = mpsc::sync_channel::<(bool, String)>(1);
        let (completed, done) = mpsc::channel();
        std::thread::Builder::new()
            .name("autoreview-display".into())
            .spawn(move || {
                while let Ok((diagnostic, text)) = lines.recv() {
                    let output = if diagnostic { &mut stderr } else { &mut stdout };
                    // File writes directly to the duplicated OS stream. Syncing
                    // an ordinary output file is outside its display contract.
                    let result = output
                        .write_all(text.as_bytes())
                        .and_then(|()| output.flush());
                    if completed.send(result).is_err() {
                        break;
                    }
                }
            })?;
        Ok(Self { send, done })
    }
    fn write(
        &self,
        stderr: bool,
        text: String,
        start: Instant,
        timeout: Duration,
        signal: &AtomicUsize,
    ) -> io::Result<()> {
        self.send
            .send((stderr, text))
            .map_err(|_| io::Error::other("stream writer exited"))?;
        loop {
            if signal.load(Ordering::Acquire) != 0 {
                return Err(io::Error::new(
                    io::ErrorKind::Interrupted,
                    "stream interrupted",
                ));
            }
            let remaining = timeout.saturating_sub(start.elapsed());
            if remaining.is_zero() {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "stream deadline exceeded",
                ));
            }
            match self
                .done
                .recv_timeout(remaining.min(Duration::from_millis(20)))
            {
                Ok(result) => return result,
                Err(mpsc::RecvTimeoutError::Timeout) => (),
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    return Err(io::Error::other("stream writer exited"));
                }
            }
        }
    }
}

#[derive(Default)]
struct Stage {
    launched: bool,
    read: u8,
    delivered: u8,
    object: bool,
    recognized: bool,
    generated: u8,
}
impl Stage {
    fn snapshot(&self, terminal: &str) -> Value {
        let mask = |bits: u8| ["none", "stdout", "stderr", "both"][usize::from(bits)];
        json!({
            "schema_version":1, "observation_kind":"helper_local_stage",
            "spoofable":true, "provider_receipt":false, "acceptance":false,
            "launch_returned": self.launched,
            "stdout_text_read": self.read & 1 != 0, "stderr_text_read": self.read & 2 != 0,
            "stdout_delivered_to_display": self.delivered & 1 != 0,
            "stderr_delivered_to_display": self.delivered & 2 != 0,
            "stdout_json_object_seen":self.object, "stdout_stage_type_seen":self.recognized,
            "stage_display_generated_streams":mask(self.generated),
            "stage_display_flushed_streams":"none", "terminal":terminal
        })
    }
}

pub struct Display {
    sink: Sink,
    stage: Stage,
    hidden: usize,
    last_visible: Instant,
    redactor: Redactor,
}
impl Display {
    pub fn new() -> io::Result<Self> {
        Ok(Self {
            sink: Sink::new()?,
            stage: Stage::default(),
            hidden: 0,
            last_visible: Instant::now(),
            redactor: Redactor::from_env()?.with_codex_credential(),
        })
    }
    pub fn launched(&mut self) {
        self.stage.launched = true;
    }

    pub fn read(&mut self, stderr: bool) {
        self.stage.read |= if stderr { 2 } else { 1 };
    }

    fn activity(&mut self) -> String {
        let count = std::mem::take(&mut self.hidden);
        if count == 0 {
            String::new()
        } else {
            format!("codex activity: {count} hidden tool/status events\n")
        }
    }

    pub fn row(
        &mut self,
        row: &[u8],
        stderr: bool,
        start: Instant,
        timeout: Duration,
        signal: &AtomicUsize,
    ) -> io::Result<()> {
        let bit = if stderr { 2 } else { 1 };
        self.stage.delivered |= bit;
        let event = if stderr {
            None
        } else {
            serde_json::from_slice::<Value>(row)
                .ok()
                .filter(Value::is_object)
        };
        self.stage.object |= event.is_some();
        let event = event.as_ref().unwrap_or(&Value::Null);
        let kind = event["type"].as_str().unwrap_or("");
        let recognized = matches!(kind, "thread.started" | "turn.started" | "turn.completed");
        self.stage.recognized |= recognized;
        let mut generated = recognized;
        let text = match kind {
            "thread.started" => format!(
                "codex thread: {}\n",
                event["thread_id"].as_str().unwrap_or("<unknown>")
            ),
            "turn.started" => "codex turn started\n".into(),
            "turn.completed" => {
                let mut message = self.activity();
                if event["usage"].is_object() {
                    let fields = [
                        "input_tokens",
                        "cached_input_tokens",
                        "output_tokens",
                        "reasoning_output_tokens",
                    ]
                    .into_iter()
                    .filter_map(|k| event["usage"][k].as_i64().map(|n| format!("{k}={n}")))
                    .collect::<Vec<_>>();
                    message.push_str("codex usage: ");
                    message.push_str(&if fields.is_empty() {
                        "unavailable".into()
                    } else {
                        fields.join(" ")
                    });
                    message.push('\n');
                } else {
                    message.push_str("codex turn completed\n");
                }
                message
            }
            _ if event["item"]["type"] == "agent_message" && event["item"]["text"].is_string() => {
                let mut message = self.activity();
                generated = !message.is_empty();
                message.push_str(event["item"]["text"].as_str().unwrap().trim_end());
                message.push('\n');
                message
            }
            _ => {
                // Raw diagnostics and arbitrary tool payloads can contain private
                // input. The operator gets the elapsed activity of those streams.
                self.hidden += 1;
                if self.last_visible.elapsed() < Duration::from_secs(20) {
                    return Ok(());
                }
                generated = true;
                self.activity()
            }
        };
        self.last_visible = Instant::now();
        self.stage.generated |= if generated { bit } else { 0 };
        let mut value = Value::String(text);
        self.redactor.redact_report(&mut value);
        let text = escaped(value.as_str().unwrap(), usize::MAX, true);
        // The sink always crosses the redaction boundary. Its successful
        // flush cannot attest delivery of the unmodified stage payload.
        self.sink.write(stderr, text, start, timeout, signal)
    }

    pub fn finish(&self, failure: Option<&Failure>) -> Value {
        let terminal = match failure {
            Some(f) if f.signal != 0 => "interrupted",
            Some(f) if f.timed_out => "engine_timeout",
            Some(f) if f.code.is_none() => "collector_failure",
            _ => "returned",
        };
        self.stage.snapshot(terminal)
    }
}

#[cfg(unix)]
pub fn persist(path: &Path, snapshot: &Value) -> io::Result<()> {
    use rustix::fs::{
        AtFlags, FileType, Mode, OFlags, fstat, linkat, open, openat, statat, unlinkat,
    };
    use rustix::process::geteuid;
    use std::path::Component;
    const PART: &str = ".engine-stage.partial";
    let flags = crate::private::READ | OFlags::DIRECTORY;
    let uid = geteuid().as_raw();
    let mut bytes = serde_json::to_vec(snapshot)?;
    bytes.push(b'\n');
    if bytes.len() > 4096
        || !path.is_absolute()
        || path.as_os_str().len() > 4096
        || path.components().count() > 64
    {
        return Ok(());
    }
    let mut dir = open("/", flags, Mode::empty())?;
    let root_owner = fstat(&dir)?.st_uid;
    let mut private = false;
    for component in path.components().skip(1) {
        let Component::Normal(name) = component else {
            return Ok(());
        };
        let info = fstat(&dir)?;
        if ![uid, root_owner].contains(&info.st_uid) || !private && info.st_mode & 0o022 != 0 {
            return Ok(());
        }
        private |= info.st_uid == uid && info.st_mode & 0o7777 == 0o700;
        dir = openat(&dir, name, flags, Mode::empty())?;
    }
    let info = fstat(&dir)?;
    if info.st_uid != uid || info.st_mode & 0o7777 != 0o700 {
        return Ok(());
    }
    let mut file = std::fs::File::from(openat(
        &dir,
        PART,
        OFlags::WRONLY
            | OFlags::CREATE
            | OFlags::EXCL
            | OFlags::NOFOLLOW
            | OFlags::NONBLOCK
            | OFlags::CLOEXEC,
        Mode::RUSR | Mode::WUSR,
    )?);
    let held = fstat(&file)?;
    let owns_name = || {
        statat(&dir, PART, AtFlags::SYMLINK_NOFOLLOW)
            .is_ok_and(|s| s.st_dev == held.st_dev && s.st_ino == held.st_ino)
    };
    let result = (|| -> io::Result<()> {
        if held.st_uid == uid
            && held.st_nlink == 1
            && FileType::from_raw_mode(held.st_mode) == FileType::RegularFile
            && file.write(&bytes)? == bytes.len()
            && owns_name()
        {
            linkat(&dir, PART, &dir, "engine-stage.json", AtFlags::empty())?;
        }
        Ok(())
    })();
    if owns_name() {
        unlinkat(&dir, PART, AtFlags::empty())?;
    }
    result
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::{PermissionsExt, symlink};

    #[test]
    fn preserves_existing_stage_entries_and_refuses_linked_directories() {
        let home = std::env::home_dir().unwrap().canonicalize().unwrap();
        let root = tempfile::Builder::new()
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir_in(home)
            .unwrap();
        let dir = root.path();
        let snapshot = Stage::default().snapshot("returned");
        let partial = dir.join(".engine-stage.partial");
        let output = dir.join("engine-stage.json");
        fs::write(&partial, b"retained").unwrap();
        assert!(persist(dir, &snapshot).is_err());
        assert_eq!(fs::read(&partial).unwrap(), b"retained");
        assert!(!output.exists());
        fs::remove_file(&partial).unwrap();
        let destination = dir.join("operator.txt");
        fs::write(&destination, b"operator").unwrap();
        symlink(&destination, &output).unwrap();
        assert!(persist(dir, &snapshot).is_err());
        assert!(!partial.exists());
        assert!(output.is_symlink());
        assert_eq!(fs::read(&destination).unwrap(), b"operator");
        fs::remove_file(output).unwrap();
        let alias = dir.join("alias");
        symlink(dir, &alias).unwrap();
        assert!(persist(&alias, &snapshot).is_err());
        assert!(!dir.join("engine-stage.json").exists());
    }
}
