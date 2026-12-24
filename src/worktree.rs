use crate::commit::Repository;
use same_file::Handle;
use sha2::{Digest, Sha256};
use std::fs;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::{self, Read};
use std::path::{Component, Path, PathBuf};

pub struct Files {
    pub paths: Vec<u8>,
    pub boundaries: [u8; 32],
}

// A registered child has independent source and index state. Bind its
// membership to the two-way administrative links so a stale registration
// or an unrelated nested repository cannot hide files from the review.
impl Files {
    pub fn from_git(repo: &Repository, raw: Vec<u8>) -> io::Result<Self> {
        if !raw.windows(2).any(|s| s == b"/\0") {
            return Ok(Self {
                paths: raw,
                boundaries: [0; 32],
            });
        }
        let path = |args: &[&str]| -> io::Result<PathBuf> {
            let bytes = repo.read(args, 32768)?;
            let p = std::str::from_utf8(&bytes).map_err(io::Error::other)?;
            repo.root
                .join(p.trim_end_matches(['\r', '\n']))
                .canonicalize()
        };
        let common = path(&["rev-parse", "--path-format=absolute", "--git-common-dir"])?;
        let list = repo.read(&["worktree", "list", "--porcelain", "-z"], 4_000_000)?;
        let registered = std::str::from_utf8(&list)
            .map_err(io::Error::other)?
            .split('\0')
            .filter_map(|s| s.strip_prefix("worktree "))
            .filter_map(|s| Path::new(s).canonicalize().ok())
            .collect::<std::collections::BTreeSet<_>>();
        let mut paths = Vec::with_capacity(raw.len());
        let mut boundaries = Sha256::new();
        for entry in raw.split(|b| *b == 0).filter(|e| !e.is_empty()) {
            let Some(dir) = entry.strip_suffix(b"/") else {
                paths.extend_from_slice(entry);
                paths.push(0);
                continue;
            };
            let rel = std::str::from_utf8(dir).map_err(io::Error::other)?;
            if !Path::new(rel)
                .components()
                .all(|c| matches!(c, Component::Normal(_)))
            {
                return Err(io::Error::other("invalid nested worktree path"));
            }
            let child = repo.root.join(rel);
            let root = child.canonicalize()?;
            if !registered.contains(&root) || !root.starts_with(&repo.root) || root == repo.root {
                return Err(io::Error::other(
                    "unregistered nested repository outside native admission",
                ));
            }
            let mut at = repo.root.clone();
            for part in Path::new(rel).components() {
                at.push(part);
                if !at.symlink_metadata()?.is_dir() || at.canonicalize()? != at {
                    return Err(io::Error::other("linked nested worktree path"));
                }
                bind_handle(&mut boundaries, &Handle::from_path(&at)?);
            }
            let pointer = root.join(".git");
            let locator = control_file(&pointer, &mut boundaries)?;
            let admin = root
                .join(
                    locator
                        .strip_prefix("gitdir: ")
                        .ok_or_else(|| io::Error::other("invalid worktree pointer"))?,
                )
                .canonicalize()?;
            if admin.parent() != Some(common.join("worktrees").as_path()) {
                return Err(io::Error::other("nested worktree has a different registry"));
            }
            bind_handle(&mut boundaries, &Handle::from_path(&admin)?);
            let shared = control_file(&admin.join("commondir"), &mut boundaries)?;
            let back = control_file(&admin.join("gitdir"), &mut boundaries)?;
            if admin.join(shared).canonicalize()? != common
                || admin.join(back).canonicalize()? != pointer
            {
                return Err(io::Error::other("nested worktree registration changed"));
            }
            boundaries.update((dir.len() as u64).to_le_bytes());
            boundaries.update(dir);
        }
        Ok(Self {
            paths,
            boundaries: boundaries.finalize().into(),
        })
    }
}

fn bind_handle(digest: &mut Sha256, handle: &Handle) {
    let mut identity = DefaultHasher::new();
    handle.hash(&mut identity);
    digest.update(identity.finish().to_le_bytes());
}

fn control_file(path: &Path, digest: &mut Sha256) -> io::Result<String> {
    if !path.symlink_metadata()?.is_file() || path.canonicalize()? != path {
        return Err(io::Error::other("invalid worktree administrative file"));
    }
    let file = fs::File::open(path)?;
    let identity = Handle::from_file(file.try_clone()?)?;
    let before = file.metadata()?;
    let mut bytes = Vec::new();
    (&file).take(32769).read_to_end(&mut bytes)?;
    if bytes.len() > 32768
        || before.len() != bytes.len() as u64
        || before.modified()? != file.metadata()?.modified()?
        || Handle::from_path(path)? != identity
    {
        return Err(io::Error::other("worktree administrative file changed"));
    }
    bind_handle(digest, &identity);
    digest.update((bytes.len() as u64).to_le_bytes());
    digest.update(&bytes);
    let text = String::from_utf8(bytes).map_err(io::Error::other)?;
    Ok(text.trim_end_matches(['\r', '\n']).to_owned())
}
