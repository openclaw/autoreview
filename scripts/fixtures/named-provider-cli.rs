use std::env;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::Path;
use std::process::Command;

fn record(name: &str) {
    writeln!(
        OpenOptions::new()
            .create(true)
            .append(true)
            .open(Path::new(env!("ROUTE_TEST_ROOT")).join("observed"))
            .unwrap(),
        "{name}"
    )
    .unwrap();
}

#[cfg(unix)]
fn verify_private_bearer(args: &[String], root: &Path) {
    use std::os::unix::fs::MetadataExt;
    let workspace = fs::canonicalize(env::current_dir().unwrap()).unwrap();
    let runtime = workspace.parent().unwrap();
    assert!(runtime.starts_with(root.join("temp")));
    assert_eq!(fs::metadata(runtime).unwrap().mode() & 0o077, 0);
    assert_eq!(workspace.read_dir().unwrap().count(), 0);
    let token = env!("ROUTE_TEST_BEARER");
    let files: Vec<_> = runtime
        .read_dir()
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| {
            p.symlink_metadata()
                .is_ok_and(|s| s.is_file() && s.len() <= 128)
        })
        .filter(|p| fs::read_to_string(p).is_ok_and(|s| s.trim_end() == token))
        .collect();
    assert_eq!(
        files.len(),
        1,
        "expected one private bearer file in the fixture runtime"
    );
    let private = &files[0];
    let stat = private.metadata().unwrap();
    assert_eq!(stat.mode() & 0o077, 0);
    assert_eq!(stat.nlink(), 1);
    assert_eq!(stat.uid(), workspace.metadata().unwrap().uid());
    let public = workspace.join("public-probe");
    fs::write(&public, "fixture\n").unwrap();
    let mut sandbox = Command::new(env!("ROUTE_TEST_CODEX"));
    sandbox
        .args([
            "sandbox",
            "--include-managed-config",
            "--permission-profile",
            "autoreview",
            "-C",
        ])
        .arg(&workspace);
    for pair in args.windows(2) {
        if pair[0] == "-c"
            && (pair[1].starts_with("permissions.autoreview.")
                || pair[1].starts_with("default_permissions="))
        {
            sandbox.args(pair);
        }
    }
    // The first open proves this is a functioning read-capable model sandbox.
    // The private fixture must fail to open there, even with its exact path.
    let observed = sandbox.args(["--","/bin/sh","-c",
        "IFS= read -r value < \"$1\" && [ \"$value\" = fixture ] || exit 2; if ( : < \"$2\" ) 2>/dev/null; then exit 3; fi",
        "autoreview-probe"]).arg(&public).arg(private).output().unwrap();
    fs::remove_file(public).unwrap();
    assert!(
        observed.status.success(),
        "sandbox bearer-read check exited {:?}",
        observed.status.code()
    );
    record("private-bearer");
}

fn main() {
    let root = Path::new(env!("ROUTE_TEST_ROOT"));
    let home = root.join("operator");
    let mut args: Vec<_> = env::args().skip(1).collect();
    let exe = env::current_exe().unwrap();
    if exe.file_stem().unwrap() == "git" {
        std::process::exit(
            Command::new(env!("ROUTE_TEST_GIT"))
                .args(args)
                .status()
                .unwrap()
                .code()
                .unwrap_or(1),
        );
    }
    assert!(env::var_os("AUTOREVIEW_UNRELATED_SECRET").is_none());
    assert!(env::var_os("CODEX_API_KEY").is_none());
    assert!(env::split_paths(&env::var_os("PATH").unwrap()).all(|dir| {
        ["python", "python3", "python.exe", "python3.exe"]
            .iter()
            .all(|name| !dir.join(name).exists())
    }));
    if exe.file_stem().unwrap() == "route-auth" {
        assert!(args.is_empty());
        #[cfg(unix)]
        assert_eq!(
            fs::canonicalize(env::var_os("HOME").unwrap()).unwrap(),
            fs::canonicalize(&home).unwrap()
        );
        record("auth");
        println!("{}", fs::read_to_string(home.join("route-token")).unwrap());
        return;
    }

    let profile = fs::canonicalize(env::var_os("CODEX_HOME").unwrap()).unwrap();
    assert_ne!(profile, fs::canonicalize(home.join(".codex")).unwrap());
    let fallback = env!("ROUTE_TEST_MODE") == "--auth-fallback";
    let exec = args.iter().any(|a| a == "exec");
    let login_status = args.windows(2).any(|a| a == ["login", "status"]);
    let provider = args.iter().any(|a| a.starts_with("model_provider="));
    if !fallback || provider || (!exec && !login_status) {
        assert!(!profile.join("auth.json").exists());
    }
    assert_ne!(
        fs::canonicalize(env::var_os("HOME").unwrap()).unwrap(),
        fs::canonicalize(&home).unwrap()
    );
    assert_ne!(
        fs::canonicalize(env::current_dir().unwrap()).unwrap(),
        fs::canonicalize(root.join("repo")).unwrap()
    );
    let mut vendor = Command::new(env!("ROUTE_TEST_CODEX"));
    if fallback && login_status {
        record("login-status");
        if fs::read_to_string(root.join("scenario")).unwrap() == "unknown-status" {
            eprintln!("Error checking login status: Not logged in could not be verified");
            std::process::exit(1);
        }
    } else if fallback && exec && !provider {
        assert!(profile.join("auth.json").is_file());
        record("subscription");
        fs::write(
            home.join(".codex/config.toml"),
            "model_provider='discarded'\n",
        )
        .unwrap();
        // The genuine CLI owns the actual HTTP failure. Add a billable sample
        // separately to exercise usage arriving before that terminal failure.
        println!(
            r#"{{"type":"turn.completed","usage":{{"input_tokens":11,"cached_input_tokens":1,"output_tokens":3,"reasoning_output_tokens":1}}}}"#
        );
        std::io::stdout().flush().unwrap();
        vendor.env("CODEX_CA_CERTIFICATE", root.join("ca.pem"));
        vendor.args([
            "-c",
            &format!(
                "openai_base_url=\"{}/subscription\"",
                env!("ROUTE_TEST_URL")
            ),
        ]);
    } else if exec {
        let staged = fs::read_to_string(profile.join("config.toml")).unwrap_or_default();
        let projection = format!("{}\n{staged}", args.join("\n"));
        assert!(projection.contains(env!("ROUTE_TEST_URL")));
        let hostname = env!("ROUTE_TEST_MODE") == "--hostname-only";
        assert!(projection.contains(if hostname {
            "hostname_target"
        } else {
            "fixture_route"
        }));
        for secret in [
            "unselected-provider-marker",
            "unselected-auth-marker",
            "fixture-command-token",
            env!("ROUTE_TEST_BEARER"),
        ] {
            assert!(!projection.contains(secret));
            assert!(!env::vars_os().any(|(_, v)| v.to_string_lossy().contains(secret)));
        }
        #[cfg(unix)]
        if hostname {
            verify_private_bearer(&args, root);
        }
        // Change the operator's route after AutoReview starts Codex. Only the
        // frozen projection should determine where this turn sends its source.
        fs::write(
            home.join(".codex/config.toml"),
            "model_provider = \"discarded\"\n",
        )
        .unwrap();
        record("exec");
        vendor.env("CODEX_CA_CERTIFICATE", root.join("ca.pem"));
    } else {
        assert!(!profile.join("config.toml").exists());
        // Linux's genuine Bubblewrap preflight needs the admitted vendor installation.
        if args.first().is_some_and(|arg| arg == "sandbox") {
            let i = args.iter().position(|arg| arg == "--").unwrap();
            args[i + 1] = env!("ROUTE_TEST_CODEX").to_string();
        }
    }
    vendor.args(args);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        panic!("could not launch installed Codex: {}", vendor.exec());
    }
    #[cfg(windows)]
    std::process::exit(vendor.status().unwrap().code().unwrap_or(1));
}
