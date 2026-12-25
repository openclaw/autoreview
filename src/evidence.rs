use crate::commit::Repository;
use crate::spool::{Spool, TextKind, read_range};
use sha2::{Digest, Sha256};
use std::fs::{File, Metadata};
use std::io;
use std::ops::Range;
use std::path::{Component, Path};
use std::time::SystemTime;

#[derive(PartialEq, Eq)]
struct Entry {
    device: u64,
    index: u64,
    mode: u32,
}

#[cfg(unix)]
impl Entry {
    fn from_meta(meta: &Metadata) -> Self {
        use std::os::unix::fs::MetadataExt;
        Self {
            device: meta.dev(),
            index: meta.ino(),
            mode: meta.mode(),
        }
    }
}

#[cfg(windows)]
impl Entry {
    fn from_file(file: &File) -> io::Result<Self> {
        let info = winapi_util::file::information(file)?;
        Ok(Self {
            device: info.volume_serial_number(),
            index: info.file_index(),
            mode: u32::from(file.metadata()?.permissions().readonly()),
        })
    }
}

#[derive(PartialEq, Eq)]
struct Stamp {
    len: u64,
    modified: SystemTime,
    change: (i64, i64),
}
impl Stamp {
    fn from_meta(meta: &Metadata) -> io::Result<Self> {
        #[cfg(unix)]
        let change = {
            use std::os::unix::fs::MetadataExt;
            (meta.ctime(), meta.ctime_nsec())
        };
        #[cfg(windows)]
        let change = {
            use std::os::windows::fs::MetadataExt;
            (meta.creation_time() as i64, 0)
        };
        Ok(Self {
            len: meta.len(),
            modified: meta.modified()?,
            change,
        })
    }
}

struct Opened {
    file: File,
    chain: Vec<Entry>,
    stamp: Stamp,
}
impl Opened {
    fn read(repo: &Repository, path: &str) -> io::Result<Self> {
        let mut at = repo.root.clone();
        let mut parts = path.split('/').peekable();
        let mut chain = Vec::new();
        while let Some(part) = parts.next() {
            at.push(part);
            let meta = at.symlink_metadata()?;
            #[cfg(windows)]
            {
                use std::os::windows::fs::MetadataExt;
                if meta.file_attributes() & 0x400 != 0 {
                    return Err(io::Error::other("linked evidence path"));
                }
            }
            if parts.peek().is_some() && !meta.is_dir() {
                return Err(io::Error::other("linked or invalid evidence directory"));
            }
            #[cfg(unix)]
            let entry = Entry::from_meta(&meta);
            #[cfg(windows)]
            let entry = Entry::from_file(same_file::Handle::from_path(&at)?.as_file())?;
            chain.push(entry);
            if parts.peek().is_none() {
                let (file, opened) = repo
                    .open_working_file(path)?
                    .ok_or_else(|| io::Error::other("missing evidence file"))?;
                #[cfg(unix)]
                let leaf = Entry::from_meta(&opened);
                #[cfg(windows)]
                let leaf = Entry::from_file(&file)?;
                let stamp = Stamp::from_meta(&meta)?;
                if chain.last() != Some(&leaf) || stamp != Stamp::from_meta(&opened)? {
                    return Err(io::Error::other("evidence changed while opening"));
                }
                return Ok(Self { file, chain, stamp });
            }
        }
        Err(io::Error::other("empty evidence path"))
    }
    fn stable(&self, repo: &Repository, path: &str, bytes: u64) -> io::Result<bool> {
        let after = Self::read(repo, path)?;
        Ok(bytes == self.stamp.len
            && self.stamp == Stamp::from_meta(&self.file.metadata()?)?
            && self.chain == after.chain
            && self.stamp == after.stamp)
    }
}
struct Input {
    path: String,
    prompt: bool,
    topology: Vec<Entry>,
    hash: String,
    stamp: Stamp,
    context: Option<Context>,
    range: Range<usize>,
}

struct Context {
    commit: String,
    oid: String,
    mode: String,
    sha256: String,
}

// These are the three reviewed source pins shipped in v0.12.0.
// A matching name grants access only to its exact non-executable Git blob.
fn reviewed_pin(path: &str) -> Option<(&'static str, &'static str)> {
    match path {
        "apps/controller/src/drivers/secret/kubernetes/index.ts" => Some((
            "4602602bcaea36a319cca892603692386f125137",
            "334fddd768cc1c0c1380ba8b0abcc678c7257d71ab43ab7446d8ce3a2fd4be90",
        )),
        "deploy/helm/openclaw-enterprise/templates/installation-secrets.yaml" => Some((
            "8278b48020dda27c20ffd69cc8f35f9848288557",
            "83b846dbd5a852b826f772995687b35526c6f466065dce576ef6159d39a5c810",
        )),
        "deploy/helm/openclaw-enterprise/templates/repository-credentials-service.yaml" => Some((
            "125fa5338910d6c2baf1fbe83a4302320921d84b",
            "917ebbd773f01b6c4dafca6c641ca653a12ffdac6d414f3f2ace395a48030c36",
        )),
        _ => None,
    }
}

fn tree_entry(repo: &Repository, commit: &str, path: &str) -> io::Result<(String, String)> {
    let raw = repo.read(&["ls-tree", "-z", commit, "--", path], 32768)?;
    let entry = std::str::from_utf8(&raw)
        .map_err(io::Error::other)?
        .strip_suffix('\0')
        .and_then(|s| s.split_once('\t'))
        .filter(|(_, p)| *p == path)
        .ok_or_else(|| io::Error::other("source context is absent from the reviewed commit"))?;
    let mut fields = entry.0.split(' ');
    match (fields.next(), fields.next(), fields.next(), fields.next()) {
        (Some(mode @ ("100644" | "100755")), Some("blob"), Some(oid), None)
            if crate::commit::oid_ok(oid) =>
        {
            Ok((mode.to_owned(), oid.to_owned()))
        }
        _ => Err(io::Error::other(
            "source context requires a committed regular file",
        )),
    }
}

pub struct Evidence {
    spool: Option<Spool>,
    files: Vec<Input>,
}

fn relative(
    repo: &Repository,
    raw: &str,
    allow_absolute: bool,
    committed: bool,
) -> io::Result<String> {
    let path = Path::new(raw);
    if path.components().any(|c| c == Component::ParentDir) {
        return Err(io::Error::other(
            "evidence must be inside the reviewed repository",
        ));
    }
    let path = if allow_absolute && path.is_absolute() {
        let relative = path.strip_prefix(&repo.root);
        #[cfg(windows)]
        let relative =
            relative.or_else(|_| path.strip_prefix(crate::spool::windows_path(&repo.root)));
        relative.map_err(|_| io::Error::other("file must be inside the reviewed repository"))?
    } else {
        path
    };
    let mut parts = Vec::new();
    for component in path.components() {
        match component {
            Component::Normal(s) => parts.push(
                s.to_str()
                    .ok_or_else(|| io::Error::other("invalid evidence path"))?,
            ),
            Component::CurDir => (),
            _ => {
                return Err(io::Error::other(
                    "evidence must be a repository-relative path",
                ));
            }
        }
    }
    let rel = parts.join("/");
    if !crate::path_policy::canonical(&rel)
        || rel.contains(':')
        || crate::path_policy::evidence_sensitive(&rel, committed)
    {
        return Err(io::Error::other(
            "evidence path outside native text admission",
        ));
    }
    Ok(rel)
}

pub(crate) fn copy_git_rules(
    repo: &Repository,
    raw: &str,
    output: &mut File,
    remaining: &mut u64,
) -> io::Result<bool> {
    use io::Read;

    if cfg!(unix) && raw == "/dev/null" {
        return Ok(true);
    }
    if raw.is_empty() {
        return Ok(false);
    }
    let path = relative(repo, raw, true, false)?;
    let opened = match Opened::read(repo, &path) {
        Ok(opened) => opened,
        Err(err)
            if matches!(
                err.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::PermissionDenied
            ) =>
        {
            return Ok(false);
        }
        Err(err) => return Err(err),
    };
    if opened.stamp.len > *remaining {
        return Err(io::Error::other(
            "configured Git rules exceed the metadata limit",
        ));
    }
    let bytes = io::copy(&mut (&opened.file).take(opened.stamp.len + 1), output)?;
    if !opened.stable(repo, &path, bytes)? {
        return Err(io::Error::other(
            "configured Git rules changed during capture",
        ));
    }
    *remaining -= bytes;
    Ok(true)
}

impl Evidence {
    pub(crate) fn manifest<T>(
        repo: &Repository,
        path: &str,
        parse: impl FnOnce(File) -> io::Result<T>,
    ) -> io::Result<(Self, T, String)> {
        use std::io::Seek;
        let evidence = Self::capture(repo, &[], &[path.to_owned()], 0)?;
        let mut reader = evidence.spool.as_ref().unwrap().reader()?;
        reader.rewind()?;
        let manifest = parse(reader)?;
        let digest = evidence.files[0].hash.clone();
        Ok((evidence, manifest, digest))
    }

    pub(crate) fn context_record(
        &self,
        path: &str,
    ) -> io::Result<(&str, &str, &str, Range<usize>)> {
        let f = self
            .files
            .iter()
            .find(|f| f.context.is_some() && f.path == path)
            .ok_or_else(|| io::Error::other("missing allocated source context"))?;
        let c = f.context.as_ref().unwrap();
        Ok((&c.mode, &c.oid, &c.sha256, f.range.clone()))
    }

    pub(crate) fn context_reader(&self) -> io::Result<File> {
        self.spool
            .as_ref()
            .ok_or_else(|| io::Error::other("missing context spool"))?
            .reader()
    }

    pub fn dataset_sizes(&self) -> io::Result<(usize, usize)> {
        self.files
            .iter()
            .filter(|f| !f.prompt)
            .try_fold((0usize, 0usize), |(sum, min), f| {
                let header = f.heading(0).len() + 2;
                let minimum = f.heading(f.range.len()).len() + 2 + 4.min(f.range.len());
                let total = sum
                    .checked_add(header)
                    .and_then(|n| n.checked_add(f.range.len()))
                    .ok_or_else(|| io::Error::other("evidence length overflow"))?;
                Ok((total, min.max(minimum)))
            })
    }
    pub fn capture(
        repo: &Repository,
        prompts: &[String],
        datasets: &[String],
        budget: usize,
    ) -> io::Result<Self> {
        let mut result = Self {
            spool: None,
            files: vec![],
        };
        for (prompt, paths) in [(true, prompts), (false, datasets)] {
            for raw in paths {
                let path = relative(repo, raw, prompt, false)?;
                let opened = Opened::read(repo, &path)?;
                if prompt && opened.stamp.len > budget as u64 {
                    return Err(io::Error::other(
                        "mandatory prompt file exceeds --max-prompt-bytes",
                    ));
                }
                if let Some(prior) = result
                    .files
                    .iter()
                    .find(|f| f.prompt == prompt && f.path == path)
                {
                    if !prior.matches_open(repo, &opened)? {
                        return Err(io::Error::other("repeated evidence changed during capture"));
                    }
                    continue;
                }
                if result.spool.is_none() {
                    result.spool = Some(Spool::new(&repo.root)?);
                }
                let spool = result.spool.as_mut().unwrap();
                let start = spool.len();
                let mut hash = Sha256::new();
                let length = spool
                    .append_text(TextKind::Evidence, &opened.file, |bytes| hash.update(bytes))?;
                if !opened.stable(repo, &path, length as u64)? {
                    return Err(io::Error::other("evidence changed during capture"));
                }
                result.files.push(Input {
                    path,
                    prompt,
                    topology: opened.chain,
                    hash: hex::encode(hash.finalize()),
                    stamp: opened.stamp,
                    context: None,
                    range: start..spool.len(),
                });
            }
        }
        Ok(result)
    }

    pub fn capture_context(
        &mut self,
        repo: &Repository,
        commit: &str,
        contexts: &[String],
        intact: &[String],
        budget: usize,
    ) -> io::Result<()> {
        for (prompt, list) in [(false, contexts), (true, intact)] {
            for raw in list {
                let pin = reviewed_pin(raw);
                let path = if pin.is_some() {
                    raw.clone()
                } else {
                    relative(repo, raw, false, true)?
                };
                let opened = Opened::read(repo, &path)?;
                if let Some(prior) = self
                    .files
                    .iter()
                    .find(|f| f.context.is_some() && f.path == path && f.prompt == prompt)
                {
                    if !prior.matches_open(repo, &opened)? {
                        return Err(io::Error::other("repeated source context changed"));
                    }
                    continue;
                }
                let (mode, oid) = tree_entry(repo, commit, &path)?;
                if pin.is_some_and(|(id, _)| id != oid || mode != "100644") {
                    return Err(io::Error::other(
                        "sensitive source context differs from its reviewed Git blob",
                    ));
                }
                let size = repo.blob_size(&oid)?;
                if prompt && size > budget {
                    return Err(io::Error::other(
                        "mandatory source context exceeds --max-prompt-bytes",
                    ));
                }
                if self.spool.is_none() {
                    self.spool = Some(Spool::new(&repo.root)?);
                }
                let spool = self.spool.as_mut().unwrap();
                let start = spool.len();
                let mut digest = Sha256::new();
                repo.copy_blob(spool, size, &oid, |b| digest.update(b))?;
                let sha256 = hex::encode(digest.finalize());
                if pin.is_some_and(|(_, hash)| hash != sha256) {
                    return Err(io::Error::other("reviewed source-context digest mismatch"));
                }
                // Only committed bytes enter the prompt. The checkout and its
                // path identity are independently fenced for the entire review.
                let (length, hash) = crate::capture::hash_stream(&opened.file, |_| {})?;
                if !opened.stable(repo, &path, length)? {
                    return Err(io::Error::other("source context changed during capture"));
                }
                self.files.push(Input {
                    path,
                    prompt,
                    topology: opened.chain,
                    hash,
                    stamp: opened.stamp,
                    range: start..spool.len(),
                    context: Some(Context {
                        commit: commit.to_owned(),
                        mode,
                        oid,
                        sha256,
                    }),
                });
            }
        }
        Ok(())
    }

    pub fn verify(&self, repo: &Repository) -> io::Result<()> {
        for f in &self.files {
            if !f.matches_open(repo, &Opened::read(repo, &f.path)?)? {
                return Err(io::Error::other("evidence changed"));
            }
        }
        Ok(())
    }

    pub fn prompt(&self, literal: &[String], budget: usize) -> io::Result<String> {
        let mut text = String::new();
        let mut first = true;
        let mut add = |chunk: &str| -> io::Result<()> {
            let separator = if first { "" } else { "\n\n" };
            if text
                .len()
                .saturating_add(chunk.len())
                .saturating_add(separator.len())
                > budget
            {
                return Err(io::Error::other(
                    "mandatory instructions exceed --max-prompt-bytes",
                ));
            }
            text.push_str(separator);
            first = false;
            text.push_str(chunk);
            Ok(())
        };
        for chunk in literal {
            add(chunk)?;
        }
        if let Some(spool) = &self.spool {
            let mut source = spool.reader()?;
            for f in self.files.iter().filter(|f| f.prompt) {
                if f.range.len() > budget {
                    return Err(io::Error::other(
                        "mandatory prompt file exceeds --max-prompt-bytes",
                    ));
                }
                let mut bytes = if f.context.is_some() {
                    f.heading(0)
                } else {
                    format!("# Prompt file: {}\n", f.path)
                }
                .into_bytes();
                read_range(&mut source, f.range.clone(), &mut bytes)?;
                add(std::str::from_utf8(&bytes).map_err(io::Error::other)?)?;
            }
        }
        Ok(text)
    }

    pub fn datasets(&self, repo: &Repository, target: usize, limit: usize) -> io::Result<Batches> {
        let records: Vec<_> = self.files.iter().filter(|f| !f.prompt).collect();
        if records.is_empty() {
            return Ok(Batches::default());
        }
        let mut source = self.spool.as_ref().unwrap().reader()?;
        let mut rendered = Spool::new(&repo.root)?;
        let mut ranges = Vec::new();
        let mut batch_start = 0;
        for f in records {
            let mut from = f.range.start;
            loop {
                let header = f.heading(from - f.range.start);
                let left = f.range.end - from;
                let used = rendered.len() - batch_start;
                if used != 0 && header.len() + 2 + left > target - used {
                    ranges.push(batch_start..rendered.len());
                    if ranges.len() >= limit {
                        return Err(crate::plan::capacity_error(
                            "dataset plan exceeds --max-review-passes",
                        ));
                    }
                    batch_start = rendered.len();
                }
                let room = target.saturating_sub(rendered.len() - batch_start + header.len() + 2);
                let mut bytes = Vec::new();
                read_range(&mut source, from..from + room.min(left), &mut bytes)?;
                let part = match std::str::from_utf8(&bytes) {
                    Ok(s) => s,
                    Err(e) if e.error_len().is_none() => {
                        std::str::from_utf8(&bytes[..e.valid_up_to()]).map_err(io::Error::other)?
                    }
                    Err(e) => return Err(io::Error::other(e)),
                };
                if header.len() + 2 > target || (part.is_empty() && left != 0) {
                    return Err(crate::plan::capacity_error(
                        "dataset framing exceeds --max-prompt-bytes",
                    ));
                }
                // Preserve complete CSV, JSONL and other LF-delimited records.
                // Split within a record only when no complete line fits.
                let part = if part.len() < left {
                    part.rfind('\n').map_or(part, |end| &part[..=end])
                } else {
                    part
                };
                rendered.append(&header)?;
                rendered.append(part)?;
                rendered.append("\n\n")?;
                from += part.len();
                if from == f.range.end {
                    break;
                }
            }
        }
        ranges.push(batch_start..rendered.len());
        Ok(Batches {
            file: Some(rendered.reader()?),
            ranges,
        })
    }
}

fn dataset_heading(path: &str, offset: usize) -> String {
    format!("# Dataset: {path}\n[Dataset byte offset: {offset}]\n")
}

impl Input {
    fn heading(&self, offset: usize) -> String {
        match &self.context {
            None => dataset_heading(&self.path, offset),
            Some(c) => format!(
                "# Source context: {}\n[Committed source: commit={} blob={} mode={}; context only]\n[Dataset byte offset: {offset}]\n",
                serde_json::to_string(&self.path).unwrap(),
                c.commit,
                c.oid,
                c.mode
            ),
        }
    }
    fn matches_open(&self, repo: &Repository, current: &Opened) -> io::Result<bool> {
        if current.chain != self.topology || current.stamp != self.stamp {
            return Ok(false);
        }
        if let Some(c) = &self.context {
            let (mode, oid) = tree_entry(repo, &c.commit, &self.path)?;
            if oid != c.oid || mode != c.mode {
                return Ok(false);
            }
            let (size, hash) = repo.stream(&["cat-file", "blob", &oid], None, |reader| {
                crate::capture::hash_stream(reader, |_| {})
            })?;
            if size != self.range.len() as u64 || hash != c.sha256 {
                return Ok(false);
            }
        }
        let (len, digest) = crate::capture::hash_stream(&current.file, |_| {})?;
        Ok(
            len == self.stamp.len
                && self.hash == digest
                && current.stable(repo, &self.path, len)?,
        )
    }
}

#[derive(Default)]
pub struct Batches {
    file: Option<File>,
    ranges: Vec<Range<usize>>,
}
impl Batches {
    pub fn count(&self) -> usize {
        self.ranges.len().max(1)
    }
    pub fn largest(&self) -> usize {
        self.ranges.iter().map(|r| r.len()).max().unwrap_or(0)
    }
    pub fn append(&mut self, index: usize, bytes: &mut Vec<u8>) -> io::Result<()> {
        if let Some(file) = &mut self.file {
            read_range(file, self.ranges[index].clone(), bytes)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn repo() -> (tempfile::TempDir, Repository) {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join(".git")).unwrap();
        let repo = Repository::open(dir.path()).unwrap();
        (dir, repo)
    }

    #[test]
    fn data_offsets_reassemble_unicode_and_roles_remain_distinct() {
        let (_root, repo) = repo();
        let data = "🙂é\r\n".repeat(130);
        let name = "test inputs.txt".to_string();
        fs::write(repo.root.join(&name), &data).unwrap();
        let absolute = repo.root.join(&name).to_str().unwrap().to_owned();
        let files = Evidence::capture(
            &repo,
            &[absolute, name.clone()],
            &[name.clone(), name.clone()],
            3000,
        )
        .unwrap();
        assert_eq!(files.files.len(), 2);
        assert_eq!(
            files.prompt(&["one".into(), "two".into()], 3000).unwrap(),
            format!("one\n\ntwo\n\n# Prompt file: {name}\n{data}")
        );
        let mut batches = files.datasets(&repo, 240, 128).unwrap();
        assert!(batches.count() > 1);
        let mut recovered = String::new();
        for i in 0..batches.count() {
            let mut bytes = vec![];
            batches.append(i, &mut bytes).unwrap();
            let text = String::from_utf8(bytes).unwrap();
            let header = format!(
                "# Dataset: {name}\n[Dataset byte offset: {}]\n",
                recovered.len()
            );
            recovered.push_str(
                text.strip_prefix(&header)
                    .unwrap()
                    .strip_suffix("\n\n")
                    .unwrap(),
            );
        }
        assert_eq!(recovered, data);
        assert!(files.datasets(&repo, 240, 1).is_err());
        files.verify(&repo).unwrap();
    }

    #[test]
    fn identical_replacement_and_private_paths_refuse_delivery() {
        let (_root, repo) = repo();
        fs::create_dir(repo.root.join("evidence")).unwrap();
        let name = "evidence/data.txt".to_string();
        let path = repo.root.join(&name);
        fs::write(&path, "the first version").unwrap();
        let files = Evidence::capture(&repo, &[], std::slice::from_ref(&name), 2000).unwrap();
        fs::rename(&path, path.with_extension("saved")).unwrap();
        fs::write(&path, "the first version").unwrap();
        assert!(files.verify(&repo).is_err());
        for name in [
            "../data.txt",
            "private/data.txt",
            ".env.txt",
            "api_keys.txt",
        ] {
            assert!(relative(&repo, name, false, false).is_err());
        }
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("evidence", repo.root.join("redirect")).unwrap();
            assert!(Evidence::capture(&repo, &[], &["redirect/data.txt".into()], 2000).is_err());
        }
    }

    #[test]
    fn every_data_batch_covers_the_same_changes_and_respects_the_call_limit() {
        use crate::commit::Candidate;
        use crate::plan::{FileSpan, Plan};
        let (_root, repo) = repo();
        fs::write(repo.root.join("facts.txt"), "é".repeat(300)).unwrap();
        let evidence = Evidence::capture(&repo, &[], &["facts.txt".into()], 360).unwrap();
        let mut source = Spool::new(&repo.root).unwrap();
        let mut spans = Vec::new();
        for (name, byte) in [("first.js", "a"), ("last.js", "z")] {
            spans.push(FileSpan::new(name, source.len()));
            source.append(&byte.repeat(90)).unwrap();
        }
        let candidate = Candidate {
            gitlink_manifest: None,
            single_line_paths: Default::default(),
            images: Default::default(),
            commit: "test".into(),
            parent: None,
            paths: Default::default(),
            omitted: (0, 0),
            evidence: source,
            files: spans,
            mixed: Default::default(),
        };
        let batches = || evidence.datasets(&repo, 150, 32).unwrap();
        let count = batches().count();
        assert!(count > 1);
        let mut plan = Plan::build(&candidate, "scope\n".into(), 480, 32, batches()).unwrap();
        assert_eq!(plan.passes.len(), count * 2);
        for i in 0..count {
            let a = plan.render(2 * i).unwrap();
            let z = plan.render(2 * i + 1).unwrap();
            let dataset = |text: &str| {
                text.split_once("# Dataset: ")
                    .unwrap()
                    .1
                    .split_once("\n\n")
                    .unwrap()
                    .0
                    .to_string()
            };
            assert!(a.len() <= 480 && z.len() <= 480);
            assert!(
                a.contains("Evidence absent from this batch")
                    && z.contains("Evidence absent from this batch")
            );
            assert_eq!(dataset(&a), dataset(&z));
            assert!(a.ends_with(&"a".repeat(90)) && z.ends_with(&"z".repeat(90)));
        }
        assert!(Plan::build(&candidate, "scope\n".into(), 480, count * 2 - 1, batches()).is_err());
        // An intact dataset can consume nearly all of the budget if the
        // change is small. A fixed fractional split would reject this review.
        fs::write(repo.root.join("facts.csv"), "z".repeat(487000)).unwrap();
        let near = Evidence::capture(&repo, &[], &["facts.csv".into()], 512000).unwrap();
        let mut single =
            Plan::with_evidence(&candidate, &repo, &near, "scope\n".into(), 512000, 1).unwrap();
        assert_eq!(single.passes.len(), 1);
        assert!(single.render(0).unwrap().contains("# Dataset: facts.csv"));
    }

    #[test]
    fn review_uses_feasible_two_change_three_dataset_partition() {
        use crate::commit::Candidate;
        use crate::plan::{FileSpan, Plan};
        let (_dir, repo) = repo();
        fs::create_dir(repo.root.join(".github")).unwrap();
        fs::write(repo.root.join(".github/rules.md"), "two\x0cpages").unwrap();
        let row = format!("{}\n", "é".repeat(49));
        fs::write(repo.root.join("résultats.csv"), row.repeat(1720)).unwrap();
        let evidence = Evidence::capture(
            &repo,
            &[".github/rules.md".into()],
            &["résultats.csv".into()],
            100000,
        )
        .unwrap();
        let prefix = evidence.prompt(&[], 100000).unwrap();
        assert!(prefix.ends_with("two\x0cpages"));
        let mut spool = Spool::new(&repo.root).unwrap();
        spool.append(&"x".repeat(76000)).unwrap();
        let candidate = Candidate {
            gitlink_manifest: None,
            single_line_paths: Default::default(),
            images: Default::default(),
            commit: "test".into(),
            parent: None,
            paths: Default::default(),
            omitted: (0, 0),
            evidence: spool,
            files: vec![FileSpan::new("one.js", 0), FileSpan::new("two.js", 38000)],
            mixed: Default::default(),
        };
        let mut plan =
            Plan::with_evidence(&candidate, &repo, &evidence, prefix, 100000, 6).unwrap();
        assert_eq!(plan.passes.len(), 6);
        let mut rows = 0;
        for i in (0..6).step_by(2) {
            let prompt = plan.render(i).unwrap();
            let offset = format!("[Dataset byte offset: {}]\n", rows * row.len());
            let dataset = prompt
                .split_once(&offset)
                .unwrap()
                .1
                .split_once("\n\n\n")
                .unwrap()
                .0;
            for line in dataset.lines() {
                assert_eq!(line, row.trim_end());
                rows += 1;
            }
        }
        assert_eq!(rows, 1720);
    }
}
