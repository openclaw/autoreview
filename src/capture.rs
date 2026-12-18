use sha2::{Digest, Sha256};
use std::fs::File;
use std::io::{self, Read, Seek, Write};
use std::path::Path;
use std::process::{Command, Stdio};

/// The file handle owns an anonymous spool. Dropping it releases the captured
/// bytes on success, a read error, or early return by the caller.
pub struct FrozenBlob {
    pub commit: String,
    pub oid: String,
    pub mode: String,
    pub length: u64,
    pub sha256: String,
    pub file: File,
}

fn blob_oid<D: Digest + Write>(file: &mut File, length: u64) -> io::Result<String>
where
    sha2::digest::Output<D>: std::fmt::LowerHex,
{
    let mut digest = D::new();
    digest.update(format!("blob {length}\0").as_bytes());
    io::copy(file, &mut digest)?;
    Ok(format!("{:x}", digest.finalize()))
}

pub fn copy_and_hash(
    mut reader: impl Read,
    mut destination: impl Write,
) -> io::Result<(u64, String)> {
    let mut hash = Sha256::new();
    let mut length = 0_u64;
    let mut buffer = [0; 32 * 1024];
    loop {
        let n = match reader.read(&mut buffer) {
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            result => result?,
        };
        if n == 0 {
            break;
        }
        destination.write_all(&buffer[..n])?;
        hash.update(&buffer[..n]);
        length += n as u64;
    }
    destination.flush()?;
    Ok((length, format!("{:x}", hash.finalize())))
}

fn git(repo: &Path) -> Command {
    let mut command = Command::new("git");
    command
        .current_dir(repo)
        .args(["--no-replace-objects", "--literal-pathspecs"]);
    command.env("GIT_OPTIONAL_LOCKS", "0");
    // An object lookup must not quietly contact a promisor remote during capture.
    command.env("GIT_NO_LAZY_FETCH", "1");
    command
}

fn metadata(repo: &Path, args: &[&str]) -> io::Result<Vec<u8>> {
    let output = git(repo).args(args).stdin(Stdio::null()).output()?;
    if !output.status.success() {
        return Err(io::Error::other(format!(
            "git {} failed ({})",
            args[0], output.status
        )));
    }
    Ok(output.stdout)
}

fn valid_oid(oid: &str) -> bool {
    matches!(oid.len(), 40 | 64) && oid.bytes().all(|byte| byte.is_ascii_hexdigit())
}

pub fn freeze_committed_blob(repo: &Path, revision: &str, path: &str) -> io::Result<FrozenBlob> {
    if path
        .split('/')
        .any(|component| matches!(component, "" | "." | ".."))
    {
        return Err(io::Error::other("expected a repository-relative Git path"));
    }
    let raw = metadata(
        repo,
        &[
            "rev-parse",
            "--verify",
            "--end-of-options",
            &format!("{revision}^{{commit}}"),
        ],
    )?;
    let commit = std::str::from_utf8(&raw)
        .ok()
        .map(str::trim)
        .filter(|value| valid_oid(value))
        .ok_or_else(|| io::Error::other("git did not return a commit ID"))?
        .to_owned();

    // Query the pinned commit by literal path. Looking up the object through the
    // index or working tree would let an unrelated edit change the selected bytes.
    let entry = metadata(repo, &["ls-tree", "-z", "--full-tree", &commit, "--", path])?;
    let entry = entry
        .strip_suffix(&[0])
        .ok_or_else(|| io::Error::other("path absent from commit"))?;
    let tab = entry
        .iter()
        .position(|b| *b == b'\t')
        .ok_or_else(|| io::Error::other("invalid tree entry"))?;
    if &entry[tab + 1..] != path.as_bytes() {
        return Err(io::Error::other(
            "tree entry did not match the requested path",
        ));
    }
    let header = std::str::from_utf8(&entry[..tab]).map_err(io::Error::other)?;
    let mut fields = header.split(' ');
    let (Some(mode @ ("100644" | "100755")), Some("blob"), Some(oid), None) =
        (fields.next(), fields.next(), fields.next(), fields.next())
    else {
        return Err(io::Error::other(
            "path must select a regular committed file",
        ));
    };
    if !valid_oid(oid) {
        return Err(io::Error::other("invalid blob ID"));
    }

    let mut file = tempfile::tempfile()?;
    let mut child = git(repo)
        .args(["cat-file", "blob", oid])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()?;
    let stdout = child.stdout.take().expect("piped git stdout");
    let captured = copy_and_hash(stdout, &mut file);
    if captured.is_err() {
        let _ = child.kill();
    }
    let status = child.wait()?;
    let (length, sha256) = captured?;
    if !status.success() {
        return Err(io::Error::other(format!("git cat-file failed ({status})")));
    }
    file.rewind()?;
    // Git's hash-object reads an entire regular stdin file into memory. Verify
    // the canonical header and spool with streaming I/O in either object format.
    let actual_oid = match oid.len() {
        40 => blob_oid::<sha1::Sha1>(&mut file, length)?,
        64 => blob_oid::<Sha256>(&mut file, length)?,
        _ => unreachable!("validated tree object ID length"),
    };
    if actual_oid != oid {
        return Err(io::Error::other(
            "captured bytes do not match the committed blob ID",
        ));
    }
    file.rewind()?;
    Ok(FrozenBlob {
        commit,
        oid: oid.to_owned(),
        mode: mode.to_owned(),
        length,
        sha256,
        file,
    })
}
