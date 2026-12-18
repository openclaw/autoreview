use rustix::fd::OwnedFd;
use rustix::fs::{
    AtFlags, FileType, FlockOperation, Mode, OFlags, Stat, flock, fstat, open, openat, statat,
    unlinkat,
};
use rustix::process::getuid;
use serde::Deserialize;
use serde_json::json;
use std::fs::{File, canonicalize};
use std::io::{self, Read, Write};
use std::path::Path;

const REQUEST_LIMIT: u64 = 4_000_000;
const RESULT_LIMIT: u64 = 2_000_000;
const READ: OFlags = OFlags::RDONLY
    .union(OFlags::NOFOLLOW)
    .union(OFlags::NONBLOCK)
    .union(OFlags::CLOEXEC);

fn private_directory(fd: &OwnedFd) -> io::Result<()> {
    let stat = fstat(fd)?;
    if stat.st_uid != getuid().as_raw() || stat.st_mode & 0o077 != 0 {
        return Err(io::Error::other(
            "handoff directory must be private and owned",
        ));
    }
    Ok(())
}

fn owned_file(dir: &OwnedFd, name: &str) -> io::Result<File> {
    let fd = openat(dir, name, READ, Mode::empty())?;
    let stat = fstat(&fd)?;
    if FileType::from_raw_mode(stat.st_mode) != FileType::RegularFile
        || stat.st_nlink != 1
        || stat.st_uid != getuid().as_raw()
    {
        return Err(io::Error::other(
            "expected an owned regular file with one link",
        ));
    }
    Ok(File::from(fd))
}

fn bounded(file: &File, limit: u64) -> io::Result<Vec<u8>> {
    let size = file.metadata()?.len();
    if size > limit {
        return Err(io::Error::other("handoff file exceeds transport limit"));
    }
    let mut bytes = Vec::with_capacity(size as usize + 1);
    file.take(limit + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err(io::Error::other("handoff file exceeds transport limit"));
    }
    Ok(bytes)
}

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

fn deliver(parent: &OwnedFd, exchange: &str, run: &str, pass: u64, raw: &[u8]) -> io::Result<()> {
    let response: PassIdentity =
        serde_json::from_slice(raw).map_err(|_| io::Error::other("invalid response identity"))?;
    if response.run_id != run || response.pass != pass {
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
    let ready = json!({"run_id":run, "pass":pass, "bytes":raw.len()});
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
    let result =
        bounded(&file, RESULT_LIMIT).and_then(|raw| deliver(&parent, exchange, run, pass, &raw));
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
