use std::fs;
use std::io::{self, Seek, Write};
use std::path::{Path, PathBuf};
use tempfile::NamedTempFile;

pub fn check_stage<'a>(
    repo: &crate::commit::Repository,
    raw: &Path,
    preflight: Option<&'a Path>,
    others: impl Iterator<Item = &'a PathBuf>,
) -> io::Result<()> {
    fn resolved(path: &Path) -> io::Result<PathBuf> {
        let path = std::path::absolute(path)?;
        let existing = path
            .ancestors()
            .find(|p| p.exists())
            .ok_or_else(|| io::Error::other("unresolvable output destination"))?;
        Ok(existing
            .canonicalize()?
            .join(path.strip_prefix(existing).unwrap()))
    }
    fn aliases(a: &Path, b: &Path) -> bool {
        same_file::is_same_file(a, b).unwrap_or(false)
            || caseless::canonical_caseless_match_str(&a.to_string_lossy(), &b.to_string_lossy())
    }
    let stage = resolved(raw)?;
    repo.require_external(&stage)?;
    if std::path::absolute(raw)?
        .ancestors()
        .any(|p| same_file::is_same_file(p, &repo.root).unwrap_or(false))
    {
        return Err(io::Error::other(
            "--engine-stage-dir must be outside the reviewed repository",
        ));
    }
    let reserved = [
        stage.join("engine-stage.json"),
        stage.join(".engine-stage.partial"),
    ];
    for path in others.map(PathBuf::as_path).chain(preflight) {
        let dest = resolved(path)?;
        if aliases(&stage, &dest)
            || reserved.iter().any(|p| aliases(p, &dest))
            || Some(path) == preflight && dest.ancestors().any(|p| aliases(p, &stage))
        {
            return Err(io::Error::other(
                "review output conflicts with --engine-stage-dir",
            ));
        }
    }
    Ok(())
}

pub struct Outputs {
    _locks: Vec<OutputLock>,
    pub preflight: Option<PathBuf>,
    pub human: Option<PathBuf>,
    pub json: Option<PathBuf>,
    pub status: Option<PathBuf>,
}

struct OutputLock {
    file: fs::File,
    path: PathBuf,
}
impl OutputLock {
    fn owns_entry(&self) -> io::Result<bool> {
        if !fs::symlink_metadata(&self.path)?.file_type().is_file() {
            return Ok(false);
        }
        Ok(same_file::Handle::from_file(self.file.try_clone()?)?
            == same_file::Handle::from_path(&self.path)?)
    }
}
impl Drop for OutputLock {
    fn drop(&mut self) {
        // All writes have finished. Unlink while retaining the exclusive
        // lock. A contender that opened the old inode must revalidate its
        // name after locking, before it can ever write a report or status.
        if self.owns_entry().unwrap_or(false) {
            if let Err(e) = fs::remove_file(&self.path) {
                eprintln!("autoreview output lock cleanup: {e}");
            }
        }
    }
}

impl Outputs {
    pub fn prepare(
        repo: &Path,
        preflight: Option<&Path>,
        human: Option<&Path>,
        json: Option<&Path>,
        status: Option<&Path>,
        live: bool,
    ) -> io::Result<Self> {
        fn checked(raw: &Path, repo: &Path) -> io::Result<PathBuf> {
            let path = std::path::absolute(raw)?;
            let parent = path
                .parent()
                .ok_or_else(|| io::Error::other("invalid output path"))?
                .canonicalize()?;
            let name = path
                .file_name()
                .ok_or_else(|| io::Error::other("missing output filename"))?;
            if name
                .to_string_lossy()
                .to_lowercase()
                .ends_with(".autoreview.lock")
            {
                return Err(io::Error::other("reserved output lock filename"));
            }
            let path = parent.join(name);
            if parent
                .ancestors()
                .any(|p| same_file::is_same_file(p, repo).unwrap_or(false))
            {
                return Err(io::Error::other(
                    "review output must be outside the repository",
                ));
            }
            match fs::symlink_metadata(&path) {
                Ok(meta) if !meta.file_type().is_file() => {
                    return Err(io::Error::other("expected a regular output file"));
                }
                Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
                _ => (),
            }
            NamedTempFile::new_in(&parent)?.close()?;
            Ok(path)
        }
        let preflight = preflight.map(|p| checked(p, repo)).transpose()?;
        let human = human.map(|p| checked(p, repo)).transpose()?;
        let json = json.map(|p| checked(p, repo)).transpose()?;
        let status = status.map(|p| checked(p, repo)).transpose()?;
        let destinations: Vec<_> = [&json, &status, &human, &preflight]
            .into_iter()
            .flatten()
            .collect();
        for (i, a) in destinations.iter().enumerate() {
            for b in &destinations[i + 1..] {
                // Resolve aliases under the actual destination filesystem's name
                // rules, even when both requested entries are currently absent.
                let same_dir = same_file::is_same_file(a.parent().unwrap(), b.parent().unwrap())?;
                let names_alias = if same_dir {
                    let probe = tempfile::tempdir_in(a.parent().unwrap())?;
                    fs::File::create_new(probe.path().join(a.file_name().unwrap()))?;
                    probe.path().join(b.file_name().unwrap()).try_exists()?
                } else {
                    false
                };
                if names_alias || (a.exists() && b.exists() && same_file::is_same_file(a, b)?) {
                    return Err(io::Error::other(
                        "review output destinations must be distinct",
                    ));
                }
            }
        }
        let mut locks = Vec::new();
        for p in destinations.into_iter().filter(|_| live) {
            // An open descriptor can outlive its directory entry. Validate
            // the name after locking so a retired inode never grants ownership.
            let mut lock_name = std::ffi::OsString::from(".");
            lock_name.push(p.file_name().unwrap());
            lock_name.push(".autoreview.lock");
            let lock = p.with_file_name(lock_name);
            let options = || {
                let mut opts = fs::OpenOptions::new();
                opts.read(true).write(true);
                #[cfg(unix)]
                {
                    use std::os::unix::fs::OpenOptionsExt;
                    opts.mode(0o600).custom_flags(
                        (rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK).bits() as i32,
                    );
                }
                opts
            };
            let f = match options().create_new(true).open(&lock) {
                Err(e)
                    if e.kind() == io::ErrorKind::AlreadyExists
                        && fs::symlink_metadata(&lock)?.file_type().is_file() =>
                {
                    options().open(&lock)?
                }
                r => r?,
            };
            if !f.metadata()?.is_file() {
                return Err(io::Error::other("invalid output lock file"));
            }
            fs2::FileExt::try_lock_exclusive(&f)
                .map_err(|_| io::Error::other("review output is in use"))?;
            let holder = OutputLock {
                file: f,
                path: lock,
            };
            if !holder.owns_entry()? {
                return Err(io::Error::other("review output lock was retired"));
            }
            locks.push(holder);
        }
        Ok(Self {
            json,
            status,
            human,
            preflight,
            _locks: locks,
        })
    }
    pub fn clear_status(&self) -> io::Result<()> {
        for path in [&self.status, &self.preflight].into_iter().flatten() {
            match fs::remove_file(path) {
                Err(e) if e.kind() == io::ErrorKind::NotFound => (),
                r => r?,
            }
        }
        Ok(())
    }
}
pub fn write(path: Option<&Path>, value: &impl serde::Serialize) -> io::Result<()> {
    if let Some(path) = path {
        let mut f = NamedTempFile::new_in(path.parent().unwrap())?;
        serde_json::to_writer_pretty(f.as_file_mut(), value)?;
        f.write_all(b"\n")?;
        f.flush()?;
        f.persist(path).map_err(|e| e.error)?;
    }
    Ok(())
}

// The tagged helper opens human and advisory output in platform text mode.
#[cfg(windows)]
struct WindowsText<'a>(&'a mut dyn Write);

#[cfg(windows)]
impl Write for WindowsText<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        for part in bytes.split_inclusive(|&b| b == b'\n') {
            if let Some(line) = part.strip_suffix(b"\n") {
                self.0.write_all(line)?;
                self.0.write_all(b"\r\n")?;
            } else {
                self.0.write_all(part)?;
            }
        }
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}

pub fn render(
    path: Option<&Path>,
    out: &mut dyn Write,
    report: impl FnOnce(&mut dyn Write) -> io::Result<()>,
) -> io::Result<()> {
    #[cfg(windows)]
    let report = |writer: &mut dyn Write| report(&mut WindowsText(writer));
    let Some(path) = path else {
        return report(out);
    };
    let mut file = NamedTempFile::new_in(path.parent().unwrap())?;
    // Render once. The terminal and the archived operator report receive
    // identical text, including audit sections and control-character escapes.
    {
        let mut writer = io::BufWriter::new(file.as_file_mut());
        report(&mut writer)?;
        writer.flush()?;
    }
    file.as_file_mut().rewind()?;
    io::copy(file.as_file_mut(), out)?;
    file.persist(path).map_err(|e| e.error)?;
    Ok(())
}
