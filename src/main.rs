mod allocation;
mod calibration;
mod capture;
mod codex;
mod codex_hostname;
mod codex_provider;
mod codex_stream;
mod commit;
mod destination;
mod display;
mod engine;
mod evidence;
mod gitlink;
#[cfg(unix)]
mod guest;
mod guest_pass;
mod guest_stream;
#[cfg(unix)]
mod handoff;
mod images;
mod local;
mod openclaw;
mod path_policy;
mod plan;
mod preflight;
#[cfg(unix)]
mod private;
mod proxy;
mod replay;
mod result;
mod review;
mod reviewer;
mod skill;
mod spool;
mod trust_paths;
mod verdict;
mod wire;
mod worktree;

use std::env;
use std::io;
use std::io::Read;
use std::process::ExitCode;

const HELP: &str = r#"autoreview [review options]

Choose a change
  --mode auto|local|uncommitted|branch|commit   Default: auto
  --base REV           Base for branch or local review
  --commit REV         Revision for commit review

Choose a reviewer
  --engine codex|claude|pi|amp|openclaw
  --model MODEL        Repeatable, accepts engine=model
  --thinking LEVEL     Repeatable, accepts engine=level
  --fallback-model MODEL   Claude fallback selection
  --max-priority P0|P1|P2|P3   Widest accepted priority (default P0)
  --engine-timeout-seconds N   Wall-clock limit per reviewer attempt
  --codex-bin PATH  --claude-bin PATH  --pi-bin PATH  --amp-bin PATH  --openclaw-bin PATH
  --codex-speed fast|ultrafast|flex|default   --codex-no-fallback
  --codex-route HOST   --codex-config KEY=VALUE   --openclaw-config PATH
  --claude-allowed-tools RULES   --no-tools   --no-web-search
  --stream-engine-output   --engine-stage-dir DIR

Plan and run a review
  --prompt TEXT   --prompt-file PATH   --dataset PATH
  --source-context PATH   --source-context-file PATH   --review-batches PATH
  --review-deleted-images   --escape-non-utf8
  --max-prompt-bytes N   --max-review-passes N   --dry-run
  --require-finding TEXT   --expect-findings
  --output PATH   --json-output PATH   --status-output PATH
  --preflight-output PATH --preflight-repo OWNER/REPO
  --native-handoff DIR   Bound OpenClaw guest exchange on POSIX

Skill and diagnostics
  autoreview skill export --dir <absolute-directory> [--symlink]
  autoreview skill verify --dir <installed-directory>
  autoreview replay <plan.json>
  autoreview harness --fixture benign [--engine ENGINE ...]
  autoreview harness --replay <plan.json> [--engine codex]
  autoreview --version | --build-info

Capture and reviewer protocols
  autoreview capture --commit <revision> --path <repository-relative path>
  autoreview --native-submit <handoff> <response>
  autoreview guest verify <installed-skill-directory>
  autoreview guest run <fresh-directory> [review-options]
  autoreview guest request|respond <directory> <pass>
  autoreview guest verify-stream-v1 <installed-skill-directory>
  autoreview guest stream-v1 [review-options]
  autoreview decode-result
  autoreview openclaw-completion [--model provider/model]
  autoreview openclaw-policy
  autoreview check-amp-stream --workspace <private-review-directory>
  autoreview amp-completion --runtime-dir <private-runtime> --exit-code <observed-exit>

Use --prompt=TEXT for instructions that start with a flag. Direct Amp and OpenClaw
reviews require POSIX. Kimi and --kimi-bin report an unavailable input channel."#;

// Match argparse's syntactic option boundary for detached values. A lone dash,
// a negative decimal, or text with an embedded space is ordinary input.
fn option_token(value: &str) -> bool {
    let Some(rest) = value.strip_prefix('-') else {
        return false;
    };
    if rest.is_empty() || value.contains(' ') {
        return false;
    }
    let decimal = rest.split_once('.').map_or_else(
        || rest.bytes().all(|b| b.is_ascii_digit()),
        |(whole, fraction)| {
            !fraction.is_empty()
                && whole
                    .bytes()
                    .chain(fraction.bytes())
                    .all(|b| b.is_ascii_digit())
        },
    );
    !decimal
}

fn source_version() -> io::Result<String> {
    // Homebrew and operator automation fingerprint the executing helper.
    let digest = skill::executable_digest()?;
    Ok(format!("autoreview source-sha256:{digest}"))
}

fn read_amp_stream() -> io::Result<String> {
    let mut input = String::new();
    io::stdin()
        .lock()
        .take(engine::AMP_MAX_CHARS as u64 * 4 + 1)
        .read_to_string(&mut input)?;
    Ok(input)
}

fn run(args: &[String]) -> io::Result<()> {
    match args {
        [cmd] if cmd == "openclaw-policy" => {
            let sections = serde_json::from_reader(io::stdin().lock())?;
            println!("{}", engine::openclaw_policy(sections)?);
        }
        [cmd, tail @ ..] if cmd == "openclaw-completion" => {
            let selected = match tail {
                [] => None,
                [flag, value] if flag == "--model" => Some(value.as_str()),
                _ => {
                    return Err(io::Error::other(
                        "expected openclaw-completion [--model selected]",
                    ));
                }
            };
            let mut bytes = Vec::new();
            io::stdin().lock().take(2_000_001).read_to_end(&mut bytes)?;
            println!("{}", engine::openclaw_completion(&bytes, selected)?);
        }
        [cmd, flag, workspace] if cmd == "check-amp-stream" && flag == "--workspace" => {
            println!(
                "{}",
                engine::amp_attestation(&read_amp_stream()?, workspace.as_ref())?
            );
        }
        [cmd, flag, _root, exit, _code]
            if cmd == "amp-completion" && flag == "--runtime-dir" && exit == "--exit-code" =>
        {
            #[cfg(unix)]
            {
                use std::io::Write;
                let code = _code
                    .parse()
                    .map_err(|_| io::Error::other("expected a process exit code"))?;
                let result = engine::amp_result(&read_amp_stream()?, _root.as_ref(), code)?
                    .map_err(io::Error::other)?;
                io::stdout().lock().write_all(result.as_bytes())?;
            }
            #[cfg(not(unix))]
            return Err(io::Error::other(
                "Amp completion requires POSIX directory custody",
            ));
        }
        [cmd] if cmd == "decode-result" => {
            let mut payload = String::new();
            io::stdin().lock().read_to_string(&mut payload)?;
            let report = result::decode(&payload)?;
            serde_json::to_writer(io::stdout().lock(), &report)?;
            println!();
        }
        [flag, _root, _spool] if flag == "--native-submit" => {
            #[cfg(unix)]
            handoff::submit(_root.as_ref(), _spool.as_ref())
                .map_err(|err| io::Error::other(format!("native response not submitted: {err}")))?;
            #[cfg(not(unix))]
            return Err(io::Error::other(
                "native submission requires POSIX directory custody",
            ));
        }
        [flag, ..] if flag == "--version" => println!("{}", source_version()?),
        [flag] if flag == "--build-info" => {
            let digest = skill::executable_digest()?;
            println!("{}", skill::build_info(&digest));
        }
        [cmd, action, flag, dir, rest @ ..] if cmd == "skill" && flag == "--dir" => {
            let info = match (action.as_str(), rest) {
                ("export", []) => skill::export(dir.as_ref(), false)?,
                ("export", [link]) if link == "--symlink" => skill::export(dir.as_ref(), true)?,
                ("verify", []) => skill::verify(dir.as_ref())?,
                _ => {
                    return Err(io::Error::other(
                        "expected skill export or verify --dir PATH",
                    ));
                }
            };
            println!("{info}");
        }
        [flag, ..] if flag == "-h" || flag == "--help" => println!("{HELP}"),
        [cmd, first, a, second, b] if cmd == "capture" => {
            let (revision, path) = match (first.as_str(), second.as_str()) {
                ("--commit", "--path") => (a, b),
                ("--path", "--commit") => (b, a),
                _ => return Err(io::Error::other(HELP)),
            };
            let blob = capture::committed_blob_identity(&env::current_dir()?, revision, path)?;
            println!(
                "{}",
                serde_json::json!({"commit":blob.commit,"blob":blob.oid,"path":path,"mode":blob.mode,"bytes":blob.length,"sha256":blob.sha256})
            );
        }
        _ => return Err(io::Error::other(HELP)),
    }
    Ok(())
}

fn main() -> ExitCode {
    let args = env::args().skip(1).collect::<Vec<_>>();
    let review = args.first().is_none_or(|s| {
        s.starts_with("--")
            && !matches!(
                s.as_str(),
                "--version" | "--build-info" | "--help" | "--native-submit"
            )
    });
    match if args.first().is_some_and(|arg| arg == "replay") {
        replay::plan_path(&args[1..]).and_then(|path| {
            reviewer::signals()
                .and_then(|signal| replay::run(path, &signal, &mut io::stdout().lock()))
        })
    } else if args.first().is_some_and(|arg| arg == "harness") {
        reviewer::signals()
            .and_then(|signal| calibration::run(&args[1..], &signal, &mut io::stdout().lock()))
    } else if args.first().is_some_and(|arg| arg == "guest") {
        match &args[1..] {
            [action, flags @ ..] if action == "stream-v1" => guest_stream::run(flags),
            [action, directory] if action == "verify-stream-v1" => guest_stream::verify(directory),
            #[cfg(unix)]
            _ => guest::command(&args[1..]),
            #[cfg(not(unix))]
            _ => Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "OpenClaw guest commands require POSIX directory custody",
            )),
        }
    } else if review {
        reviewer::signals().and_then(|signal| review::run(&args, &signal, &mut io::stdout().lock()))
    } else {
        run(&args).map(|_| 0)
    } {
        Ok(code) => ExitCode::from(code),
        Err(error) => {
            eprintln!("autoreview: {error}");
            if error.kind() == io::ErrorKind::InvalidInput {
                ExitCode::from(2)
            } else {
                ExitCode::FAILURE
            }
        }
    }
}
