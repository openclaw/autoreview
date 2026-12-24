use super::{CancelReader, Repository};
use sha1::{Digest, Sha1};
use sha2::Sha256;
use std::io::{self, Read};

// Deliver every original byte exactly once. Preserve incomplete UTF-8 tails
// between reads; at EOF the remaining tail consists of invalid source bytes.
pub(super) fn segments(
    mut input: impl Read,
    mut visit: impl FnMut(&str, &[u8]) -> io::Result<()>,
) -> io::Result<()> {
    let mut block = [0u8; 64 * 1024 + 4];
    let mut carry = 0;
    loop {
        let n = match input.read(&mut block[carry..]) {
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            other => other?,
        };
        let end = carry + n;
        let mut start = 0;
        while start < end {
            match std::str::from_utf8(&block[start..end]) {
                Ok(text) => {
                    visit(text, b"")?;
                    start = end;
                }
                Err(e) => {
                    let bad = start + e.valid_up_to();
                    let next = e
                        .error_len()
                        .map_or(if n == 0 { end } else { bad }, |len| bad + len);
                    let text = std::str::from_utf8(&block[start..bad]).map_err(io::Error::other)?;
                    visit(text, &block[bad..next])?;
                    start = next;
                    if e.error_len().is_none() {
                        break;
                    }
                }
            }
        }
        if n == 0 {
            return Ok(());
        }
        block.copy_within(start..end, 0);
        carry = end - start;
    }
}

#[derive(Default)]
pub(super) struct Classification {
    pub(super) invalid: bool,
    control: bool,
    nul: bool,
}
impl Classification {
    pub(super) fn binary(&self) -> bool {
        self.nul || self.invalid && self.control
    }
}

fn inspect<D: Digest>(reader: impl Read, size: usize, oid: &str) -> io::Result<Classification> {
    let mut hash = D::new();
    hash.update(format!("blob {size}\0"));
    let mut scanned = 0usize;
    let mut result = Classification::default();
    segments(reader, |text, invalid| {
        for bytes in [text.as_bytes(), invalid] {
            hash.update(bytes);
            scanned = scanned
                .checked_add(bytes.len())
                .ok_or_else(|| io::Error::other("committed byte count overflow"))?;
            result.nul |= bytes.contains(&0);
            result.control |= bytes.iter().any(|b| matches!(b,0..=8|11|12|14..=31|127));
        }
        result.invalid |= !invalid.is_empty();
        Ok(())
    })?;
    if scanned != size || hex::encode(hash.finalize()) != oid {
        return Err(io::Error::other(
            "captured bytes do not match committed blob",
        ));
    }
    Ok(result)
}

pub(super) fn classify_blob(
    repo: &Repository,
    oid: &str,
    check: &dyn Fn() -> io::Result<()>,
) -> io::Result<Classification> {
    let size = repo.blob_size(oid)?;
    repo.stream(&["cat-file", "blob", oid], None, |input| {
        let read = CancelReader {
            inner: input,
            check,
        };
        if oid.len() == 40 {
            inspect::<Sha1>(read, size, oid)
        } else {
            inspect::<Sha256>(read, size, oid)
        }
    })
}
