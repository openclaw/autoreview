use crate::{commit::Repository, engine};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::env;
use std::ffi::OsString;
use std::fs::File;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

// OpenClaw owns environment interpolation, file includes and external auth.
// Retain its trusted host inputs without forwarding interpreter startup hooks.
const PATH_KEYS: &[&str] = &[
    "HOME",
    "USERPROFILE",
    "SHELL",
    "OPENCLAW_HOME",
    "OPENCLAW_STATE_DIR",
    "OPENCLAW_CONFIG_PATH",
    "OPENCLAW_OAUTH_DIR",
    "CODEX_HOME",
    "CLAUDE_CONFIG_DIR",
    "PI_CODING_AGENT_DIR",
    "XDG_CONFIG_HOME",
    "XDG_DATA_HOME",
    "XDG_CACHE_HOME",
    "XDG_RUNTIME_DIR",
    "NODE_EXTRA_CA_CERTS",
    "SSL_CERT_FILE",
    "CURL_CA_BUNDLE",
    "REQUESTS_CA_BUNDLE",
    "CODEX_CA_CERTIFICATE",
    "AWS_CONFIG_FILE",
    "AWS_CONTAINER_AUTHORIZATION_TOKEN_FILE",
    "AWS_SHARED_CREDENTIALS_FILE",
    "AWS_WEB_IDENTITY_TOKEN_FILE",
    "GOOGLE_APPLICATION_CREDENTIALS",
];
fn startup(key: &str) -> bool {
    matches!(
        key,
        "PATH"
            | "TMPDIR"
            | "TMP"
            | "TEMP"
            | "ENV"
            | "BASH_ENV"
            | "KSH_ENV"
            | "BASHOPTS"
            | "SHELLOPTS"
            | "IFS"
            | "CDPATH"
            | "ZDOTDIR"
            | "FPATH"
            | "PS4"
            | "PROMPT_COMMAND"
            | "GCONV_PATH"
            | "GLIBC_TUNABLES"
            | "JAVA_TOOL_OPTIONS"
            | "JDK_JAVA_OPTIONS"
            | "_JAVA_OPTIONS"
            | "JAVA_OPTS"
            | "DOTNET_STARTUP_HOOKS"
            | "DOTNET_ADDITIONAL_DEPS"
            | "SSLKEYLOGFILE"
            | "OPENCODE_CONFIG"
            | "OPENCODE_PERMISSION"
            | "OPENCODE_AUTO_SHARE"
            | "COPILOT_ALLOW_ALL"
    ) || [
        "LD_",
        "DYLD_",
        "NODE_",
        "BUN_",
        "PYTHON",
        "RUBY",
        "PERL",
        "GIT_",
        "BASH_FUNC_",
        "NPM_CONFIG_",
        "PNPM_",
    ]
    .iter()
    .any(|p| key.starts_with(p))
}

#[derive(PartialEq, Eq)]
struct Source {
    real: PathBuf,
    digest: [u8; 32],
}

fn read_config(
    repo: &Repository,
    path: &Path,
    roots: &[PathBuf],
    remaining: usize,
) -> io::Result<(Source, Vec<u8>)> {
    repo.require_external(path)?;
    let real = path.canonicalize()?;
    if !roots.iter().any(|root| real.starts_with(root)) || !real.is_file() {
        return Err(io::Error::other(
            "OpenClaw config must use regular files in trusted external roots",
        ));
    }
    let mut bytes = Vec::new();
    File::open(&real)?
        .take(remaining as u64 + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() > remaining {
        return Err(io::Error::other(
            "OpenClaw config graph exceeds its byte limit",
        ));
    }
    Ok((
        Source {
            real,
            digest: Sha256::digest(&bytes).into(),
        },
        bytes,
    ))
}
fn normalize_absolute(path: &Path) -> PathBuf {
    let mut result = PathBuf::new();
    for part in path.components() {
        if part == std::path::Component::ParentDir {
            result.pop();
        } else {
            result.push(part.as_os_str());
        }
    }
    result
}
fn graph(
    repo: &Repository,
    source: &Path,
    roots: &[PathBuf],
) -> io::Result<BTreeMap<PathBuf, Source>> {
    let mut queue = vec![(source.to_owned(), 0)];
    let mut result = BTreeMap::new();
    let mut remaining = 16 * 1024 * 1024;
    while let Some((path, depth)) = queue.pop() {
        if result.contains_key(&path) {
            continue;
        }
        if depth > 10 || result.len() >= 1024 {
            return Err(io::Error::other(
                "OpenClaw include graph exceeds its budget",
            ));
        }
        let budget = if depth == 0 {
            remaining
        } else {
            remaining.min(2 * 1024 * 1024)
        };
        let (source, bytes) = read_config(repo, &path, roots, budget)?;
        remaining -= bytes.len();
        let raw = std::str::from_utf8(&bytes)
            .map_err(|_| io::Error::other("invalid OpenClaw config encoding"))?;
        let document = json5::from_str::<Value>(raw)
            .map_err(|_| io::Error::other("invalid OpenClaw JSON5 config"))?;
        let mut nodes = vec![&document];
        while let Some(node) = nodes.pop() {
            if let Some(obj) = node.as_object() {
                for (key, value) in obj {
                    if key != "$include" {
                        nodes.push(value);
                        continue;
                    }
                    let paths = value
                        .as_array()
                        .map(Vec::as_slice)
                        .unwrap_or_else(|| std::slice::from_ref(value));
                    for item in paths {
                        let relative = item
                            .as_str()
                            .ok_or_else(|| io::Error::other("invalid OpenClaw include path"))?;
                        queue.push((
                            normalize_absolute(&path.parent().unwrap().join(relative)),
                            depth + 1,
                        ));
                    }
                }
            } else if let Some(array) = node.as_array() {
                nodes.extend(array);
            }
        }
        result.insert(path, source);
    }
    Ok(result)
}

pub struct Context {
    path: Option<PathBuf>,
    roots: Vec<PathBuf>,
    sources: BTreeMap<PathBuf, Source>,
    environment: Vec<(OsString, OsString)>,
}
impl Context {
    pub fn new(repo: &Repository, explicit: Option<&Path>) -> io::Result<Self> {
        let mut ctx = Self {
            path: None,
            roots: vec![],
            sources: BTreeMap::new(),
            environment: vec![],
        };
        for (k, v) in env::vars_os() {
            let Some(name) = k.to_str() else { continue };
            if name == "OPENCLAW_CONFIG_PATH" {
                continue;
            }
            if PATH_KEYS.contains(&name) {
                if v.is_empty() || repo.require_external(Path::new(&v)).is_err() {
                    continue;
                }
            } else if matches!(name, "SSL_CERT_DIR" | "OPENCLAW_INCLUDE_ROOTS") {
                let paths: Vec<_> = env::split_paths(&v).collect();
                if paths.is_empty() || paths.iter().any(|p| repo.require_external(p).is_err()) {
                    continue;
                }
                if name == "OPENCLAW_INCLUDE_ROOTS" {
                    ctx.roots
                        .extend(paths.iter().filter_map(|p| p.canonicalize().ok()));
                }
            } else if startup(&name.to_ascii_uppercase()) {
                continue;
            }
            ctx.environment.push((k, v));
        }
        let ambient = env::var_os("OPENCLAW_CONFIG_PATH")
            .map(PathBuf::from)
            .filter(|p| repo.require_external(p).is_ok());
        if let Some(path) = explicit.or(ambient.as_deref()) {
            ctx.bind(repo, path, explicit.is_some())?;
        }
        Ok(ctx)
    }
    pub fn bound(&self) -> bool {
        self.path.is_some()
    }
    pub fn bind(&mut self, repo: &Repository, path: &Path, required: bool) -> io::Result<()> {
        repo.require_external(path)?;
        if path.try_exists()? {
            let root = path
                .parent()
                .ok_or_else(|| io::Error::other("OpenClaw config has no parent"))?
                .canonicalize()?;
            self.roots.push(root);
            // The operator may select a symlink as the root config. Includes
            // still resolve from its selected directory, under vendor policy.
            let real = path.canonicalize()?;
            self.roots.push(real);
            self.sources = graph(repo, path, &self.roots)?;
        } else if required {
            return Err(io::Error::other("selected OpenClaw config is missing"));
        }
        self.path = Some(path.to_owned());
        Ok(())
    }
    pub fn configure(&self, cmd: &mut Command) {
        cmd.envs(self.environment.iter().map(|(k, v)| (k, v)));
        if let Some(path) = &self.path {
            cmd.env("OPENCLAW_CONFIG_PATH", path);
        }
    }
    pub fn verify(&self, repo: &Repository) -> io::Result<()> {
        if self.sources.is_empty() {
            if let Some(path) = &self.path {
                repo.require_external(path)?;
                if path.try_exists()? {
                    return Err(io::Error::other("OpenClaw config appeared during review"));
                }
            }
        }
        for (path, expected) in &self.sources {
            repo.require_external(path)?;
            if path.canonicalize()? != expected.real || !expected.real.is_file() {
                return Err(io::Error::other("OpenClaw config target changed"));
            }
            let (size, digest) = crate::capture::hash_stream(
                File::open(&expected.real)?.take(16 * 1024 * 1024 + 1),
                |_| {},
            )?;
            if size > 16 * 1024 * 1024 || digest != hex::encode(expected.digest) {
                return Err(io::Error::other("OpenClaw config changed"));
            }
        }
        Ok(())
    }
    pub fn arguments(
        &self,
        cmd: &mut Command,
        policy: &Value,
        workspace: &Path,
        model: &str,
        thinking: &str,
        timeout: Duration,
    ) {
        cmd.args(["agent", "exec", "--message-file", "-", "--config-override"])
            .arg(policy.to_string())
            .arg("--cwd")
            .arg(workspace)
            .args(["--code-mode", "direct", "--json"]);
        if timeout != Duration::MAX {
            cmd.arg("--timeout").arg(
                timeout
                    .as_secs()
                    .saturating_add(u64::from(timeout.subsec_nanos() != 0))
                    .to_string(),
            );
        }
        if let Some(path) = self.path.as_ref().filter(|_| !self.sources.is_empty()) {
            cmd.arg("--config").arg(path);
        }
        if !model.is_empty() {
            cmd.args(["--model", model]);
        }
        if !thinking.is_empty() {
            cmd.args(["--thinking", thinking]);
        }
    }
}
pub fn unset_section(bytes: &[u8], section: &str) -> bool {
    serde_json::from_slice::<Value>(bytes).is_ok_and(|v| {
        v["ok"] == false
            && v["error"]["type"] == "cli_error"
            && v["error"]["message"].as_str().is_some_and(|s| {
                s.starts_with(&format!("Config path is valid but unset: {section}."))
            })
    })
}
pub fn completion(bytes: &[u8], model: &str, models: &mut Vec<String>) -> io::Result<Vec<u8>> {
    let out = engine::openclaw_completion(bytes, (!model.is_empty()).then_some(model))?;
    if let Some(actual) = out["effective_model"].as_str() {
        if !models.iter().any(|s| s == actual) {
            models.push(actual.to_owned());
        }
    }
    let report = crate::result::decode(out["final"].as_str().unwrap())?;
    Ok(serde_json::to_vec(&report)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::fs;

    #[test]
    fn binds_nested_json5_includes_and_a_missing_ambient_config() {
        let directory = tempfile::tempdir().unwrap();
        let repo_root = directory.path().join("repo");
        fs::create_dir(&repo_root).unwrap();
        fs::create_dir(repo_root.join(".git")).unwrap();
        let repo = Repository::open(&repo_root).unwrap();
        let config = directory.path().join("operator.json5");
        let included = directory.path().join("provider.json5");
        let inner = directory.path().join("tools.json");
        fs::write(
            &config,
            "{agents: {defaults: {$include: ['provider.json5']}},}",
        )
        .unwrap();
        fs::write(&included, "{tools: {$include: 'tools.json'}}").unwrap();
        fs::write(&inner, r#"{"allow":["read"]}"#).unwrap();
        let empty = || Context {
            path: None,
            roots: vec![],
            sources: BTreeMap::new(),
            environment: vec![],
        };
        let mut context = empty();
        context.bind(&repo, &config, true).unwrap();
        assert_eq!(context.sources.len(), 3);
        context.verify(&repo).unwrap();
        fs::write(inner, "{}").unwrap();
        assert!(context.verify(&repo).is_err());
        let absent = directory.path().join("missing.json");
        let mut ambient = empty();
        ambient.bind(&repo, &absent, false).unwrap();
        ambient.verify(&repo).unwrap();
        fs::write(absent, "{}").unwrap();
        assert!(ambient.verify(&repo).is_err());
        fs::write(&config, "{tools: {$include: 'repo/inside.json'}}").unwrap();
        fs::write(repo_root.join("inside.json"), "{}").unwrap();
        assert!(empty().bind(&repo, &config, true).is_err());
    }

    #[test]
    fn terminal_authority_and_unset_section_are_independent() {
        let mut models = Vec::new();
        let raw = json!({"ok":true,"status":"ok","model":"fixture","provider":"local",
            "final":"```json\n{\"findings\":[]}\n```"})
        .to_string();
        assert_eq!(
            completion(raw.as_bytes(), "local/fixture", &mut models).unwrap(),
            br#"{"findings":[]}"#
        );
        completion(raw.as_bytes(), "fixture", &mut models).unwrap();
        assert_eq!(models, ["local/fixture"]);
        assert!(completion(raw.as_bytes(), "remote/fixture", &mut models).is_err());
        let error=json!({"ok":false,"error":{"type":"cli_error","message":"Config path is valid but unset: tools. Default applies."}}).to_string();
        assert!(unset_section(error.as_bytes(), "tools"));
        assert!(!unset_section(error.as_bytes(), "agents"));
    }
}
