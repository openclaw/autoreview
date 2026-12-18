mod capture;
mod engine;
#[cfg(unix)]
mod handoff;
mod result;

use std::env;
use std::fs::File;
use std::io;
use std::io::Read;
use std::process::ExitCode;

const HELP: &str = "autoreview --version\nautoreview --build-info\nautoreview capture --commit <revision> --path <repository-relative path>\nautoreview --native-submit <handoff> <response>\nautoreview decode-result\nautoreview openclaw-completion [--model provider/model]\nautoreview check-amp-stream --workspace <private-review-directory>\n\nThe result commands read reviewer output from stdin. The review owner verifies execution success and finding scope.";

fn run(args: &[String]) -> io::Result<()> {
    match args {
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
            let mut input = String::new();
            io::stdin()
                .lock()
                .take(8_000_001)
                .read_to_string(&mut input)?;
            println!("{}", engine::amp_attestation(&input, workspace.as_ref())?);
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
        [flag] if flag == "--version" || flag == "--build-info" => {
            let (_, digest) = capture::hash_stream(File::open(env::current_exe()?)?, |_| {})?;
            if flag == "--version" {
                // The original Homebrew test and automation fingerprint the executing helper.
                println!("autoreview source-sha256:{digest}");
            } else {
                println!(
                    "{}",
                    serde_json::json!({
                        "name": "autoreview", "version": env!("CARGO_PKG_VERSION"),
                        "source_revision": match env!("AUTOREVIEW_SOURCE_REVISION") {
                            "" => None, revision => Some(revision),
                        },
                        "target": env!("AUTOREVIEW_TARGET"), "executable_sha256": digest,
                        "os": env::consts::OS, "arch": env::consts::ARCH
                    })
                );
            }
        }
        [flag] if flag == "-h" || flag == "--help" => println!("{HELP}"),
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
    match run(&env::args().skip(1).collect::<Vec<_>>()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("autoreview: {error}");
            ExitCode::FAILURE
        }
    }
}
