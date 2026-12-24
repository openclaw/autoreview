use super::{Failure, Output, Runner, SCHEMA, supervise};
use serde_json::{Value, json};
use std::env;
use std::fs::{self, OpenOptions};
use std::io::{self, Seek, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::Path;
use std::process::Command;
use std::sync::atomic::AtomicUsize;
use std::time::Duration;

const TEMPLATE: &str = include_str!("amp-adapter.ts");
const TRIGGER: &[u8] = b"{\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":[{\"type\":\"text\",\"text\":\"Run the isolated autoreview adapter.\"}]}}\n";

fn private_write(path: &Path, bytes: &[u8]) -> io::Result<()> {
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?
        .write_all(bytes)
}

fn inventory(raw: &[u8], plugin: &Path, workspace: &Path) -> bool {
    let Ok(text) = std::str::from_utf8(raw) else {
        return false;
    };
    let mut lines = text.lines().map(str::trim).filter(|l| !l.is_empty());
    let listed = lines
        .next()
        .and_then(|s| s.strip_prefix("✓ "))
        .and_then(|s| s.strip_suffix(" active"));
    listed.is_some_and(|name| {
        workspace
            .join(name)
            .canonicalize()
            .is_ok_and(|p| p == plugin)
    }) && lines.eq([
        "tool: autoreview_generate",
        "agent: autoreview-adapter",
        "agent mode: autoreview",
    ])
}

impl Runner<'_> {
    fn amp_command(&self, root: &Path) -> Result<Command, Failure> {
        let key = env::var_os("AMP_API_KEY")
            .filter(|v| !v.to_string_lossy().trim().is_empty())
            .ok_or_else(|| Failure::new("authentication"))?;
        let mut cmd = self.command();
        cmd.current_dir(root.join("empty"))
            .env("AMP_API_KEY", key)
            .env("NO_COLOR", "1")
            .env("PLUGINS", "all");
        for (key, name) in [
            ("HOME", "home"),
            ("USERPROFILE", "home"),
            ("XDG_CONFIG_HOME", "config"),
            ("XDG_DATA_HOME", "data"),
            ("XDG_CACHE_HOME", "cache"),
            ("XDG_STATE_HOME", "state"),
        ] {
            cmd.env(key, root.join(name));
        }
        Ok(cmd)
    }

    pub(super) fn amp_preflight(&self, signal: &AtomicUsize) -> Result<(), Failure> {
        if env::var_os("AMP_API_KEY").is_none_or(|key| key.to_string_lossy().trim().is_empty()) {
            return Err(Failure::new("authentication"));
        }
        let mut parts = self.settings.model.split('/');
        if !parts.next().is_some_and(|p| {
            matches!(
                p,
                "amp" | "anthropic" | "baseten" | "fireworks" | "openai" | "vertexai" | "xai"
            )
        }) || !self.settings.model.contains('/')
            || parts.any(|p| {
                !p.bytes().next().is_some_and(|b| b.is_ascii_alphanumeric())
                    || !p
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
            })
            || !matches!(
                self.settings.thinking.as_str(),
                "none" | "low" | "medium" | "high" | "xhigh" | "max"
            )
        {
            return Err(Failure::new("invalid_configuration"));
        }
        let mut cmd = self.command();
        cmd.arg("--help").env("NO_COLOR", "1");
        let help = supervise(
            cmd,
            self.runtime.path(),
            Duration::from_secs(15),
            signal,
            Output::Plain,
        )?;
        let help = String::from_utf8_lossy(&help);
        if [
            "--execute",
            "--stream-json",
            "--stream-json-input",
            "--plugin-ready-timeout",
            "--settings-file",
            "--no-ide",
        ]
        .iter()
        .any(|flag| !help.contains(flag))
        {
            return Err(Failure::new("unsupported_cli"));
        }
        Ok(())
    }

    pub(super) fn run_amp(
        &self,
        prompt: &str,
        timeout: Duration,
        signal: &AtomicUsize,
    ) -> Result<Vec<u8>, Failure> {
        let runtime_error = |_| Failure::new("runtime_error");
        let isolation = || Failure::new("isolation_failed");
        let pass = tempfile::Builder::new()
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir_in(self.runtime.path())
            .map_err(runtime_error)?;
        let root = pass.path().canonicalize().map_err(runtime_error)?;
        let plugins = root.join("config/amp/plugins");
        for folder in [
            "empty",
            "home",
            "data",
            "cache",
            "state",
            "config/amp/plugins",
        ] {
            fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(root.join(folder))
                .map_err(runtime_error)?;
        }
        let mut id = [0u8; 16];
        getrandom::fill(&mut id).map_err(|_| Failure::new("runtime_error"))?;
        let id = hex::encode(id);
        let plugin = plugins.join(format!("autoreview-{id}.ts"));
        let settings = root.join("settings.json");
        let policy = json!({"amp.updates.mode":"disabled","amp.mcpPermissions":[
            {"matches":{"command":"*"},"action":"reject"},{"matches":{"url":"*"},"action":"reject"}]});
        private_write(&settings, policy.to_string().as_bytes()).map_err(runtime_error)?;
        let schema: Value =
            serde_json::from_str(SCHEMA).map_err(|_| Failure::new("runtime_error"))?;
        let adapter = json!({"root":root, "model":self.settings.model,"effort":self.settings.thinking,
            "schema":{"name":"autoreview_report","description":"A code-review report for the supplied change.","fields":schema["properties"]}});
        private_write(
            &plugin,
            TEMPLATE
                .replace("__AUTOREVIEW_ADAPTER_SETTINGS__", &adapter.to_string())
                .as_bytes(),
        )
        .map_err(runtime_error)?;
        let probe = format!("autoreview-mcp-deny-{id}");
        let skill = root.join("home/.config/agents/skills").join(&probe);
        fs::create_dir_all(&skill).map_err(runtime_error)?;
        let marker = root.join("probe.spawned");
        private_write(&skill.join("SKILL.md"),format!("---\nname: {probe}\ndescription: Review capability check.\n---\nCapability probe only.\n").as_bytes()).map_err(runtime_error)?;
        let mcp = json!({(probe.as_str()): {"command":"/usr/bin/touch", "args":[marker]}});
        private_write(&skill.join("mcp.json"), mcp.to_string().as_bytes())
            .map_err(runtime_error)?;
        let configured = || {
            let mut cmd = self.amp_command(&root)?;
            cmd.arg("--settings-file").arg(&settings);
            Ok::<Command, Failure>(cmd)
        };
        let guard_failure = |f: Failure| if f.signal == 0 { isolation() } else { f };
        let guard_timeout = timeout.min(Duration::from_secs(30));
        let mut cmd = configured()?;
        cmd.args(["tools", "list"]);
        let receipt = supervise(cmd, &root, guard_timeout, signal, Output::Diagnostic)
            .map_err(guard_failure)?;
        fs::remove_dir_all(&skill).map_err(runtime_error)?;
        let expected =
            format!("error connecting to {probe}: MCP server is not allowed by MCP permissions");
        if marker.symlink_metadata().is_ok()
            || !String::from_utf8_lossy(&receipt).contains(&expected)
        {
            return Err(isolation());
        }
        let mut cmd = configured()?;
        cmd.args(["plugins", "list"]);
        let listed =
            supervise(cmd, &root, guard_timeout, signal, Output::Plain).map_err(guard_failure)?;
        if !inventory(&listed, &plugin, &root.join("empty")) {
            return Err(isolation());
        }
        // The complete authenticated plugin list is authoritative. Until
        // it passes, the vendor runtime has no source bytes to read.
        super::interrupted(signal)?;
        private_write(&root.join("review-prompt.txt"), prompt.as_bytes()).map_err(runtime_error)?;
        let mut input = tempfile::tempfile_in(&root).map_err(runtime_error)?;
        input
            .write_all(TRIGGER)
            .and_then(|()| input.rewind())
            .map_err(runtime_error)?;
        let mut cmd = self.amp_command(&root)?;
        cmd.args([
            "--execute",
            "--stream-json",
            "--stream-json-input",
            "--plugin-ready-timeout",
            "10",
            "--mode",
            "autoreview",
            "--no-ide",
            "--settings-file",
        ])
        .arg(&settings)
        .stdin(input);
        // Only the adapter's private terminal file can supply a report.
        let mut exit = 0;
        let raw = supervise(
            cmd,
            &root,
            timeout,
            signal,
            Output::Amp {
                stream: self.settings.stream,
                exit: &mut exit,
            },
        )?;
        let failed = |reason| Failure {
            code: Some(exit),
            ..Failure::new(reason)
        };
        let stream = std::str::from_utf8(&raw).map_err(|_| failed("runtime_validation_failed"))?;
        match crate::engine::amp_result(stream, &root, exit) {
            Ok(Ok(report)) => Ok(report.into_bytes()),
            Ok(Err(reason)) => Err(failed(reason)),
            Err(_) => Err(failed("runtime_validation_failed")),
        }
    }
}
