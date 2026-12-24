use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use tempfile::NamedTempFile;

pub struct Outputs {
    _locks: Vec<OutputLock>,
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
        let json = json.map(|p| checked(p, repo)).transpose()?;
        let status = status.map(|p| checked(p, repo)).transpose()?;
        if let (Some(a), Some(b)) = (&json, &status) {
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
                    "report and status destinations must be distinct",
                ));
            }
        }
        let mut locks = Vec::new();
        for p in [&json, &status].into_iter().flatten().filter(|_| live) {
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
            _locks: locks,
        })
    }
    pub fn clear_status(&self) -> io::Result<()> {
        if let Some(path) = &self.status {
            match fs::remove_file(path) {
                Err(e) if e.kind() == io::ErrorKind::NotFound => (),
                r => r?,
            }
        }
        Ok(())
    }
}
pub fn write(path: Option<&Path>, value: &serde_json::Value) -> io::Result<()> {
    if let Some(path) = path {
        let mut f = NamedTempFile::new_in(path.parent().unwrap())?;
        serde_json::to_writer_pretty(f.as_file_mut(), value)?;
        f.write_all(b"\n")?;
        f.flush()?;
        f.persist(path).map_err(|e| e.error)?;
    }
    Ok(())
}
