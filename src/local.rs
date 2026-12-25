//! Capture local Git transitions separately so an index-only change remains reviewable.
mod index;
mod sparse;

use crate::commit::{Candidate, Repository, oid_ok, verify_object};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{self, BufWriter, Read, Seek, Write};
use std::path::{Path, PathBuf};
use tempfile::TempDir;

#[derive(Clone, PartialEq, Eq)]
pub struct Version {
    pub id: String,
    pub body: Option<String>,
}

impl Version {
    fn absent() -> Self {
        Self {
            id: "absent".into(),
            body: None,
        }
    }

    fn blob(repo: &Repository, mode: &str, oid: &str, limit: usize) -> io::Result<Self> {
        if mode == "000000" {
            return Ok(Self::absent());
        }
        let data = repo.read(&["cat-file", "blob", oid], limit)?;
        verify_object("blob", &data, oid)?;
        Ok(Self {
            id: format!("git:{oid}:{mode}"),
            body: Some(text(data)?),
        })
    }

    fn working(repo: &Repository, path: &str, limit: usize) -> io::Result<Self> {
        let Some((file, meta)) = repo.open_working_file(path)? else {
            return Ok(Self::absent());
        };
        if meta.len() > limit as u64 {
            return Err(io::Error::other("working source exceeds text admission"));
        }
        #[cfg(unix)]
        let executable = {
            use std::os::unix::fs::PermissionsExt;
            meta.permissions().mode() & 0o100 != 0
        };
        #[cfg(not(unix))]
        let executable = false;
        let mode = if executable { "100755" } else { "100644" };
        let mut data = Vec::new();
        file.take(limit as u64 + 1).read_to_end(&mut data)?;
        if data.len() > limit {
            return Err(io::Error::other("working source exceeds the native budget"));
        }
        Ok(Self {
            id: format!("sha256:{}:{mode}", hex::encode(Sha256::digest(&data))),
            body: Some(text(data)?),
        })
    }
}

fn text(data: Vec<u8>) -> io::Result<String> {
    let s = String::from_utf8(data).map_err(io::Error::other)?;
    if s.chars()
        .any(|c| c.is_control() && !matches!(c, '\t' | '\r' | '\n'))
    {
        return Err(io::Error::other("local review requires regular UTF-8 text"));
    }
    Ok(s)
}

#[derive(PartialEq, Eq)]
pub struct Record {
    pub id: String,
    pub base: Version,
    pub index: Version,
    pub working: Version,
    pub index_removed: BTreeMap<u64, String>,
    pub working_removed: BTreeMap<u64, String>,
}

impl Record {
    fn freeze(
        repo: &Repository,
        path: &str,
        base: &str,
        c: &Change,
        patch: &str,
        working: Version,
        limit: usize,
    ) -> io::Result<Self> {
        // Re-adding text after a staged binary removal still establishes
        // distinct index and working identities. The removed binary has
        // no textual lines that a reviewer can cite or reproduce.
        let before = if c.binary_deletion {
            Version {
                id: format!("git:{}:{}", c.before, c.old_mode),
                body: None,
            }
        } else {
            Version::blob(repo, &c.old_mode, &c.before, limit)?
        };
        let index = Version::blob(repo, &c.new_mode, &c.after, limit)?;
        let index_removed = removed_lines(&c.patch, &before)?;
        let working_removed = removed_lines(patch, &index)?;
        let fields = [
            path,
            base,
            &before.id,
            &index.id,
            &working.id,
            &c.patch,
            patch,
        ];
        // The released helper hashes Python's ensure_ascii JSON array,
        // including comma-space delimiters and the complete Git patch units.
        let mut hash = Sha256::new();
        hash.update(b"[");
        for (i, field) in fields.into_iter().enumerate() {
            if i > 0 {
                hash.update(b", ");
            }
            if base.starts_with("unborn:") && i == 1 {
                // The released record hashes a missing base revision as
                // JSON null; the separate worktree snapshot binds its ref.
                hash.update(b"null");
            } else {
                hash.update(ascii_json(field));
            }
        }
        hash.update(b"]");
        let id = hex::encode(hash.finalize());
        Ok(Self {
            id,
            base: before,
            index,
            working,
            index_removed,
            working_removed,
        })
    }

    pub fn source(&self, index: bool, removed: bool) -> &Version {
        match (index, removed) {
            (true, true) => &self.base,
            (true, false) | (false, true) => &self.index,
            (false, false) => &self.working,
        }
    }
}

fn removed_lines(patch: &str, source: &Version) -> io::Result<BTreeMap<u64, String>> {
    let mut removed = BTreeMap::new();
    let mut old = None;
    let lines: Vec<_> = source
        .body
        .as_deref()
        .unwrap_or("")
        .split_terminator('\n')
        .collect();
    for line in patch.split_terminator('\n') {
        if let Some(hunk) = line.strip_prefix("@@ -") {
            let n = hunk
                .split([',', ' '])
                .next()
                .unwrap()
                .parse::<u64>()
                .map_err(io::Error::other)?;
            old = Some(n);
        } else if let Some(n) = old {
            if let Some(body) = line.strip_prefix('-') {
                if n == 0 || lines.get((n - 1) as usize) != Some(&body) {
                    return Err(io::Error::other(
                        "removed local line differs from its frozen source",
                    ));
                }
                removed.insert(n, body.to_owned());
            }
            if line.starts_with(['-', ' ']) {
                old = n.checked_add(1);
            }
        }
    }
    Ok(removed)
}

struct Change {
    position: usize,
    binary_deletion: bool,
    old_mode: String,
    new_mode: String,
    before: String,
    after: String,
    patch: String,
}

impl Change {
    fn link(&self) -> bool {
        self.old_mode == "160000" || self.new_mode == "160000"
    }
    fn pin_only(&self) -> bool {
        self.link()
            && [&self.old_mode, &self.new_mode]
                .into_iter()
                .all(|m| matches!(m.as_str(), "000000" | "160000"))
    }
    fn bind_working_pin(&mut self) -> io::Result<()> {
        if self.new_mode != "160000" {
            return Ok(());
        }
        let mut pins = self
            .patch
            .lines()
            .filter_map(|line| line.strip_prefix("+Subproject commit "))
            .filter(|p| oid_ok(p));
        let pin = pins
            .next()
            .filter(|p| p.len() == self.after.len() && !p.bytes().all(|b| b == b'0'))
            .ok_or_else(|| io::Error::other("missing working gitlink pin in captured patch"))?;
        if pins.next().is_some() || !(self.after.bytes().all(|b| b == b'0') || self.after == pin) {
            return Err(io::Error::other(
                "working gitlink differs from the captured change",
            ));
        }
        self.after = pin.to_owned();
        Ok(())
    }
    fn append_pin(
        &self,
        path: &str,
        label: &str,
        mapping: Option<&crate::gitlink::Mappings>,
        spool: &mut crate::spool::Spool,
    ) -> io::Result<()> {
        if self.link() {
            let row = mapping
                .ok_or_else(|| io::Error::other("missing gitlink mapping"))?
                .row(
                    path,
                    (&self.old_mode, &self.before),
                    (&self.new_mode, &self.after),
                );
            spool.append(&crate::gitlink::header(label))?;
            spool.append("\n")?;
            spool.append(&row)?;
            spool.append("\n")?;
        }
        Ok(())
    }
    fn deletion_identity(&self, spool: &mut crate::spool::Spool) -> io::Result<()> {
        if self.binary_deletion {
            spool.append(&format!(
                "Deleted binary (mode {}, object {}). Review the removal using metadata only.\n",
                self.old_mode, self.before
            ))?;
        }
        Ok(())
    }
}

fn changes(raw: &[u8], omitted: &mut BTreeSet<String>) -> io::Result<BTreeMap<String, Change>> {
    let mut result = BTreeMap::new();
    if raw.is_empty() {
        return Ok(result);
    }
    let bad = || io::Error::other("cannot bind complete local Git patches");
    let s = std::str::from_utf8(raw).map_err(io::Error::other)?;
    let (header, patch) = s.split_once("\0\0").ok_or_else(bad)?;
    if patch
        .chars()
        .any(|c| c.is_control() && !matches!(c, '\t' | '\n' | '\r'))
    {
        return Err(io::Error::other("local patch outside UTF-8 text admission"));
    }
    let mut fields = header.split('\0').peekable();
    let mut queue = Vec::new();
    while fields.peek().is_some_and(|s| s.starts_with(':')) {
        let f: Vec<_> = fields.next().unwrap()[1..]
            .split_ascii_whitespace()
            .collect();
        let [old, new, before, after, kind] = f.as_slice() else {
            return Err(bad());
        };
        let path = fields.next().ok_or_else(bad)?;
        let regular = [old, new]
            .into_iter()
            .all(|m| matches!(*m, "100644" | "100755" | "000000"));
        let link = (*old == "160000" || *new == "160000")
            && [old, new]
                .iter()
                .all(|m| matches!(**m, "160000" | "100644" | "100755" | "000000"));
        let supported = regular && matches!(*kind, "A" | "M" | "D")
            || crate::commit::symlink_diff(old, new, kind)
            || link && matches!(*kind, "A" | "M" | "D" | "T");
        let sensitive = crate::path_policy::sensitive(path, true, regular);
        if !crate::path_policy::canonical(path)
            || !sensitive && !supported
            || !oid_ok(before)
            || !oid_ok(after)
        {
            return Err(io::Error::other(
                "local candidate outside regular text admission",
            ));
        }
        queue.push((
            path,
            sensitive,
            *kind,
            Change {
                position: queue.len(),
                binary_deletion: false,
                old_mode: old.to_string(),
                new_mode: new.to_string(),
                before: before.to_string(),
                after: after.to_string(),
                patch: String::new(),
            },
        ));
    }
    let mut offset = 0;
    for (path, sensitive, kind, mut change) in queue {
        let stats: Vec<_> = fields.next().ok_or_else(bad)?.splitn(3, '\t').collect();
        let deletion = kind == "D"
            && change.new_mode == "000000"
            && change.old_mode != "000000"
            && change.before.len() == change.after.len()
            && change.before.bytes().any(|b| b != b'0')
            && change.after.bytes().all(|b| b == b'0');
        if stats.len() != 3
            || stats[2] != path
            || !(stats[..2].iter().all(|n| n.parse::<u64>().is_ok())
                || deletion && stats[..2] == ["-", "-"])
        {
            return Err(bad());
        }
        let start = offset;
        // Raw -z and numstat bind the name and order. A type change emits a
        // deletion and addition. Git prefixes hunk content, keeping headers distinct.
        for _ in 0..if kind == "T" { 2 } else { 1 } {
            let rest = &patch[offset..];
            if !rest.starts_with("diff --git ") {
                return Err(bad());
            }
            offset += rest.find("\ndiff --git ").map_or(rest.len(), |i| i + 1);
        }
        if sensitive {
            omitted.insert(path.to_owned());
        } else {
            change.patch = patch[start..offset].to_owned();
            change.binary_deletion = deletion && stats[..2] == ["-", "-"];
            if change.binary_deletion
                && change
                    .patch
                    .lines()
                    .any(|row| row.starts_with("@@ ") || row == "GIT binary patch")
            {
                return Err(io::Error::other(
                    "binary deletion must contain only Git metadata",
                ));
            }
            if result.insert(path.to_owned(), change).is_some() {
                return Err(bad());
            }
        }
    }
    if offset != patch.len() || fields.next().is_some() {
        return Err(bad());
    }
    Ok(result)
}

fn path_from_git(repo: &Repository, name: &str) -> io::Result<PathBuf> {
    // --path-format=absolute resolves a linked leaf before our no-follow open.
    // Git's default spelling preserves the leaf and is relative to its cwd.
    let s = String::from_utf8(repo.read(&["rev-parse", "--git-path", name], 32768)?)
        .map_err(io::Error::other)?;
    let path = Path::new(s.trim_end_matches(['\r', '\n']));
    if path.file_name().is_none() {
        return Err(io::Error::other("invalid Git metadata path"));
    }
    Ok(repo.root.join(path))
}

fn quote_config(value: &str) -> String {
    format!(
        "\"{}\"",
        value
            .replace('\\', "\\\\")
            .replace('"', "\\\"")
            .replace('\n', "\\n")
            .replace('\t', "\\t")
    )
}

fn project_diff_config(repo: &Repository, private_git: &Path) -> io::Result<()> {
    let items = repo.read(
        &["config", "--includes", "--null", "--get-regexp", "^diff\\."],
        1_000_000,
    )?;
    let items = std::str::from_utf8(&items).map_err(io::Error::other)?;
    let mut config = BufWriter::new(
        fs::OpenOptions::new()
            .append(true)
            .open(private_git.join("config"))?,
    );
    for item in items.split_terminator('\0') {
        let (key, value) = item
            .split_once('\n')
            .map_or((item, None), |(k, v)| (k, Some(v)));
        let field = key
            .strip_prefix("diff.")
            .ok_or_else(|| io::Error::other("invalid diff key"))?;
        let (driver, field) = field
            .rsplit_once('.')
            .map_or((None, field), |(d, f)| (Some(d), f));
        match (driver, field) {
            // Both the release and native Git invocation disable these commands.
            // Never copy their executable names into the private configuration.
            (None, "external") | (Some(_), "command" | "textconv") if value.is_some() => continue,
            // Only git difftool reads these selectors. The capture runs git diff.
            (None, "tool" | "guitool") => continue,
            // Select and copy the effective order file once, after scalar projection.
            (None, "orderfile") if value.is_some() => continue,
            (
                None,
                "renames"
                | "suppressblankempty"
                | "suppress-blank-empty"
                | "indentheuristic"
                | "noprefix"
                | "mnemonicprefix"
                | "relative"
                | "context"
                | "interhunkcontext"
                | "algorithm"
                | "color"
                | "colormoved"
                | "colormovedws"
                | "wserrorhighlight"
                | "wordregex"
                | "dirstat"
                | "statnamewidth"
                | "statgraphwidth"
                | "renamelimit"
                | "submodule"
                | "ignoresubmodules",
            )
            | (Some(_), "binary" | "cachetextconv" | "funcname" | "xfuncname" | "wordregex") => {}
            _ => {
                return Err(io::Error::other(
                    "configured Git diff setting outside native local admission",
                ));
            }
        }
        // Keep source order and bare booleans. Only literal data enters these
        // sections. Git itself validates the values when reading the private diff.
        if let Some(driver) = driver {
            if driver.chars().any(char::is_control) {
                return Err(io::Error::other("invalid Git diff driver name"));
            }
            writeln!(config, "[diff {}]", quote_config(driver))?;
        } else {
            writeln!(config, "[diff]")?;
        }
        match value {
            Some(v) => writeln!(config, "\t{field} = {}", quote_config(v))?,
            None => writeln!(config, "\t{field}")?,
        }
    }
    config.flush()
}

fn project_filter_requirements(repo: &Repository, private_git: &str) -> io::Result<()> {
    let raw = repo.read(
        &[
            "config",
            "--includes",
            "--null",
            "--get-regexp",
            "^filter\\.",
        ],
        1_000_000,
    )?;
    let end = raw
        .strip_suffix(&[0])
        .ok_or_else(|| io::Error::other("incomplete Git filter configuration"))?;
    let mut effective = BTreeMap::new();
    for record in end.split(|&byte| byte == 0) {
        let boundary = record
            .iter()
            .position(|&b| b == b'\n')
            .unwrap_or(record.len());
        let key = std::str::from_utf8(&record[..boundary]).map_err(io::Error::other)?;
        let Some((driver, field)) = key.strip_prefix("filter.").and_then(|s| s.rsplit_once('.'))
        else {
            continue;
        };
        if matches!(field, "clean" | "process" | "smudge") && boundary == record.len() {
            return Err(io::Error::other("Git filter command must have a value"));
        }
        if matches!(field, "clean" | "process" | "required") {
            // Git gives the final value precedence, including a final empty override.
            effective.insert((driver, field), record.len().saturating_sub(boundary) > 1);
        }
    }
    let mut required = BTreeSet::new();
    for ((driver, field), populated) in effective {
        let active = if field == "required" {
            let name = format!("filter.{driver}.required");
            repo.read(&["config", "--includes", "--type=bool", "--get", &name], 16)? == b"true\n"
        } else {
            populated
        };
        if active {
            required.insert(driver);
        }
    }
    // An unused configured driver has no effect. If Git needs its conversion
    // it must stop, even for an originally optional filter. Executable commands
    // never enter the private Git directory or the diff process.
    for driver in required {
        let key = format!("filter.{driver}.required");
        repo.read(&[private_git, "config", "--local", &key, "true"], 1024)?;
    }
    Ok(())
}

// A split overlay names a base in its own worktree's Git directory. Git merges
// both files in the private index, so staged changes remain independent of HEAD.
fn copy_indexes(repo: &Repository, destination: &Path, sha256: bool) -> io::Result<bool> {
    let index = path_from_git(repo, "index")?;
    match index.symlink_metadata() {
        Ok(_) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e),
    }
    let mut remaining = 32_000_000;
    copy_git_metadata(&index, &destination.join("index"), &mut remaining)?;
    let overlay = fs::read(destination.join("index"))?;
    let Some(oid) = index::shared_base(&overlay, if sha256 { 32 } else { 20 })? else {
        return Ok(false);
    };
    drop(overlay);
    let filename = format!("sharedindex.{oid}");
    let base = index.with_file_name(&filename);
    let copy = destination.join(&filename);
    copy_git_metadata(&base, &copy, &mut remaining)?;
    let mut file = fs::File::open(copy)?;
    if sha256 {
        verify_index_base::<Sha256>(&mut file, &oid)
    } else {
        verify_index_base::<sha1::Sha1>(&mut file, &oid)
    }?;
    Ok(true)
}

#[cfg(unix)]
fn open_git_metadata(source: &Path) -> io::Result<fs::File> {
    use rustix::fs::{Mode, OFlags, open, openat};
    let read = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK;
    let dir = open(
        source.parent().unwrap(),
        read | OFlags::DIRECTORY,
        Mode::empty(),
    )?;
    Ok(fs::File::from(openat(
        &dir,
        source.file_name().unwrap(),
        read,
        Mode::empty(),
    )?))
}

#[cfg(windows)]
fn open_git_metadata(source: &Path) -> io::Result<fs::File> {
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
    // Keep the real directory open without delete sharing until the child is bound.
    // BACKUP_SEMANTICS permits opening a directory. OPEN_REPARSE_POINT opens the link itself.
    let open = |path: &Path, flags: u32| {
        let file = fs::OpenOptions::new()
            .read(true)
            .share_mode(3)
            .custom_flags(0x0020_0000 | flags)
            .open(path)?;
        if file.metadata()?.file_attributes() & 0x400 != 0 {
            return Err(io::Error::other("reparse point in Git metadata"));
        }
        Ok(file)
    };
    let _dir = open(source.parent().unwrap(), 0x0200_0000)?;
    open(source, 0)
}

fn copy_git_metadata(source: &Path, destination: &Path, remaining: &mut u64) -> io::Result<()> {
    let input = open_git_metadata(source)?;
    let metadata = input.metadata()?;
    if !metadata.is_file() || metadata.len() > *remaining {
        return Err(io::Error::other("unsafe or oversized Git metadata"));
    }
    let mut output = fs::File::create_new(destination)?;
    let bytes = io::copy(&mut input.take(metadata.len() + 1), &mut output)?;
    if bytes != metadata.len() {
        return Err(io::Error::other("Git metadata changed during capture"));
    }
    *remaining -= bytes;
    // Git uses the overlay mtime when deciding whether to reread same-size files.
    output.set_modified(metadata.modified()?)
}

fn verify_index_base<D: Digest>(file: &mut fs::File, oid: &str) -> io::Result<()> {
    let expected = hex::decode(oid).map_err(io::Error::other)?;
    let len = file
        .metadata()?
        .len()
        .checked_sub(expected.len() as u64)
        .ok_or_else(|| io::Error::other("truncated shared Git index"))?;
    let mut digest = D::new();
    let mut trailer = vec![0; expected.len()];
    let mut body = Read::by_ref(file).take(len);
    let mut buf = [0; 64 * 1024];
    loop {
        let count = body.read(&mut buf)?;
        if count == 0 {
            break;
        }
        digest.update(&buf[..count]);
    }
    file.read_exact(&mut trailer)?;
    if digest.finalize().as_slice() != expected || trailer != expected {
        return Err(io::Error::other(
            "shared Git index differs from its object ID",
        ));
    }
    Ok(())
}

fn prepare_index(repo: &Repository, base: &str, for_diff: bool) -> io::Result<(TempDir, String)> {
    let temp = crate::spool::temp_root(&repo.root)?;
    let mut builder = tempfile::Builder::new();
    builder.prefix("autoreview-index-");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(fs::Permissions::from_mode(0o700));
    }
    let git = builder.tempdir_in(temp)?;
    let dir = git
        .path()
        .to_str()
        .ok_or_else(|| io::Error::other("non-UTF-8 temporary path"))?;
    let sha256 = if base.starts_with("unborn:") {
        match repo
            .read(&["rev-parse", "--show-object-format"], 32)?
            .trim_ascii()
        {
            b"sha256" => true,
            b"sha1" => false,
            _ => return Err(io::Error::other("unsupported Git object format")),
        }
    } else {
        base.len() == 64
    };
    let format = if sha256 {
        "--object-format=sha256"
    } else {
        "--object-format=sha1"
    };
    let split = copy_indexes(repo, git.path(), sha256)?;
    let owned = format!("--git-dir={dir}");
    if for_diff || split {
        repo.read(&["init", "-q", "--bare", "--template=", format, dir], 1024)?;
        let objects = path_from_git(repo, "objects")?;
        let objects = objects
            .to_str()
            .filter(|p| !p.contains(['\r', '\n']))
            .ok_or_else(|| io::Error::other("invalid Git object store path"))?;
        // Alternates are read-only for this queue. Only the private index may be refreshed.
        fs::write(
            git.path().join("objects/info/alternates"),
            format!("{}\n", objects.replace(std::path::MAIN_SEPARATOR, "/")),
        )?;
        // Check the same private index the diff will consume. Masked entries can
        // hide working edits. Inspect indexed gitlinks through the separate nested
        // state check, using the same copied index as the parent diff.
    }
    if split {
        // A GIT_INDEX_FILE still prefers a shared base from the source Git
        // directory. Flatten the private pair before handing it to ls-files,
        // which must use the original repository’s exclude rules.
        let index = git.path().join("index");
        let modified = index.metadata()?.modified()?;
        repo.read(
            &[&owned, "--work-tree=.", "update-index", "--no-split-index"],
            1024,
        )?;
        fs::OpenOptions::new()
            .write(true)
            .open(index)?
            .set_modified(modified)?;
    }
    Ok((git, owned))
}

// Git may run repository-configured clean filters even for ordinary working-tree
// diffs. Read the index through a private Git directory with no executable drivers.
fn local_git(
    repo: &Repository,
    base: &str,
    for_capture: bool,
) -> io::Result<(TempDir, Vec<String>)> {
    let keys = repo.read(
        &["config", "--includes", "--name-only", "--null", "--list"],
        1_000_000,
    )?;
    let keys = std::str::from_utf8(&keys).map_err(io::Error::other)?;
    let (git, owned) = prepare_index(repo, base, true)?;
    if for_capture && keys.split('\0').any(|k| k.starts_with("diff.")) {
        project_diff_config(repo, git.path())?;
    }
    if keys.split('\0').any(|k| k.starts_with("filter.")) {
        project_filter_requirements(repo, &owned)?;
    }
    // No consumer opens this private Git directory until the full projection is
    // flushed. Keep Git's typed reads, and write the selected values together.
    let mut config = BufWriter::new(
        fs::OpenOptions::new()
            .append(true)
            .open(git.path().join("config"))?,
    );
    let mut setting = |key: &str, value: &str| {
        let (section, field) = key.split_once('.').expect("built-in Git config key");
        writeln!(config, "[{section}]\n\t{field} = {}", quote_config(value))
    };
    setting("core.autocrlf", &repo.autocrlf()?)?;
    let mut sparse = false;
    for key in [
        "core.filemode",
        "core.eol",
        "core.ignorecase",
        "core.precomposeunicode",
        "core.symlinks",
        "core.sparsecheckout",
        "core.sparsecheckoutcone",
        "index.sparse",
    ] {
        if keys.split('\0').any(|k| k == key) {
            let kind = if key == "core.eol" {
                "--type=bool-or-str"
            } else {
                "--type=bool"
            };
            let value =
                String::from_utf8(repo.read(&["config", "--includes", kind, "--get", key], 128)?)
                    .map_err(io::Error::other)?;
            if key == "core.sparsecheckout" {
                sparse = value.trim_end() == "true";
            }
            setting(key, value.trim_end())?;
        }
    }
    let attrs = path_from_git(repo, "info/attributes")?;
    // Git gives this file priority over every working-tree .gitattributes.
    // Copy only the attribute rules. The private config still owns all drivers.
    let private_info = git.path().join("info");
    fs::create_dir_all(&private_info)?;
    let mut metadata_budget = 16_000_000;
    let ordered = for_capture && keys.split('\0').any(|k| k == "diff.orderfile");
    for (key, filename, selected) in [
        (
            "core.attributesfile",
            "configured-attributes",
            keys.split('\0').any(|k| k == "core.attributesfile"),
        ),
        ("diff.orderfile", "configured-order", ordered),
    ] {
        if !selected {
            continue;
        }
        let configured_path = repo.read(
            &[
                "config",
                "--includes",
                "--null",
                "--type=path",
                "--get",
                key,
            ],
            32768,
        )?;
        let raw = configured_path
            .strip_suffix(&[0])
            .ok_or_else(|| io::Error::other("invalid configured Git rules path"))?;
        let dest = private_info.join(filename);
        let copied = crate::evidence::copy_git_rules(
            repo,
            std::str::from_utf8(raw).map_err(io::Error::other)?,
            &mut fs::File::create_new(&dest)?,
            &mut metadata_budget,
        )?;
        // An unreadable attributes file suppresses the user's default rules.
        // Git opens the order file only for a nonempty tracked diff queue.
        if !copied && key == "diff.orderfile" {
            fs::remove_file(&dest)?;
        }
        let path = dest
            .to_str()
            .ok_or_else(|| io::Error::other("invalid private Git rules path"))?;
        setting(key, path)?;
    }
    config.flush()?;
    if sparse {
        // The sparse file is per worktree. Git must classify skipped paths
        // with the same rules that the private index's diff will use.
        copy_git_metadata(
            &path_from_git(repo, "info/sparse-checkout")?,
            &private_info.join("sparse-checkout"),
            &mut metadata_budget,
        )?;
    }
    if let Err(e) = copy_git_metadata(
        &attrs,
        &private_info.join("attributes"),
        &mut metadata_budget,
    ) {
        if e.kind() != io::ErrorKind::NotFound {
            return Err(e);
        }
    }
    let tracked = repo.read(
        &[&owned, "--work-tree=.", "ls-files", "-v", "--stage", "-z"],
        16_000_000,
    )?;
    let mut skipped = if sparse {
        Some(BufWriter::new(tempfile::tempfile_in(git.path())?))
    } else {
        None
    };
    for entry in tracked.split(|&b| b == 0).filter(|entry| !entry.is_empty()) {
        let mut fields = entry.splitn(2, |&byte| byte == b'\t');
        let metadata = fields.next().unwrap();
        if metadata.ends_with(b" 0")
            && [b"H 100644 ", b"H 100755 ", b"H 120000 ", b"H 160000 "]
                .iter()
                .any(|prefix| metadata.starts_with(*prefix))
        {
            continue;
        }
        if let (Some(input), Some(path)) = (skipped.as_mut(), fields.next()) {
            if metadata.starts_with(b"S ") && metadata.ends_with(b" 0") {
                input.write_all(path)?;
                input.write_all(&[0])?;
                continue;
            }
        }
        return Err(io::Error::other(
            "masked, unmerged or nonregular entry outside native local admission",
        ));
    }
    if let Some(writer) = skipped {
        let mut input = writer.into_inner()?;
        if input.stream_position()? != 0 {
            input.rewind()?;
            if sparse::includes_skipped(repo, git.path(), &owned, input)? {
                return Err(io::Error::other(
                    "masked index entry inside the sparse checkout",
                ));
            }
        }
    }
    let links = crate::gitlink::index_paths(&tracked)?
        .into_iter()
        .map(|p| {
            std::str::from_utf8(p)
                .map(str::to_owned)
                .map_err(io::Error::other)
        })
        .collect::<io::Result<_>>()?;
    Ok((git, links))
}

pub(crate) fn snapshot_index(repo: &Repository, head: &str) -> io::Result<TempDir> {
    Ok(prepare_index(repo, head, false)?.0)
}

fn dirty_link(repo: &Repository, rel: &str) -> io::Result<bool> {
    if !crate::path_policy::canonical(rel) {
        return Err(io::Error::other("invalid tracked gitlink path"));
    }
    let path = repo.root.join(rel);
    match path.symlink_metadata() {
        Ok(meta) if meta.is_dir() => repo
            .nested_link(rel)?
            .map_or(Ok(false), |nested| dirty(&nested)),
        Ok(_) => Ok(false),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

pub fn dirty(repo: &Repository) -> io::Result<bool> {
    let head = repo.head_state()?;
    let (tmp, links) = local_git(repo, &head, false)?;
    if !repo
        .files(false, 16_000_000, Some(&tmp.path().join("index")))?
        .paths
        .is_empty()
    {
        return Ok(true);
    }
    let dir = format!("--git-dir={}", tmp.path().display());
    // Examine names without rendering patches or invoking checkout-configured
    // clean filters. Branch selection does not need local diff formatting.
    let changed = |staged| {
        let mut args = vec![
            dir.as_str(),
            "--work-tree=.",
            "diff",
            "--no-ext-diff",
            "--no-textconv",
            "--no-renames",
            "--ignore-submodules=dirty",
            "--name-only",
            "-z",
        ];
        if staged {
            args.push("--cached");
            if !head.starts_with("unborn:") {
                args.push(&head);
            }
        }
        repo.read(&args, 16_000_000).map(|bytes| !bytes.is_empty())
    };
    if changed(true)? || changed(false)? {
        return Ok(true);
    }
    for rel in links {
        if dirty_link(repo, &rel)? {
            return Ok(true);
        }
    }
    Ok(false)
}

fn ascii_json(s: &str) -> String {
    use std::fmt::Write;
    let quoted = serde_json::to_string(s).expect("string serialization");
    let mut out = String::new();
    for c in quoted.chars() {
        if c < '\u{7f}' {
            out.push(c);
        } else {
            for unit in c.encode_utf16(&mut [0; 2]) {
                write!(out, "\\u{unit:04x}").unwrap();
            }
        }
    }
    out
}

#[derive(Clone, Copy, PartialEq)]
enum Layer {
    Both,
    Index,
    Working,
}

fn render_order<'a>(
    paths: &'a BTreeSet<String>,
    staged: &'a BTreeMap<String, Change>,
    unstaged: &'a BTreeMap<String, Change>,
    untracked: &BTreeSet<&str>,
) -> Vec<(&'a String, Layer)> {
    // The release emits Git's staged queue, then its working queue, then
    // untracked paths. Merge adjacent transitions only, preserving this order.
    let mut ranked = Vec::new();
    for (path, change) in staged {
        ranked.push((0, change.position, path));
    }
    for (path, change) in unstaged {
        if !untracked.contains(path.as_str()) {
            ranked.push((1, change.position, path));
        }
    }
    ranked.extend(
        paths
            .iter()
            .filter(|path| untracked.contains(path.as_str()))
            .map(|path| (2, 0, path)),
    );
    ranked.sort_unstable();
    let mut units = Vec::with_capacity(ranked.len());
    for (queue, _, path) in ranked {
        if let Some((_, layer)) = units.last_mut().filter(|(prior, _)| *prior == path) {
            *layer = Layer::Both;
        } else {
            units.push((
                path,
                if queue == 0 {
                    Layer::Index
                } else {
                    Layer::Working
                },
            ));
        }
    }
    units
}

pub fn capture(
    repo: &Repository,
    base: String,
    explicit: bool,
    limit: usize,
) -> io::Result<Candidate> {
    let (tmp, links) = local_git(repo, &base, true)?;
    let dir = format!("--git-dir={}", tmp.path().display());
    let mut omitted_tracked = BTreeSet::new();
    // Inspect nested contents through their own private indexes. Parent Git
    // captures only pointer transitions, so its diff never runs nested filters.
    for rel in links {
        if dirty_link(repo, &rel)? {
            if crate::path_policy::sensitive(&rel, true, false) {
                omitted_tracked.insert(rel);
            } else {
                return Err(io::Error::other(
                    "uncommitted submodule contents are not bundled; commit them or use branch mode",
                ));
            }
        }
    }
    let mut diff = |extra: &[&str]| {
        let mut args = vec![
            &dir[..],
            "--work-tree=.",
            "-c",
            "diff.suppressBlankEmpty=false",
            "diff",
            "--no-ext-diff",
            "--no-textconv",
            "--no-renames",
            "--no-color",
            "--no-abbrev",
            "--submodule=short",
            "--ignore-submodules=dirty",
            "--raw",
            "--numstat",
            "--patch",
            "-z",
        ];
        args.extend_from_slice(extra);
        changes(&repo.read(&args, limit)?, &mut omitted_tracked)
    };
    let unborn = base.starts_with("unborn:");
    let staged = if unborn {
        diff(&["--cached"])?
    } else {
        diff(&["--cached", &base])?
    };
    let mut unstaged = diff(&[])?;
    for c in unstaged.values_mut() {
        c.bind_working_pin()?;
    }
    use crate::gitlink::{Mappings, Source};
    let staged_pins = staged
        .values()
        .any(Change::link)
        .then(|| {
            Mappings::read(
                repo,
                if unborn {
                    Source::Absent
                } else {
                    Source::Commit(&base)
                },
                Source::Index(&dir),
            )
        })
        .transpose()?;
    let working_pins = unstaged
        .values()
        .any(Change::link)
        .then(|| Mappings::read(repo, Source::Index(&dir), Source::Working))
        .transpose()?;

    let extra = repo
        .files(false, limit, Some(&tmp.path().join("index")))?
        .paths;
    let mut untracked: BTreeSet<_> = std::str::from_utf8(&extra)
        .map_err(io::Error::other)?
        .split_terminator('\0')
        .collect();
    let untracked_count = untracked.len();
    untracked.retain(|path| {
        !crate::path_policy::sensitive(path, false, true) && !repo.root.join(path).is_symlink()
    });
    let omitted = (omitted_tracked.len(), untracked_count - untracked.len());
    let paths: BTreeSet<_> = staged
        .keys()
        .chain(unstaged.keys())
        .map(String::as_str)
        .chain(untracked.iter().copied())
        .map(str::to_owned)
        .collect();
    if paths.is_empty() && omitted == (0, 0) && !explicit {
        return Err(io::Error::other("no local changes to review"));
    }
    let mut evidence = crate::spool::Spool::new(&repo.root)?;
    if paths.is_empty() && omitted == (0, 0) {
        evidence.append(&format!("# Selected Local Scope\nbase: {base}\nZero selected changes: base, index and working tree agree; no untracked inputs.\n"))?;
    }
    let mut files = Vec::new();
    let mut mixed = BTreeMap::new();
    let mut single_line_paths = BTreeSet::new();
    for (path, layer) in render_order(&paths, &staged, &unstaged, &untracked) {
        let mut span = crate::plan::FileSpan::new(path, evidence.len());
        let a = staged.get(path);
        let b = unstaged.get(path);
        let new = untracked.contains(path.as_str());
        if a.is_some_and(Change::pin_only) || b.is_some_and(Change::pin_only) {
            single_line_paths.insert(path.clone());
        }
        if a.is_some_and(Change::link) && (new || b.is_some())
            || b.is_some_and(Change::link) && a.is_some()
        {
            return Err(io::Error::other(
                "mixed gitlink transitions have no line-attributable source versions",
            ));
        }
        if let Some(staged) = a.filter(|_| new || b.is_some()) {
            // Mixed findings cite regular base and index versions. A link
            // blob is a target name, even on hosts that check it out as a file.
            if [staged.old_mode.as_str(), staged.new_mode.as_str()].contains(&"120000") {
                return Err(io::Error::other("mixed source requires regular Git blobs"));
            }
        }
        if !crate::path_policy::canonical(path) {
            return Err(io::Error::other("local path outside native admission"));
        }
        let cached = mixed.get(path).map(|record: &Record| &record.working);
        let fresh = if cached.is_none()
            && (new || (a.is_some() && b.is_some()) || a.is_some_and(|c| c.new_mode == "000000"))
        {
            Some(Version::working(
                repo,
                path,
                limit.saturating_sub(evidence.len()),
            )?)
        } else {
            None
        };
        let working = cached.or(fresh.as_ref());
        if a.is_some_and(|c| c.new_mode == "000000")
            && working.as_ref().is_some_and(|v| v.body.is_some())
            && !new
        {
            return Err(io::Error::other(
                "staged deletion was re-added outside untracked membership",
            ));
        }
        if let Some(c) = a.filter(|_| layer != Layer::Working) {
            span.section(evidence.len(), "staged diff", true);
            evidence.append("\n# Staged Diff\n")?;
            c.deletion_identity(&mut evidence)?;
            c.append_pin(path, "base -> index", staged_pins.as_ref(), &mut evidence)?;
            evidence.append(&c.patch)?;
        }
        let untracked_section;
        let working_patch = if new {
            let content = working
                .as_ref()
                .and_then(|v| v.body.as_deref())
                .ok_or_else(|| io::Error::other("untracked file disappeared"))?;
            use std::fmt::Write;
            let mut section = format!("# Untracked File\npath: {}", ascii_json(path));
            let lines = content
                .split_inclusive('\n')
                .chain(content.is_empty().then_some(""));
            for (i, line) in lines.enumerate() {
                write!(section, "\nsource-line {}: {}", i + 1, ascii_json(line)).unwrap();
                if section.len() > limit.saturating_sub(evidence.len()) {
                    return Err(io::Error::other(
                        "untracked candidate exceeds the native capture limit",
                    ));
                }
            }
            untracked_section = section;
            Some(untracked_section.as_str())
        } else {
            b.map(|c| c.patch.as_str())
        };
        if let Some(patch) = working_patch.filter(|_| layer != Layer::Index) {
            span.section(
                evidence.len(),
                if new {
                    "numbered untracked source"
                } else {
                    "unstaged diff"
                },
                !new,
            );
            evidence.append("\n# Unstaged Diff\n")?;
            if let Some(change) = b {
                change.deletion_identity(&mut evidence)?;
                change.append_pin(
                    path,
                    "index -> working_tree",
                    working_pins.as_ref(),
                    &mut evidence,
                )?;
            }
            evidence.append(patch)?;
        }
        if let (Some(c), Some(patch)) = (a, working_patch) {
            let record = match mixed.entry(path.clone()) {
                std::collections::btree_map::Entry::Occupied(entry) => entry.into_mut(),
                std::collections::btree_map::Entry::Vacant(entry) => {
                    if b.is_some_and(|v| v.before != c.after || v.old_mode != c.new_mode) {
                        return Err(io::Error::other("staged and unstaged queues disagree"));
                    }
                    entry.insert(Record::freeze(
                        repo,
                        path,
                        &base,
                        c,
                        patch,
                        fresh.ok_or_else(|| io::Error::other("missing mixed working snapshot"))?,
                        limit.saturating_sub(evidence.len()),
                    )?)
                }
            };
            span.repeated_suffix = Some(evidence.len());
            evidence.append(&format!(
                "\nMixed source {} record_id={}\n",
                ascii_json(path),
                record.id
            ))?;
            for (label, v) in [("index", &record.index), ("working_tree", &record.working)] {
                evidence.append(&format!(
                    "{label} source_id={}\n{}\n",
                    v.id,
                    v.body.as_deref().unwrap_or("(absent)")
                ))?;
            }
            evidence.append(&format!(
                "base source_id={}\nremoved base lines: {}\nremoved index lines: {}\n",
                record.base.id,
                serde_json::to_string(&record.index_removed)?,
                serde_json::to_string(&record.working_removed)?
            ))?;
        }
        if evidence.len() > limit {
            return Err(io::Error::other(
                "local candidate exceeds the native capture limit",
            ));
        }
        files.push(span);
    }
    Ok(Candidate {
        gitlink_manifest: None,
        single_line_paths,
        images: Default::default(),
        commit: base,
        parent: None,
        paths,
        omitted,
        evidence,
        files,
        mixed,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    fn git(repo: &Path, args: &[&str]) {
        assert!(
            Command::new("git")
                .current_dir(repo)
                .args([
                    "-c",
                    "user.name=Test",
                    "-c",
                    "user.email=test@example.invalid",
                    "-c",
                    "commit.gpgSign=false"
                ])
                .args(args)
                .output()
                .unwrap()
                .status
                .success()
        );
    }

    #[test]
    fn private_attributes_bind_repository_rules_and_keep_git_precedence() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        git(root, &["init", "-q", "--template="]);
        git(root, &["config", "core.attributesFile", "./rules/attrs"]);
        fs::create_dir(root.join("rules")).unwrap();
        fs::write(root.join("rules/attrs"), "*.txt -diff\n").unwrap();
        fs::write(root.join(".gitattributes"), "visible.txt diff\n").unwrap();
        let repo = Repository::open(root).unwrap();
        let head = repo.head_state().unwrap();
        let (private, _) = local_git(&repo, &head, true).unwrap();
        fs::write(root.join("rules/attrs"), "*.txt diff\n").unwrap();
        let flag = format!("--git-dir={}", private.path().display());
        assert_eq!(
            repo.read(
                &[
                    &flag,
                    "--work-tree=.",
                    "check-attr",
                    "diff",
                    "--",
                    "visible.txt",
                    "other.txt"
                ],
                1024
            )
            .unwrap(),
            b"visible.txt: diff: set\nother.txt: diff: unset\n"
        );
        let outside = tempfile::NamedTempFile::new().unwrap();
        git(
            root,
            &[
                "config",
                "core.attributesFile",
                outside.path().to_str().unwrap(),
            ],
        );
        assert!(local_git(&repo, &head, true).is_err());
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(root.join("rules"), root.join("linked")).unwrap();
            git(root, &["config", "core.attributesFile", "linked/attrs"]);
            assert!(local_git(&repo, &head, true).is_err());
        }
    }

    #[test]
    fn private_diff_settings_round_trip_through_git() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        git(root, &["init", "-q", "--template="]);
        let key = r#"diff.Guide."v2"\notes.xfuncname"#;
        let values = ["!^old\n^[a-z]+", "  ^(guide|note)\t# \\"];
        for value in values {
            git(root, &["config", "--add", key, value]);
        }
        git(
            root,
            &["config", "diff.Guide.textconv", "unused-fixture-command"],
        );
        git(root, &["config", "diff.tool", "unused-fixture-tool"]);
        let repo = Repository::open(root).unwrap();
        let (private, flag) = prepare_index(&repo, &repo.head_state().unwrap(), true).unwrap();
        project_diff_config(&repo, private.path()).unwrap();
        assert_eq!(
            repo.read(&[&flag, "config", "--null", "--get-all", key], 2048)
                .unwrap(),
            repo.read(&["config", "--null", "--get-all", key], 2048)
                .unwrap()
        );
        let config = fs::read_to_string(private.path().join("config")).unwrap();
        assert!(!config.contains("unused-fixture-command"));
        assert!(!config.contains("unused-fixture-tool"));
    }

    #[test]
    fn captures_staged_unstaged_untracked_and_empty_explicit_scope() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        git(root, &["init", "-q", "--template="]);
        for path in ["staged.js", "unstaged.js", "mixed.js", "readded.js"] {
            fs::write(root.join(path), "// base\n").unwrap();
        }
        git(root, &["add", "."]);
        git(root, &["commit", "-qm", "base"]);
        let repo = Repository::open(root).unwrap();
        let head = repo.pin("HEAD").unwrap();
        assert!(capture(&repo, head.clone(), false, 512000).is_err());
        assert!(
            capture(&repo, head.clone(), true, 512000)
                .unwrap()
                .paths
                .is_empty()
        );
        for path in ["staged.js", "mixed.js"] {
            fs::write(root.join(path), "// index α\n").unwrap();
        }
        git(root, &["add", "staged.js", "mixed.js"]);
        git(root, &["rm", "--cached", "--", "readded.js"]);
        for path in ["unstaged.js", "mixed.js", "new.js", "readded.js"] {
            fs::write(root.join(path), "// working β\n").unwrap();
        }
        let result = capture(&repo, head.clone(), false, 512000).unwrap();
        assert_eq!(result.paths.len(), 5);
        assert_eq!(
            result
                .files
                .iter()
                .map(|file| file.path.as_str())
                .collect::<Vec<_>>(),
            [
                "mixed.js",
                "readded.js",
                "staged.js",
                "mixed.js",
                "unstaged.js",
                "new.js",
                "readded.js"
            ]
        );
        assert_eq!(result.mixed.len(), 2);
        let m = &result.mixed["mixed.js"];
        assert_eq!(m.index_removed.get(&1).unwrap(), "// base");
        assert_eq!(m.working_removed.get(&1).unwrap(), "// index α");
        let readded = &result.mixed["readded.js"];
        assert!(readded.index.body.is_none());
        assert_eq!(readded.working.body.as_deref(), Some("// working β\n"));

        git(root, &["config", "diff.custom.textconv", "fixture"]);
        assert_eq!(
            capture(&repo, head.clone(), false, 512000).unwrap().paths,
            result.paths
        );
        git(root, &["config", "diff.orderFile", "order"]);
        assert!(capture(&repo, head.clone(), false, 512000).is_err());
        fs::write(root.join("order"), "staged.js\nmixed.js\nreadded.js\n").unwrap();
        let ordered = capture(&repo, head, false, 512000).unwrap();
        assert_eq!(
            ordered
                .files
                .iter()
                .map(|file| file.path.as_str())
                .collect::<Vec<_>>(),
            [
                "staged.js",
                "mixed.js",
                "readded.js",
                "mixed.js",
                "unstaged.js",
                "new.js",
                "order",
                "readded.js"
            ]
        );
    }
}
