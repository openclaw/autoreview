use crate::commit::Repository;
use std::env;
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

const CONTEXT: [&str; 3] = [
    "model_context_window",
    "model_auto_compact_token_limit",
    "model_auto_compact_token_limit_scope",
];

fn invalid(detail: &'static str) -> io::Error {
    io::Error::other(format!("Codex inference configuration refused: {detail}"))
}

fn identifier(value: &str) -> bool {
    !value.is_empty()
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

pub fn selector(settings: &[String]) -> io::Result<Option<&str>> {
    let mut selected = None;
    for s in settings {
        let Some(value) = s.strip_prefix("model_provider=") else {
            continue;
        };
        let id = value
            .strip_prefix('"')
            .and_then(|v| v.strip_suffix('"'))
            .or_else(|| value.strip_prefix('\'').and_then(|v| v.strip_suffix('\'')))
            .unwrap_or(value);
        if !identifier(id) || selected.replace(id).is_some() {
            return Err(invalid("select one bare or quoted provider identifier"));
        }
    }
    if selected.is_some()
        && settings.iter().any(|s| {
            s.split_once('=')
                .is_some_and(|(key, _)| CONTEXT.contains(&key))
        })
    {
        return Err(invalid(
            "context overrides would split the selected inference route",
        ));
    }
    Ok(selected)
}

fn endpoint(value: &str) -> io::Result<url::Url> {
    let bad =
        || invalid("provider base URL requires absolute HTTPS without userinfo, query or fragment");
    let (scheme, rest) = value.split_once("://").ok_or_else(bad)?;
    let authority = rest.split('/').next().ok_or_else(bad)?;
    if !scheme.eq_ignore_ascii_case("https")
        || authority.is_empty()
        || authority.contains('@')
        || authority.ends_with(':')
        || value
            .chars()
            .any(|c| c.is_control() || c.is_whitespace() || matches!(c, '\\' | '?' | '#'))
        || value.as_bytes().iter().enumerate().any(|(i, &b)| {
            b == b'%'
                && !value
                    .as_bytes()
                    .get(i + 1..i + 3)
                    .is_some_and(|p| p.iter().all(u8::is_ascii_hexdigit))
        })
    {
        return Err(bad());
    }
    let url = url::Url::parse(value).map_err(|_| bad())?;
    if url.host().is_none() || url.port() == Some(0) {
        return Err(bad());
    }
    Ok(url)
}

// Resolve every link in the external path, including intermediate spellings.
// The final target alone cannot establish whether the candidate controls a hop.
fn external(repo: &Repository, path: &Path, directory: bool) -> io::Result<PathBuf> {
    if !path.is_absolute() {
        return Err(invalid("route paths must resolve outside the candidate"));
    }
    let resolved = path
        .canonicalize()
        .map_err(|_| invalid("external route path is unavailable"))?;
    let mut pending = vec![path.to_path_buf()];
    let mut seen = std::collections::HashSet::new();
    while let Some(next) = pending.pop() {
        for ancestor in next.ancestors() {
            if !seen.insert(ancestor.to_owned()) {
                continue;
            }
            if ancestor.starts_with(&repo.root) || ancestor.canonicalize()?.starts_with(&repo.root)
            {
                return Err(invalid("route path crosses the reviewed repository"));
            }
            if ancestor.symlink_metadata()?.is_symlink() {
                let target = ancestor.read_link()?;
                pending.push(ancestor.parent().unwrap_or(ancestor).join(target));
            }
        }
    }
    if if directory {
        !resolved.is_dir()
    } else {
        !resolved.is_file()
    } {
        return Err(invalid("invalid route file or directory"));
    }
    Ok(resolved)
}

fn path_setting(
    repo: &Repository,
    source: &Path,
    value: &str,
    directory: bool,
) -> io::Result<PathBuf> {
    if value.is_empty() {
        return Err(invalid("empty route path"));
    }
    let path = if value == "~" || value.starts_with("~/") {
        let home = env::home_dir().ok_or_else(|| invalid("missing external home directory"))?;
        home.join(value.strip_prefix("~/").unwrap_or(""))
    } else {
        source.join(value)
    };
    external(repo, &path, directory)
}

fn literal(v: &toml::Value) -> io::Result<String> {
    match v {
        toml::Value::String(s) => Ok(serde_json::to_string(s)?),
        toml::Value::Integer(n) => Ok(n.to_string()),
        toml::Value::Boolean(b) => Ok(b.to_string()),
        toml::Value::Float(n) if n.is_finite() => Ok(format!("{n:?}")),
        toml::Value::Array(items) => Ok(format!(
            "[{}]",
            items
                .iter()
                .map(literal)
                .collect::<io::Result<Vec<_>>>()?
                .join(",")
        )),
        _ => Err(invalid("unsupported route setting type")),
    }
}

fn private_file(path: &Path, bytes: &[u8], executable: bool) -> io::Result<()> {
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(if executable { 0o700 } else { 0o600 });
    }
    #[cfg(windows)]
    let _ = executable;
    options.open(path)?.write_all(bytes)
}

// Codex owns the command invocation, refresh policy and stream idle deadline.
// Only the selected provider's inference settings cross into the private home.
pub struct Route {
    pub flags: Vec<String>,
}

impl Route {
    pub fn stage(
        repo: &Repository,
        source: &Path,
        runtime: &Path,
        id: &str,
        config: &toml::Table,
    ) -> io::Result<Self> {
        if config.get("model_provider").and_then(toml::Value::as_str) != Some(id)
            || matches!(
                id,
                "openai" | "ollama" | "lmstudio" | "amazon-bedrock" | "amazon-bedrock-runtime"
            )
            || config.contains_key("profile")
            || config.contains_key("openai_base_url")
        {
            return Err(invalid(
                "selected provider must match one distinct operator route",
            ));
        }
        let p = config
            .get("model_providers")
            .and_then(|p| p.get(id))
            .and_then(toml::Value::as_table)
            .ok_or_else(|| invalid("selected provider is missing"))?;
        let prefix = format!("model_providers.{id}.");
        let mut flags = vec![format!("model_provider={}", serde_json::to_string(id)?)];
        for name in CONTEXT {
            if let Some(v) = config.get(name) {
                flags.push(format!("{name}={}", literal(v)?));
            }
        }
        endpoint(
            p.get("base_url")
                .and_then(toml::Value::as_str)
                .ok_or_else(|| invalid("provider base URL is required"))?,
        )?;
        for (key, v) in p {
            let accepted = match key.as_str() {
                "name" | "base_url" => v.is_str(),
                "wire_api" => v.as_str() == Some("responses"),
                "requires_openai_auth" => v.as_bool() == Some(false),
                "supports_websockets" => v.is_bool(),
                "stream_idle_timeout_ms" => v.as_integer().is_some_and(|n| n >= 0),
                "auth" => continue,
                _ => false,
            };
            if !accepted {
                return Err(invalid("unsupported provider field or value"));
            }
            flags.push(format!("{prefix}{key}={}", literal(v)?));
        }
        let auth = p
            .get("auth")
            .and_then(toml::Value::as_table)
            .ok_or_else(|| invalid("selected route requires command authentication"))?;
        for (key, value) in auth {
            match key.as_str() {
                "command" | "cwd" if value.is_str() => (),
                "args" if value.as_array().is_some_and(Vec::is_empty) => (),
                "timeout_ms" | "refresh_interval_ms"
                    if value
                        .as_integer()
                        .is_some_and(|n| n >= i64::from(key == "timeout_ms")) =>
                {
                    flags.push(format!("{prefix}auth.{key}={}", literal(value)?))
                }
                _ => return Err(invalid("unsupported provider authentication fields")),
            }
        }
        let command = auth
            .get("command")
            .and_then(toml::Value::as_str)
            .ok_or_else(|| invalid("external authentication command is required"))?;
        let command = external(repo, Path::new(command), false)?;
        let cwd = match auth.get("cwd").and_then(toml::Value::as_str) {
            Some(v) => path_setting(repo, source, v, true)?,
            None => external(repo, source, true)?,
        };
        #[cfg(unix)]
        let command = {
            use std::os::unix::fs::PermissionsExt;
            if command.metadata()?.permissions().mode() & 0o111 == 0 {
                return Err(invalid("authentication command is not executable"));
            }
            let home = env::var_os("HOME")
                .ok_or_else(|| invalid("missing external authentication home"))?;
            let home = external(repo, Path::new(&home), true)?;
            let quote = |p: &Path| -> io::Result<String> {
                Ok(format!(
                    "'{}'",
                    p.to_str()
                        .ok_or_else(|| invalid("non-UTF-8 auth path"))?
                        .replace('\'', "'\\''")
                ))
            };
            let wrapper = runtime.join("provider-auth");
            private_file(
                &wrapper,
                format!(
                    "#!/bin/sh\nexport HOME={}\nexec {}\n",
                    quote(&home)?,
                    quote(&command)?
                )
                .as_bytes(),
                true,
            )?;
            wrapper
        };
        for (k, path) in [("command", &command), ("cwd", &cwd)] {
            let path = path
                .to_str()
                .ok_or_else(|| invalid("non-UTF-8 auth path"))?;
            flags.push(format!("{prefix}auth.{k}={}", serde_json::to_string(path)?));
        }
        if let Some(catalogue) = config.get("model_catalog_json") {
            let value = catalogue
                .as_str()
                .ok_or_else(|| invalid("invalid model catalogue path"))?;
            let original = path_setting(repo, source, value, false)?;
            let mut data = Vec::new();
            let limit = 16 * 1024 * 1024;
            fs::File::open(original)?
                .take(limit + 1)
                .read_to_end(&mut data)?;
            if data.len() as u64 > limit {
                return Err(invalid("model catalogue exceeds 16 MiB"));
            }
            let snapshot = runtime.join("model-catalog.json");
            private_file(&snapshot, &data, false)?;
            flags.push(format!(
                "model_catalog_json={}",
                serde_json::to_string(&snapshot)?
            ));
        }
        Ok(Self { flags })
    }
}
