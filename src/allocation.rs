use crate::commit::{Candidate, FrozenDiff, Repository};
use crate::evidence::Evidence;
use crate::plan::CAPTURE_LIMIT;
use crate::spool::read_range;
use crate::spool::{Spool, TextKind};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json, value::RawValue};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::io::{self, Read};
use std::ops::Range;
use std::sync::atomic::{AtomicUsize, Ordering};

#[path = "allocation_manifest.rs"]
mod manifest;

struct Manifest {
    version: u64,
    base: String,
    head: String,
    bundle_sha256: String,
    contexts: Vec<ContextRef>,
    batches: Vec<Assignment>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ContextRef {
    path: String,
    blob: String,
    mode: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Assignment {
    name: String,
    kind: String,
    changes: Vec<String>,
    contexts: Vec<String>,
    obligations: Vec<Obligation>,
}

#[derive(Serialize)]
struct Side {
    mode: String,
    blob: String,
}

#[derive(Serialize)]
struct Unit {
    path: String,
    byte_offset: usize,
    bytes: usize,
    sha256: String,
    before: Side,
    after: Side,
    status: String,
}

struct Bundle {
    spool: Spool,
    header_bytes: usize,
    units: Vec<Unit>,
}

fn metadata(input: impl Read) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    input
        .take(CAPTURE_LIMIT as u64 + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() > CAPTURE_LIMIT {
        return Err(io::Error::other(
            "allocation metadata exceeds capture limit",
        ));
    }
    Ok(bytes)
}

impl Bundle {
    fn capture(
        repo: &Repository,
        candidate: &Candidate,
        base_label: &str,
        signal: &AtomicUsize,
    ) -> io::Result<Self> {
        let base = candidate
            .parent
            .as_deref()
            .ok_or_else(|| io::Error::other("missing branch merge base"))?;
        let head = &candidate.commit;
        if candidate.omitted != (0, 0) {
            return Err(io::Error::other(
                "review-batches omitted a sensitive path from this committed range. Remove that file from the commits and regenerate the manifest. Rename the file only when it is confirmed benign.",
            ));
        }
        if candidate.paths.is_empty() || !candidate.images.is_empty() {
            return Err(io::Error::other(
                "review-batches requires a nonempty text-only range without omissions",
            ));
        }
        let identity = candidate
            .plain_branch_identity(repo, base_label, signal)?
            .ok_or_else(|| io::Error::other("review-batches cannot allocate a projected change"))?;
        let frozen = FrozenDiff::new(repo, head)?;
        let stats = frozen.tree_diff(Some(base), head, &["--numstat", "-z"], None, metadata)?;
        if !crate::commit::binary_paths(&stats)?.is_empty() {
            return Err(io::Error::other(
                "review-batches cannot allocate a binary change",
            ));
        }
        let records = frozen.tree_diff(Some(base), head, &["--raw", "-z"], None, metadata)?;
        let raw = std::str::from_utf8(&records)
            .map_err(io::Error::other)?
            .strip_suffix('\0')
            .ok_or_else(|| io::Error::other("incomplete branch metadata"))?;
        let mut entries = raw.split('\0');
        let mut spool = Spool::new(&repo.root)?;
        spool.append(&format!("# Branch Diff\n\nbase: {base_label}\n\n"))?;
        frozen.tree_diff(Some(base), head, &["--stat"], None, |input| {
            spool.append_text(TextKind::Evidence, input, |_| {})
        })?;
        spool.append("\n\n")?;
        let header_bytes = spool.len();
        let mut units = Vec::new();
        let mut seen = BTreeSet::new();
        while let Some(header) = entries.next() {
            if signal.load(Ordering::Relaxed) != 0 {
                return Err(io::Error::other("allocation capture interrupted"));
            }
            let path = entries
                .next()
                .ok_or_else(|| io::Error::other("missing change path"))?;
            let fields: Vec<_> = header.strip_prefix(':').unwrap_or("").split(' ').collect();
            let [old, new, before, after, status] = fields.as_slice() else {
                return Err(io::Error::other("invalid branch metadata"));
            };
            if !candidate.paths.contains(path)
                || !seen.insert(path.to_owned())
                || ![old, new]
                    .iter()
                    .all(|mode| matches!(**mode, "000000" | "100644" | "100755"))
                || !matches!(*status, "A" | "M" | "D")
                || !crate::commit::oid_ok(before)
                || !crate::commit::oid_ok(after)
            {
                return Err(io::Error::other("invalid branch allocation unit"));
            }
            // Git associates the NUL-delimited path with its raw record. Capture
            // that literal path alone, then prove the complete reconstruction.
            let byte_offset = spool.len();
            let mut hash = Sha256::new();
            let bytes = frozen.tree_diff(Some(base), head, &["--patch"], Some(path), |input| {
                spool.append_text(TextKind::Evidence, input, |part| hash.update(part))
            })?;
            if bytes == 0 {
                return Err(io::Error::other("missing change unit"));
            }
            units.push(Unit {
                path: path.to_owned(),
                byte_offset,
                bytes,
                sha256: hex::encode(hash.finalize()),
                before: Side {
                    mode: old.to_string(),
                    blob: before.to_string(),
                },
                after: Side {
                    mode: new.to_string(),
                    blob: after.to_string(),
                },
                status: status.to_string(),
            });
        }
        if seen != candidate.paths || identity["bundle_sha256"] != hex::encode(spool.digest()) {
            return Err(io::Error::other(
                "allocation units do not reconstruct frozen branch bundle",
            ));
        }
        Ok(Self {
            spool,
            header_bytes,
            units,
        })
    }
}

/// Serde JSON accepts lone UTF-16 surrogates when reading byte strings.
struct Obligation(Vec<u8>);

impl<'de> Deserialize<'de> for Obligation {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        d.deserialize_bytes(StringBytes).map(Self)
    }
}

fn blank(text: &str) -> bool {
    // Match str.strip in the released assignment validator, including the
    // ASCII information separators that Rust does not classify as whitespace.
    text.chars()
        .all(|c| c.is_whitespace() || matches!(c, '\u{1c}'..='\u{1f}'))
}

struct StringBytes;
impl<'de> serde::de::Visitor<'de> for StringBytes {
    type Value = Vec<u8>;
    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("a JSON obligation string")
    }
    fn visit_bytes<E: serde::de::Error>(self, v: &[u8]) -> Result<Vec<u8>, E> {
        Ok(v.to_vec())
    }
}
impl Obligation {
    fn escaped(&self, redact: Option<&crate::display::Redactor>) -> io::Result<Box<RawValue>> {
        let mut input = self.0.as_slice();
        let mut result = String::from("\"");
        while !input.is_empty() {
            let valid = std::str::from_utf8(input).map_or_else(|e| e.valid_up_to(), str::len);
            let mut v = json!(std::str::from_utf8(&input[..valid]).unwrap());
            if let Some(redactor) = redact {
                redactor.redact_report(&mut v);
            }
            let encoded = crate::wire::encode(&v);
            result.push_str(std::str::from_utf8(&encoded[1..encoded.len() - 1]).unwrap());
            input = &input[valid..];
            if input.is_empty() {
                break;
            }
            let [0xed, b @ 0xa0..=0xbf, c @ 0x80..=0xbf, rest @ ..] = input else {
                return Err(io::Error::other("invalid obligation encoding"));
            };
            let surrogate = 0xd000 | ((u16::from(*b) & 0x3f) << 6) | (u16::from(*c) & 0x3f);
            result.push_str(&format!("\\u{surrogate:04x}"));
            input = rest;
        }
        result.push('"');
        Ok(RawValue::from_string(result)?)
    }
}

const POLICY: &str = "\nReview every assigned change and obligation, including the stated cross-owner contracts. The header describes the frozen full range; only the assigned change units are finding targets here. Do not rely on another assignment to supply a missing caller, callee or integration contract. Missing necessary evidence requires review_completion=incomplete. Other assignments cannot waive that result.";

fn wire_len(text: &str) -> usize {
    crate::wire::encode(&text).len()
}

fn choose(legacy: String, compact: String) -> String {
    if compact.len() <= legacy.len() && wire_len(&compact) <= wire_len(&legacy) {
        compact
    } else {
        legacy
    }
}

impl Assignment {
    fn instructions(&self) -> io::Result<String> {
        #[derive(Serialize)]
        struct Description<'a> {
            name: &'a str,
            kind: &'a str,
            changes: &'a [String],
            contexts: &'a [String],
            #[serde(skip_serializing_if = "Option::is_none")]
            obligations: Option<Vec<Box<RawValue>>>,
        }
        let mut desc = Description {
            name: &self.name,
            kind: &self.kind,
            changes: &self.changes,
            contexts: &self.contexts,
            obligations: Some(
                self.obligations
                    .iter()
                    .map(|x| x.escaped(None))
                    .collect::<io::Result<_>>()?,
            ),
        };
        let prefix = "# Explicit review assignment\n";
        let legacy = format!(
            "{prefix}{}{POLICY}",
            String::from_utf8(crate::wire::encode(&desc)).map_err(io::Error::other)?
        );
        desc.obligations = None;
        let mut compact = format!(
            "{prefix}{}{POLICY}\n\n# Assignment obligations\nEach header is [index,UTF-8 bytes]; the complete obligation follows unchanged.",
            serde_json::to_string(&desc)?
        );
        for (i, item) in self.obligations.iter().enumerate() {
            let Ok(text) = std::str::from_utf8(&item.0) else {
                return Ok(legacy);
            };
            compact.push_str(&format!("\n\n## Obligation [{i},{}]\n{text}", text.len()));
        }
        Ok(choose(legacy, compact))
    }
}

#[derive(Serialize)]
struct Context {
    #[serde(flatten)]
    identity: ContextRef,
    bytes: usize,
    sha256: String,
    #[serde(skip)]
    range: Range<usize>,
}

struct ContextSection {
    header: String,
    range: Range<usize>,
}

fn context_sections(head: &str, selected: &[&Context]) -> io::Result<Vec<ContextSection>> {
    let mut legacy = Vec::new();
    for c in selected {
        let path =
            String::from_utf8(crate::wire::encode(&c.identity.path)).map_err(io::Error::other)?;
        let header = format!(
            "# Source context: {path}\n[Committed source: commit={head} blob={} mode={}; context only]\n[Dataset byte offset: 0]\n",
            c.identity.blob, c.identity.mode
        );
        legacy.push(ContextSection {
            header,
            range: c.range.clone(),
        });
    }
    if selected.len() < 2
        || selected
            .iter()
            .any(|c| c.identity.mode != selected[0].identity.mode)
    {
        return Ok(legacy);
    }
    let mut compact = Vec::new();
    for (i, c) in selected.iter().enumerate() {
        let mut header = if i == 0 {
            format!(
                "# Source contexts (context only)\nCommon provenance: commit={head}; mode={}; dataset_byte_offset=0.\nEach header is [path,blob,UTF-8 bytes]; the dataset body follows unchanged.\n\n",
                c.identity.mode
            )
        } else {
            String::new()
        };
        let path =
            String::from_utf8(crate::wire::encode(&c.identity.path)).map_err(io::Error::other)?;
        header.push_str(&format!(
            "# Source context: [{path},\"{}\",{}]\n",
            c.identity.blob, c.bytes
        ));
        compact.push(ContextSection {
            header,
            range: c.range.clone(),
        });
    }
    // Both layouts deliver the same bodies and separators in order. Compare
    // only framing bytes, including JSON wire escaping, before reading a body.
    let cost = |sections: &[ContextSection]| {
        sections.iter().fold((0usize, 0usize), |(plain, wire), s| {
            (plain + s.header.len(), wire + wire_len(&s.header))
        })
    };
    let (plain, wire) = cost(&legacy);
    let (next_plain, next_wire) = cost(&compact);
    Ok(if next_plain <= plain && next_wire <= wire {
        compact
    } else {
        legacy
    })
}

struct Pass {
    assignment: Assignment,
    paths: BTreeSet<String>,
    units: Vec<usize>,
    sections: Vec<ContextSection>,
    instructions: String,
    bytes: usize,
    digest: String,
}

pub struct Allocation {
    bundle: Bundle,
    prefix: String,
    evidence: Evidence,
    head: String,
    base: String,
    manifest_sha256: String,
    contexts: Vec<Context>,
    passes: Vec<Pass>,
    budget: usize,
}

impl Allocation {
    pub fn prepare(
        repo: &Repository,
        candidate: &Candidate,
        base_label: &str,
        path: &str,
        prefix: String,
        limits: (usize, usize),
        signal: &AtomicUsize,
    ) -> io::Result<Self> {
        let (budget, limit) = limits;
        let (mut evidence, manifest, manifest_sha256) =
            Evidence::manifest(repo, path, |file| manifest::read(file, budget, limit))?;
        let bundle = Bundle::capture(repo, candidate, base_label, signal)?;
        if manifest.version != 1
            || manifest.head != candidate.commit
            || candidate.parent.as_deref() != Some(&manifest.base)
            || manifest.bundle_sha256 != hex::encode(bundle.spool.digest())
        {
            return Err(io::Error::other(
                "review-batches version or frozen range/bundle identity mismatch",
            ));
        }
        if manifest.batches.is_empty() || manifest.batches.len() > limit {
            return Err(io::Error::other(
                "allocation must fit the review pass limit",
            ));
        }
        let mut context_index = BTreeMap::new();
        let mut selected = Vec::new();
        for (i, c) in manifest.contexts.iter().enumerate() {
            if !crate::path_policy::canonical(&c.path)
                || context_index.insert(c.path.clone(), i).is_some()
            {
                return Err(io::Error::other(
                    "duplicate or noncanonical allocation context",
                ));
            }
            selected.push(c.path.clone());
        }
        evidence.capture_context(repo, &candidate.commit, &selected, &[], budget)?;
        let mut contexts = Vec::new();
        for c in manifest.contexts {
            let (mode, oid, sha256, range) = evidence.context_record(&c.path)?;
            if c.blob != oid || c.mode != mode {
                return Err(io::Error::other("allocation context blob/mode mismatch"));
            }
            contexts.push(Context {
                identity: c,
                bytes: range.len(),
                sha256: sha256.to_owned(),
                range,
            });
        }
        let mut names = BTreeSet::new();
        let mut changes = BTreeSet::new();
        let mut used_contexts = BTreeSet::new();
        let mut integration = false;
        let mut passes = Vec::new();
        for mut assignment in manifest.batches {
            let name = assignment.name.as_bytes();
            if name.is_empty()
                || name.len() > 64
                || !name[0].is_ascii_alphanumeric()
                || !name
                    .iter()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
                || !names.insert(assignment.name.clone())
                || !matches!(assignment.kind.as_str(), "owner" | "integration")
            {
                return Err(io::Error::other(
                    "invalid or duplicate allocation assignment",
                ));
            }
            integration |= assignment.kind == "integration";
            let paths: BTreeSet<_> = assignment.changes.iter().cloned().collect();
            let sources: BTreeSet<_> = assignment.contexts.iter().cloned().collect();
            if paths.iter().chain(&sources).any(|s| blank(s))
                || paths.is_empty()
                || paths.len() != assignment.changes.len()
                || !paths.is_subset(&candidate.paths)
                || sources.len() != assignment.contexts.len()
                || sources.iter().any(|p| !context_index.contains_key(p))
            {
                return Err(io::Error::other(
                    "invalid allocation change or context selection",
                ));
            }
            let mut obligations = BTreeSet::new();
            if assignment.obligations.is_empty() {
                return Err(io::Error::other("allocation requires obligations"));
            }
            let mut obligation_bytes = 0usize;
            for item in &assignment.obligations {
                let bytes = item.0.as_slice();
                obligation_bytes = obligation_bytes.saturating_add(bytes.len());
                if obligation_bytes > budget {
                    return Err(io::Error::other(
                        "assignment obligations exceed --max-prompt-bytes",
                    ));
                }
                if blank(&String::from_utf8_lossy(bytes)) || !obligations.insert(bytes) {
                    return Err(io::Error::other(
                        "allocation requires distinct nonblank obligations",
                    ));
                }
            }
            changes.extend(paths.iter().cloned());
            used_contexts.extend(sources);
            let units: Vec<_> = bundle
                .units
                .iter()
                .enumerate()
                .filter_map(|(i, u)| paths.contains(&u.path).then_some(i))
                .collect();
            assignment.changes = units
                .iter()
                .map(|&i| bundle.units[i].path.clone())
                .collect();
            let selected: Vec<_> = assignment
                .contexts
                .iter()
                .map(|p| &contexts[context_index[p]])
                .collect();
            let sections = context_sections(&candidate.commit, &selected)?;
            let instructions = assignment.instructions()?;
            passes.push(Pass {
                assignment,
                paths,
                units,
                instructions,
                sections,
                bytes: 0,
                digest: String::new(),
            });
        }
        if changes != candidate.paths
            || used_contexts.len() != contexts.len()
            || passes.len() > 1 && !integration
        {
            return Err(io::Error::other(
                "allocation requires complete coverage and an explicit integration assignment",
            ));
        }
        let mut plan = Self {
            bundle,
            prefix,
            evidence,
            head: manifest.head,
            base: manifest.base,
            manifest_sha256,
            contexts,
            passes,
            budget,
        };
        for i in 0..plan.passes.len() {
            let bytes = plan.prompt(i)?;
            plan.passes[i].bytes = bytes.len();
            plan.passes[i].digest = hex::encode(Sha256::digest(&bytes));
        }
        Ok(plan)
    }

    fn prompt(&self, index: usize) -> io::Result<Vec<u8>> {
        let pass = &self.passes[index];
        let mut size = self
            .prefix
            .len()
            .saturating_add(pass.instructions.len())
            .saturating_add(self.bundle.header_bytes)
            .saturating_add(b"\n\n# Change Bundle\n".len());
        for s in &pass.sections {
            size = size
                .saturating_add(2)
                .saturating_add(s.header.len())
                .saturating_add(s.range.len());
        }
        for &i in &pass.units {
            size = size.saturating_add(self.bundle.units[i].bytes);
        }
        if size > self.budget {
            return Err(io::Error::other("assignment exceeds --max-prompt-bytes"));
        }
        let mut bytes = Vec::with_capacity(size);
        bytes.extend_from_slice(self.prefix.as_bytes());
        bytes.extend_from_slice(pass.instructions.as_bytes());
        if !pass.sections.is_empty() {
            let mut source = self.evidence.context_reader()?;
            for section in &pass.sections {
                bytes.extend_from_slice(b"\n\n");
                bytes.extend_from_slice(section.header.as_bytes());
                read_range(&mut source, section.range.clone(), &mut bytes)?;
            }
        }
        bytes.extend_from_slice(b"\n\n# Change Bundle\n");
        let mut reader = self.bundle.spool.reader()?;
        read_range(&mut reader, 0..self.bundle.header_bytes, &mut bytes)?;
        for &i in &pass.units {
            let u = &self.bundle.units[i];
            read_range(
                &mut reader,
                u.byte_offset..u.byte_offset + u.bytes,
                &mut bytes,
            )?;
        }
        debug_assert_eq!(size, bytes.len());
        Ok(bytes)
    }

    pub fn verify(&self, repo: &Repository) -> io::Result<()> {
        self.evidence.verify(repo)
    }
    pub fn len(&self) -> usize {
        self.passes.len()
    }
    pub fn name(&self, index: usize) -> &str {
        &self.passes[index].assignment.name
    }
    pub fn paths(&self, index: usize) -> &BTreeSet<String> {
        &self.passes[index].paths
    }
    pub fn render(&self, index: usize) -> io::Result<String> {
        let bytes = self.prompt(index)?;
        if hex::encode(Sha256::digest(&bytes)) != self.passes[index].digest {
            return Err(io::Error::other("allocated prompt changed"));
        }
        String::from_utf8(bytes).map_err(io::Error::other)
    }

    pub fn summary(&self) -> String {
        format!(
            "review plan: {} passes; {} total prompt bytes; largest {} bytes; limit {} bytes per pass",
            self.len(),
            self.passes.iter().map(|p| p.bytes).sum::<usize>(),
            self.passes.iter().map(|p| p.bytes).max().unwrap(),
            self.budget
        )
    }

    pub fn receipt(
        &self,
        complete: &[bool],
        redactor: &crate::display::Redactor,
    ) -> io::Result<Box<RawValue>> {
        #[derive(Serialize)]
        struct BatchReceipt {
            #[serde(flatten)]
            fields: Value,
            obligations: Vec<Box<RawValue>>,
        }
        #[derive(Serialize)]
        struct Receipt {
            #[serde(flatten)]
            fields: Value,
            batches: Vec<BatchReceipt>,
        }
        let mut fields = json!({"version":1,"base":self.base,"head":self.head,"bundle_sha256":hex::encode(self.bundle.spool.digest()),
            "bundle_bytes":self.bundle.spool.len(),"header_bytes":self.bundle.header_bytes,"manifest_sha256":self.manifest_sha256,
            "omitted_paths":[],"units":self.bundle.units,"contexts":self.contexts});
        redactor.redact_report(&mut fields);
        let mut batches = Vec::new();
        for (pass, &ok) in self.passes.iter().zip(complete) {
            let a = &pass.assignment;
            let mut fields = json!({"name":a.name,"kind":a.kind,"changes":a.changes,"contexts":a.contexts,
                "prompt_bytes":pass.bytes,"prompt_sha256":pass.digest,"review_completion":if ok {"complete"}else{"incomplete"}});
            redactor.redact_report(&mut fields);
            batches.push(BatchReceipt {
                fields,
                obligations: a
                    .obligations
                    .iter()
                    .map(|o| o.escaped(Some(redactor)))
                    .collect::<io::Result<_>>()?,
            });
        }
        Ok(serde_json::value::to_raw_value(&Receipt {
            fields,
            batches,
        })?)
    }
}
