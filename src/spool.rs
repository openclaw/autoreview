use sha2::{Digest, Sha256};
use std::env;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::ops::Range;
use std::path::{Path, PathBuf};

pub(crate) fn temp_root(root: &Path) -> io::Result<PathBuf> {
    let temp = env::temp_dir();
    if !temp.is_absolute() {
        return Err(io::Error::other("temporary root must be absolute"));
    }
    let temp = temp.canonicalize()?;
    if temp.starts_with(root)
        || (cfg!(target_os = "macos")
            && ["/tmp", "/private/tmp", "/var/tmp", "/private/var/tmp"]
                .iter()
                .any(|s| temp.starts_with(s)))
    {
        return Err(io::Error::other(
            "review needs a private temporary root outside the repository and macOS shared scratch",
        ));
    }
    // Git for Windows accepts a DOS or UNC --git-dir argument, while Rust
    // canonicalize returns a verbatim path. Verify the shortened spelling
    // still names the resolved directory before passing it to other tools.
    #[cfg(windows)]
    {
        let plain = windows_path(&temp);
        if plain.canonicalize()? != temp {
            return Err(io::Error::other("ambiguous Windows temporary path"));
        }
        Ok(plain)
    }
    #[cfg(unix)]
    Ok(temp)
}

#[cfg(windows)]
pub fn windows_path(path: &Path) -> PathBuf {
    let raw = path.to_str().unwrap_or("");
    if let Some(unc) = raw.strip_prefix(r"\\?\UNC\") {
        PathBuf::from(format!(r"\\{unc}"))
    } else if let Some(drive) = raw
        .strip_prefix(r"\\?\")
        .filter(|s| s.as_bytes().get(1) == Some(&b':'))
    {
        PathBuf::from(drive)
    } else {
        path.to_owned()
    }
}

/// Append-only capture. Other handles may seek after the final append, so
/// appending always resets the writer to its recorded end.
pub struct Spool {
    file: File,
    length: usize,
    hash: Sha256,
}

impl Spool {
    pub fn new(root: &Path) -> io::Result<Self> {
        Ok(Self::from_file(tempfile::tempfile_in(temp_root(root)?)?))
    }

    pub fn from_file(file: File) -> Self {
        Self {
            file,
            length: 0,
            hash: Sha256::new(),
        }
    }

    pub fn len(&self) -> usize {
        self.length
    }
    pub fn digest(&self) -> [u8; 32] {
        self.hash.clone().finalize().into()
    }
    pub fn reader(&self) -> io::Result<File> {
        self.file.try_clone()
    }

    fn append_bytes(&mut self, bytes: &[u8]) -> io::Result<()> {
        let length = self
            .length
            .checked_add(bytes.len())
            .ok_or_else(|| io::Error::other("capture offset overflow"))?;
        self.file.write_all(bytes)?;
        self.hash.update(bytes);
        self.length = length;
        Ok(())
    }

    pub fn append(&mut self, text: &str) -> io::Result<()> {
        self.file.seek(SeekFrom::Start(self.length as u64))?;
        self.append_bytes(text.as_bytes())
    }

    pub fn append_text(
        &mut self,
        kind: TextKind,
        mut input: impl Read,
        mut observe: impl FnMut(&[u8]),
    ) -> io::Result<usize> {
        self.file.seek(SeekFrom::Start(self.length as u64))?;
        let start = self.length;
        let mut buffer = [0u8; 64 * 1024];
        let mut carry = 0;
        loop {
            let n = match input.read(&mut buffer[carry..]) {
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                result => result?,
            };
            if n == 0 {
                if carry != 0 {
                    return Err(io::Error::other("incomplete UTF-8 source"));
                }
                return Ok(self.length - start);
            }
            let end = carry + n;
            let text = match std::str::from_utf8(&buffer[..end]) {
                Ok(s) => s,
                Err(e) if e.error_len().is_none() => {
                    std::str::from_utf8(&buffer[..e.valid_up_to()]).map_err(io::Error::other)?
                }
                Err(_) => {
                    return Err(io::Error::other(
                        "non-UTF-8 source outside native text admission",
                    ));
                }
            };
            let binary = match kind {
                TextKind::Evidence => text.as_bytes().contains(&0),
                TextKind::Source => text
                    .chars()
                    .any(|c| c.is_control() && !matches!(c, '\t' | '\r' | '\n')),
            };
            if binary {
                return Err(io::Error::other(
                    "binary source outside native text admission",
                ));
            }
            let valid = text.len();
            self.append_bytes(text.as_bytes())?;
            observe(text.as_bytes());
            buffer.copy_within(valid..end, 0);
            carry = end - valid;
        }
    }
}

pub enum TextKind {
    Source,
    Evidence,
}

pub fn read_range(input: &mut File, range: Range<usize>, bytes: &mut Vec<u8>) -> io::Result<()> {
    if range.is_empty() {
        return Ok(());
    }
    input.seek(SeekFrom::Start(range.start as u64))?;
    let start = bytes.len();
    bytes.resize(
        start
            .checked_add(range.len())
            .ok_or_else(|| io::Error::other("capture offset overflow"))?,
        0,
    );
    input.read_exact(&mut bytes[start..])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utf8_boundary_and_seek_preserve_exact_bytes() {
        let text = format!("{}🙂\r\n", "a".repeat(65535));
        let mut spool = Spool::from_file(tempfile::tempfile().unwrap());
        spool.append("prefix").unwrap();
        let mut observed = Sha256::new();
        let count = spool
            .append_text(TextKind::Source, text.as_bytes(), |bytes| {
                observed.update(bytes)
            })
            .unwrap();
        assert_eq!(count, text.len());
        assert_eq!(observed.finalize(), Sha256::digest(&text));
        let mut reader = spool.reader().unwrap();
        let mut bytes = vec![];
        read_range(&mut reader, 6..6 + count, &mut bytes).unwrap();
        assert_eq!(bytes, text.as_bytes());
        reader.rewind().unwrap();
        spool.append("tail").unwrap();
        assert_eq!(
            spool.digest(),
            <[u8; 32]>::from(Sha256::digest(format!("prefix{text}tail")))
        );
    }

    #[test]
    fn invalid_or_incomplete_text_is_refused() {
        for bytes in [&b"a\0b"[..], &[0xe7, 0x95], &[0xc2, 0x80], &[0xff]] {
            let mut spool = Spool::from_file(tempfile::tempfile().unwrap());
            assert!(spool.append_text(TextKind::Source, bytes, |_| {}).is_err());
        }
    }
}
