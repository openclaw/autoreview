use crate::private::{READ, bounded, owned_file, private_directory};
use rustix::fd::OwnedFd;
use rustix::fs::{
    AtFlags, FlockOperation, Mode, OFlags, Stat, flock, fstat, open, openat, statat, unlinkat,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::fs::{File, canonicalize};
use std::io::{self, Write};
use std::path::Path;

pub(crate) const REQUEST_LIMIT: u64 = 4_000_000;
pub(crate) const RESULT_LIMIT: u64 = 2_000_000;
fn create(dir: &OwnedFd, name: &str) -> io::Result<File> {
    Ok(File::from(openat(
        dir,
        name,
        OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::CLOEXEC,
        Mode::RUSR | Mode::WUSR,
    )?))
}

fn publish(dir: &OwnedFd, name: &str, bytes: &[u8]) -> io::Result<()> {
    // A committed pass has one writer. The ready marker becomes visible only
    // after the entire result and marker have been written.
    let partial = format!(".submit-{name}.partial");
    let mut file = create(dir, &partial)?;
    let write = file.write_all(bytes).and_then(|()| {
        drop(file);
        // Rename is atomic: readers reject files with more than one hard link.
        rustix::fs::renameat(dir, partial.as_str(), dir, name)?;
        Ok(())
    });
    if write.is_err() {
        unlinkat(dir, partial.as_str(), AtFlags::empty())?;
    }
    write
}

fn same_file(a: Stat, b: Stat) -> bool {
    a.st_dev == b.st_dev && a.st_ino == b.st_ino
}

// Submission binds transport identity. Only the waiting guest decodes the
// prompt and reviewer output. Skipping those fields avoids duplicating them in RAM.
#[derive(Deserialize, PartialEq)]
struct PassIdentity {
    run_id: String,
    pass: u64,
    prompt_sha256: String,
}

pub(crate) fn deliver(
    parent: &OwnedFd,
    exchange: &str,
    run: Option<&str>,
    pass: u64,
    raw: &[u8],
) -> io::Result<()> {
    let response: PassIdentity =
        serde_json::from_slice(raw).map_err(|_| io::Error::other("invalid response identity"))?;
    if run.is_some_and(|r| response.run_id != r) || response.pass != pass {
        return Err(io::Error::other(
            "response spool does not match its request identity",
        ));
    }
    let dir = openat(parent, exchange, READ | OFlags::DIRECTORY, Mode::empty())?;
    private_directory(&dir)?;
    let lock = owned_file(&dir, ".lock")?;
    flock(&lock, FlockOperation::LockExclusive)?;
    if !same_file(
        fstat(&dir)?,
        statat(parent, exchange, AtFlags::SYMLINK_NOFOLLOW)?,
    ) || fstat(&lock)?.st_nlink != 1
    {
        return Err(io::Error::other("handoff has retired"));
    }
    let request = bounded(
        &owned_file(&dir, &format!("{pass}.request.json"))?,
        REQUEST_LIMIT,
    )?;
    let request: PassIdentity = serde_json::from_slice(&request)
        .map_err(|_| io::Error::other("invalid prepared request identity"))?;
    if request != response {
        return Err(io::Error::other(
            "response does not match the live prepared pass",
        ));
    }
    // Claim before writing anything that the waiting review can consume.
    // Keep the claim on a partial write so a retry cannot create a second outcome.
    create(&dir, &format!("{pass}.submitted"))?;
    publish(&dir, &format!("{pass}.result.json"), raw)?;
    let ready = json!({"run_id":request.run_id, "pass":pass, "bytes":raw.len()});
    publish(&dir, &format!("{pass}.ready"), &serde_json::to_vec(&ready)?)
}

pub fn submit(root: &Path, spool: &Path) -> io::Result<()> {
    let root = std::path::absolute(root)?;
    let spool = std::path::absolute(spool)?;
    let exchange = root
        .file_name()
        .and_then(|p| p.to_str())
        .ok_or_else(|| io::Error::other("invalid exchange name"))?;
    let name = spool
        .file_name()
        .and_then(|p| p.to_str())
        .ok_or_else(|| io::Error::other("invalid response spool name"))?;
    let parent = root
        .parent()
        .ok_or_else(|| io::Error::other("missing private parent"))?;
    if canonicalize(parent)? != canonicalize(spool.parent().expect("spool has file name"))? {
        return Err(io::Error::other(
            "response spool must be beside the handoff",
        ));
    }
    let (run, ordinal) = name
        .strip_prefix(exchange)
        .and_then(|n| n.strip_prefix('.'))
        .and_then(|n| n.strip_suffix(".response.json"))
        .and_then(|n| n.split_once('.'))
        .ok_or_else(|| io::Error::other("invalid response spool name"))?;
    let pass = ordinal
        .parse::<u64>()
        .ok()
        .filter(|p| *p > 0 && p.to_string() == ordinal)
        .ok_or_else(|| io::Error::other("invalid response pass number"))?;
    if run.len() != 32
        || !run
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Err(io::Error::other("invalid response run identity"));
    }
    let parent = open(parent, READ | OFlags::DIRECTORY, Mode::empty())?;
    private_directory(&parent)?;
    let file = owned_file(&parent, name)?;
    let identity = fstat(&file)?;
    let result = bounded(&file, RESULT_LIMIT)
        .and_then(|raw| deliver(&parent, exchange, Some(run), pass, &raw));
    // A late collector still releases its own spool after retirement. A name
    // now pointing to a different file belongs to that file's owner.
    match statat(&parent, name, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(now) if same_file(identity, now) => match unlinkat(&parent, name, AtFlags::empty()) {
            Ok(()) | Err(rustix::io::Errno::NOENT) => {}
            Err(error) => return Err(error.into()),
        },
        Ok(_) | Err(rustix::io::Errno::NOENT) => {}
        Err(error) => return Err(error.into()),
    }
    result
}

use crate::reviewer::{Failure, Settings, interrupted};
use crate::{commit::Repository, plan::Plan};
use sha2::{Digest, Sha256};
use std::sync::atomic::AtomicUsize;
use std::time::Duration;

pub struct Producer {
    parent: OwnedFd,
    dir: OwnedFd,
    lock: File,
    name: String,
    run_id: String,
    pass_count: usize,
    pass: usize,
    model: Option<String>,
    thinking: Option<String>,
    timeout: Option<f64>,
    retired: bool,
}
struct Request<'a> {
    run_id: &'a str,
    count: usize,
    model: Option<&'a str>,
    thinking: Option<&'a str>,
    timeout: Option<f64>,
}

// Keep the v1 transport's ASCII escaping and separator bytes. Its limit is
// applied to the serialized envelope, even when the prompt fits by itself.
struct WireFormat;
impl serde_json::ser::Formatter for WireFormat {
    fn write_string_fragment<W: ?Sized + Write>(
        &mut self,
        writer: &mut W,
        fragment: &str,
    ) -> io::Result<()> {
        let mut remaining = fragment;
        while let Some(i) = remaining.find(|c: char| c >= '\u{7f}') {
            writer.write_all(&remaining.as_bytes()[..i])?;
            let c = remaining[i..].chars().next().unwrap();
            for unit in c.encode_utf16(&mut [0; 2]) {
                write!(writer, "\\u{unit:04x}")?;
            }
            remaining = &remaining[i + c.len_utf8()..];
        }
        writer.write_all(remaining.as_bytes())
    }
    fn begin_object_key<W: ?Sized + Write>(
        &mut self,
        writer: &mut W,
        first: bool,
    ) -> io::Result<()> {
        if first {
            Ok(())
        } else {
            writer.write_all(b", ")
        }
    }
    fn begin_object_value<W: ?Sized + Write>(&mut self, writer: &mut W) -> io::Result<()> {
        writer.write_all(b": ")
    }
}
impl Request<'_> {
    fn encode(&self, number: usize, prompt: &str) -> io::Result<(Vec<u8>, String)> {
        let digest = hex::encode(Sha256::digest(prompt.as_bytes()));
        let mut encoded = Vec::new();
        json!({"protocol":"autoreview-exec-v1","admitted_model":true,
            "run_id":self.run_id,"pass":number,"passes":self.count,"prompt":prompt,
            "prompt_bytes":prompt.len(),"prompt_sha256":digest,"model":self.model,"thinking":self.thinking,
            "engine_timeout_seconds":self.timeout,"timeout_owner":"host","max_result_bytes":RESULT_LIMIT})
            .serialize(&mut serde_json::Serializer::with_formatter(&mut encoded, WireFormat))?;
        if encoded.len() as u64 > REQUEST_LIMIT {
            return Err(io::Error::other(format!(
                "native handoff request {number}/{} exceeds {REQUEST_LIMIT} bytes; reduce --max-prompt-bytes",
                self.count
            )));
        }
        Ok((encoded, digest))
    }
}
impl Producer {
    pub fn start(
        root: &Path,
        repo: &Repository,
        settings: &Settings,
        timeout: Duration,
        plan: &mut Plan,
        signal: &AtomicUsize,
    ) -> io::Result<Self> {
        let root = std::path::absolute(root)?;
        repo.require_external(&root)?;
        let name = root
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| io::Error::other("invalid handoff directory name"))?
            .to_owned();
        let path = root
            .parent()
            .ok_or_else(|| io::Error::other("missing handoff parent"))?;
        let parent = open(path, READ | OFlags::DIRECTORY, Mode::empty())?;
        private_directory(&parent)?;
        let mut id = [0; 16];
        getrandom::fill(&mut id)
            .map_err(|_| io::Error::other("could not allocate a run identity"))?;
        let run_id = hex::encode(id);
        let model = (!settings.model.is_empty()).then(|| settings.model.clone());
        let thinking = (!settings.thinking.is_empty()).then(|| settings.thinking.clone());
        let timeout = (timeout != Duration::MAX).then_some(timeout.as_secs_f64());
        let pass_count = plan.passes.len();
        let request = Request {
            run_id: &run_id,
            count: pass_count,
            model: model.as_deref(),
            thinking: thinking.as_deref(),
            timeout,
        };
        // Validate every fully escaped envelope before creating an exchange.
        // An undeliverable later pass must never spend an earlier model call.
        for i in 0..pass_count {
            interrupted(signal)
                .map_err(|_| io::Error::new(io::ErrorKind::Interrupted, "review interrupted"))?;
            request.encode(i + 1, &plan.render(i)?)?;
        }
        rustix::fs::mkdirat(&parent, name.as_str(), Mode::RWXU)?;
        let dir = openat(
            &parent,
            name.as_str(),
            READ | OFlags::DIRECTORY,
            Mode::empty(),
        )?;
        let lock = private_directory(&dir).and_then(|()| create(&dir, ".lock"));
        match lock {
            Ok(lock) => Ok(Self {
                parent,
                dir,
                lock,
                name,
                run_id,
                model,
                thinking,
                timeout,
                pass_count,
                pass: 0,
                retired: false,
            }),
            Err(e) => {
                if same_file(
                    fstat(&dir)?,
                    statat(&parent, name.as_str(), AtFlags::SYMLINK_NOFOLLOW)?,
                ) {
                    let _ = unlinkat(&parent, name.as_str(), AtFlags::REMOVEDIR);
                }
                Err(e)
            }
        }
    }
    fn live(&self) -> io::Result<bool> {
        match statat(&self.parent, self.name.as_str(), AtFlags::SYMLINK_NOFOLLOW) {
            Ok(now) => Ok(same_file(fstat(&self.dir)?, now) && fstat(&self.lock)?.st_nlink == 1),
            Err(rustix::io::Errno::NOENT) => Ok(false),
            Err(e) => Err(e.into()),
        }
    }
    pub fn run(
        &mut self,
        prompt: &str,
        signal: &AtomicUsize,
        models: &mut Vec<String>,
    ) -> Result<Vec<u8>, Failure> {
        let invalid = || Failure::new("invalid_report");
        interrupted(signal)?;
        let pass = self.pass + 1;
        if pass > self.pass_count || !self.live().unwrap_or(false) {
            return Err(invalid());
        }
        let request = Request {
            run_id: &self.run_id,
            count: self.pass_count,
            model: self.model.as_deref(),
            thinking: self.thinking.as_deref(),
            timeout: self.timeout,
        };
        let (encoded, digest) = request.encode(pass, prompt).map_err(|_| invalid())?;
        publish(&self.dir, &format!("{pass}.request.json"), &encoded).map_err(|_| invalid())?;
        self.pass = pass;
        eprintln!("native pass ready: {pass}/{}", self.pass_count);
        let ready = loop {
            interrupted(signal)?;
            if !self.live().unwrap_or(false) {
                return Err(invalid());
            }
            match owned_file(&self.dir, &format!("{pass}.ready")) {
                Ok(file) => break bounded(&file, 1024).map_err(|_| invalid())?,
                Err(e) if e.kind() == io::ErrorKind::NotFound => {
                    std::thread::sleep(Duration::from_millis(50))
                }
                Err(_) => return Err(invalid()),
            }
        };
        let raw = bounded(
            &owned_file(&self.dir, &format!("{pass}.result.json")).map_err(|_| invalid())?,
            RESULT_LIMIT,
        )
        .map_err(|_| invalid())?;
        let ready: Value = serde_json::from_slice(&ready).map_err(|_| invalid())?;
        if ready != json!({"run_id":self.run_id,"pass":pass,"bytes":raw.len()}) {
            return Err(invalid());
        }
        let result: Value = serde_json::from_slice(&raw).map_err(|_| invalid())?;
        let keys = result.as_object().ok_or_else(invalid)?;
        if !["run_id", "pass", "prompt_sha256", "status", "output"]
            .iter()
            .all(|k| keys.contains_key(*k))
            || keys.len() != 5 + usize::from(keys.contains_key("model"))
            || result["run_id"] != self.run_id
            || result["pass"].as_u64() != Some(pass as u64)
            || result["prompt_sha256"] != digest
        {
            return Err(invalid());
        }
        if result["status"] != "done" {
            return Err(Failure::new("execution_failed"));
        }
        let model = match result.get("model") {
            None => self.model.as_deref().unwrap_or(""),
            Some(value) => value
                .as_str()
                .filter(|v| {
                    v.split_once('/')
                        .is_some_and(|(p, m)| !p.trim().is_empty() && !m.trim().is_empty())
                })
                .ok_or_else(invalid)?,
        };
        let output = result["output"].as_str().ok_or_else(invalid)?;
        crate::openclaw::completion(output.as_bytes(), model, models).map_err(|_| invalid())
    }
    pub fn retire(&mut self) -> io::Result<()> {
        if self.retired {
            return Ok(());
        }
        flock(&self.lock, FlockOperation::LockExclusive)?;
        self.retired = true;
        if !self.live()? {
            return Ok(());
        }
        // Work only through our original descriptor. Late collectors observe
        // a removed lock or retired directory before they can commit a result.
        for item in rustix::fs::Dir::read_from(&self.dir)? {
            let item = item?;
            let name = item.file_name();
            if name.to_bytes() != b"." && name.to_bytes() != b".." {
                unlinkat(&self.dir, name, AtFlags::empty())?;
            }
        }
        if same_file(
            fstat(&self.dir)?,
            statat(&self.parent, self.name.as_str(), AtFlags::SYMLINK_NOFOLLOW)?,
        ) {
            unlinkat(&self.parent, self.name.as_str(), AtFlags::REMOVEDIR)?;
        }
        Ok(())
    }
}
impl Drop for Producer {
    fn drop(&mut self) {
        if let Err(e) = self.retire() {
            eprintln!("native handoff cleanup failed: {e}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn admission_counts_the_entire_ascii_escaped_request() {
        let req = Request {
            run_id: "test",
            count: 2,
            model: None,
            thinking: None,
            timeout: None,
        };
        let (bytes, _) = req.encode(1, "ordinary 🦊\n").unwrap();
        let text = String::from_utf8(bytes).unwrap();
        assert!(text.contains(r#"\ud83e\udd8a\n"#));
        assert_eq!(
            serde_json::from_str::<Value>(&text).unwrap()["prompt_bytes"],
            14
        );
        assert!(req.encode(2, &"🦊".repeat(350_000)).is_err());
    }
}
