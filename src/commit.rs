use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::ffi::OsString;
use std::io::{self, Read, Seek};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::spool::{Spool, TextKind};
use sha1::{Digest, Sha1};
use sha2::Sha256;
#[path = "compressed.rs"]
mod compressed;
pub(crate) use compressed::binary_paths;
#[path = "tabular.rs"]
mod tabular;
#[path = "text_blob.rs"]
mod text_blob;

pub struct BranchCapture<'a> {
    pub signal: &'a std::sync::atomic::AtomicUsize,
    pub escape_non_utf8: bool,
    pub review_deleted_images: bool,
}

#[derive(Clone)]
pub struct Repository {
    pub root: PathBuf,
    git: PathBuf,
    include_home: Option<PathBuf>,
    pub path: OsString,
}

fn bounded_metadata(input: std::process::ChildStdout, limit: usize) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    input.take(limit as u64 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > limit {
        return Err(io::Error::other(
            "Git output exceeds the native metadata limit",
        ));
    }
    Ok(bytes)
}

fn read_command<T>(
    mut cmd: Command,
    args: &[&str],
    consume: impl FnOnce(std::process::ChildStdout) -> io::Result<T>,
) -> io::Result<T> {
    let mut child = cmd.args(args).stdout(Stdio::piped()).spawn()?;
    let result = consume(child.stdout.take().unwrap());
    if result.is_err() {
        let _ = child.kill();
    }
    let status = child.wait()?;
    let value = result?;
    if !status.success() {
        return Err(io::Error::other(format!(
            "git {} failed ({status})",
            args[0]
        )));
    }
    Ok(value)
}

pub(crate) struct FrozenDiff<'a> {
    repo: &'a Repository,
    flags: Vec<OsString>,
    private_index: Option<tempfile::TempDir>,
}

impl<'a> FrozenDiff<'a> {
    pub(crate) fn new(repo: &'a Repository, commit: &str) -> io::Result<Self> {
        let flag = format!("--attr-source={commit}");
        if repo.read(&[&flag, "version"], 256).is_ok() {
            return Ok(Self {
                repo,
                flags: vec![flag.into()],
                private_index: None,
            });
        }
        // Git before 2.43 reads missing worktree attributes from its index.
        // Give it the reviewed tree's index and an empty worktree. The source
        // index, its locks and its configured hooks must remain untouched.
        let storage = tempfile::tempdir_in(crate::spool::temp_root(&repo.root)?)?;
        let work = storage.path().join("work");
        std::fs::create_dir(&work)?;
        let git = String::from_utf8(repo.read(&["rev-parse", "--absolute-git-dir"], 32768)?)
            .map_err(io::Error::other)?;
        let flags = vec![
            "--git-dir".into(),
            git.trim_end_matches(['\r', '\n']).into(),
            "--work-tree".into(),
            work.as_os_str().into(),
            "-c".into(),
            format!("core.hooksPath={}", work.display()).into(),
        ];
        let view = Self {
            repo,
            flags,
            private_index: Some(storage),
        };
        view.stream(&["read-tree", commit], |mut input| {
            io::copy(&mut input, &mut io::sink())
        })?;
        Ok(view)
    }

    pub(crate) fn tree_diff<T>(
        &self,
        base: Option<&str>,
        head: &str,
        format: &[&str],
        path: Option<&str>,
        consume: impl FnOnce(std::process::ChildStdout) -> io::Result<T>,
    ) -> io::Result<T> {
        let mut args = vec![
            "-c",
            "diff.suppressBlankEmpty=false",
            "diff-tree",
            "--no-ext-diff",
            "--no-textconv",
            "--no-renames",
            "--no-color",
            "--no-abbrev",
            "--submodule=short",
            "--ignore-submodules=none",
            "--root",
            "--no-commit-id",
            "-r",
        ];
        args.extend_from_slice(format);
        args.push("--end-of-options");
        args.extend(base);
        args.push(head);
        if let Some(path) = path {
            args.extend(["--", path]);
        }
        self.stream(&args, consume)
    }

    fn stream<T>(
        &self,
        args: &[&str],
        consume: impl FnOnce(std::process::ChildStdout) -> io::Result<T>,
    ) -> io::Result<T> {
        let mut cmd = self.repo.git_command();
        cmd.args(&self.flags);
        if let Some(storage) = &self.private_index {
            cmd.env("GIT_INDEX_FILE", storage.path().join("index"));
            cmd.current_dir(storage.path().join("work"));
        }
        read_command(cmd, args, consume)
    }
}

enum WorkingSource {
    File(std::fs::File, std::fs::Metadata),
    Link(PathBuf),
    Absent,
}

pub struct Candidate {
    pub commit: String,
    pub parent: Option<String>,
    pub paths: BTreeSet<String>,
    pub omitted: (usize, usize),
    pub evidence: Spool,
    pub files: Vec<crate::plan::FileSpan>,
    pub images: crate::images::Images,
    pub gitlink_manifest: Option<Spool>,
    pub single_line_paths: BTreeSet<String>,
    pub mixed: BTreeMap<String, crate::local::Record>,
}

impl Candidate {
    /// v1 assignment manifests name the released branch diff, including the
    /// operator's base label and Git's diffstat. Projected evidence has its own
    /// digest and cannot use the identity of the original raw patch.
    pub fn plain_branch_identity(
        &self,
        repo: &Repository,
        base_label: &str,
        signal: &std::sync::atomic::AtomicUsize,
    ) -> io::Result<Option<serde_json::Value>> {
        if self.omitted != (0, 0) || self.files.iter().any(|file| file.projected_binary) {
            return Ok(None);
        }
        let base = self
            .parent
            .as_deref()
            .ok_or_else(|| io::Error::other("missing branch merge base"))?;
        let frozen = FrozenDiff::new(repo, &self.commit)?;
        let mut digest = Sha256::new();
        digest.update(format!("# Branch Diff\n\nbase: {base_label}\n\n"));
        let feed = |hash: &mut Sha256, input: &mut dyn Read| -> io::Result<()> {
            let mut block = [0_u8; 64 * 1024];
            loop {
                if signal.load(std::sync::atomic::Ordering::Relaxed) != 0 {
                    return Err(io::Error::other("branch identity capture interrupted"));
                }
                let n = input.read(&mut block)?;
                if n == 0 {
                    return Ok(());
                }
                hash.update(&block[..n]);
            }
        };
        // Hash Git's byte stream directly so large diffs need no second spool.
        for format in ["--stat", "--patch"] {
            frozen.tree_diff(Some(base), &self.commit, &[format], None, |mut input| {
                feed(&mut digest, &mut input)
            })?;
            if format == "--stat" {
                digest.update(b"\n\n");
            }
        }
        if let Some(manifest) = &self.gitlink_manifest {
            digest.update(b"\n\n");
            let mut source = manifest.reader()?;
            source.rewind()?;
            feed(&mut digest, &mut source)?;
        }
        Ok(Some(
            serde_json::json!({"base":base, "head":self.commit, "bundle_sha256":hex::encode(digest.finalize())}),
        ))
    }
}

pub fn executable(name: &Path, path: &std::ffi::OsStr, repo: &Path) -> io::Result<PathBuf> {
    let candidates = if name.is_absolute() {
        vec![name.to_owned()]
    } else if name.components().count() == 1 {
        env::split_paths(path).map(|dir| dir.join(name)).collect()
    } else {
        return Err(io::Error::other(
            "expected an executable name or absolute path",
        ));
    };
    for mut file in candidates {
        if cfg!(windows) && file.extension().is_none() {
            file.set_extension("exe");
        }
        if file.is_absolute() && !file.starts_with(repo) {
            if let Ok(real) = file.canonicalize() {
                if real.is_file() && !real.starts_with(repo) {
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::PermissionsExt;
                        if real.metadata()?.permissions().mode() & 0o111 == 0 {
                            continue;
                        }
                    }
                    return Ok(real);
                }
            }
        }
    }
    Err(io::Error::other(
        "could not resolve an executable outside the reviewed repository",
    ))
}

impl Repository {
    pub fn open(cwd: &Path) -> io::Result<Self> {
        let cwd = cwd.canonicalize()?;
        let root = cwd
            .ancestors()
            .find(|p| p.join(".git").exists())
            .ok_or_else(|| io::Error::other("run in a Git working tree"))?;
        Self::from_root(root, &[])
    }

    pub(crate) fn from_root(root: &Path, exclude: &[PathBuf]) -> io::Result<Self> {
        // Snapshot and external-path checks compare canonical identities. A fixture root
        // can arrive with the shorter DOS spelling used to launch Git on Windows.
        let root = root.canonicalize()?;
        let external =
            |path: &Path| !path.starts_with(&root) && !exclude.iter().any(|p| path.starts_with(p));
        let dirs: Vec<_> = env::split_paths(&env::var_os("PATH").unwrap_or_default())
            .filter(|p| p.is_absolute() && external(p))
            .filter_map(|p| p.canonicalize().ok())
            .filter(|p| external(p))
            .collect();
        let path = env::join_paths(dirs).map_err(io::Error::other)?;
        let requested = env::var_os("AUTOREVIEW_GIT").unwrap_or_else(|| "git".into());
        let git = executable(Path::new(&requested), &path, &root)?;
        if !external(&git) {
            return Err(io::Error::other(
                "fixture Git resolves inside an operator checkout",
            ));
        }
        let mut repo = Self {
            root,
            git,
            path,
            include_home: None,
        };
        let home = env::var_os("HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(env::home_dir);
        repo.include_home = home.filter(|p| repo.require_external(p).is_ok());
        if let Some(home) = &repo.include_home {
            for name in [".config/git/attributes", ".config/git/ignore"] {
                repo.require_external(&home.join(name))?;
            }
        }
        Ok(repo)
    }

    pub(crate) fn read(&self, args: &[&str], limit: usize) -> io::Result<Vec<u8>> {
        self.read_with_home(args, limit, None)
    }

    fn read_with_home(
        &self,
        args: &[&str],
        limit: usize,
        home: Option<&Path>,
    ) -> io::Result<Vec<u8>> {
        self.stream(args, home, |input| bounded_metadata(input, limit))
    }

    fn git_environment(&self, cmd: &mut Command) {
        cmd.env_clear().env("PATH", &self.path);
        for key in ["SystemRoot", "WINDIR", "TEMP", "TMP", "TMPDIR"] {
            if let Some(v) = env::var_os(key) {
                cmd.env(key, v);
            }
        }
        let null = if cfg!(windows) { "NUL" } else { "/dev/null" };
        cmd.env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", null)
            .env("GIT_GRAFT_FILE", null)
            .env("GIT_NO_LAZY_FETCH", "1")
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_OPTIONAL_LOCKS", "0")
            .env("GIT_ALLOW_PROTOCOL", "")
            .env("LC_ALL", "C");
    }

    pub fn branch_base(&self, signal: &std::sync::atomic::AtomicUsize) -> io::Result<String> {
        let Ok(gh) = executable(Path::new("gh"), &self.path, &self.root) else {
            return Ok("origin/main".into());
        };
        let mut cmd = Command::new(gh);
        self.git_environment(&mut cmd);
        let git_dir = self.git.parent().unwrap();
        let path = env::join_paths(
            std::iter::once(git_dir.to_owned()).chain(env::split_paths(&self.path)),
        )
        .map_err(io::Error::other)?;
        // gh resolves Git by name; its first executable must be the approved
        // Git, including when the operator selected AUTOREVIEW_GIT explicitly.
        let first = env::split_paths(&path)
            .map(|p| p.join(if cfg!(windows) { "git.exe" } else { "git" }))
            .find(|p| p.is_file());
        if first.as_ref().and_then(|p| p.canonicalize().ok()).as_ref() != Some(&self.git) {
            return Err(io::Error::other(
                "PR-base discovery cannot select the approved Git; pass --base explicitly",
            ));
        }
        cmd.current_dir(&self.root)
            .env("PATH", path)
            .env("NoDefaultCurrentDirectoryInExePath", "1")
            .env("GH_PROMPT_DISABLED", "1")
            .env("GH_NO_UPDATE_NOTIFIER", "1")
            .stdin(Stdio::null())
            .stderr(Stdio::null());
        for (i, (key, value)) in [
            ("core.fsmonitor", "false"),
            ("core.pager", "cat"),
            ("diff.external", ""),
            ("diff.renames", "false"),
        ]
        .iter()
        .enumerate()
        {
            cmd.env(format!("GIT_CONFIG_KEY_{i}"), key)
                .env(format!("GIT_CONFIG_VALUE_{i}"), value);
        }
        cmd.env("GIT_CONFIG_COUNT", "4");
        let home = self.config_home()?;
        cmd.env("HOME", &home);
        for key in [
            "USERPROFILE",
            "APPDATA",
            "XDG_CONFIG_HOME",
            "GH_CONFIG_DIR",
            "SSL_CERT_FILE",
            "SSL_CERT_DIR",
        ] {
            if let Some(value) = env::var_os(key).filter(|v| !v.is_empty()) {
                if key == "SSL_CERT_DIR" {
                    for p in env::split_paths(&value) {
                        self.require_external(&p)?;
                    }
                } else {
                    self.require_external(Path::new(&value))?;
                }
                cmd.env(key, value);
            }
        }
        let config = env::var_os("GH_CONFIG_DIR")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(|| {
                env::var_os("XDG_CONFIG_HOME")
                    .filter(|v| !v.is_empty())
                    .map(|v| PathBuf::from(v).join("gh"))
            })
            .or_else(|| {
                if cfg!(windows) {
                    env::var_os("APPDATA").map(|p| PathBuf::from(p).join("GitHub CLI"))
                } else {
                    None
                }
            })
            .unwrap_or_else(|| home.join(".config/gh"));
        for p in [
            &config,
            &config.join("hosts.yml"),
            &config.join("config.yml"),
        ] {
            self.require_external(p)?;
        }
        cmd.env("GH_CONFIG_DIR", config);
        for key in [
            "GH_TOKEN",
            "GITHUB_TOKEN",
            "GH_ENTERPRISE_TOKEN",
            "GITHUB_ENTERPRISE_TOKEN",
            "GH_HOST",
            "NO_PROXY",
            "no_proxy",
            "ALL_PROXY",
            "HTTP_PROXY",
            "HTTPS_PROXY",
            "all_proxy",
            "http_proxy",
            "https_proxy",
        ] {
            if let Some(value) = env::var_os(key) {
                cmd.env(key, value);
            }
        }
        cmd.args([
            "pr",
            "view",
            "--json",
            "baseRefName",
            "--jq",
            ".baseRefName",
        ]);
        let runtime = tempfile::tempdir_in(crate::spool::temp_root(&self.root)?)?;
        let base = crate::reviewer::discovered_base(cmd, runtime.path(), signal)?;
        Ok(base.map_or_else(|| "origin/main".into(), |name| format!("origin/{name}")))
    }

    pub(crate) fn git_command(&self) -> Command {
        let mut cmd = Command::new(&self.git);
        self.git_environment(&mut cmd);
        if let Some(home) = &self.include_home {
            // Repository includes and Git's default attributes/ignore use HOME.
            // The original global and system configs stay disabled for diffs.
            cmd.env("HOME", home);
        }
        cmd.current_dir(&self.root)
            .args([
                "--no-pager",
                "--no-replace-objects",
                "--literal-pathspecs",
                "-c",
                "core.fsmonitor=false",
            ])
            .stdin(Stdio::null())
            .stderr(Stdio::null());
        cmd
    }

    pub(crate) fn stream<T>(
        &self,
        args: &[&str],
        home: Option<&Path>,
        consume: impl FnOnce(std::process::ChildStdout) -> io::Result<T>,
    ) -> io::Result<T> {
        let mut cmd = self.git_command();
        if let Some(home) = home {
            // Only scalar config queries get the caller's config. Git operations
            // that read paths or run diff never receive global commands or drivers.
            cmd.env("HOME", home).env_remove("GIT_CONFIG_GLOBAL");
            for key in ["GIT_CONFIG_GLOBAL", "XDG_CONFIG_HOME"] {
                if let Some(raw) = env::var_os(key).filter(|v| !v.is_empty()) {
                    let p = PathBuf::from(raw);
                    self.require_external(&p)?;
                    cmd.env(key, p);
                }
            }
        }
        read_command(cmd, args, consume)
    }

    pub(crate) fn require_external(&self, p: &Path) -> io::Result<()> {
        if !p.is_absolute()
            || p.starts_with(&self.root)
            || p.components()
                .any(|c| matches!(c, std::path::Component::ParentDir))
        {
            return Err(io::Error::other(
                "config source must be outside the reviewed repository",
            ));
        }
        let parent = p
            .ancestors()
            .find(|part| part.exists())
            .ok_or_else(|| io::Error::other("Git config source cannot be resolved"))?;
        if parent.canonicalize()?.starts_with(&self.root) {
            return Err(io::Error::other(
                "config source resolves inside the repository",
            ));
        }
        Ok(())
    }

    fn config_home(&self) -> io::Result<PathBuf> {
        let home = self
            .include_home
            .clone()
            .ok_or_else(|| io::Error::other("cannot establish the operator's Git config home"))?;
        let xdg = env::var_os("XDG_CONFIG_HOME")
            .filter(|p| !p.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".config"));
        if let Some(p) = env::var_os("GIT_CONFIG_GLOBAL").filter(|p| !p.is_empty()) {
            self.require_external(Path::new(&p))?;
        } else {
            self.require_external(&home.join(".gitconfig"))?;
            self.require_external(&xdg.join("git/config"))?;
        }
        Ok(home)
    }

    pub(crate) fn autocrlf(&self) -> io::Result<String> {
        let value = String::from_utf8(self.read_with_home(
            &[
                "config",
                "--includes",
                "--type=bool-or-str",
                "--default",
                "false",
                "--get",
                "core.autocrlf",
            ],
            64,
            Some(&self.config_home()?),
        )?)
        .map_err(io::Error::other)?;
        let value = value.trim_end();
        if !matches!(value, "true" | "false" | "input") {
            return Err(io::Error::other("invalid Git line-ending configuration"));
        }
        Ok(value.to_owned())
    }

    fn index_metadata(
        &self,
        args: &[&str],
        limit: usize,
        index: Option<&Path>,
    ) -> io::Result<Vec<u8>> {
        let mut cmd = self.git_command();
        if let Some(path) = index {
            cmd.env("GIT_INDEX_FILE", path);
        }
        read_command(cmd, args, |input| bounded_metadata(input, limit))
    }

    pub(crate) fn files(
        &self,
        cached: bool,
        limit: usize,
        index: Option<&Path>,
    ) -> io::Result<crate::worktree::Files> {
        let home = self
            .include_home
            .as_ref()
            .ok_or_else(|| io::Error::other("missing operator home for Git excludes"))?;
        self.require_external(&home.join(".gitconfig"))?;
        self.require_external(&home.join(".config/git/config"))?;
        // Ignore discovery follows the released helper’s HOME-default config.
        // Only core.autocrlf consults explicit caller XDG/GIT_CONFIG_GLOBAL overrides.
        let mut config = self.git_command();
        config.env_remove("GIT_CONFIG_GLOBAL");
        let raw = String::from_utf8(read_command(
            config,
            &[
                "config",
                "--global",
                "--path",
                "--default",
                "",
                "--get",
                "core.excludesFile",
            ],
            |input| bounded_metadata(input, 32768),
        )?)
        .map_err(io::Error::other)?;
        let raw = raw.trim_end_matches(['\r', '\n']);
        let ignore = if raw.is_empty() {
            home.join(".config/git/ignore")
        } else {
            home.join(raw)
        };
        self.require_external(&ignore)?;
        let mut args = Vec::new();
        let policy;
        if ignore.try_exists()? {
            if !ignore.is_file() {
                return Err(io::Error::other("invalid global excludes file"));
            }
            policy = format!(
                "core.excludesFile={}",
                ignore
                    .to_str()
                    .ok_or_else(|| io::Error::other("non-UTF-8 global excludes path"))?
            );
            args.extend(["-c", &policy]);
        }
        args.push("ls-files");
        if cached {
            args.push("--cached");
        }
        args.extend(["--others", "--exclude-standard", "-z"]);
        crate::worktree::Files::from_git(self, self.index_metadata(&args, limit, index)?)
    }

    pub(crate) fn open_working_file(
        &self,
        rel: &str,
    ) -> io::Result<Option<(std::fs::File, std::fs::Metadata)>> {
        match self.working_source(rel)? {
            WorkingSource::File(handle, meta) => Ok(Some((handle, meta))),
            WorkingSource::Absent => Ok(None),
            WorkingSource::Link(_) => Err(io::Error::other(
                "source requires a regular working-tree file",
            )),
        }
    }

    fn working_source(&self, rel: &str) -> io::Result<WorkingSource> {
        let file = self.root.join(rel);
        match file.symlink_metadata() {
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                return Ok(WorkingSource::Absent);
            }
            Err(e) => return Err(e),
            Ok(meta) if meta.file_type().is_symlink() => {
                let parent = file
                    .parent()
                    .ok_or_else(|| io::Error::other("missing source parent"))?;
                if parent.canonicalize()? != parent {
                    return Err(io::Error::other("linked source ancestor"));
                }
                return std::fs::read_link(file).map(WorkingSource::Link);
            }
            Ok(meta) if !meta.file_type().is_file() => {
                return Err(io::Error::other(
                    "source snapshot requires regular working-tree files",
                ));
            }
            Ok(_) => (),
        }
        if file.canonicalize()? != file {
            return Err(io::Error::other(
                "source snapshot requires an unlinked path",
            ));
        }
        let mut open = std::fs::OpenOptions::new();
        open.read(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            open.custom_flags(
                (rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK).bits() as i32,
            );
        }
        let handle = open.open(file)?;
        let meta = handle.metadata()?;
        if !meta.is_file() {
            return Err(io::Error::other("source changed during capture"));
        }
        Ok(WorkingSource::File(handle, meta))
    }

    pub(crate) fn nested_link(&self, rel: &str) -> io::Result<Option<Self>> {
        let root = self.root.join(rel);
        if root.canonicalize()? != root {
            return Err(io::Error::other("linked submodule directory"));
        }
        let control = root.join(".git");
        let meta = match control.symlink_metadata() {
            Ok(meta) => meta,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e),
        };
        if !(meta.is_dir() || meta.is_file()) || control.canonicalize()? != control {
            return Err(io::Error::other("invalid submodule Git control path"));
        }
        // Reuse the superproject's trusted executable and PATH. A nested
        // core.worktree setting must not redirect capture beyond this path.
        let nested = Self {
            root,
            git: self.git.clone(),
            include_home: self.include_home.clone(),
            path: self.path.clone(),
        };
        let top = nested.read(&["rev-parse", "--show-toplevel"], 32768)?;
        let top = std::str::from_utf8(&top)
            .map_err(io::Error::other)?
            .trim_end_matches(['\r', '\n']);
        if Path::new(top).canonicalize()? != nested.root {
            return Err(io::Error::other(
                "submodule working tree differs from its tracked path",
            ));
        }
        Ok(Some(nested))
    }

    pub fn snapshot(
        &self,
        signal: &std::sync::atomic::AtomicUsize,
        local: bool,
    ) -> io::Result<Vec<u8>> {
        let cancelled = || {
            if signal.load(std::sync::atomic::Ordering::Acquire) != 0 {
                Err(io::Error::other("interrupted"))
            } else {
                Ok(())
            }
        };
        cancelled()?;
        let mut state = Sha256::new();
        let head = self.head_state()?;
        state.update(&head);
        let view = local
            .then(|| crate::local::snapshot_index(self, &head))
            .transpose()?;
        let path = view.as_ref().map(|dir| dir.path().join("index"));
        let index =
            self.index_metadata(&["ls-files", "--stage", "-z"], 16_000_000, path.as_deref())?;
        state.update((index.len() as u64).to_le_bytes());
        state.update(&index);
        let links = crate::gitlink::index_paths(&index)?;
        let files = self.files(true, 16_000_000, path.as_deref())?;
        state.update(files.boundaries);
        for raw in files.paths.split(|b| *b == 0).filter(|v| !v.is_empty()) {
            cancelled()?;
            let rel = std::str::from_utf8(raw).map_err(io::Error::other)?;
            if Path::new(rel)
                .components()
                .any(|p| !matches!(p, std::path::Component::Normal(_)))
            {
                return Err(io::Error::other("invalid working-tree snapshot path"));
            }
            state.update((raw.len() as u64).to_le_bytes());
            state.update(raw);
            if links.contains(raw) {
                let path = self.root.join(rel);
                if let Ok(meta) = path.symlink_metadata() {
                    if meta.is_dir() {
                        state.update(b"gitlink-directory");
                        if let Some(nested) = self.nested_link(rel)? {
                            state.update(nested.snapshot(signal, local)?);
                        } else {
                            state.update(b"uninitialized");
                            state.update(meta.len().to_le_bytes());
                        }
                        continue;
                    }
                }
            }
            let (handle, meta) = match self.working_source(rel)? {
                WorkingSource::Absent => {
                    state.update(b"absent");
                    continue;
                }
                WorkingSource::Link(target) => {
                    // Preserve the link spelling. A target's contents may be
                    // outside the checkout and never belong to this snapshot.
                    let bytes = target.as_os_str().as_encoded_bytes();
                    state.update(b"link");
                    state.update((bytes.len() as u64).to_le_bytes());
                    state.update(bytes);
                    continue;
                }
                WorkingSource::File(handle, meta) => (handle, meta),
            };
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                state.update(meta.permissions().mode().to_le_bytes());
            }
            state.update(b"file");
            let checked = CancelReader {
                inner: handle,
                check: &cancelled,
            };
            let (len, digest) = crate::capture::hash_stream(checked, |_| {})?;
            if len != meta.len() {
                return Err(io::Error::other("working file size changed during capture"));
            }
            state.update(len.to_le_bytes());
            state.update(digest);
        }
        Ok(state.finalize().to_vec())
    }

    pub fn head_state(&self) -> io::Result<String> {
        if let Ok(oid) = self.pin("HEAD") {
            return Ok(oid);
        }
        let bytes = self.read(&["symbolic-ref", "-q", "HEAD"], 32768)?;
        let name = std::str::from_utf8(&bytes)
            .map_err(io::Error::other)?
            .trim_end_matches(['\r', '\n']);
        if !name.starts_with("refs/") || name.bytes().any(|b| b.is_ascii_control()) {
            return Err(io::Error::other("invalid symbolic HEAD"));
        }
        // A missing object or a broken existing ref is not an empty branch.
        // Bind the full symbolic ref so switching unborn branches invalidates
        // the source even if their index and working files are identical.
        let status = self
            .git_command()
            .args(["show-ref", "--verify", "--quiet", name])
            .stdout(Stdio::null())
            .status()?;
        if status.code() != Some(1) {
            return Err(io::Error::other("cannot verify unborn HEAD"));
        }
        Ok(format!("unborn:{name}"))
    }

    pub fn pin(&self, revision: &str) -> io::Result<String> {
        if revision.is_empty()
            || revision.starts_with('-')
            || revision.contains(':')
            || revision.chars().any(char::is_whitespace)
        {
            return Err(io::Error::other("invalid commit revision"));
        }
        let bytes = self.read(
            &[
                "rev-parse",
                "--verify",
                "--end-of-options",
                &format!("{revision}^{{commit}}"),
            ],
            66,
        )?;
        let oid = std::str::from_utf8(&bytes)
            .map_err(io::Error::other)?
            .trim_end();
        if !oid_ok(oid) {
            return Err(io::Error::other("invalid Git commit identity"));
        }
        Ok(oid.to_owned())
    }

    pub fn capture(&self, revision: &str, limit: usize) -> io::Result<Candidate> {
        let commit = self.pin(revision)?;
        let bytes = self.read(&["cat-file", "commit", &commit], 4_000_000)?;
        verify_object("commit", &bytes, &commit)?;
        let mut headers = bytes.split(|&b| b == b'\n');
        let tree = headers
            .next()
            .and_then(|s| s.strip_prefix(b"tree "))
            .and_then(|s| std::str::from_utf8(s).ok());
        if !tree.is_some_and(|t| t.len() == commit.len() && oid_ok(t)) {
            return Err(io::Error::other("invalid raw commit tree"));
        }
        let mut parent = None;
        for line in headers.take_while(|s| s.starts_with(b"parent ")) {
            let p = std::str::from_utf8(&line[7..]).map_err(io::Error::other)?;
            if p.len() != commit.len() || !oid_ok(p) || parent.is_some() {
                return Err(io::Error::other(
                    "commit review requires a root or single-parent commit",
                ));
            }
            parent = Some(p.to_owned());
        }
        self.range(commit, parent, limit, None)
    }

    pub fn merge_base(&self, head: &str, base: &str) -> io::Result<String> {
        let raw = self.read(&["merge-base", head, base], 66)?;
        let oid = std::str::from_utf8(&raw)
            .map_err(io::Error::other)?
            .trim_end();
        if !oid_ok(oid) || oid.len() != head.len() {
            return Err(io::Error::other("invalid merge base"));
        }
        Ok(oid.to_owned())
    }

    pub fn range(
        &self,
        commit: String,
        parent: Option<String>,
        limit: usize,
        branch: Option<BranchCapture<'_>>,
    ) -> io::Result<Candidate> {
        let mut args = vec![
            "diff-tree",
            "--root",
            "--no-commit-id",
            "-r",
            "--raw",
            "-z",
            "--no-abbrev",
            "--no-renames",
            "--ignore-submodules=none",
        ];
        if let Some(p) = &parent {
            if self.read(&["cat-file", "-t", p], 32).ok().as_deref() != Some(b"commit\n") {
                return Err(io::Error::other(
                    "missing or invalid parent commit; deepen the history and retry",
                ));
            }
            args.push(p);
        }
        args.push(&commit);
        let raw = self.read(&args, limit)?;
        let mut projection = compressed::Budget::default();
        let mut stat = args.clone();
        stat.splice(1..1, ["--no-textconv", "--no-ext-diff"]);
        *stat.iter_mut().find(|arg| **arg == "--raw").unwrap() = "--numstat";
        let frozen = FrozenDiff::new(self, &commit)?;
        let binary_paths = frozen.stream(&stat, |input| {
            let mut bytes = Vec::new();
            input.take(limit as u64 + 1).read_to_end(&mut bytes)?;
            if bytes.len() > limit {
                return Err(io::Error::other("Git numstat exceeds metadata limit"));
            }
            compressed::binary_paths(&bytes)
        })?;
        let records = if raw.is_empty() {
            &[][..]
        } else {
            raw.strip_suffix(&[0])
                .ok_or_else(|| io::Error::other("incomplete raw changes"))?
        };
        let mut entries = records.split(|b| *b == 0).filter(|_| !records.is_empty());
        let mut paths = BTreeSet::new();
        let mut omitted = 0;
        let mut evidence = Spool::new(&self.root)?;
        let mut files = Vec::new();
        let mut images = crate::images::Images::default();
        let mut links = None;
        let mut gitlink_manifest = None;
        let mut single_line_paths = BTreeSet::new();
        while let Some(header) = entries.next() {
            let fields: Vec<_> = std::str::from_utf8(header)
                .map_err(io::Error::other)?
                .strip_prefix(':')
                .unwrap_or("")
                .split_ascii_whitespace()
                .collect();
            let path = std::str::from_utf8(
                entries
                    .next()
                    .ok_or_else(|| io::Error::other("missing change path"))?,
            )
            .map_err(io::Error::other)?;
            let [old, new, before, after, kind] = fields.as_slice() else {
                return Err(io::Error::other("invalid raw change"));
            };
            let regular = [old, new]
                .into_iter()
                .all(|m| matches!(*m, "000000" | "100644" | "100755"));
            if !crate::path_policy::canonical(path) || !oid_ok(before) || !oid_ok(after) {
                return Err(io::Error::other("invalid raw change path or object"));
            }
            if crate::path_policy::sensitive(path, true, regular) {
                if binary_paths.contains(path) && *kind != "D" {
                    return Err(io::Error::other("cannot review a changed sensitive binary"));
                }
                omitted += 1;
                continue;
            }
            let link = (*old == "160000" || *new == "160000")
                && [old, new]
                    .iter()
                    .all(|m| matches!(**m, "000000" | "100644" | "100755" | "160000"));
            if !(regular && matches!(*kind, "A" | "D" | "M")
                || symlink_diff(old, new, kind)
                || link && matches!(*kind, "A" | "D" | "M" | "T"))
            {
                return Err(io::Error::other(
                    "unsupported file mode or status in native commit review",
                ));
            }
            let archive_kind = branch
                .as_ref()
                .filter(|_| regular)
                .and_then(|_| compressed::kind(path));
            let table = regular && branch.is_some() && tabular::path(path);
            if *kind == "D"
                && (*new != "000000"
                    || before.len() != after.len()
                    || !after.bytes().all(|b| b == b'0')
                    || before.bytes().all(|b| b == b'0'))
            {
                return Err(io::Error::other("invalid deleted object identity"));
            }
            if !paths.insert(path.to_owned()) {
                return Err(io::Error::other("duplicate change path"));
            }
            let mut span = crate::plan::FileSpan::new(path, evidence.len());
            let check = || {
                if branch.as_ref().is_some_and(|scope| {
                    scope.signal.load(std::sync::atomic::Ordering::Relaxed) != 0
                }) {
                    return Err(io::Error::other("committed source capture interrupted"));
                }
                Ok(())
            };
            let append_patch = |out: &mut Spool| -> io::Result<()> {
                let count = frozen.tree_diff(
                    parent.as_deref(),
                    &commit,
                    &["--patch", "--text", "--unified=3", "--diff-algorithm=myers"],
                    Some(path),
                    |input| {
                        out.append_text(
                            TextKind::Evidence,
                            CancelReader {
                                inner: input,
                                check: &check,
                            },
                            |_| {},
                        )
                    },
                )?;
                if count == 0 {
                    return Err(io::Error::other("missing unified diff for changed file"));
                }
                Ok(())
            };
            if link {
                if [old, new]
                    .iter()
                    .all(|m| matches!(**m, "000000" | "160000"))
                {
                    single_line_paths.insert(path.to_owned());
                }
                if binary_paths.contains(path) {
                    return Err(io::Error::other("unsupported binary gitlink type change"));
                }
                for (mode, oid) in [(*old, *before), (*new, *after)] {
                    if matches!(mode, "100644" | "100755") {
                        let text = text_blob::classify_blob(self, oid, &check)?;
                        if text.binary() || text.invalid {
                            return Err(io::Error::other(
                                "gitlink type change requires regular UTF-8 text",
                            ));
                        }
                    }
                }
                let transition = if branch.is_some() {
                    "merge-base -> HEAD"
                } else {
                    "parent -> commit"
                };
                let header = crate::gitlink::header(transition);
                if links.is_none() {
                    use crate::gitlink::{Mappings, Source};
                    links = Some(Mappings::read(
                        self,
                        parent.as_deref().map_or(Source::Absent, Source::Commit),
                        Source::Commit(&commit),
                    )?);
                    let mut manifest = Spool::new(&self.root)?;
                    manifest.append(&header)?;
                    gitlink_manifest = Some(manifest);
                }
                let row = links
                    .as_ref()
                    .unwrap()
                    .row(path, (*old, *before), (*new, *after));
                let manifest = gitlink_manifest.as_mut().unwrap();
                manifest.append("\n")?;
                manifest.append(&row)?;
                evidence.append(&header)?;
                evidence.append("\n")?;
                evidence.append(&row)?;
                evidence.append("\n")?;
                span.section(evidence.len(), "committed gitlink diff", true);
                append_patch(&mut evidence)?;
                files.push(span);
                continue;
            }
            if let Some(branch) = branch.as_ref().filter(|_| table || archive_kind.is_some()) {
                if archive_kind.is_some() && before == after && old != new {
                    evidence.append(&format!(
                        "Mode of {} changed from {old} to {new}; unchanged blob {before}.\n",
                        serde_json::to_string(path)?
                    ))?;
                    files.push(span);
                    continue;
                }
                let binary = binary_paths.contains(path);
                if table {
                    tabular::append(
                        &frozen,
                        branch.signal,
                        tabular::Change {
                            parent: parent
                                .as_deref()
                                .ok_or_else(|| io::Error::other("missing branch merge base"))?,
                            head: &commit,
                            sides: [(*old, *before), (*new, *after)],
                        },
                        branch.escape_non_utf8,
                        binary,
                        &mut span,
                        &mut evidence,
                    )?;
                    files.push(span);
                    continue;
                }
                if binary {
                    if *kind == "D" {
                        evidence.append(&format!(
                            "Deleted binary archive {} ({before}, mode {old}).\n",
                            serde_json::to_string(path)?
                        ))?;
                    } else {
                        projection.append(
                            self,
                            branch.signal,
                            archive_kind.unwrap(),
                            &mut span,
                            &mut evidence,
                            [(*old, *before), (*new, *after)],
                        )?;
                    }
                    files.push(span);
                    continue;
                }
            }
            let image = branch
                .as_ref()
                .filter(|scope| regular && (*kind != "D" || scope.review_deleted_images))
                .and_then(|_| crate::images::Format::from_path(path));
            let sides = [(*old, *before), (*new, *after)];
            let mut binary = binary_paths.contains(path);
            let attachment = image
                .map(|format| {
                    images
                        .checked_sizes(self, sides)
                        .map(|sizes| (format, sizes))
                })
                .transpose()?;
            if !binary {
                for (mode, oid) in [(*old, *before), (*new, *after)] {
                    if mode == "000000" {
                        continue;
                    }
                    let side = text_blob::classify_blob(self, oid, &check)?;
                    if side.binary() {
                        binary = true;
                    } else if side.invalid {
                        return Err(io::Error::other(
                            "committed source outside native text admission",
                        ));
                    }
                }
            }
            if binary {
                if let Some((format, sizes)) = attachment {
                    images.capture(self, path, format, kind, sides, sizes)?;
                    single_line_paths.insert(path.to_owned());
                    evidence.append(&format!("Binary image {} changed ({kind}, {old} {before} -> {new} {after}). See the attached image versions.\n", serde_json::to_string(path)?))?;
                    span.projected_binary = !binary_paths.contains(path);
                    files.push(span);
                    continue;
                }
                if *kind != "D" {
                    return Err(io::Error::other(
                        "candidate includes an unsupported binary change",
                    ));
                }
                span.projected_binary = !binary_paths.contains(path);
                evidence.append(&format!(
                    "Deleted binary {} (mode {old}, object {before}). Evaluate the removal using metadata only.\n",
                    serde_json::to_string(path)?
                ))?;
            } else {
                // Validate both complete Git objects above. Only their change
                // hunks belong in the spool, even if the prompt could fit more.
                span.section(evidence.len(), "committed diff", true);
                append_patch(&mut evidence)?;
            }
            files.push(span);
        }
        // The released commit bundle includes the log and diffstat. Both may
        // disclose omitted paths, so generate them only after path admission.
        if branch.is_none() && omitted == 0 {
            files.push(crate::plan::FileSpan::new(
                &format!("commit {commit}"),
                evidence.len(),
            ));
            evidence.append("\n# Commit summary\n")?;
            self.stream(
                &[
                    "log",
                    "-1",
                    "--no-patch",
                    "--no-notes",
                    "--no-decorate",
                    "--no-show-signature",
                    "--no-color",
                    "--format=fuller",
                    &commit,
                ],
                None,
                |input| evidence.append_text(TextKind::Evidence, input, |_| {}),
            )?;
            frozen.tree_diff(parent.as_deref(), &commit, &["--stat"], None, |input| {
                evidence.append_text(TextKind::Evidence, input, |_| {})
            })?;
        }
        Ok(Candidate {
            commit,
            parent,
            paths,
            omitted: (omitted, 0),
            evidence,
            files,
            images,
            gitlink_manifest,
            single_line_paths,
            mixed: BTreeMap::new(),
        })
    }

    pub(crate) fn blob_size(&self, oid: &str) -> io::Result<usize> {
        let bytes = self.read(&["cat-file", "-s", oid], 32)?;
        std::str::from_utf8(&bytes)
            .map_err(io::Error::other)?
            .trim_end()
            .parse()
            .map_err(io::Error::other)
    }
    pub(crate) fn copy_blob(
        &self,
        spool: &mut Spool,
        size: usize,
        oid: &str,
        observe: impl FnMut(&[u8]),
    ) -> io::Result<()> {
        self.stream(&["cat-file", "blob", oid], None, |input| {
            if oid.len() == 40 {
                append_blob::<Sha1>(spool, input, size, oid, observe)
            } else {
                append_blob::<Sha256>(spool, input, size, oid, observe)
            }
        })
    }
}

fn append_blob<D: Digest>(
    spool: &mut Spool,
    input: impl Read,
    size: usize,
    oid: &str,
    mut observe: impl FnMut(&[u8]),
) -> io::Result<()> {
    let mut hash = D::new();
    hash.update(format!("blob {size}\0").as_bytes());
    let count = spool.append_text(TextKind::Source, input, |bytes| {
        hash.update(bytes);
        observe(bytes);
    })?;
    if size != count || hex::encode(hash.finalize()) != oid {
        return Err(io::Error::other(
            "captured bytes do not match committed blob",
        ));
    }
    Ok(())
}

struct CancelReader<'a, R> {
    inner: R,
    check: &'a dyn Fn() -> io::Result<()>,
}
impl<R: Read> Read for CancelReader<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        (self.check)()?;
        self.inner.read(buf)
    }
}
// Git records a symlink's literal target in a blob. Its path suffix and
// working-tree referent never select a binary decoder or an attachment.
pub(crate) fn symlink_diff(old: &str, new: &str, kind: &str) -> bool {
    [old, new].contains(&"120000")
        && [old, new]
            .iter()
            .all(|mode| matches!(*mode, "000000" | "100644" | "100755" | "120000"))
        && matches!(kind, "A" | "D" | "M" | "T")
}

pub(crate) fn oid_ok(s: &str) -> bool {
    matches!(s.len(), 40 | 64) && s.bytes().all(|b| b.is_ascii_hexdigit())
}

pub(crate) fn verify_object(kind: &str, bytes: &[u8], oid: &str) -> io::Result<()> {
    let header = format!("{kind} {}\0", bytes.len());
    let hash = if oid.len() == 40 {
        hex::encode(
            Sha1::new()
                .chain_update(header)
                .chain_update(bytes)
                .finalize(),
        )
    } else {
        hex::encode(
            Sha256::new()
                .chain_update(header)
                .chain_update(bytes)
                .finalize(),
        )
    };
    if hash == oid {
        Ok(())
    } else {
        Err(io::Error::other("Git object identity mismatch"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fixture_root_resolves_regular_files_and_refuses_directory_links() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path().join("repo");
        let other = temp.path().join("other");
        std::fs::create_dir(&root)?;
        std::fs::create_dir(&other)?;
        std::fs::write(root.join("plain.txt"), "reviewed")?;
        std::fs::write(other.join("plain.txt"), "outside")?;

        let repo = Repository::from_root(&root, &[])?;
        assert_eq!(repo.root, root.canonicalize()?);
        assert!(repo.open_working_file("plain.txt")?.is_some());
        #[cfg(unix)]
        std::os::unix::fs::symlink(&other, root.join("linked"))?;
        #[cfg(windows)]
        assert!(
            Command::new("cmd.exe")
                .current_dir(temp.path())
                .args(["/d", "/c", "mklink", "/J", "repo\\linked", "other"])
                .output()?
                .status
                .success()
        );
        assert_eq!(std::fs::read(root.join("linked/plain.txt"))?, b"outside");
        assert!(repo.open_working_file("linked/plain.txt").is_err());
        Ok(())
    }
}
