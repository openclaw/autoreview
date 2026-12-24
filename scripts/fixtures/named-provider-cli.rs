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
    assert!(!profile.join("auth.json").exists());
    assert_ne!(
        fs::canonicalize(env::var_os("HOME").unwrap()).unwrap(),
        fs::canonicalize(&home).unwrap()
    );
    assert_ne!(
        fs::canonicalize(env::current_dir().unwrap()).unwrap(),
        fs::canonicalize(root.join("repo")).unwrap()
    );
    let mut vendor = Command::new(env!("ROUTE_TEST_CODEX"));
    if args.iter().any(|arg| arg == "exec") {
        let staged = fs::read_to_string(profile.join("config.toml")).unwrap_or_default();
        let projection = format!("{}\n{staged}", args.join("\n"));
        assert!(projection.contains(env!("ROUTE_TEST_URL")));
        assert!(projection.contains("fixture_route"));
        for secret in [
            "unselected-provider-marker",
            "unselected-auth-marker",
            "fixture-command-token",
        ] {
            assert!(!projection.contains(secret));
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
