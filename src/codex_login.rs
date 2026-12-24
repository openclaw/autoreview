use crate::commit::Repository;
use serde_json::Value;
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::Command;

pub struct Login {
    source: PathBuf,
    linked: bool,
    policy: Policy,
}

#[derive(PartialEq, Eq)]
struct Policy {
    store: &'static str,
    restrictions: Vec<String>,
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

pub(crate) fn read_config(repo: &Repository, source: &Path) -> io::Result<toml::Table> {
    let path = source.join("config.toml");
    repo.require_external(&path)?;
    let resolved = match path.canonicalize() {
        Ok(path) => path,
        Err(e) if e.kind() == io::ErrorKind::NotFound && !path.is_symlink() => {
            return Ok(toml::Table::new());
        }
        Err(e) => return Err(e),
    };
    repo.require_external(&resolved)?;
    let Some(data) = contents(&resolved, 4 * 1024 * 1024)? else {
        return Ok(toml::Table::new());
    };
    // Parsing errors can contain original TOML. Return only a stable diagnosis.
    std::str::from_utf8(&data)
        .ok()
        .and_then(|t| toml::from_str(t).ok())
        .ok_or_else(|| io::Error::other("invalid external Codex configuration"))
}

fn policy(config: &toml::Table) -> io::Result<Policy> {
    let store = match config
        .get("cli_auth_credentials_store")
        .map(toml::Value::as_str)
    {
        None | Some(Some("file")) => "file",
        Some(Some("keyring")) => "keyring",
        Some(Some("auto")) => "auto",
        Some(Some("ephemeral")) => "ephemeral",
        _ => return Err(io::Error::other("invalid Codex credential store")),
    };
    Ok(Policy {
        store,
        restrictions: constraints(config)?,
    })
}

pub(crate) fn constraints(config: &toml::Table) -> io::Result<Vec<String>> {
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

impl Login {
    pub fn stage(
        repo: &Repository,
        source: &Path,
        private_home: &Path,
        config: &toml::Table,
    ) -> io::Result<Self> {
        let mut login = Self {
            source: source.to_owned(),
            policy: policy(config)?,
            linked: false,
        };
        let original = source.join("auth.json");
        repo.require_external(&original)?;
        // Codex owns keyring lookup, auto's file fallback and the ephemeral
        // store. Only file mode reads and links auth.json into our private home.
        if login.policy.store != "file" {
            return Ok(login);
        }
        login.linked = match fs::symlink_metadata(&original) {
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
        Ok(login)
    }

    pub fn allows_execution_without_key(&self) -> bool {
        self.linked || self.policy.store != "file"
    }

    pub fn configure_exec(&self, cmd: &mut Command) {
        if self.policy.store != "file" {
            // The keyring key derives from canonical CODEX_HOME. All capability
            // probes and the workspace, state and logs retain their private roots.
            cmd.env("CODEX_HOME", &self.source);
        }
        cmd.args([
            "-c",
            &format!("cli_auth_credentials_store=\"{}\"", self.policy.store),
        ]);
        for restriction in &self.policy.restrictions {
            cmd.args(["-c", restriction]);
        }
    }

    pub fn verify(&self, repo: &Repository) -> io::Result<()> {
        // Codex derives keyring namespaces from the resolved home. A directory
        // replaced by a symlink can select another account under identical TOML.
        if self.policy.store != "file" && self.source.canonicalize()? != self.source {
            return Err(io::Error::other(
                "Codex credential namespace changed during review",
            ));
        }
        // A refresh intentionally changes auth.json, including its inode.
        // The operator's login constraints still bind each admitted attempt.
        if policy(&read_config(repo, &self.source)?)? != self.policy {
            return Err(io::Error::other("Codex login policy changed during review"));
        }
        let original = self.source.join("auth.json");
        repo.require_external(&original)?;
        if self.policy.store != "file" {
            return Ok(());
        }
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

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn same_policy_cannot_redirect_keyring_namespace() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path().canonicalize().unwrap();
        let workspace = base.join("repo");
        assert!(
            Command::new("git")
                .args(["init", "-q", "--template="])
                .arg(&workspace)
                .status()
                .unwrap()
                .success()
        );
        let repo = Repository::open(&workspace).unwrap();
        let source = base.join("operator");
        let moved = base.join("moved");
        fs::create_dir(&source).unwrap();
        fs::write(
            source.join("config.toml"),
            "cli_auth_credentials_store='keyring'\n",
        )
        .unwrap();
        let config = read_config(&repo, &source).unwrap();
        let login = Login::stage(&repo, &source, &base.join("private"), &config).unwrap();
        login.verify(&repo).unwrap();
        fs::rename(&source, &moved).unwrap();
        std::os::unix::fs::symlink(&moved, &source).unwrap();
        assert_eq!(
            login.verify(&repo).unwrap_err().to_string(),
            "Codex credential namespace changed during review"
        );
    }
}
