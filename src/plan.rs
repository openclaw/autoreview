use crate::commit::Candidate;
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::ops::Range;

pub const CAPTURE_LIMIT: usize = 64 << 20;
pub const PASS_LIMIT: usize = 4096;
pub const PASS_HEADER_BYTES: usize =
    "Pass 0000/0000. Review only the supplied changes. Other passes cover the rest.\n".len();
fn pass_header(index: usize, total: usize) -> String {
    if total == 1 {
        String::new()
    } else {
        format!(
            "Pass {:04}/{total:04}. Review only the supplied changes. Other passes cover the rest.\n",
            index + 1
        )
    }
}

pub struct FileSpan {
    pub path: String,
    pub mixed_context: Option<usize>,
    sections: Vec<(usize, &'static str, bool)>,
}
impl FileSpan {
    pub fn new(path: &str, start: usize) -> Self {
        Self {
            path: path.into(),
            mixed_context: None,
            sections: vec![(start, "file metadata", false)],
        }
    }

    pub fn section(&mut self, start: usize, source: &'static str, diff: bool) {
        self.sections.push((start, source, diff));
    }

    pub fn start(&self) -> usize {
        self.sections[0].0
    }
}

pub struct Pass {
    range: Range<usize>,
    context: String,
    digest: [u8; 32],
    suffix: Range<usize>,
    pub records: BTreeSet<String>,
}
pub struct Plan {
    pub passes: Vec<Pass>,
    prefix: String,
    spool: File,
    pub evidence_hash: [u8; 32],
}

// Track positions in Git's unified hunks even when a source line spans prompts.
// Counters refer to the next line on each side at the beginning of a diff row.
#[derive(Default)]
struct Position {
    line: usize,
    line_start: usize,
    hunk: Option<(usize, usize)>,
}
impl Position {
    fn advance(&mut self, text: &str, from: usize, to: usize, diff: bool) {
        for (offset, _) in text[from..to].match_indices('\n') {
            let end = from + offset;
            let row = &text[self.line_start..end];
            if diff {
                if let Some(header) = row.strip_prefix("@@ -") {
                    let number = |v: &str| v.split(',').next()?.parse::<usize>().ok();
                    self.hunk = header.split_once(" +").and_then(|(a, b)| {
                        Some((number(a)?, number(b.split_whitespace().next()?)?))
                    });
                } else if let Some((old, new)) = &mut self.hunk {
                    match row.as_bytes().first() {
                        Some(b'+') => *new += 1,
                        Some(b'-') => *old += 1,
                        Some(b' ') => {
                            *old += 1;
                            *new += 1;
                        }
                        _ => (),
                    }
                }
            }
            self.line += 1;
            self.line_start = end + 1;
        }
    }
}

struct Builder<'a> {
    prefix: &'a str,
    evidence: &'a str,
    budget: usize,
    limit: usize,
    passes: Vec<Pass>,
    cursor: usize,
}
impl Builder<'_> {
    fn push(
        &mut self,
        range: Range<usize>,
        context: String,
        records: BTreeSet<String>,
        suffix: Range<usize>,
    ) -> io::Result<()> {
        if self.passes.len() >= self.limit {
            return Err(io::Error::other(
                "planned review exceeds --max-review-passes",
            ));
        }
        if self.prefix.len() + context.len() + range.len() + suffix.len() > self.budget
            || range.start != self.cursor
        {
            return Err(io::Error::other(
                "incomplete or oversized native review pass",
            ));
        }
        self.cursor = range.end;
        self.passes.push(Pass {
            range,
            context,
            digest: [0; 32],
            suffix,
            records,
        });
        Ok(())
    }

    fn split_file(
        &mut self,
        file: &FileSpan,
        file_end: usize,
        record: Option<&String>,
    ) -> io::Result<()> {
        let end = file.mixed_context.unwrap_or(file_end);
        let suffix = end..file_end;
        for (i, &(start, source, diff)) in file.sections.iter().enumerate() {
            let end = file.sections.get(i + 1).map_or(end, |s| s.0).min(end);
            let section = &self.evidence[start..end];
            let mut pos = Position::default();
            let mut from = 0;
            while from < section.len() {
                let lines = pos.hunk.map_or(String::new(), |(old, new)| {
                    format!(", old line {old}, new line {new}")
                });
                let context = format!(
                    "Fragment of {}, {source}, section line {}, byte {} within line{lines}.\n",
                    serde_json::to_string(&file.path)?,
                    pos.line + 1,
                    from - pos.line_start + 1
                );
                let capacity = self
                    .budget
                    .saturating_sub(self.prefix.len() + context.len() + suffix.len());
                let mut to = (from + capacity).min(section.len());
                while !section.is_char_boundary(to) {
                    to -= 1;
                }
                if to == from {
                    return Err(io::Error::other(
                        "fragment framing or one UTF-8 character exceeds --max-prompt-bytes",
                    ));
                }
                if to < section.len() {
                    let part = &section[from..to];
                    // Keep a following unified hunk together when the current
                    // pass already contains changes. A long first hunk still advances.
                    let hunk = diff.then(|| part.rfind("\n@@ -")).flatten().filter(|&i| {
                        pos.hunk.is_some()
                            || part.starts_with("@@ -")
                            || part[..i].contains("\n@@ -")
                    });
                    if let Some(n) =
                        hunk.or_else(|| part.rfind('\n').filter(|n| *n >= part.len() / 2))
                    {
                        to = from + n + 1;
                    }
                }
                self.push(
                    start + from..start + to,
                    context,
                    record.into_iter().cloned().collect(),
                    suffix.clone(),
                )?;
                pos.advance(section, from, to, diff);
                from = to;
            }
        }
        // Every fragment above carries the same authoritative suffix. It is
        // context for the transitions, not an independently reviewable change.
        self.cursor = file_end;
        Ok(())
    }
}

impl Plan {
    pub fn build(
        candidate: &mut Candidate,
        prefix: String,
        budget: usize,
        limit: usize,
        mut spool: File,
    ) -> io::Result<Self> {
        let evidence = std::mem::take(&mut candidate.evidence);
        let reserve = if prefix.len() + evidence.len() > budget {
            PASS_HEADER_BYTES
        } else {
            0
        };
        let usable = budget.saturating_sub(reserve);
        let capacity = usable
            .checked_sub(prefix.len())
            .ok_or_else(|| io::Error::other("review instructions exceed --max-prompt-bytes"))?;
        let mut builder = Builder {
            prefix: &prefix,
            evidence: &evidence,
            budget: usable,
            cursor: 0,
            limit,
            passes: vec![],
        };
        let mut records = BTreeSet::new();
        let mut pending = 0;
        for (i, file) in candidate.files.iter().enumerate() {
            let start = file.start();
            let end = candidate
                .files
                .get(i + 1)
                .map_or(evidence.len(), FileSpan::start);
            if end - pending > capacity && start > pending {
                builder.push(
                    pending..start,
                    String::new(),
                    std::mem::take(&mut records),
                    0..0,
                )?;
                pending = start;
            }
            let record = candidate.mixed.get(&file.path).map(|r| &r.id);
            if end - start > capacity {
                builder.split_file(file, end, record)?;
                pending = end;
            } else if let Some(id) = record {
                records.insert(id.clone());
            }
        }
        if pending < evidence.len() || builder.passes.is_empty() {
            builder.push(pending..evidence.len(), String::new(), records, 0..0)?;
        }
        let mut passes = builder.passes;
        let total = passes.len();
        for (i, p) in passes.iter_mut().enumerate() {
            let mut hash = Sha256::new();
            for part in [
                &prefix,
                &pass_header(i, total),
                &p.context,
                &evidence[p.range.clone()],
                &evidence[p.suffix.clone()],
            ] {
                hash.update(part);
            }
            p.digest = hash.finalize().into();
        }
        // An anonymous spool holds the frozen bytes. Only the dispatched prompt
        // is materialized again after planning and its digest is checked on read.
        spool.write_all(evidence.as_bytes())?;
        Ok(Self {
            evidence_hash: Sha256::digest(evidence.as_bytes()).into(),
            spool,
            prefix,
            passes,
        })
    }

    pub fn render(&mut self, index: usize) -> io::Result<String> {
        let p = &self.passes[index];
        let mut bytes = Vec::with_capacity(
            self.prefix.len()
                + PASS_HEADER_BYTES
                + p.context.len()
                + p.range.len()
                + p.suffix.len(),
        );
        bytes.extend_from_slice(self.prefix.as_bytes());
        bytes.extend_from_slice(pass_header(index, self.passes.len()).as_bytes());
        bytes.extend_from_slice(p.context.as_bytes());
        for range in [&p.range, &p.suffix] {
            if range.is_empty() {
                continue;
            }
            let offset = bytes.len();
            bytes.resize(offset + range.len(), 0);
            self.spool.seek(SeekFrom::Start(range.start as u64))?;
            self.spool.read_exact(&mut bytes[offset..])?;
        }
        if <[u8; 32]>::from(Sha256::digest(&bytes)) != p.digest {
            return Err(io::Error::other("frozen review prompt changed"));
        }
        String::from_utf8(bytes).map_err(io::Error::other)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::local::{Record, Version};
    use std::collections::BTreeMap;

    fn candidate(evidence: String, file: FileSpan) -> Candidate {
        Candidate {
            commit: "test".into(),
            parent: None,
            paths: BTreeSet::from([file.path.clone()]),
            files: vec![file],
            evidence,
            mixed: BTreeMap::new(),
        }
    }

    #[test]
    fn long_unicode_diff_lines_reassemble_and_corrupt_spools_are_refused() {
        let text = format!("@@ -7 +9 @@\n-old\n+{}\n", "🙂".repeat(200));
        let mut file = FileSpan::new("patch.js", 0);
        file.section(0, "staged diff", true);
        let mut c = candidate(text.clone(), file);
        let mut plan = Plan::build(
            &mut c,
            "scope\n".into(),
            230,
            32,
            tempfile::tempfile().unwrap(),
        )
        .unwrap();
        let mut delivered = String::new();
        for i in 0..plan.passes.len() {
            let prompt = plan.render(i).unwrap();
            assert!(prompt.len() <= 230);
            let p = &plan.passes[i];
            if i > 0 {
                assert!(p.context.contains("new line 9"));
            }
            delivered.push_str(&prompt[prompt.len() - p.range.len()..]);
        }
        assert_eq!(delivered, text);
        plan.spool.rewind().unwrap();
        plan.spool.write_all(b"!").unwrap();
        assert!(plan.render(0).is_err());
    }

    #[test]
    fn mixed_context_repeats_only_on_owning_fragments_and_must_fit() {
        let change = format!("{}\n{}\n", "-old\n".repeat(70), "+new\n".repeat(70));
        let context = "record_id=example\nindex source_id=original\nworking_tree source_id=fixed\n";
        let make = || {
            let mut file = FileSpan::new("mixed.js", 0);
            file.section(0, "staged diff", true);
            file.mixed_context = Some(change.len());
            let mut c = candidate(format!("{change}{context}"), file);
            let version = || Version {
                id: "test".into(),
                body: Some("content".into()),
            };
            c.mixed.insert(
                "mixed.js".into(),
                Record {
                    id: "example".into(),
                    base: version(),
                    index: version(),
                    working: version(),
                    index_removed: BTreeMap::new(),
                    working_removed: BTreeMap::new(),
                },
            );
            c.files.push(FileSpan::new("tail.js", c.evidence.len()));
            c.evidence.push_str("other file");
            c
        };
        let mut p = Plan::build(
            &mut make(),
            "scope\n".into(),
            300,
            PASS_LIMIT,
            tempfile::tempfile().unwrap(),
        )
        .unwrap();
        let mut joined = String::new();
        for i in 0..p.passes.len() - 1 {
            let message = p.render(i).unwrap();
            assert!(message.ends_with(context) && message.len() <= 300);
            assert!(p.passes[i].records.contains("example"));
            let content = message.strip_suffix(context).unwrap();
            joined.push_str(&content[content.len() - p.passes[i].range.len()..]);
        }
        assert_eq!(joined, change);
        let i = p.passes.len() - 1;
        assert!(p.passes[i].records.is_empty());
        assert!(!p.render(i).unwrap().contains(context));
        assert!(
            Plan::build(
                &mut make(),
                "scope\n".into(),
                100,
                PASS_LIMIT,
                tempfile::tempfile().unwrap()
            )
            .is_err()
        );
    }
}
