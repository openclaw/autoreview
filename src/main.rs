mod capture;
#[cfg(unix)]
mod handoff;

use std::env;
use std::fs::File;
use std::io;
use std::process::ExitCode;

const HELP: &str = "autoreview --version\nautoreview --build-info\nautoreview capture --commit <revision> --path <repository-relative path>\nautoreview --native-submit <handoff> <response>\n\nCapture prints the identity of one committed Git blob. Native submission delivers a response to a live OpenClaw exchange.";

fn run(args: &[String]) -> io::Result<()> {
    match args {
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
            let (_, digest) = capture::copy_and_hash(File::open(env::current_exe()?)?, io::sink())?;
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
            let blob = capture::freeze_committed_blob(&env::current_dir()?, revision, path)?;
            // Verify the replayable spool length before reporting completed capture.
            if blob.file.metadata()?.len() != blob.length {
                return Err(io::Error::other("captured file length mismatch"));
            }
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
