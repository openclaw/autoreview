use crate::commit::Repository;
use serde_json::Value;
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

pub struct FileLogin {
    source: PathBuf,
    pub linked: bool,
    pub restrictions: Vec<String>,
}

fn contents(path: &Path, limit: u64) -> io::Result<Option<Vec<u8>>> {
    let mut open = fs::OpenOptions::new();
    open.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        open.custom_flags(
            (rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK).bits() as i32,
        );
    }
    let file = match open.open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    if !file.metadata()?.is_file() {
        return Err(io::Error::other("Codex profile requires regular files"));
    }
    let mut data = Vec::new();
    file.take(limit + 1).read_to_end(&mut data)?;
    if data.len() as u64 > limit {
        return Err(io::Error::other(
            "Codex profile file exceeds its input limit",
        ));
    }
    Ok(Some(data))
}

fn restrictions(repo: &Repository, source: &Path) -> io::Result<Vec<String>> {
    let path = source.join("config.toml");
    repo.require_external(&path)?;
    let resolved = match path.canonicalize() {
        Ok(path) => path,
        Err(e) if e.kind() == io::ErrorKind::NotFound && !path.is_symlink() => {
            return Ok(Vec::new());
        }
        Err(e) => return Err(e),
    };
    repo.require_external(&resolved)?;
    let Some(data) = contents(&resolved, 4 * 1024 * 1024)? else {
        return Ok(Vec::new());
    };
    // Parsing errors can contain original TOML. Return only a stable diagnosis.
    let config: toml::Table = std::str::from_utf8(&data)
        .ok()
        .and_then(|t| toml::from_str(t).ok())
        .ok_or_else(|| io::Error::other("invalid external Codex login configuration"))?;
    if config
        .get("cli_auth_credentials_store")
        .is_some_and(|v| v.as_str() != Some("file"))
    {
        return Err(io::Error::other(
            "native Codex login currently supports the file credential store",
        ));
    }
    let mut result = Vec::new();
    if let Some(value) = config.get("forced_login_method") {
        let mode = value
            .as_str()
            .filter(|m| matches!(*m, "api" | "chatgpt"))
            .ok_or_else(|| io::Error::other("invalid Codex forced login method"))?;
        result.push(format!("forced_login_method=\"{mode}\""));
    }
    if let Some(value) = config.get("forced_chatgpt_workspace_id") {
        let ids: Vec<&str> = match value {
            toml::Value::String(id) => vec![id.as_str()],
            toml::Value::Array(ids) => ids.iter().filter_map(toml::Value::as_str).collect(),
            _ => return Err(io::Error::other("invalid Codex workspace restriction")),
        };
        let normalized: Vec<_> = ids
            .into_iter()
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .collect();
        if !normalized.is_empty() {
            let value = if value.is_str() {
                serde_json::to_string(normalized[0])?
            } else {
                serde_json::to_string(&normalized)?
            };
            result.push(format!("forced_chatgpt_workspace_id={value}"));
        }
    }
    Ok(result)
}

impl FileLogin {
    pub fn stage(repo: &Repository, source: &Path, private_home: &Path) -> io::Result<Self> {
        let restrictions = restrictions(repo, source)?;
        let original = source.join("auth.json");
        repo.require_external(&original)?;
        let linked = match fs::symlink_metadata(&original) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => false,
            Err(e) => return Err(e),
            Ok(meta) => {
                if !meta.file_type().is_file() {
                    return Err(io::Error::other(
                        "Codex auth.json must be a regular external file",
                    ));
                }
                let data = contents(&original, 1_000_000)?
                    .ok_or_else(|| io::Error::other("Codex login source changed"))?;
                if !serde_json::from_slice::<Value>(&data).is_ok_and(|v| v.is_object()) {
                    return Err(io::Error::other("invalid Codex auth.json"));
                }
                // Codex locks the resolved destination and atomically replaces
                // it on refresh. Copying it would lose the operator's new login.
                let target = private_home.join("auth.json");
                #[cfg(unix)]
                let link = std::os::unix::fs::symlink(&original, target);
                #[cfg(windows)]
                let link = std::os::windows::fs::symlink_file(&original, target);
                link.map_err(|e| {
                    io::Error::other(format!(
                        "unable to isolate Codex file login with a symbolic link ({:?})",
                        e.kind()
                    ))
                })?;
                true
            }
        };
        Ok(Self {
            source: source.to_owned(),
            linked,
            restrictions,
        })
    }

    pub fn verify(&self, repo: &Repository) -> io::Result<()> {
        // A refresh intentionally changes auth.json, including its inode.
        // The operator's login constraints still bind each admitted attempt.
        if restrictions(repo, &self.source)? != self.restrictions {
            return Err(io::Error::other("Codex login policy changed during review"));
        }
        let original = self.source.join("auth.json");
        repo.require_external(&original)?;
        let valid = match fs::symlink_metadata(original) {
            Ok(meta) => self.linked && meta.file_type().is_file(),
            Err(e) if e.kind() == io::ErrorKind::NotFound => !self.linked,
            Err(e) => return Err(e),
        };
        if !valid {
            return Err(io::Error::other("Codex login source changed"));
        }
        Ok(())
    }
}
