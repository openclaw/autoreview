use process_wrap::std::*;
use serde_json::{Value, json};
use std::env;
use std::fs::{self, File};
use std::io::{self, Read, Seek, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant};
use tempfile::TempDir;

use crate::commit::{Repository, executable};
#[cfg(unix)]
#[path = "amp.rs"]
mod amp;
#[path = "codex_login.rs"]
pub(crate) mod codex_login;

pub struct Failure {
    pub reason: &'static str,
    pub code: Option<i32>,
    pub signal: usize,
    pub timed_out: bool,
    pub codex_route_failure: bool,
}
impl Failure {
    pub fn new(reason: &'static str) -> Self {
        Self {
            reason,
            code: None,
            signal: 0,
            timed_out: reason == "timeout",
            codex_route_failure: false,
        }
    }
}
pub fn signals() -> io::Result<Arc<AtomicUsize>> {
    let signal = Arc::new(AtomicUsize::new(0));
    #[cfg(unix)]
    for s in [
        signal_hook::consts::SIGINT,
        signal_hook::consts::SIGTERM,
        signal_hook::consts::SIGHUP,
    ] {
        signal_hook::flag::register_usize(s, signal.clone(), s as usize)?;
    }
    #[cfg(windows)]
    {
        let copy = signal.clone();
        ctrlc::set_handler(move || copy.store(2, Ordering::Release)).map_err(io::Error::other)?;
    }
    Ok(signal)
}
pub fn interrupted(signal: &AtomicUsize) -> Result<(), Failure> {
    let s = signal.load(Ordering::Acquire);
    if s == 0 {
        Ok(())
    } else {
        Err(Failure {
            signal: s,
            ..Failure::new("interrupted")
        })
    }
}
fn usage(event: Option<&Value>, completed: bool) -> Value {
    let keys = [
        "input_tokens",
        "cached_input_tokens",
        "output_tokens",
        "reasoning_output_tokens",
    ];
    let tokens = event
        .filter(|v| {
            keys.iter().all(|k| v[k].is_u64()) && keys.iter().any(|k| v[k].as_u64() != Some(0))
        })
        .map(|v| {
            Value::Object(
                keys.into_iter()
                    .map(|k| (k.to_owned(), v[k].clone()))
                    .collect(),
            )
        });
    let known = usize::from(tokens.is_some());
    json!({"attempts":1,"reported_attempts":known,"unknown_attempts":1-known,"partial_attempts":usize::from(known==1 && !completed),"complete":known==1 && completed,"tokens":tokens})
}

pub fn add_usage(total: &mut Value, next: &Value) -> Result<(), Failure> {
    if total.is_null() {
        *total = next.clone();
        return Ok(());
    }
    let add = |v: &Value, n: &Value| {
        v.as_u64()
            .unwrap_or(0)
            .checked_add(n.as_u64().unwrap_or(0))
            .map(Value::from)
            .ok_or_else(|| Failure::new("invalid_report"))
    };
    for key in [
        "attempts",
        "reported_attempts",
        "unknown_attempts",
        "partial_attempts",
    ] {
        total[key] = add(&total[key], &next[key])?;
    }
    total["complete"] = Value::from(total["complete"] == true && next["complete"] == true);
    if let Some(tokens) = next["tokens"].as_object() {
        for (key, n) in tokens {
            total["tokens"][key] = add(&total["tokens"][key], n)?;
        }
    }
    Ok(())
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Engine {
    Amp,
    Codex,
    Pi,
    Claude,
    OpenClaw,
}
impl Engine {
    pub fn name(self) -> &'static str {
        match self {
            Self::Amp => "amp",
            Self::Codex => "codex",
            Self::Pi => "pi",
            Self::Claude => "claude",
            Self::OpenClaw => "openclaw",
        }
    }
    pub fn parse(value: &str) -> io::Result<Self> {
        match value {
            "amp" if cfg!(unix) => Ok(Self::Amp),
            "amp" => Err(io::Error::other(
                "amp requires Linux, macOS, or Windows via WSL for private runtime files",
            )),
            "codex" => Ok(Self::Codex),
            "pi" => Ok(Self::Pi),
            "claude" => Ok(Self::Claude),
            "openclaw" if cfg!(unix) => Ok(Self::OpenClaw),
            "openclaw" => Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "native handoff currently requires a POSIX host with private directory permissions",
            )),
            "kimi" => Err(io::Error::other(
                "kimi review is unavailable: its supported CLI prompt mode has no private input channel; refusing to place review content in process arguments",
            )),
            _ => Err(io::Error::other(
                "native review supports codex, pi, claude and POSIX amp or openclaw",
            )),
        }
    }
}

pub struct Settings {
    pub engine: Engine,
    pub model: String,
    pub thinking: String,
    pub fallback: String,
    pub codex_config: Vec<String>,
    pub codex_route: Option<String>,
    pub codex_auth_fallback: bool,
    pub web_search: bool,
    pub stream: bool,
    pub stage_dir: Option<PathBuf>,
    pub claude_rules: Vec<String>,
    pub openclaw_config: Option<PathBuf>,
}

pub struct Runner<'a> {
    runtime: TempDir,
    workspace: PathBuf,
    binary: PathBuf,
    path: std::ffi::OsString,
    settings: &'a Settings,
    images: &'a crate::images::Images,
    profile: Option<PathBuf>,
    codex_features: codex_login::ReviewFeatures,
    proxy_env: Vec<(&'static str, std::ffi::OsString)>,
    trust_env: Vec<(&'static str, std::ffi::OsString)>,
    codex_login: Option<codex_login::Login>,
    codex_provider: Option<crate::codex_provider::Route>,
    pending_codex_provider: Option<crate::codex_provider::Route>,
    first_stage: Option<Box<Value>>,
    openclaw: Option<crate::openclaw::Context>,
    openclaw_policy: Option<Value>,
    provider_keys: Vec<String>,
}
pub const SCHEMA: &str = include_str!("provider-schema.json");
impl Drop for Runner<'_> {
    fn drop(&mut self) {
        // Publish the first attempt's frozen observations only after all
        // attempts, output decisions and owned child cleanup have settled.
        #[cfg(unix)]
        if let (Some(dir), Some(stage)) = (&self.settings.stage_dir, &self.first_stage) {
            let _ = crate::codex_stream::persist(dir, stage);
        }
    }
}
const PI_FLAGS: &[&str] = &[
    "--print",
    "--no-approve",
    "--no-session",
    "--no-context-files",
    "--no-extensions",
    "--no-skills",
    "--no-prompt-templates",
    "--no-themes",
    "--no-tools",
];
const CLAUDE_FLAGS: &[&str] = &[
    "--safe-mode",
    "--setting-sources",
    "user",
    "--strict-mcp-config",
    "--disallowedTools",
    "mcp__*",
];
fn external_profile(
    repo: &Repository,
    key: &str,
    default: &str,
    files: &[&str],
) -> io::Result<Option<PathBuf>> {
    let explicit = env::var_os(key)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);
    let path = explicit.clone().or_else(|| {
        env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
            .map(|p| PathBuf::from(p).join(default))
    });
    let Some(path) = path else {
        return Ok(None);
    };
    repo.require_external(&path)?;
    if !path.try_exists()? && explicit.is_none() {
        return Ok(None);
    }
    if !path.is_dir() {
        return Err(io::Error::other(
            "selected reviewer profile must be an external directory",
        ));
    }
    for f in files {
        repo.require_external(&path.join(f))?;
    }
    Ok(Some(path.canonicalize()?))
}

impl<'a> Runner<'a> {
    pub fn output_redactor(&self) -> io::Result<crate::display::Redactor> {
        let redactor = crate::display::Redactor::from_env()?;
        Ok(match self.settings.engine {
            Engine::Codex => redactor.with_credentials(["CODEX_API_KEY"]),
            Engine::Pi => redactor.with_credentials(
                ["OPENAI_API_KEY", "ANTHROPIC_API_KEY", "GEMINI_API_KEY"]
                    .into_iter()
                    .chain(self.provider_keys.iter().map(String::as_str)),
            ),
            _ => redactor,
        })
    }

    pub fn new(
        repo: &Repository,
        bin: &Path,
        settings: &'a Settings,
        images: &'a crate::images::Images,
    ) -> io::Result<Self> {
        let temp = crate::spool::temp_root(&repo.root)?;
        let mut builder = tempfile::Builder::new();
        builder.prefix("autoreview-engine-");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            builder.permissions(fs::Permissions::from_mode(0o700));
        }
        let runtime = builder.tempdir_in(temp)?;
        let workspace = runtime.path().join("workspace");
        for name in [
            "workspace",
            "home",
            "codex",
            "provider-home",
            "state",
            "log",
            "config",
            "cache",
            "data",
            "tmp",
        ] {
            fs::create_dir(runtime.path().join(name))?;
        }
        fs::write(runtime.path().join("schema.json"), SCHEMA)?;
        let binary = executable(bin, &repo.path, &repo.root)?;
        let profile = match settings.engine {
            Engine::Pi => external_profile(
                repo,
                "PI_CODING_AGENT_DIR",
                ".pi/agent",
                &["settings.json", "auth.json", "models.json"],
            )?,
            Engine::Claude => external_profile(
                repo,
                "CLAUDE_CONFIG_DIR",
                ".claude",
                &["settings.json", ".credentials.json"],
            )?,
            Engine::Codex => external_profile(repo, "CODEX_HOME", ".codex", &["config.toml"])?,
            Engine::OpenClaw | Engine::Amp => None,
        };
        let named = crate::codex_provider::selector(&settings.codex_config)?;
        let mut codex_provider = None;
        let mut codex_login = None;
        let mut codex_features = codex_login::ReviewFeatures::default();
        let proxy_env = crate::proxy::environment()?;
        let trust_env = crate::trust_paths::environment(
            &repo.root,
            matches!(settings.engine, Engine::Codex | Engine::OpenClaw),
        );
        let mut pending_codex_provider = None;
        if let Some(source) = profile
            .as_deref()
            .filter(|_| settings.engine == Engine::Codex)
        {
            if settings.codex_route.is_some() {
                crate::codex_hostname::trusted_config(repo, source)?;
            }
            let config = codex_login::read_config(repo, source)?;
            codex_features = codex_login::ReviewFeatures::read(&config)?;
            let id = match &settings.codex_route {
                Some(host) => Some(crate::codex_hostname::provider(&config, host)?),
                None => named,
            };
            let stage = |id, by_host| {
                crate::codex_provider::Route::stage(
                    repo,
                    source,
                    runtime.path(),
                    id,
                    &config,
                    by_host,
                )
            };
            if let Some(id) = id {
                codex_provider = Some(stage(id, settings.codex_route.is_some())?);
            } else {
                codex_login = Some(codex_login::Login::stage(
                    repo,
                    source,
                    &runtime.path().join("codex"),
                    &config,
                )?);
                // The optional route and login policy come from one snapshot.
                // Invalid optional providers leave the subscription route intact.
                if settings.codex_auth_fallback
                    && !crate::codex_provider::context_override(&settings.codex_config)
                {
                    pending_codex_provider = config
                        .get("model_provider")
                        .and_then(toml::Value::as_str)
                        .and_then(|id| stage(id, false).ok());
                }
            }
        } else if named.is_some() || settings.codex_route.is_some() {
            return Err(io::Error::other(
                "selected Codex provider requires an external configuration",
            ));
        }
        let mut provider_keys = vec![];
        if settings.engine == Engine::Pi {
            for k in env::var("AUTOREVIEW_PROVIDER_ENV_ALLOW")
                .unwrap_or_default()
                .split(',')
                .map(str::trim)
                .filter(|k| !k.is_empty())
            {
                if !k.starts_with(|c: char| c.is_ascii_uppercase())
                    || !k
                        .bytes()
                        .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
                    || ![
                        "API_KEY",
                        "ACCESS_KEY",
                        "AUTH_TOKEN",
                        "ACCESS_TOKEN",
                        "API_TOKEN",
                        "TOKEN",
                        "PAT",
                    ]
                    .iter()
                    .any(|s| k.len() > s.len() && k.ends_with(s))
                {
                    return Err(io::Error::other(
                        "invalid AUTOREVIEW_PROVIDER_ENV_ALLOW credential name",
                    ));
                }
                provider_keys.push(k.to_owned());
            }
        }
        let openclaw = (settings.engine == Engine::OpenClaw)
            .then(|| crate::openclaw::Context::new(repo, settings.openclaw_config.as_deref()))
            .transpose()?;
        Ok(Self {
            openclaw,
            openclaw_policy: None,
            runtime,
            workspace,
            binary,
            path: repo.path.clone(),
            settings,
            images,
            first_stage: None,
            profile,
            codex_features,
            proxy_env,
            trust_env,
            codex_login,
            codex_provider,
            pending_codex_provider,
            provider_keys,
        })
    }

    fn command(&self) -> Command {
        let r = self.runtime.path();
        let mut cmd = Command::new(&self.binary);
        cmd.env_clear()
            .current_dir(&self.workspace)
            .envs(self.trust_env.iter().map(|(key, value)| (*key, value)))
            .env("PATH", &self.path);
        for (key, dir) in [
            ("HOME", "home"),
            ("USERPROFILE", "home"),
            ("CODEX_HOME", "codex"),
            ("XDG_CONFIG_HOME", "config"),
            ("XDG_DATA_HOME", "data"),
            ("XDG_STATE_HOME", "state"),
            ("XDG_CACHE_HOME", "cache"),
            ("TMPDIR", "tmp"),
            ("TMP", "tmp"),
            ("TEMP", "tmp"),
        ] {
            cmd.env(key, r.join(dir));
        }
        for key in ["SystemRoot", "WINDIR", "LANG"] {
            if let Some(v) = env::var_os(key) {
                cmd.env(key, v);
            }
        }
        match self.settings.engine {
            Engine::Codex | Engine::Amp => (),
            Engine::OpenClaw => self.openclaw.as_ref().unwrap().configure(&mut cmd),
            Engine::Pi => {
                cmd.env("PI_OFFLINE", "1").env("PI_SKIP_VERSION_CHECK", "1");
                if let Some(profile) = &self.profile {
                    cmd.env("PI_CODING_AGENT_DIR", profile);
                } else {
                    cmd.env("PI_CODING_AGENT_DIR", r.join("config"));
                }
            }
            Engine::Claude => {
                cmd.env(
                    "CLAUDE_CONFIG_DIR",
                    self.profile.clone().unwrap_or_else(|| r.join("config")),
                )
                .env("CLAUDE_CODE_DISABLE_AUTO_MEMORY", "1")
                .env("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1");
            }
        }
        cmd.stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        cmd
    }
    fn isolation(&self, cmd: &mut Command, web_search: bool) {
        let mut access = r#"{":minimal"="read",":workspace_roots"="read""#.to_owned();
        if cfg!(target_os = "macos") {
            for path in ["/tmp", "/private/tmp", "/var/tmp", "/private/var/tmp"] {
                access.push_str(&format!(",\"{path}{{,/**}}\"=\"deny\""));
            }
        }
        access.push('}');
        for value in [
            "project_doc_max_bytes=0",
            "features.shell_snapshot=false",
            "features.hooks=false",
            "features.plugins=false",
            "skills.include_instructions=false",
            "skills.config=[]",
            "allow_login_shell=false",
            // The Linux sandbox re-exec needs PATH and the isolated HOME.
            // Codex's core allowlist excludes the reviewer's API credential.
            "shell_environment_policy.inherit=\"core\"",
            "shell_environment_policy.experimental_use_profile=false",
            "default_permissions=\"autoreview\"",
        ] {
            cmd.args(["-c", value]);
        }
        // Match the released helper's root CLI option. The selected Codex
        // provider and managed policy determine the available search mode.
        if web_search {
            cmd.arg("--search");
        } else {
            cmd.args(["-c", r#"web_search="disabled""#]);
        }
        cmd.args(["-c", &format!("permissions.autoreview.filesystem={access}")]);
        let quote = |p: &Path| serde_json::to_string(&p.to_string_lossy()).unwrap();
        cmd.args([
            "-c",
            &format!(
                "projects={{{}={{trust_level=\"untrusted\"}}}}",
                quote(&self.workspace)
            ),
        ]);
        for (key, dir) in [("sqlite_home", "state"), ("log_dir", "log")] {
            cmd.args([
                "-c",
                &format!("{key}={}", quote(&self.runtime.path().join(dir))),
            ]);
        }
    }

    fn network_command(&self) -> Command {
        let mut cmd = self.command();
        // Credentialed review and login share the operator's transport. OpenClaw
        // also uses its own configuration environment for interpolation during setup.
        if self.settings.engine == Engine::Codex {
            self.codex_features.configure_transport(&mut cmd);
        }
        cmd.envs(self.proxy_env.iter().map(|(key, value)| (*key, value)));
        cmd
    }

    pub fn verify_config(&self, repo: &Repository) -> io::Result<()> {
        if let Some(source) = self
            .profile
            .as_deref()
            .filter(|_| self.settings.engine == Engine::Codex)
        {
            let config = match &self.codex_login {
                Some(login) => login.verified_config(repo)?,
                None => codex_login::read_config(repo, source)?,
            };
            if codex_login::ReviewFeatures::read(&config)? != self.codex_features {
                return Err(io::Error::other(
                    "Codex review feature settings changed during review",
                ));
            }
        }
        if let Some(context) = &self.openclaw {
            context.verify(repo)?;
        }
        Ok(())
    }

    pub fn activate_codex_fallback(&mut self) -> bool {
        let Some(route) = self.pending_codex_provider.take() else {
            return false;
        };
        self.codex_provider = Some(route);
        self.codex_login = None;
        true
    }

    pub fn prepare_codex_route(&mut self, signal: &AtomicUsize) -> Result<(), Failure> {
        self.select_logged_out_route(signal)?;
        if self
            .codex_login
            .as_ref()
            .is_some_and(codex_login::Login::uses_external_home)
        {
            // Status may select a private provider. Only the surviving keyring route
            // needs the upstream thread-start acknowledgement before review input.
            let home = tempfile::tempdir_in(self.runtime.path())
                .map_err(|_| Failure::new("runtime_error"))?;
            let mut cmd = self.command();
            cmd.env("CODEX_HOME", home.path()).args(["exec", "--help"]);
            let output = supervise(
                cmd,
                self.runtime.path(),
                Duration::from_secs(15),
                signal,
                Output::Plain,
            )?;
            if !String::from_utf8_lossy(&output).lines().any(|line| {
                line.split_ascii_whitespace().next() == Some("--ignore-user-instructions")
            }) {
                eprintln!(
                    "Codex keyring and auto reviews require codex exec --ignore-user-instructions. Select an approved file-backed login or explicitly configure a review provider."
                );
                return Err(Failure::new("codex_home_instructions_unsupported"));
            }
        }
        Ok(())
    }

    fn select_logged_out_route(&mut self, signal: &AtomicUsize) -> Result<(), Failure> {
        if self.pending_codex_provider.is_none() {
            return Ok(());
        }
        let mut cmd = self.network_command();
        self.isolation(&mut cmd, false);
        if let Some(login) = &self.codex_login {
            login.configure_status(&mut cmd);
        }
        cmd.args(["login", "status"]);
        let mut missing = false;
        match supervise(
            cmd,
            self.runtime.path(),
            Duration::from_secs(10),
            signal,
            Output::LoginStatus(&mut missing),
        ) {
            Ok(_) if missing && self.activate_codex_fallback() => {
                eprintln!("Codex is logged out; using the configured provider");
            }
            Err(f) if f.signal != 0 || matches!(f.reason, "process_cleanup" | "process_wait") => {
                return Err(f);
            }
            _ => (),
        }
        Ok(())
    }

    fn policy(&self, timeout: Duration, signal: &AtomicUsize) -> Result<Value, Failure> {
        let mut sections = json!({});
        for name in ["agents", "tools"] {
            let mut cmd = self.command();
            cmd.args(["config", "get", name, "--json"]);
            let bytes = supervise(
                cmd,
                self.runtime.path(),
                timeout,
                signal,
                Output::Config(name),
            )?;
            sections[name] = serde_json::from_slice(&bytes)
                .map_err(|_| Failure::new("invalid_configuration"))?;
        }
        crate::engine::openclaw_policy(sections).map_err(|_| Failure::new("invalid_configuration"))
    }

    pub fn preflight(
        &mut self,
        repo: &Repository,
        signal: &AtomicUsize,
        timeout: Duration,
    ) -> Result<(), Failure> {
        #[cfg(unix)]
        if self.settings.engine == Engine::Amp {
            return self.amp_preflight(signal);
        }
        let mut cmd = self.command();
        // Capability probes run before review admission. An empty Codex
        // home keeps managed-policy lookup and token refresh on the exec path.
        let probe_home = (self.settings.engine == Engine::Codex)
            .then(|| tempfile::tempdir_in(self.runtime.path()))
            .transpose()
            .map_err(|_| Failure::new("runtime_error"))?;
        if let Some(home) = &probe_home {
            cmd.env("CODEX_HOME", home.path());
        }
        cmd.arg("--version");
        let version = supervise(
            cmd,
            self.runtime.path(),
            Duration::from_secs(15),
            signal,
            Output::Plain,
        )?;
        if self.settings.engine == Engine::OpenClaw {
            let mut cmd = self.command();
            cmd.args(["agent", "exec", "--help"]);
            let bytes = supervise(
                cmd,
                self.runtime.path(),
                Duration::from_secs(30),
                signal,
                Output::Plain,
            )?;
            let help = String::from_utf8_lossy(&bytes);
            if [
                "--message-file",
                "--config-override",
                "--cwd",
                "--model",
                "--thinking",
                "--json",
                "--code-mode",
            ]
            .iter()
            .any(|flag| !help.contains(flag))
            {
                return Err(Failure::new("unsupported_cli"));
            }
            if !self.openclaw.as_ref().unwrap().bound() {
                let mut cmd = self.command();
                cmd.args(["config", "file", "--json"]);
                let bytes = supervise(cmd, self.runtime.path(), timeout, signal, Output::Plain)?;
                let value: Value = serde_json::from_slice(&bytes)
                    .map_err(|_| Failure::new("invalid_configuration"))?;
                let path = value["path"]
                    .as_str()
                    .ok_or_else(|| Failure::new("invalid_configuration"))?;
                self.openclaw
                    .as_mut()
                    .unwrap()
                    .bind(repo, Path::new(path), false)
                    .map_err(|_| Failure::new("invalid_configuration"))?;
            }
            self.openclaw_policy = Some(self.policy(timeout, signal)?);
            self.verify_config(repo)
                .map_err(|_| Failure::new("configuration_changed"))?;
            return Ok(());
        }
        if self.settings.engine != Engine::Codex {
            return self.check_print_cli(&version, signal);
        }
        if cfg!(target_os = "linux") {
            let mut cmd = self.command();
            cmd.env("CODEX_HOME", probe_home.as_ref().unwrap().path());
            cmd.args([
                "sandbox",
                "--include-managed-config",
                "--permission-profile",
                "autoreview",
            ]);
            self.isolation(&mut cmd, false);
            cmd.arg("-C")
                .arg(&self.workspace)
                .arg("--")
                .arg(&self.binary)
                .arg("--version");
            supervise(
                cmd,
                self.runtime.path(),
                Duration::from_secs(20),
                signal,
                Output::Plain,
            )?;
        }
        Ok(())
    }

    fn check_print_cli(&self, version: &[u8], signal: &AtomicUsize) -> Result<(), Failure> {
        let parsed = std::str::from_utf8(version).ok().and_then(|v| {
            v.split(|c: char| !c.is_ascii_digit() && c != '.')
                .find_map(|word| {
                    let mut parts = word.split('.');
                    let triple = (
                        parts.next()?.parse::<u64>().ok()?,
                        parts.next()?.parse::<u64>().ok()?,
                        parts.next()?.parse::<u64>().ok()?,
                    );
                    parts.next().is_none().then_some(triple)
                })
        });
        let (minimum, required) = if self.settings.engine == Engine::Pi {
            ((0, 79, 0), PI_FLAGS)
        } else {
            (
                (
                    2,
                    1,
                    if std::iter::once(self.settings.model.as_str())
                        .chain(self.settings.fallback.split(',').map(str::trim))
                        .any(|m| matches!(m, "fable" | "claude-fable-5"))
                    {
                        170
                    } else {
                        169
                    },
                ),
                &[
                    "--safe-mode",
                    "--setting-sources",
                    "--strict-mcp-config",
                    "--disallowedTools",
                    "--tools",
                ][..],
            )
        };
        if parsed.is_none_or(|v| v < minimum) {
            return Err(Failure::new("unsupported_cli"));
        }
        let mut cmd = self.command();
        cmd.arg("--help");
        let output = supervise(
            cmd,
            self.runtime.path(),
            Duration::from_secs(20),
            signal,
            Output::Plain,
        )?;
        let help = String::from_utf8_lossy(&output);
        if required.iter().any(|flag| !help.contains(flag))
            || (self.settings.engine == Engine::Pi && !help.contains("--thinking"))
        {
            return Err(Failure::new("unsupported_cli"));
        }
        Ok(())
    }

    fn run_print_cli(
        &self,
        prompt: &str,
        timeout: Duration,
        signal: &AtomicUsize,
        models: &mut Vec<String>,
    ) -> Result<Vec<u8>, Failure> {
        let mut cmd = self.network_command();
        let settings = self.settings;
        let creds: &[&str] = match settings.engine {
            Engine::Pi => {
                cmd.args(PI_FLAGS);
                if !settings.model.is_empty() {
                    cmd.args(["--model", &settings.model]);
                }
                if !settings.thinking.is_empty() {
                    cmd.args(["--thinking", &settings.thinking]);
                }
                &[
                    "OPENAI_API_KEY",
                    "OPENAI_BASE_URL",
                    "ANTHROPIC_API_KEY",
                    "ANTHROPIC_BASE_URL",
                    "GEMINI_API_KEY",
                ]
            }
            Engine::Claude => {
                if self.profile.is_none()
                    && ![
                        "ANTHROPIC_API_KEY",
                        "ANTHROPIC_AUTH_TOKEN",
                        "CLAUDE_CODE_OAUTH_TOKEN",
                    ]
                    .into_iter()
                    .any(|k| env::var_os(k).is_some_and(|v| !v.is_empty()))
                {
                    return Err(Failure::new("authentication"));
                }
                cmd.args(CLAUDE_FLAGS).args([
                    "--print",
                    "--no-session-persistence",
                    "--output-format",
                    if settings.stream {
                        "stream-json"
                    } else {
                        "json"
                    },
                    "--json-schema",
                    SCHEMA,
                ]);
                if settings.stream {
                    cmd.arg("--verbose");
                }
                let model = if settings.model == "claude-fable-5" {
                    "fable"
                } else {
                    &settings.model
                };
                cmd.args(["--model", model]);
                if !settings.fallback.is_empty() {
                    let models = settings
                        .fallback
                        .split(',')
                        .map(str::trim)
                        .filter(|m| !m.is_empty())
                        .map(|m| if m == "claude-fable-5" { "fable" } else { m })
                        .collect::<Vec<_>>()
                        .join(",");
                    cmd.args(["--fallback-model", &models]);
                }
                if !settings.thinking.is_empty() {
                    cmd.args(["--effort", &settings.thinking]);
                }
                let mut names = Vec::new();
                for rule in &settings.claude_rules {
                    let name = rule.split('(').next().unwrap();
                    if !names.contains(&name) {
                        names.push(name);
                    }
                }
                cmd.args(["--tools", &names.join(",")]);
                if !names.is_empty() {
                    cmd.args(["--allowedTools", &settings.claude_rules.join(",")]);
                }
                &[
                    "ANTHROPIC_API_KEY",
                    "ANTHROPIC_AUTH_TOKEN",
                    "CLAUDE_CODE_OAUTH_TOKEN",
                    "ANTHROPIC_BASE_URL",
                ]
            }
            Engine::OpenClaw => {
                let policy = self
                    .openclaw_policy
                    .as_ref()
                    .ok_or_else(|| Failure::new("invalid_configuration"))?;
                self.openclaw.as_ref().unwrap().arguments(
                    &mut cmd,
                    policy,
                    &self.workspace,
                    &settings.model,
                    &settings.thinking,
                    timeout,
                );
                &[]
            }
            Engine::Codex | Engine::Amp => unreachable!(),
        };
        for key in creds
            .iter()
            .copied()
            .chain(self.provider_keys.iter().map(String::as_str))
        {
            if let Some(value) = env::var_os(key) {
                cmd.env(key, value);
            }
        }
        let mut input = tempfile::tempfile_in(self.runtime.path())
            .map_err(|_| Failure::new("runtime_error"))?;
        input
            .write_all(prompt.as_bytes())
            .and_then(|()| input.rewind())
            .map_err(|_| Failure::new("runtime_error"))?;
        cmd.stdin(input);
        let output = supervise(
            cmd,
            self.runtime.path(),
            timeout,
            signal,
            match (settings.engine, settings.stream) {
                (Engine::OpenClaw, _) => Output::OpenClaw,
                (Engine::Claude, true) => Output::EngineStream("claude"),
                (Engine::Pi, true) => {
                    let sink = self
                        .output_redactor()
                        .and_then(crate::display::StreamSink::new)
                        .map_err(|_| Failure::new("runtime_error"))?;
                    Output::PiStream(sink)
                }
                _ => Output::Plain,
            },
        )
        .map_err(|mut failure| {
            // A reviewer can itself exit 124. Only the supervisor's timeout
            // sets timed_out, even though the released sidecar uses code 124.
            if failure.timed_out {
                failure.reason = "engine_failed";
                failure.code = Some(124);
            } else if failure.reason == "engine_error" && failure.code.is_some() {
                failure.reason = "engine_failed";
            }
            failure
        })?;
        if settings.engine == Engine::OpenClaw {
            return crate::openclaw::completion(&output, &settings.model, models)
                .map_err(|_| Failure::new("invalid_report"));
        }
        let text = std::str::from_utf8(&output).map_err(|_| Failure::new("invalid_report"))?;
        let report = crate::result::decode(text).map_err(|_| Failure::new("invalid_report"))?;
        serde_json::to_vec(&report).map_err(|_| Failure::new("invalid_report"))
    }

    pub fn run(
        &mut self,
        prompt: &str,
        timeout: Duration,
        signal: &AtomicUsize,
        observed_usage: &mut Option<Value>,
        models: &mut Vec<String>,
        model: &str,
    ) -> Result<Vec<u8>, Failure> {
        #[cfg(unix)]
        if self.settings.engine == Engine::Amp {
            return self.run_amp(prompt, timeout, signal);
        }
        if self.settings.engine != Engine::Codex {
            return self.run_print_cli(prompt, timeout, signal, models);
        }
        let key =
            env::var_os("CODEX_API_KEY").filter(|k| !k.is_empty() && self.codex_provider.is_none());
        if key.is_none()
            && self.codex_provider.is_none()
            && self.pending_codex_provider.is_none()
            && !self
                .codex_login
                .as_ref()
                .is_some_and(|login| login.allows_execution_without_key())
        {
            return Err(Failure::new("authentication"));
        }
        let r = self.runtime.path();
        // A later successful turn that omitted its last message must fail.
        // Each invocation gets an empty directory for its terminal payload.
        let result_dir = tempfile::tempdir_in(r).map_err(|_| Failure::new("runtime_error"))?;
        let out = result_dir.path().join("last.json");
        let mut stdin = tempfile::tempfile_in(r).map_err(|_| Failure::new("runtime_error"))?;
        stdin
            .write_all(prompt.as_bytes())
            .and_then(|_| stdin.rewind())
            .map_err(|_| Failure::new("runtime_error"))?;
        let mut cmd = self.network_command();
        if let Some(key) = key {
            cmd.env("CODEX_API_KEY", key);
        }
        cmd.args(["--model", model]);
        for value in self
            .settings
            .codex_config
            .iter()
            .filter(|s| !s.starts_with("model_provider="))
            .chain(self.codex_provider.iter().flat_map(|p| p.flags.iter()))
        {
            cmd.args(["-c", value]);
        }
        cmd.args([
            "-c",
            &format!(
                "model_reasoning_effort={}",
                serde_json::to_string(&self.settings.thinking).unwrap()
            ),
        ]);
        self.isolation(&mut cmd, self.settings.web_search);
        // Exec inherits root config overrides, but the interactive CLI owns
        // --ask-for-approval. Refuse escalation in the actual review thread.
        cmd.args(["-c", r#"approval_policy="never""#]);
        self.codex_features.restrict_shell(&mut cmd);
        if let Some(login) = &self.codex_login {
            login.configure_exec(&mut cmd);
        } else {
            if self.codex_provider.is_some() {
                // A route switch must never inherit the subscription auth.json
                // already linked into the original private Codex home.
                cmd.env("CODEX_HOME", r.join("provider-home"));
            }
            cmd.args(["-c", "cli_auth_credentials_store=\"file\""]);
        }
        cmd.arg("exec");
        if self
            .codex_login
            .as_ref()
            .is_some_and(codex_login::Login::uses_external_home)
        {
            cmd.arg("--ignore-user-instructions");
        }
        cmd.args([
            "--json",
            "--ignore-user-config",
            "--ignore-rules",
            "--skip-git-repo-check",
            "--ephemeral",
            "-C",
        ])
        .arg(&self.workspace)
        .arg("--output-schema")
        .arg(r.join("schema.json"))
        .arg("--output-last-message")
        .arg(&out);
        for path in self
            .images
            .stage(result_dir.path())
            .map_err(|_| Failure::new("source_changed"))?
        {
            cmd.arg("--image").arg(path);
        }
        if !self.images.is_empty() {
            cmd.arg("--");
        }
        cmd.arg("-").stdin(stdin);
        let mut display = self
            .settings
            .stream
            .then(|| {
                self.output_redactor()
                    .and_then(crate::codex_stream::Display::new)
            })
            .transpose()
            .map_err(|_| Failure::new("runtime_error"))?;
        let events = supervise(
            cmd,
            self.runtime.path(),
            timeout,
            signal,
            Output::Codex(observed_usage, model, display.as_mut()),
        );
        if let Some(display) = &display
            && self.settings.stage_dir.is_some()
            && self.first_stage.is_none()
        {
            self.first_stage = Some(Box::new(display.finish(events.as_ref().err())));
        }
        let events = events?;
        let mut terminal = None;
        for line in events.split(|b| *b == b'\n').filter(|v| !v.is_empty()) {
            let event: Value =
                serde_json::from_slice(line).map_err(|_| Failure::new("invalid_report"))?;
            match event["type"].as_str() {
                Some("turn.completed") => {
                    terminal = Some(event["usage"].clone());
                }
                // Codex emits an error event during a recoverable transport retry.
                // Only the subsequently completed turn can authorize its last message.
                Some("turn.started" | "error") => terminal = None,
                Some("turn.failed") => return Err(Failure::new("engine_error")),
                Some(_) => (),
                None => return Err(Failure::new("invalid_report")),
            }
        }
        let event = terminal.ok_or_else(|| Failure::new("invalid_report"))?;
        let complete = usage(Some(&event), true);
        if !complete["tokens"].is_null() {
            *observed_usage = Some(complete);
        }
        if !fs::symlink_metadata(&out).is_ok_and(|m| m.file_type().is_file()) {
            return Err(Failure::new("invalid_report"));
        }
        let mut bytes = vec![];
        File::open(out)
            .and_then(|f| f.take(2_000_001).read_to_end(&mut bytes))
            .map_err(|_| Failure::new("invalid_report"))?;
        if bytes.len() > 2_000_000 {
            return Err(Failure::new("invalid_report"));
        }
        Ok(bytes)
    }
}

#[cfg(unix)]
fn exited_without_reaping(id: u32) -> io::Result<bool> {
    use rustix::process::{Pid, WaitId, WaitIdOptions, waitid};
    let pid = Pid::from_raw(id as i32).expect("child PID");
    waitid(
        WaitId::Pid(pid),
        WaitIdOptions::EXITED | WaitIdOptions::NOHANG | WaitIdOptions::NOWAIT,
    )
    .map(|status| status.is_some())
    .map_err(io::Error::from)
}

#[cfg(target_os = "macos")]
fn darwin_group_members(group: i32, members: &mut [i32; 16]) -> Option<&[i32]> {
    // XNU can cap the result at its sampled process count plus 20. A smaller
    // buffer rules out hidden truncation when the returned count is below capacity.
    // SAFETY: libproc writes at most the supplied size into this live array.
    let count = unsafe {
        libc::proc_listpgrppids(
            group,
            members.as_mut_ptr().cast(),
            std::mem::size_of_val(members) as i32,
        )
    };
    let count = usize::try_from(count).ok()?;
    (count > 0 && count < members.len()).then(|| &members[..count])
}

#[cfg(target_os = "macos")]
fn darwin_zombie_in_group(pid: i32, group: i32) -> bool {
    let mut info = std::mem::MaybeUninit::<libc::proc_bsdinfo>::uninit();
    let size = std::mem::size_of::<libc::proc_bsdinfo>() as i32;
    // SAFETY: The buffer has the selected flavor's layout. A nonzero flag includes zombies.
    if unsafe {
        libc::proc_pidinfo(
            pid,
            libc::PROC_PIDTBSDINFO,
            1,
            info.as_mut_ptr().cast(),
            size,
        )
    } != size
    {
        return false;
    }
    // SAFETY: A full-size result initializes the entire record.
    let info = unsafe { info.assume_init() };
    info.pbi_pid == pid as u32 && info.pbi_pgid == group as u32 && info.pbi_status == libc::SZOMB
}

#[cfg(target_os = "macos")]
fn darwin_pid_exited_before(pid: i32, cutoff: u64) -> bool {
    let mut usage = std::mem::MaybeUninit::<libc::rusage_info_v0>::uninit();
    // SAFETY: The buffer has the selected flavor's layout and is initialized on success.
    if unsafe { libc::proc_pid_rusage(pid, libc::RUSAGE_INFO_V0, usage.as_mut_ptr().cast()) } != 0 {
        return false;
    }
    // SAFETY: libproc returned success for the full version-zero record.
    let usage = unsafe { usage.assume_init() };
    let exit = usage.ri_proc_exit_abstime;
    usage.ri_proc_start_abstime > 0 && usage.ri_proc_start_abstime <= exit && exit < cutoff
}

#[cfg(target_os = "macos")]
fn darwin_exit_clock() -> u64 {
    // Match the kernel's exit clock without adding another FFI dependency.
    #[allow(deprecated)]
    // SAFETY: mach_absolute_time has no arguments or memory requirements.
    unsafe {
        libc::mach_absolute_time()
    }
}

#[cfg(target_os = "macos")]
fn darwin_group_exited(id: u32) -> bool {
    // Darwin may return EPERM for killpg on an exited group. Keep the leader
    // unreaped so the group ID cannot be recycled during the proof.
    if !exited_without_reaping(id).unwrap_or(false) {
        return false;
    }
    let cutoff = darwin_exit_clock();
    let group = id as i32;
    let mut members = [0; 16];
    let Some(members) = darwin_group_members(group, &mut members) else {
        return false;
    };
    if members == [group] {
        return true;
    }
    if !members.contains(&group)
        || !members
            .iter()
            .all(|&pid| pid == group || (pid > 0 && darwin_zombie_in_group(pid, group)))
    {
        return false;
    }

    // Confirm membership after checking zombie states so a member that forked
    // before its state read cannot hide a live child. The earlier cutoff rules
    // out PID reuse between the state reads and the final census.
    let mut final_members = [0; 16];
    darwin_group_members(group, &mut final_members).is_some_and(|final_members| {
        final_members.contains(&group)
            && final_members.iter().all(|&pid| {
                pid == group || (members.contains(&pid) && darwin_pid_exited_before(pid, cutoff))
            })
    })
}

pub(crate) fn owned_command(cmd: Command) -> StdCommandWrap {
    let mut wrapped = StdCommandWrap::from(cmd);
    #[cfg(unix)]
    wrapped.wrap(ProcessGroup::leader());
    #[cfg(windows)]
    wrapped.wrap(JobObject);
    wrapped
}

pub(crate) fn group_leader_exited(child: &mut dyn StdChildWrapper) -> io::Result<bool> {
    #[cfg(unix)]
    return exited_without_reaping(child.id());
    #[cfg(windows)]
    return child.inner_mut().try_wait().map(|status| status.is_some());
}

pub(crate) fn stop_owned_group(child: &mut dyn StdChildWrapper) -> io::Result<()> {
    // The group has an unreaped leader on POSIX; Windows retains the job
    // handle across process exit. Neither cleanup targets a reused PID.
    let cleanup = child.start_kill();
    if let Err(err) = cleanup {
        let gone = err.raw_os_error() == Some(3);
        #[cfg(target_os = "macos")]
        let gone =
            gone || (err.raw_os_error() == Some(libc::EPERM) && darwin_group_exited(child.id()));
        if !gone {
            let _ = child.inner_mut().kill();
            let _ = child.inner_mut().wait();
            return Err(err);
        }
    }
    Ok(())
}

#[cfg(all(test, target_os = "macos"))]
mod darwin_group_tests {
    use super::*;
    use std::os::unix::process::CommandExt;

    fn wait_until_exited(id: u32) -> io::Result<()> {
        let deadline = Instant::now() + Duration::from_secs(2);
        while !exited_without_reaping(id)? {
            if Instant::now() >= deadline {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "owned child did not exit",
                ));
            }
            thread::sleep(Duration::from_millis(1));
        }
        Ok(())
    }

    #[test]
    fn darwin_cleanup_accepts_two_unreaped_exits_but_refuses_a_live_member() -> io::Result<()> {
        let read_stdin = || {
            let mut command = Command::new("/bin/sh");
            command
                .args(["-c", "read -r line; exit 0"])
                .stdin(Stdio::piped());
            command
        };
        let mut leader = owned_command(read_stdin()).spawn()?;
        let id = leader.id();
        let member = read_stdin().process_group(id as i32).spawn();
        drop(leader.inner_mut().stdin.take());
        let observed = member.and_then(|mut member| {
            let result = (|| {
                wait_until_exited(id)?;
                let rejected_live = !darwin_group_exited(id);
                let live_cutoff = darwin_exit_clock();
                drop(member.stdin.take());
                wait_until_exited(member.id())?;
                let rejected_late = !darwin_pid_exited_before(member.id() as i32, live_cutoff);
                let accepted_exited = darwin_group_exited(id);
                stop_owned_group(&mut *leader)?;
                Ok::<_, io::Error>((rejected_live, rejected_late, accepted_exited))
            })();
            let member_status = member.wait();
            Ok((result?, member_status?))
        });
        let leader_status = leader.inner_mut().wait()?;
        let ((rejected_live, rejected_late, accepted_exited), member_status) = observed?;
        assert!(rejected_live);
        assert!(rejected_late);
        assert!(accepted_exited);
        assert!(leader_status.success() && member_status.success());
        Ok(())
    }
}

pub fn discovered_base(
    cmd: Command,
    runtime: &Path,
    signal: &AtomicUsize,
) -> io::Result<Option<String>> {
    match supervise(cmd, runtime, Duration::from_secs(20), signal, Output::Plain) {
        Ok(bytes) => {
            let text = String::from_utf8(bytes).map_err(io::Error::other)?;
            let name = text.trim();
            if name.is_empty() {
                Ok(None)
            } else {
                Ok(Some(name.to_owned()))
            }
        }
        Err(f) if f.signal != 0 => Err(io::Error::new(
            io::ErrorKind::Interrupted,
            "PR-base discovery interrupted",
        )),
        Err(_) => Ok(None),
    }
}

enum Output<'a> {
    Plain,
    OpenClaw,
    PiStream(crate::display::StreamSink),
    GitFile(&'a mut File, u64, bool),
    #[cfg(unix)]
    Diagnostic,
    EngineStream(&'static str),
    #[cfg(unix)]
    Amp {
        stream: bool,
        exit: &'a mut i32,
    },
    Codex(
        &'a mut Option<Value>,
        &'a str,
        Option<&'a mut crate::codex_stream::Display>,
    ),
    Config(&'a str),
    LoginStatus(&'a mut bool),
}

pub(crate) fn capture_git_file(
    cmd: Command,
    file: &mut File,
    limit: u64,
    diff: bool,
    runtime: &Path,
    timeout: Duration,
    signal: &AtomicUsize,
) -> io::Result<()> {
    supervise(
        cmd,
        runtime,
        timeout,
        signal,
        Output::GitFile(file, limit, diff),
    )
    .map(|_| ())
    .map_err(|f| {
        io::Error::other(format!(
            "compressed projection Git operation failed ({})",
            f.reason
        ))
    })
}

#[derive(Default)]
struct LogCursor {
    offset: u64,
    partial: Vec<u8>,
}
impl LogCursor {
    fn visit(
        &mut self,
        reader: &mut File,
        end: u64,
        eof: bool,
        mut stop: impl FnMut(&[u8]) -> io::Result<bool>,
    ) -> io::Result<bool> {
        if end <= self.offset && (!eof || self.partial.is_empty()) {
            return Ok(false);
        }
        let prior = self.partial.len();
        self.offset += reader
            .take(end - self.offset)
            .read_to_end(&mut self.partial)? as u64;
        // Search only the appended bytes. A large partial JSON row may span
        // many polls and must not be parsed or rescanned on each write.
        let complete = if eof {
            self.partial.len()
        } else if let Some(last) = self.partial[prior..].iter().rposition(|&b| b == b'\n') {
            prior + last + 1
        } else {
            return Ok(false);
        };
        let mut stopped = false;
        for row in self.partial[..complete].split_inclusive(|&b| b == b'\n') {
            if stop(row)? {
                stopped = true;
                break;
            }
        }
        self.partial.drain(..complete);
        Ok(stopped)
    }
}

fn reviewer_row(
    mode: &mut Output<'_>,
    auth: &mut crate::codex::AuthStop,
    row: &[u8],
    stderr: bool,
    start: Instant,
    timeout: Duration,
    signal: &AtomicUsize,
) -> io::Result<bool> {
    // Pi's print protocol is plain text on stdout and stderr. Keep line
    // endings for display while the original stdout stays intact for validation.
    if let Output::PiStream(sink) = mode {
        let text = String::from_utf8_lossy(row).replace("\r\n", "\n");
        sink.write(stderr, text, start, timeout, signal)?;
        return Ok(false);
    }
    let row = row.strip_suffix(b"\n").unwrap_or(row);
    let Output::Codex(_, _, stream) = mode else {
        unreachable!()
    };
    if let Some(stream) = stream {
        stream.read(stderr);
    }
    let stopped = auth.observe(row, stderr, Instant::now());
    if !stopped && let Some(stream) = stream {
        stream.row(row, stderr, start, timeout, signal)?;
    }
    Ok(stopped)
}

fn supervise(
    mut cmd: Command,
    runtime: &Path,
    timeout: Duration,
    signal: &AtomicUsize,
    mode: Output<'_>,
) -> Result<Vec<u8>, Failure> {
    interrupted(signal)?;
    let problem = |error: io::Error| {
        if error.kind() == io::ErrorKind::TimedOut {
            return Failure::new("timeout");
        }
        if error.kind() == io::ErrorKind::Interrupted
            && let Err(failure) = interrupted(signal)
        {
            return failure;
        }
        eprintln!("reviewer process supervision: {error}");
        Failure::new("engine_error")
    };
    // File-backed stdout cannot keep the caller waiting for EOF if a vendor
    // helper retains a duplicated descriptor after its launcher exits.
    let progress = match &mode {
        Output::EngineStream(name) => Some(*name),
        #[cfg(unix)]
        Output::Amp { stream: true, .. } => Some("amp"),
        _ => None,
    };
    let codex = matches!(mode, Output::Codex(..));
    let line_stream = codex || matches!(mode, Output::PiStream(_));
    let mut stream = (progress.is_some() || line_stream)
        .then(|| tempfile::NamedTempFile::new_in(runtime))
        .transpose()
        .map_err(problem)?;
    let (mut output, output_limit) = match (&mode, &stream) {
        (Output::GitFile(file, limit, _), _) => (file.try_clone().map_err(problem)?, *limit),
        (Output::LoginStatus(_), _) => (tempfile::tempfile_in(runtime).map_err(problem)?, 4096),
        (_, Some(f)) => (f.reopen().map_err(problem)?, 8_000_000),
        _ => (tempfile::tempfile_in(runtime).map_err(problem)?, 8_000_000),
    };
    let mut stdout_cursor = LogCursor::default();
    let mut stderr_cursor = LogCursor::default();
    let mut auth_stop = crate::codex::AuthStop::default();
    let auth_failure = || Failure {
        code: Some(1),
        codex_route_failure: true,
        ..Failure::new("engine_failed")
    };
    cmd.stdout(output.try_clone().map_err(problem)?);
    if matches!(mode, Output::LoginStatus(_)) {
        cmd.stderr(output.try_clone().map_err(problem)?);
    }
    #[cfg(unix)]
    if matches!(mode, Output::Diagnostic) {
        cmd.stdout(Stdio::null())
            .stderr(output.try_clone().map_err(problem)?);
    }
    let mut diagnostics = line_stream
        .then(|| tempfile::NamedTempFile::new_in(runtime))
        .transpose()
        .map_err(problem)?;
    if let Some(log) = &diagnostics {
        cmd.stderr(log.reopen().map_err(problem)?);
    }
    let mut child = owned_command(cmd).spawn().map_err(problem)?;
    let mut mode = mode;
    if let Output::Codex(out, _, display) = &mut mode {
        **out = Some(usage(None, false));
        if let Some(display) = display {
            display.launched();
        }
    }
    let start = Instant::now();
    let observed = loop {
        if let Err(e) = interrupted(signal) {
            break Err(e);
        }
        if start.elapsed() >= timeout {
            break Err(Failure::new("timeout"));
        }
        // Observe exit before reading the final captured bytes. A short-lived
        // child can finish a last row between the preceding poll and its exit.
        let done = group_leader_exited(&mut *child);
        let eof = matches!(done, Ok(true));
        if let Some(log) = &mut diagnostics {
            match log.as_file().metadata() {
                Ok(m) if m.len() > 2_000_000 => break Err(Failure::new("invalid_report")),
                Ok(m) => {
                    let prior = stderr_cursor.offset;
                    let result = stderr_cursor.visit(log.as_file_mut(), m.len(), eof, |row| {
                        reviewer_row(&mut mode, &mut auth_stop, row, true, start, timeout, signal)
                    });
                    if stderr_cursor.offset > prior
                        && let Output::Codex(_, _, Some(display)) = &mut mode
                    {
                        display.read(true);
                    }
                    match result {
                        Ok(true) => break Err(auth_failure()),
                        Ok(false) => (),
                        Err(e) => break Err(problem(e)),
                    }
                }
                Err(e) => break Err(problem(e)),
            }
        }
        match output.metadata() {
            Ok(m) if m.len() > output_limit => break Err(Failure::new("invalid_report")),
            Ok(m) if stream.is_some() => {
                let reader = stream.as_mut().unwrap().as_file_mut();
                let prior = stdout_cursor.offset;
                let result = stdout_cursor.visit(reader, m.len(), eof, |row| {
                    if line_stream {
                        return reviewer_row(
                            &mut mode,
                            &mut auth_stop,
                            row,
                            false,
                            start,
                            timeout,
                            signal,
                        );
                    }
                    if let (Some(engine), Ok(event)) =
                        (progress, serde_json::from_slice::<Value>(row))
                    {
                        match event["type"].as_str() {
                            Some("system") => eprintln!("{engine} turn started"),
                            Some("assistant") => eprintln!("{engine} assistant message received"),
                            Some("result") => eprintln!("{engine} result received"),
                            _ => (),
                        }
                    }
                    Ok(false)
                });
                if stdout_cursor.offset > prior
                    && let Output::Codex(_, _, Some(display)) = &mut mode
                {
                    display.read(false);
                }
                match result {
                    Ok(true) => break Err(auth_failure()),
                    Ok(false) => (),
                    Err(e) => break Err(problem(e)),
                }
            }
            Err(e) => break Err(problem(e)),
            _ => (),
        }
        match done {
            Ok(true) => break Ok(()),
            Ok(false) => thread::sleep(Duration::from_millis(20)),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => {
                eprintln!("reviewer process wait: {e}");
                break Err(Failure::new("process_wait"));
            }
        }
    };
    #[cfg(unix)]
    if observed.is_err() {
        let _ = child.signal(signal_hook::consts::SIGTERM);
        thread::sleep(Duration::from_millis(150));
    }
    stop_owned_group(&mut *child).map_err(|err| {
        eprintln!("reviewer process cleanup: {err}");
        Failure::new("process_cleanup")
    })?;
    let status = child.inner_mut().wait().map_err(problem)?;
    if let Output::LoginStatus(missing) = mode {
        interrupted(signal)?;
        observed?;
        if status.code() == Some(1) && output.metadata().map_err(problem)?.len() <= output_limit {
            output.rewind().map_err(problem)?;
            let mut bytes = Vec::new();
            output
                .take(output_limit + 1)
                .read_to_end(&mut bytes)
                .map_err(problem)?;
            let diagnostic = bytes.trim_ascii();
            *missing = diagnostic.is_empty() || diagnostic.eq_ignore_ascii_case(b"Not logged in");
        }
        return Ok(Vec::new());
    }
    let outcome = interrupted(signal).and(observed).and_then(|()| {
        #[cfg(unix)]
        if let Output::Amp { exit, .. } = &mut mode {
            use std::os::unix::process::ExitStatusExt;
            // Amp validates the stream and private result together with the
            // observed child exit. A partial stream cannot authorize a report.
            **exit = status
                .code()
                .or_else(|| status.signal().map(|s| -s))
                .ok_or_else(|| Failure::new("process_wait"))?;
            return Ok(());
        }
        if status.success()
            || matches!(mode, Output::GitFile(_, _, true)) && status.code() == Some(1)
        {
            Ok(())
        } else {
            eprintln!("reviewer process exited with {status}");
            Err(Failure {
                code: {
                    #[cfg(unix)]
                    {
                        use std::os::unix::process::ExitStatusExt;
                        status.code().or_else(|| status.signal().map(|s| -s))
                    }
                    #[cfg(windows)]
                    {
                        status.code()
                    }
                },
                ..Failure::new("engine_error")
            })
        }
    });
    if let Output::GitFile(file, _, _) = mode {
        outcome?;
        if file.metadata().map_err(problem)?.len() > output_limit {
            return Err(Failure::new("capture_limit"));
        }
        file.rewind().map_err(problem)?;
        return Ok(Vec::new());
    }
    let mut bytes = Vec::new();
    let read = output
        .rewind()
        .and_then(|()| output.take(8_000_001).read_to_end(&mut bytes));
    // Usage can arrive after a malformed or failed row even on zero exit.
    // Record the last billable sample independently of report validation.
    if read.is_ok()
        && bytes.len() <= 8_000_000
        && let Output::Codex(out, _, _) = &mut mode
    {
        for line in bytes.split(|&b| b == b'\n').rev().filter(|l| !l.is_empty()) {
            if let Ok(event) = serde_json::from_slice::<Value>(line)
                && event["type"] == "turn.completed"
            {
                let sample = usage(Some(&event["usage"]), false);
                if !sample["tokens"].is_null() {
                    **out = Some(sample);
                    break;
                }
            }
        }
    }
    if let Err(mut failure) = outcome {
        // agent exec can retain a valid model answer in a failed cleanup envelope.
        // Keep the exit authoritative and expose only the fixed diagnostic.
        if matches!(mode, Output::OpenClaw)
            && failure.reason == "engine_error"
            && failure.code == Some(1)
            && read.is_ok()
            && crate::openclaw::cleanup_failed(&bytes)
        {
            eprintln!("OpenClaw could not finish cleanup after the review");
        }
        // A CLI can emit billable usage before failing or being interrupted.
        // Keep the last valid sample without authorizing its terminal result.
        if let Output::Config(section) = mode
            && read.is_ok()
            && failure.reason == "engine_error"
            && failure.code.is_some()
            && crate::openclaw::unset_section(&bytes, section)
        {
            return Ok(b"{}".to_vec());
        }
        if let Output::Codex(_, model, _) = mode
            && failure.reason == "engine_error"
            && failure.code.is_some()
            && read.is_ok()
            && bytes.len() <= 8_000_000
        {
            let log = diagnostics.as_mut().unwrap().as_file_mut();
            let mut errors = Vec::new();
            if log
                .rewind()
                .and_then(|()| log.take(2_000_001).read_to_end(&mut errors))
                .is_ok()
                && errors.len() <= 2_000_000
            {
                if failure.code.is_some_and(|c| c > 0) {
                    failure.codex_route_failure = crate::codex::auth_route_failure(&bytes, &errors);
                }
                if crate::codex::model_access_failure(&bytes, &errors, model) {
                    failure.reason = "model_access";
                }
            }
        }
        return Err(failure);
    }
    read.map_err(problem)?;
    if bytes.len() > 8_000_000 {
        return Err(Failure::new("invalid_report"));
    }
    Ok(bytes)
}
