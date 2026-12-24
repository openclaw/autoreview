use super::Repository;
use crate::plan::FileSpan;
use crate::spool::{Spool, TextKind, temp_root};
use flate2::bufread::GzDecoder;
use std::collections::BTreeSet;
use std::fs::File;
use std::io::{self, BufRead, BufReader, Read, Seek};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

const MIB: u64 = 1 << 20;

pub fn kind(path: &str) -> Option<&'static str> {
    if path.ends_with(".json.gz") {
        Some("JSON")
    } else if path.ends_with(".sql.gz") {
        Some("SQL")
    } else {
        None
    }
}

pub fn binary_paths(stat: &[u8]) -> io::Result<BTreeSet<String>> {
    stat.split(|&b| b == 0)
        .filter_map(|row| row.strip_prefix(b"-\t-\t"))
        .map(|raw| {
            std::str::from_utf8(raw)
                .map(str::to_owned)
                .map_err(io::Error::other)
        })
        .collect()
}

#[derive(Default)]
pub struct Budget {
    deadline: Option<Instant>,
    encoded: u64,
    decoded: u64,
    lines: usize,
}

struct Projection<'a> {
    repo: &'a Repository,
    runtime: &'a Path,
    signal: &'a AtomicUsize,
    deadline: Instant,
}
impl Projection<'_> {
    fn remaining(&self) -> io::Result<Duration> {
        if self.signal.load(Ordering::Acquire) != 0 {
            // Spool retries interrupted system reads. An operator signal
            // persists, so returning EINTR here would spin instead of exiting.
            return Err(io::Error::other("compressed projection interrupted"));
        }
        self.deadline
            .checked_duration_since(Instant::now())
            .ok_or_else(|| {
                io::Error::other("compressed projection exceeded its preparation budget")
            })
    }

    fn git(&self, args: &[&str], limit: u64, diff: bool) -> io::Result<File> {
        let mut cmd = Command::new(&self.repo.git);
        self.repo.git_environment(&mut cmd);
        cmd.stdin(Stdio::null()).stderr(Stdio::null()).args([
            "--no-replace-objects",
            "--literal-pathspecs",
            "-c",
            "core.fsmonitor=false",
        ]);
        let mut timeout = self.remaining()?;
        if diff {
            // The reviewed checkout's attributes and config must never supply
            // drivers, hunk labels or text conversions for the decoded files.
            cmd.current_dir(self.runtime)
                .env("GIT_DIR", self.runtime.join("no-repository"))
                .env("GIT_ATTR_NOSYSTEM", "1")
                .args([
                    "-c",
                    "core.autocrlf=false",
                    "-c",
                    if cfg!(windows) {
                        "core.attributesFile=NUL"
                    } else {
                        "core.attributesFile=/dev/null"
                    },
                ]);
            timeout = timeout.min(Duration::from_secs(30));
        } else {
            cmd.current_dir(&self.repo.root);
        }
        cmd.args(args);
        let mut file = tempfile::tempfile_in(self.runtime)?;
        crate::reviewer::capture_git_file(
            cmd,
            &mut file,
            limit,
            diff,
            self.runtime,
            timeout,
            self.signal,
        )?;
        Ok(file)
    }
}

impl Budget {
    fn side(
        &mut self,
        op: &Projection<'_>,
        label: &str,
        side: &str,
        mode: &str,
        oid: &str,
    ) -> io::Result<String> {
        let mut decoded = Spool::from_file(File::create(op.runtime.join(side))?);
        if mode == "000000" {
            return Ok(format!("{label} {side}: absent\n"));
        }
        let mut size = String::new();
        op.git(&["cat-file", "-s", oid], 32, false)?
            .read_to_string(&mut size)?;
        let size: u64 = size.trim_end().parse().map_err(io::Error::other)?;
        if size > (20 * MIB).min(100 * MIB - self.encoded) {
            return Err(io::Error::other(
                "compressed archive exceeds encoded byte budget",
            ));
        }
        let mut input = op.git(&["cat-file", "blob", oid], size, false)?;
        let encoded_hash = if oid.len() == 40 {
            crate::capture::verify_blob::<sha1::Sha1>(&mut input, size, oid)?
        } else {
            crate::capture::verify_blob::<sha2::Sha256>(&mut input, size, oid)?
        };
        input.rewind()?;
        let mut decoder = GzDecoder::new(BufReader::new(input));
        let limit = (32 * MIB).min(100 * MIB - self.decoded);
        let mut lines = 0;
        let mut last = None;
        // The extra byte distinguishes exact-limit output from a larger member.
        let check = || op.remaining().map(|_| ());
        let len = decoded.append_text(
            TextKind::Evidence,
            super::CancelReader {
                inner: (&mut decoder).take(limit + 1),
                check: &check,
            },
            |bytes| {
                lines += bytes.iter().filter(|&&b| b == b'\n').count();
                last = bytes.last().copied().or(last);
            },
        )? as u64;
        if len > limit {
            return Err(io::Error::other(
                "compressed archive exceeds decoded byte budget",
            ));
        }
        if !decoder.into_inner().fill_buf()?.is_empty() {
            return Err(io::Error::other(
                "compressed archive requires one complete gzip member without trailing data",
            ));
        }
        lines += usize::from(last.is_some_and(|b| b != b'\n'));
        if lines > 250_000 || self.lines + lines > 500_000 {
            return Err(io::Error::other(
                "compressed projection exceeds line budget",
            ));
        }
        op.remaining()?;
        self.lines += lines;
        self.encoded += size;
        self.decoded += len;
        Ok(format!(
            "{label} {side}: oid={oid} mode={mode} encoded_bytes={size} decoded_bytes={len} encoded_sha256={encoded_hash} decoded_sha256={}\n",
            hex::encode(decoded.digest())
        ))
    }

    pub fn append(
        &mut self,
        repo: &Repository,
        signal: &AtomicUsize,
        kind: &str,
        span: &mut FileSpan,
        evidence: &mut Spool,
        sides: [(&str, &str); 2],
    ) -> io::Result<()> {
        let deadline = *self
            .deadline
            .get_or_insert_with(|| Instant::now() + Duration::from_secs(60));
        let dir = tempfile::tempdir_in(temp_root(&repo.root)?)?;
        let op = Projection {
            repo,
            runtime: dir.path(),
            signal,
            deadline,
        };
        span.projected_binary = true;
        let label = format!("compressed-{}", kind.to_ascii_lowercase());
        let mut provenance = String::new();
        for ((mode, oid), side) in sides.into_iter().zip(["before", "after"]) {
            provenance.push_str(&self.side(&op, &label, side, mode, oid)?);
        }
        let before = serde_json::to_string(&format!("a/{}", span.path))?;
        let after = serde_json::to_string(&format!("b/{}", span.path))?;
        let old = if sides[0].0 == "000000" {
            "/dev/null"
        } else {
            &before
        };
        evidence.append(&format!(
            "diff --git {before} {after}\n--- {old}\n+++ {after}\n"
        ))?;
        span.section(evidence.len(), "decoded committed diff", true);
        let diff = op.git(
            &[
                "diff",
                "--no-index",
                "--no-ext-diff",
                "--no-textconv",
                "--no-color",
                "--text",
                "--diff-algorithm=myers",
                "-U3",
                "--inter-hunk-context=0",
                "--no-indent-heuristic",
                "--",
                "before",
                "after",
            ],
            68 * MIB,
            true,
        )?;
        let mut patch = BufReader::new(diff);
        let mut line = Vec::new();
        let mut chunk = String::new();
        let mut in_hunk = false;
        while patch.read_until(b'\n', &mut line)? != 0 {
            op.remaining()?;
            if line.starts_with(b"@@ -") {
                // Git's optional function label can end inside a UTF-8 character.
                // Retain the complete hunk coordinates before decoding any text.
                let end = line
                    .windows(3)
                    .position(|v| v == b" @@")
                    .ok_or_else(|| io::Error::other("invalid decoded diff hunk"))?
                    + 3;
                line.truncate(end);
                line.push(b'\n');
                in_hunk = true;
            }
            if in_hunk {
                let text = std::str::from_utf8(&line).map_err(io::Error::other)?;
                if text.len() + chunk.len() >= 64 * 1024 {
                    evidence.append(&chunk)?;
                    chunk.clear();
                }
                if text.len() >= 64 * 1024 {
                    evidence.append(text)?;
                } else {
                    chunk.push_str(text);
                }
            }
            line.clear();
        }
        evidence.append(&chunk)?;
        if !in_hunk {
            let summary = if sides[0].0 == "000000" {
                format!("Added empty decoded {kind}; review compression provenance.\n")
            } else {
                format!("Decoded {kind} unchanged; review compression provenance.\n")
            };
            evidence.append(&summary)?;
        }
        span.repeated_suffix = Some(evidence.len());
        evidence.append(&provenance)?;
        op.remaining()?;
        Ok(())
    }
}
