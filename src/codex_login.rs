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
    #[cfg(target_os = "linux")]
    keyring_env: Vec<(&'static str, std::ffi::OsString)>,
}

#[derive(PartialEq, Eq)]
struct Policy {
    store: &'static str,
    restrictions: Vec<String>,
}

#[cfg(target_os = "linux")]
fn keyring_environment(repo: &Repository) -> Vec<(&'static str, std::ffi::OsString)> {
    use std::os::unix::fs::FileTypeExt;
    use std::sync::LazyLock;
    // Secret Service accepts one external Unix socket, optionally followed by its bus GUID.
    static ADDRESS: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r"^unix:path=([^,;%]+)(,guid=[a-fA-F0-9]+)?$").unwrap());
    let resolve = |path: &Path| crate::codex_provider::check_ancestry(repo, path, |_| Ok(())).ok();
    let mut values = Vec::new();
    let socket_address = |address: String| {
        let parts = ADDRESS.captures(&address)?;
        let socket = resolve(Path::new(&parts[1]))?;
        if !socket.metadata().ok()?.file_type().is_socket() {
            return None;
        }
        let path = socket.to_str().filter(|p| !p.contains([',', ';', '%']))?;
        let guid = parts.get(2).map_or("", |m| m.as_str());
        Some(format!("unix:path={path}{guid}"))
    };
    if let Some(address) = std::env::var("DBUS_SESSION_BUS_ADDRESS")
        .ok()
        .and_then(socket_address)
    {
        values.push(("DBUS_SESSION_BUS_ADDRESS", address.into()));
    }
    if let Some(dir) = std::env::var_os("XDG_RUNTIME_DIR")
        .and_then(|p| resolve(Path::new(&p)))
        .filter(|p| p.is_dir())
    {
        values.push(("XDG_RUNTIME_DIR", dir.into_os_string()));
    }
    values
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
            #[cfg(target_os = "linux")]
            keyring_env: Vec::new(),
        };
        let original = source.join("auth.json");
        repo.require_external(&original)?;
        // Codex owns keyring lookup, auto's file fallback and the ephemeral
        // store. Only file mode reads and links auth.json into our private home.
        if login.policy.store != "file" {
            #[cfg(target_os = "linux")]
            if matches!(login.policy.store, "keyring" | "auto") {
                login.keyring_env = keyring_environment(repo);
            }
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

    pub fn check_instruction_isolation(&self) -> Result<(), super::Failure> {
        // Ordinary exec reloads global AGENTS.md on each model request. A file
        // existence check at launch cannot isolate a credential-bound profile.
        if self.policy.store != "file" {
            eprintln!(
                "Codex exec cannot isolate personal instructions with the {} credential store. Use an explicitly selected review provider or a file-backed review login.",
                self.policy.store
            );
            return Err(super::Failure::new(
                "profile_instruction_isolation_unavailable",
            ));
        }
        Ok(())
    }

    pub fn configure_exec(&self, cmd: &mut Command) {
        if self.policy.store != "file" {
            // The keyring key derives from canonical CODEX_HOME. All capability
            // probes and the workspace, state and logs retain their private roots.
            cmd.env("CODEX_HOME", &self.source);
        }
        #[cfg(target_os = "linux")]
        cmd.envs(self.keyring_env.iter().map(|(name, value)| (*name, value)));
        cmd.args([
            "-c",
            &format!("cli_auth_credentials_store=\"{}\"", self.policy.store),
        ]);
        for restriction in &self.policy.restrictions {
            cmd.args(["-c", restriction]);
        }
    }

    pub fn verify(&self, repo: &Repository) -> io::Result<()> {
        #[cfg(target_os = "linux")]
        if matches!(self.policy.store, "keyring" | "auto")
            && keyring_environment(repo) != self.keyring_env
        {
            return Err(io::Error::other(
                "Codex keyring session changed during review",
            ));
        }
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
