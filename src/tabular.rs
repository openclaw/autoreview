use super::text_blob::{classify_blob, segments};
use super::{CancelReader, FrozenDiff};
use crate::plan::FileSpan;
use crate::spool::{Spool, TextKind};
use std::fmt::Write as _;
use std::io::{self, BufRead, BufReader, Read};
use std::sync::atomic::{AtomicUsize, Ordering};

pub fn path(name: &str) -> bool {
    name.rsplit_once('.')
        .is_some_and(|(_, ext)| ext.eq_ignore_ascii_case("csv") || ext.eq_ignore_ascii_case("tsv"))
}

fn escape(input: impl Read, output: &mut Spool) -> io::Result<()> {
    let mut text = String::with_capacity(64 * 1024);
    segments(input, |valid, invalid| {
        for part in valid.split_inclusive('\\') {
            text.push_str(part);
            if part.ends_with('\\') {
                text.push('\\');
            }
        }
        for b in invalid {
            write!(&mut text, "\\x{b:02x}").unwrap();
        }
        if text.len() >= 64 * 1024 {
            output.append(&text)?;
            text.clear();
        }
        Ok(())
    })?;
    output.append(&text)
}

pub struct Change<'a> {
    pub parent: &'a str,
    pub head: &'a str,
    pub sides: [(&'a str, &'a str); 2],
}

pub fn append(
    frozen: &FrozenDiff,
    signal: &AtomicUsize,
    change: Change<'_>,
    escape_requested: bool,
    mut binary: bool,
    span: &mut FileSpan,
    evidence: &mut Spool,
) -> io::Result<()> {
    let check = || {
        if signal.load(Ordering::Acquire) == 0 {
            Ok(())
        } else {
            Err(io::Error::other("tabular projection interrupted"))
        }
    };
    let git_binary = binary;
    let mut invalid = false;
    if !binary {
        for (mode, oid) in change.sides {
            if mode == "000000" {
                continue;
            }
            let side = classify_blob(frozen.repo, oid, &check)?;
            binary |= side.binary();
            invalid |= side.invalid;
        }
    }
    if binary {
        if change.sides[1].0 != "000000" {
            return Err(io::Error::other(
                "binary tabular addition or modification outside review admission",
            ));
        }
        span.projected_binary = !git_binary;
        evidence.append(&format!(
            "Deleted binary {} ({}, mode {}). Binary files differ.\n",
            serde_json::to_string(&span.path)?,
            change.sides[0].1,
            change.sides[0].0
        ))?;
        return Ok(());
    }
    if invalid && !escape_requested {
        return Err(io::Error::other(format!(
            "non-UTF-8 branch text in {} (use --escape-non-utf8 for byte escapes)",
            span.path
        )));
    }
    span.section(evidence.len(), "committed tabular diff", true);
    let args = [
        "diff-tree",
        "--no-commit-id",
        "-r",
        "--patch",
        "--no-textconv",
        "--no-ext-diff",
        "--no-color",
        "--no-renames",
        "--unified=3",
        "--diff-algorithm=myers",
        change.parent,
        change.head,
        "--",
        &span.path,
    ];
    frozen.stream(&args, |input| {
        let reader = CancelReader {
            inner: input,
            check: &check,
        };
        if !invalid {
            evidence.append_text(TextKind::Evidence, reader, |_| {})?;
            return Ok(());
        }
        let mut input = BufReader::new(reader);
        let mut header = Vec::new();
        // Only hunk bytes are escaped. Preserve Git path and identity headers.
        while (&mut input).take(65_536).read_until(b'\n', &mut header)? != 0 {
            if header.starts_with(b"@@ ") {
                return escape(header.as_slice().chain(input), evidence);
            }
            if !header.ends_with(b"\n") {
                return Err(io::Error::other("invalid tabular diff header"));
            }
            evidence.append(std::str::from_utf8(&header).map_err(io::Error::other)?)?;
            header.clear();
        }
        Ok(())
    })?;
    span.repeated_suffix = Some(evidence.len());
    let description = if invalid {
        "Reversible byte escapes in the hunk: literal backslashes are doubled; each invalid byte is written as \\xNN. "
    } else {
        ""
    };
    evidence.append(&format!(
        "{description}Tabular path {}: before {} {}, after {} {}.\n",
        serde_json::to_string(&span.path)?,
        change.sides[0].0,
        change.sides[0].1,
        change.sides[1].0,
        change.sides[1].1
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn escapes_invalid_bytes_and_literal_backslashes_across_utf8_boundaries() {
        let mut input = vec![b'a'; 64 * 1024 + 3];
        input.extend_from_slice("é\\xff/".as_bytes());
        input.extend_from_slice(&[0xff, 0xe2, 0x82]);
        let mut out = Spool::from_file(tempfile::tempfile().unwrap());
        escape(&input[..], &mut out).unwrap();
        use std::io::Seek;
        let mut file = out.reader().unwrap();
        file.rewind().unwrap();
        let mut observed = String::new();
        file.read_to_string(&mut observed).unwrap();
        assert_eq!(
            observed,
            format!("{}é\\\\xff/\\xff\\xe2\\x82", "a".repeat(64 * 1024 + 3))
        );
    }
}
