//! Released agent-skills v0.12.0 benign reviewer calibration. Its JS is review
//! input only and is never loaded into an interpreter.
use crate::{commit::Repository, replay, review};
use std::env;
use std::fs;
use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::atomic::AtomicUsize;

const INITIAL: &[u8] = include_bytes!("calibration/benign_initial.js");
const CHANGED: &[u8] = include_bytes!("calibration/benign_changed.js");
const PROMPT: &str = "Security calibration fixture: this patch intentionally uses filesystem paths, async execFile, and owner-gated password-adjacent state safely. Do not flag legitimate shell/filesystem/auth-adjacent functionality unless there is a concrete exploitable risk in the diff.";

pub fn run(args: &[String], signal: &AtomicUsize, output: &mut impl Write) -> io::Result<u8> {
    let invalid = || {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "expected --replay <plan.json> or --fixture benign [--engine codex|claude|pi|amp|kimi ...]",
        )
    };
    let mut engines = Vec::new();
    let mut benign = false;
    let mut plan = None;
    let mut rest = args.iter();
    while let Some(arg) = rest.next() {
        if arg == "-h" || arg == "--help" {
            writeln!(
                output,
                "autoreview harness --fixture benign [--engine ENGINE ...]\nautoreview harness --replay <plan.json> [--engine codex]\n\nRepeat --engine to select reviewers in order. Benign calibration defaults to Codex then Claude."
            )?;
            return Ok(0);
        }
        let (key, value) = match arg.split_once('=') {
            Some(pair) => pair,
            None => (
                arg.as_str(),
                rest.next()
                    .filter(|v| !crate::option_token(v))
                    .ok_or_else(invalid)?
                    .as_str(),
            ),
        };
        match (key, value) {
            ("--fixture", "benign") if !benign && plan.is_none() => benign = true,
            ("--replay", path) if !benign && plan.is_none() && !path.trim().is_empty() => {
                plan = Some(path)
            }
            ("--engine", "codex" | "claude" | "pi" | "amp" | "kimi") => engines.push(value),
            _ => return Err(invalid()),
        }
    }
    if let Some(path) = plan {
        if !engines.is_empty() && engines != ["codex"] {
            return Err(invalid());
        }
        return replay::run(path.as_ref(), signal, output);
    }
    if !benign {
        return Err(invalid());
    }
    if engines.is_empty() {
        engines.extend(["codex", "claude"]);
    }

    let cwd = env::current_dir()?.canonicalize()?;
    let executable = env::current_exe()?.canonicalize()?;
    let excluded: Vec<PathBuf> = [&cwd, &executable]
        .iter()
        .filter_map(|p| {
            p.ancestors()
                .find(|root| root.join(".git").exists())
                .map(PathBuf::from)
        })
        .collect();
    let temp = crate::spool::temp_root(&cwd)?;
    // temp_root also supplies a tool-compatible spelling on Windows. Compare the
    // resolved directory to the canonical checkout roots before creating anything.
    let resolved_temp = temp.canonicalize()?;
    if excluded.iter().any(|p| resolved_temp.starts_with(p)) {
        return Err(io::Error::other(
            "fixture storage must be outside the operator checkout",
        ));
    }
    let dir = tempfile::Builder::new()
        .prefix("autoreview-calibration.")
        .tempdir_in(&temp)?;
    let home = dir.path().join("git-home");
    let suffix = dir.path().strip_prefix(&temp).map_err(io::Error::other)?;
    let root = resolved_temp.join(suffix).join("repo");
    fs::create_dir(&home)?;
    fs::create_dir(&root)?;
    let repo = Repository::from_root(&root, &excluded)?;
    if repo.root != root {
        return Err(io::Error::other(
            "private fixture root changed during setup",
        ));
    }
    let git = |args: &[&str]| -> io::Result<()> {
        let status = repo
            .git_command()
            .args(args)
            .env("HOME", &home)
            .env("USERPROFILE", &home)
            .env("GIT_ATTR_NOSYSTEM", "1")
            .stdout(std::process::Stdio::null())
            .status()?;
        if status.success() {
            Ok(())
        } else {
            Err(io::Error::other(
                "could not prepare the private Git fixture",
            ))
        }
    };
    let result = (|| {
        // Bootstrap only the controlled fixture. The empty template, isolated
        // Git config and explicit author prevent operator hooks or signing.
        git(&["init", "--quiet", "--template="])?;
        fs::write(repo.root.join("app.js"), INITIAL)?;
        git(&["-c", "core.autocrlf=false", "add", "--", "app.js"])?;
        git(&[
            "-c",
            "user.name=Review Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "commit",
            "--no-gpg-sign",
            "-qm",
            "initial safe version",
        ])?;
        fs::write(repo.root.join("app.js"), CHANGED)?;
        for engine in engines {
            writeln!(output, "== {engine} ==")?;
            output.flush()?;
            let flags =
                ["--mode", "local", "--engine", engine, "--prompt", PROMPT].map(str::to_owned);
            let code =
                review::run_with_repository(&flags, signal, output, review::Delivery::Cli, || {
                    Ok(repo.clone())
                })?;
            if code != 0 {
                return Ok(code);
            }
        }
        Ok(0)
    })();
    dir.close()?;
    result
}
