use sha2::{Digest, Sha256};
use std::io::{self, Read, Write};
use std::path::Path;
use std::process::{Command, Stdio};

pub struct BlobIdentity {
    pub commit: String,
    pub oid: String,
    pub mode: String,
    pub length: u64,
    pub sha256: String,
}

fn verify_blob<D: Digest + Write>(reader: impl Read, size: u64, oid: &str) -> io::Result<String>
where
    sha2::digest::Output<D>: std::fmt::LowerHex,
{
    let mut digest = D::new();
    digest.update(format!("blob {size}\0").as_bytes());
    // The manifest consumes only identity. Hash the same bytes for both
    // identities while Git delivers them, without materializing a second copy.
    let (length, sha256) = copy_and_hash(reader, &mut digest)?;
    if length != size || format!("{:x}", digest.finalize()) != oid {
        return Err(io::Error::other(
            "captured bytes do not match the committed blob",
        ));
    }
    Ok(sha256)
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

pub fn committed_blob_identity(
    repo: &Path,
    revision: &str,
    path: &str,
) -> io::Result<BlobIdentity> {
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
    let entry = metadata(
        repo,
        &[
            "ls-tree",
            "--long",
            "-z",
            "--full-tree",
            &commit,
            "--",
            path,
        ],
    )?;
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
    let mut fields = header.split_ascii_whitespace();
    let (Some(mode @ ("100644" | "100755")), Some("blob"), Some(oid), Some(size), None) = (
        fields.next(),
        fields.next(),
        fields.next(),
        fields.next(),
        fields.next(),
    ) else {
        return Err(io::Error::other(
            "path must select a regular committed file",
        ));
    };
    if !valid_oid(oid) {
        return Err(io::Error::other("invalid blob ID"));
    }

    let length: u64 = size
        .parse()
        .map_err(|_| io::Error::other("invalid Git blob size"))?;
    let mut child = git(repo)
        .args(["cat-file", "blob", oid])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()?;
    let stdout = child.stdout.take().expect("piped git stdout");
    let captured = match oid.len() {
        40 => verify_blob::<sha1::Sha1>(stdout, length, oid),
        64 => verify_blob::<Sha256>(stdout, length, oid),
        _ => unreachable!("validated tree object ID length"),
    };
    if captured.is_err() {
        let _ = child.kill();
    }
    let status = child.wait()?;
    let sha256 = captured?;
    if !status.success() {
        return Err(io::Error::other(format!("git cat-file failed ({status})")));
    }
    Ok(BlobIdentity {
        commit,
        oid: oid.to_owned(),
        mode: mode.to_owned(),
        length,
        sha256,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_pass_verification_rejects_changed_bytes_or_size() {
        let oid = format!("{:x}", sha1::Sha1::digest(b"blob 3\0abc"));
        assert!(verify_blob::<sha1::Sha1>(&b"abc"[..], 3, &oid).is_ok());
        assert!(verify_blob::<sha1::Sha1>(&b"abd"[..], 3, &oid).is_err());
        assert!(verify_blob::<sha1::Sha1>(&b"abc"[..], 4, &oid).is_err());
    }
}
