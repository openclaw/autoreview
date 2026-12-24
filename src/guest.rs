use crate::private::{READ, bounded, owned_file, private_directory};
use crate::{commit::Repository, handoff, review, reviewer};
use rustix::fd::OwnedFd;
use rustix::fs::{AtFlags, Mode, OFlags, fstat, mkdirat, open, openat, statat, unlinkat};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicUsize;
use std::time::Duration;

const ENVELOPE_LIMIT: usize = 8 * 1024 * 1024;

fn private_dir(path: &Path) -> io::Result<OwnedFd> {
    let dir = open(path, READ | OFlags::DIRECTORY, Mode::empty())?;
    private_directory(&dir)?;
    Ok(dir)
}

struct Operation {
    parent: OwnedFd,
    dir: OwnedFd,
    name: String,
    path: PathBuf,
}
impl Operation {
    fn create(path: &Path) -> io::Result<Self> {
        Repository::open(&std::env::current_dir()?)?.require_external(path)?;
        let parent_path = path
            .parent()
            .ok_or_else(|| io::Error::other("missing operation parent"))?
            .canonicalize()?;
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| io::Error::other("invalid operation name"))?
            .to_owned();
        let parent = open(&parent_path, READ | OFlags::DIRECTORY, Mode::empty())?;
        mkdirat(&parent, name.as_str(), Mode::RWXU)?;
        let dir = openat(
            &parent,
            name.as_str(),
            READ | OFlags::DIRECTORY,
            Mode::empty(),
        )?;
        private_directory(&dir)?;
        Ok(Self {
            path: parent_path.join(&name),
            parent,
            dir,
            name,
        })
    }
    fn envelope(&self, code: u8) -> io::Result<Vec<u8>> {
        let mut bytes = format!("{{\"code\":{code}").into_bytes();
        for (name, field) in [
            ("report.json", b",\"report\":".as_slice()),
            ("status.json", b",\"status\":".as_slice()),
        ] {
            bytes.extend_from_slice(field);
            match owned_file(&self.dir, name) {
                Ok(file) => {
                    let remaining = ENVELOPE_LIMIT.saturating_sub(bytes.len() + 1);
                    bytes.extend(bounded(&file, remaining as u64).map_err(|_| io::Error::other("Auto Review report exceeds 8 MiB; split the review into smaller changes."))?);
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => bytes.extend_from_slice(b"null"),
                Err(e) => return Err(e),
            }
        }
        bytes.push(b'}');
        if bytes.len() > ENVELOPE_LIMIT {
            return Err(io::Error::other(
                "Auto Review report exceeds 8 MiB; split the review into smaller changes.",
            ));
        }
        Ok(bytes)
    }
    fn remove(&self) -> io::Result<()> {
        let current = statat(&self.parent, self.name.as_str(), AtFlags::SYMLINK_NOFOLLOW)?;
        let ours = fstat(&self.dir)?;
        if (current.st_dev, current.st_ino) != (ours.st_dev, ours.st_ino) {
            return Err(io::Error::other("guest operation directory was replaced"));
        }
        for name in ["report.json", "status.json"] {
            match unlinkat(&self.dir, name, AtFlags::empty()) {
                Ok(()) | Err(rustix::io::Errno::NOENT) => (),
                Err(e) => return Err(e.into()),
            }
        }
        Ok(unlinkat(
            &self.parent,
            self.name.as_str(),
            AtFlags::REMOVEDIR,
        )?)
    }
}

fn run(path: &Path, flags: &[String], signal: &AtomicUsize) -> io::Result<u8> {
    // The sandbox caller can select evidence and review settings. The outer
    // operation owns engine selection, exchange and all output destinations.
    let mut pairs = flags.chunks_exact(2);
    if !pairs.remainder().is_empty()
        || !pairs.all(|pair| {
            matches!(
                pair[0].as_str(),
                "--mode"
                    | "--commit"
                    | "--base"
                    | "--model"
                    | "--thinking"
                    | "--max-priority"
                    | "--engine-timeout-seconds"
                    | "--max-review-passes"
                    | "--prompt"
                    | "--dataset"
                    | "--prompt-file"
                    | "--source-context"
                    | "--source-context-file"
            )
        })
    {
        return Err(io::Error::other("unsupported guest review argument"));
    }
    let op = Operation::create(path)?;
    let mut args = flags.to_vec();
    args.extend(["--engine".into(), "openclaw".into()]);
    for (flag, name) in [
        ("--native-handoff", "handoff"),
        ("--json-output", "report.json"),
        ("--status-output", "status.json"),
    ] {
        args.extend([
            flag.to_owned(),
            op.path.join(name).to_string_lossy().into_owned(),
        ]);
    }
    let code = review::run(&args, signal, &mut io::stderr().lock()).unwrap_or_else(|e| {
        eprintln!("autoreview: {e}");
        if e.kind() == io::ErrorKind::InvalidInput {
            2
        } else {
            1
        }
    });
    let envelope = op.envelope(code);
    op.remove()?;
    io::stdout().lock().write_all(&envelope?)?;
    Ok(code)
}

fn request(path: &Path, pass: u64, signal: &AtomicUsize) -> io::Result<u8> {
    let mut exchange = None;
    let name = format!("{pass}.request.json");
    loop {
        if let Err(f) = reviewer::interrupted(signal) {
            return Ok(128 + f.signal as u8);
        }
        let result = (|| {
            if exchange.is_none() {
                let outer = private_dir(path)?;
                let dir = openat(&outer, "handoff", READ | OFlags::DIRECTORY, Mode::empty())?;
                private_directory(&dir)?;
                exchange = Some(dir);
            }
            bounded(
                &owned_file(exchange.as_ref().unwrap(), &name)?,
                handoff::REQUEST_LIMIT,
            )
        })();
        match result {
            Ok(bytes) => {
                io::stdout().lock().write_all(&bytes)?;
                return Ok(0);
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                std::thread::sleep(Duration::from_millis(50))
            }
            Err(e) => return Err(e),
        }
    }
}

pub fn command(args: &[String]) -> io::Result<u8> {
    let [action, directory, rest @ ..] = args else {
        return Err(io::Error::other(
            "expected guest run|request|respond DIRECTORY",
        ));
    };
    let path = Path::new(directory);
    if !path.is_absolute() {
        return Err(io::Error::other("guest directory must be absolute"));
    }
    if action == "verify" && rest.is_empty() {
        crate::skill::verify(path)?;
        print!("autoreview-exec-v1");
        return Ok(0);
    }
    if action == "run" {
        return run(path, rest, reviewer::signals()?.as_ref());
    }
    let [ordinal] = rest else {
        return Err(io::Error::other("expected one positive pass number"));
    };
    let pass = ordinal
        .parse::<u64>()
        .ok()
        .filter(|p| *p > 0 && p.to_string() == *ordinal)
        .ok_or_else(|| io::Error::other("invalid guest pass number"))?;
    match action.as_str() {
        "request" => request(path, pass, reviewer::signals()?.as_ref()),
        "respond" => {
            let outer = private_dir(path)?;
            let mut bytes = Vec::new();
            io::stdin()
                .lock()
                .take(handoff::RESULT_LIMIT + 1)
                .read_to_end(&mut bytes)?;
            if bytes.len() as u64 > handoff::RESULT_LIMIT {
                return Err(io::Error::other("response exceeds 2,000,000 bytes"));
            }
            handoff::deliver(&outer, "handoff", None, pass, &bytes)?;
            Ok(0)
        }
        _ => Err(io::Error::other("expected guest run, request or respond")),
    }
}
