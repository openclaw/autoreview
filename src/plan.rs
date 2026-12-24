use crate::commit::Candidate;
use crate::spool::read_range;
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::fs::File;
use std::ops::Range;
use std::{fmt, io};

pub const CAPTURE_LIMIT: usize = 64 << 20;
pub const PASS_LIMIT: usize = 4096;
pub const PASS_HEADER_BYTES: usize =
    "Pass 0000/0000. Review only the supplied changes. Other passes cover the rest.\n".len();

#[derive(Debug)]
struct Capacity(&'static str);
impl fmt::Display for Capacity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.0)
    }
}
impl std::error::Error for Capacity {}
pub(crate) fn capacity_error(reason: &'static str) -> io::Error {
    io::Error::other(Capacity(reason))
}

fn batch_header(index: usize, total: usize) -> String {
    if total <= 1 {
        String::new()
    } else {
        format!(
            "Evidence batch {:04}/{total:04}. Every batch covers the complete change. Evidence absent from this batch cannot establish missing behavior.\n",
            index + 1
        )
    }
}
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

#[derive(Clone)]
pub struct FileSpan {
    pub path: String,
    pub projected_binary: bool,
    pub repeated_suffix: Option<usize>,
    sections: Vec<(usize, &'static str, bool)>,
}
impl FileSpan {
    pub fn new(path: &str, start: usize) -> Self {
        Self {
            path: path.into(),
            projected_binary: false,
            repeated_suffix: None,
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

#[derive(Clone)]
pub struct Pass {
    range: Range<usize>,
    context: String,
    digest: [u8; 32],
    suffix: Range<usize>,
    pub records: BTreeSet<String>,
    batch: usize,
}
pub enum ReviewPlan {
    Automatic(Plan),
    Assigned(Box<crate::allocation::Allocation>),
}

impl ReviewPlan {
    pub fn len(&self) -> usize {
        match self {
            Self::Automatic(plan) => plan.passes.len(),
            Self::Assigned(plan) => plan.len(),
        }
    }
    pub fn render(&mut self, index: usize) -> io::Result<String> {
        match self {
            Self::Automatic(plan) => plan.render(index),
            Self::Assigned(plan) => plan.render(index),
        }
    }
}

pub struct Plan {
    pub passes: Vec<Pass>,
    prefix: String,
    datasets: crate::evidence::Batches,
    spool: File,
    pub evidence_hash: [u8; 32],
}

// Track positions in Git's unified hunks even when a source line spans prompts.
// Counters refer to the next line on each side at the beginning of a diff row.
#[derive(Default)]
struct Position {
    line: usize,
    column_bytes: usize,
    row_prefix: Vec<u8>,
    hunk: Option<(usize, usize)>,
}
impl Position {
    fn advance(&mut self, part: &str, diff: bool) {
        for piece in part.split_inclusive('\n') {
            // Git's hunk coordinates use at most four machine integers. Keep
            // their prefix across fragments, even for a multi-megabyte line.
            if diff {
                let keep = (128 - self.row_prefix.len()).min(piece.len());
                self.row_prefix.extend_from_slice(&piece.as_bytes()[..keep]);
            }
            self.column_bytes += piece.len();
            if !piece.ends_with('\n') {
                continue;
            }
            if diff {
                if let Some(raw) = self.row_prefix.strip_prefix(b"@@ -") {
                    let header = String::from_utf8_lossy(raw);
                    let number = |v: &str| v.split(',').next()?.parse::<usize>().ok();
                    self.hunk = header.split_once(" +").and_then(|(a, b)| {
                        Some((number(a)?, number(b.split_whitespace().next()?)?))
                    });
                } else if let Some((old, new)) = &mut self.hunk {
                    match self.row_prefix.first() {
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
            self.column_bytes = 0;
            self.row_prefix.clear();
        }
    }
}

struct Builder<'a> {
    prefix: &'a str,
    evidence: &'a mut File,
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
            return Err(capacity_error("planned review exceeds --max-review-passes"));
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
            batch: 0,
        });
        Ok(())
    }

    fn split_file(
        &mut self,
        file: &FileSpan,
        file_end: usize,
        record: Option<&String>,
    ) -> io::Result<()> {
        let end = file.repeated_suffix.unwrap_or(file_end);
        let suffix = end..file_end;
        for (i, &(start, source, diff)) in file.sections.iter().enumerate() {
            let end = file.sections.get(i + 1).map_or(end, |s| s.0).min(end);
            let section_len = end - start;
            let mut pos = Position::default();
            let mut from = 0;
            while from < section_len {
                let lines = pos.hunk.map_or(String::new(), |(old, new)| {
                    format!(", old line {old}, new line {new}")
                });
                let context = format!(
                    "Fragment of {}, {source}, section line {}, byte {} within line{lines}.\n",
                    serde_json::to_string(&file.path)?,
                    pos.line + 1,
                    pos.column_bytes + 1
                );
                let capacity = self
                    .budget
                    .saturating_sub(self.prefix.len() + context.len() + suffix.len());
                let mut bytes = Vec::new();
                let requested = capacity.min(section_len - from);
                read_range(
                    self.evidence,
                    start + from..start + from + requested,
                    &mut bytes,
                )?;
                let part = match std::str::from_utf8(&bytes) {
                    Ok(s) => s,
                    Err(e) if e.error_len().is_none() && from + requested < section_len => {
                        std::str::from_utf8(&bytes[..e.valid_up_to()]).map_err(io::Error::other)?
                    }
                    Err(e) => return Err(io::Error::other(e)),
                };
                if part.is_empty() {
                    return Err(capacity_error(
                        "fragment framing or one UTF-8 character exceeds --max-prompt-bytes",
                    ));
                }
                let mut to = from + part.len();
                if to < section_len {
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
                pos.advance(&part[..to - from], diff);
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
    pub fn with_evidence(
        candidate: &Candidate,
        repo: &crate::commit::Repository,
        evidence: &crate::evidence::Evidence,
        prefix: String,
        budget: usize,
        limit: usize,
    ) -> io::Result<Self> {
        let (whole, minimum) = evidence.dataset_sizes()?;
        if whole == 0 {
            return Self::build(candidate, prefix, budget, limit, Default::default());
        }
        let available = budget.saturating_sub(prefix.len());
        let shared = available.saturating_sub(PASS_HEADER_BYTES + batch_header(0, 2).len());
        // Try the intact dataset first, then keep all changes in each data
        // pass when possible. Reduce the data share only when mixed-source
        // anchors or the pass limit make the initial allocation infeasible.
        let mut sizes = vec![];
        if whole <= available {
            sizes.push(whole);
        }
        let change = candidate.evidence.len();
        let first_chunks = change.div_ceil(shared.max(1)).max(1);
        for chunks in first_chunks..first_chunks.saturating_add(4) {
            let keep_change = shared.saturating_sub(change.div_ceil(chunks)).min(whole);
            if keep_change >= minimum && !sizes.contains(&keep_change) {
                sizes.push(keep_change);
            }
        }
        let mut share = (shared / 2).max(minimum).min(whole);
        loop {
            if !sizes.contains(&share) {
                sizes.push(share);
            }
            if share <= minimum {
                break;
            }
            share = (share / 2).max(minimum);
        }
        let mut last = capacity_error("evidence and changes exceed the prompt budget");
        for target in sizes {
            let result = evidence
                .datasets(repo, target, limit)
                .and_then(|batches| Self::build(candidate, prefix.clone(), budget, limit, batches));
            match result {
                Err(e)
                    if e.get_ref()
                        .and_then(|cause| cause.downcast_ref::<Capacity>())
                        .is_some() =>
                {
                    last = e
                }
                other => return other,
            }
        }
        Err(last)
    }
    pub fn build(
        candidate: &Candidate,
        prefix: String,
        budget: usize,
        limit: usize,
        datasets: crate::evidence::Batches,
    ) -> io::Result<Self> {
        let evidence = &candidate.evidence;
        let mut spool = evidence.reader()?;
        let reserve = if datasets.count() > 1
            || prefix.len() + evidence.len() + datasets.largest() > budget
        {
            PASS_HEADER_BYTES
        } else {
            0
        };
        let usable = budget
            .saturating_sub(reserve)
            .saturating_sub(batch_header(0, datasets.count()).len())
            .saturating_sub(datasets.largest());
        let capacity = usable
            .checked_sub(prefix.len())
            .ok_or_else(|| capacity_error("review instructions exceed --max-prompt-bytes"))?;
        let mut builder = Builder {
            prefix: &prefix,
            evidence: &mut spool,
            budget: usable,
            cursor: 0,
            limit: limit / datasets.count(),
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
        let changes = passes.len();
        for batch in 1..datasets.count() {
            for i in 0..changes {
                let mut pass = passes[i].clone();
                pass.batch = batch;
                passes.push(pass);
            }
        }
        let mut plan = Self {
            passes,
            datasets,
            evidence_hash: evidence.digest(),
            spool,
            prefix,
        };
        for index in 0..plan.passes.len() {
            let bytes = plan.prompt_bytes(index)?;
            plan.passes[index].digest = Sha256::digest(bytes).into();
        }
        Ok(plan)
    }

    fn prompt_bytes(&mut self, index: usize) -> io::Result<Vec<u8>> {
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
        bytes.extend_from_slice(batch_header(p.batch, self.datasets.count()).as_bytes());
        self.datasets.append(p.batch, &mut bytes)?;
        bytes.extend_from_slice(p.context.as_bytes());
        read_range(&mut self.spool, p.range.clone(), &mut bytes)?;
        read_range(&mut self.spool, p.suffix.clone(), &mut bytes)?;
        Ok(bytes)
    }

    pub fn render(&mut self, index: usize) -> io::Result<String> {
        let bytes = self.prompt_bytes(index)?;
        if <[u8; 32]>::from(Sha256::digest(&bytes)) != self.passes[index].digest {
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
    use std::io::{Seek, Write};

    fn candidate(text: String, file: FileSpan) -> Candidate {
        let mut evidence = crate::spool::Spool::from_file(tempfile::tempfile().unwrap());
        evidence.append(&text).unwrap();
        Candidate {
            gitlink_manifest: None,
            single_line_paths: Default::default(),
            images: Default::default(),
            commit: "test".into(),
            parent: None,
            paths: BTreeSet::from([file.path.clone()]),
            omitted: (0, 0),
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
        let c = candidate(text.clone(), file);
        let mut plan = Plan::build(&c, "scope\n".into(), 230, 32, Default::default()).unwrap();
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
    fn repeated_suffix_repeats_only_on_owning_fragments_and_must_fit() {
        let change = format!("{}\n{}\n", "-old\n".repeat(70), "+new\n".repeat(70));
        let context = "record_id=example\nindex source_id=original\nworking_tree source_id=fixed\n";
        let make = || {
            let mut file = FileSpan::new("mixed.js", 0);
            file.section(0, "staged diff", true);
            file.repeated_suffix = Some(change.len());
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
            c.evidence.append("other file").unwrap();
            c
        };
        let mut p = Plan::build(
            &make(),
            "scope\n".into(),
            300,
            PASS_LIMIT,
            Default::default(),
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
                &make(),
                "scope\n".into(),
                100,
                PASS_LIMIT,
                Default::default()
            )
            .is_err()
        );
    }
}
