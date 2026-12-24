// Qualification-only launcher. The runtime receives an installed Codex binary
// with a loopback URL and a synthetic credential. No operator config is used.
use std::io::{Read, Write};
use std::{env, fs, io, process::Command, thread, time::Duration};

fn run(command: &mut Command) -> ! {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        panic!("unable to exec test program: {}", command.exec());
    }
    #[cfg(windows)]
    std::process::exit(command.status().unwrap().code().unwrap_or(1));
}
#[cfg(windows)]
fn measure_native(args: &[std::ffi::OsString]) -> ! {
    use std::os::windows::io::AsRawHandle;
    #[repr(C)]
    #[derive(Default)]
    struct Counters {
        cb: u32,
        faults: u32,
        peak_working_set: usize,
        rest: [usize; 7],
    }
    #[link(name = "psapi")]
    extern "system" {
        fn GetProcessMemoryInfo(
            process: *mut std::ffi::c_void,
            counters: *mut Counters,
            size: u32,
        ) -> i32;
    }
    let mut child = Command::new(&args[1]).args(&args[2..]).spawn().unwrap();
    let mut peak = 0;
    let status = loop {
        let mut counters = Counters::default();
        let size = std::mem::size_of::<Counters>() as u32;
        // Read the kernel-maintained process peak while the child handle is live.
        if unsafe { GetProcessMemoryInfo(child.as_raw_handle(), &mut counters, size) } != 0 {
            peak = peak.max(counters.peak_working_set);
        }
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        thread::sleep(Duration::from_millis(20));
    };
    fs::write(env!("TEST_RSS"), peak.to_string()).unwrap();
    std::process::exit(status.code().unwrap_or(1));
}

#[cfg(windows)]
fn interrupt_in_private_console(args: &[std::ffi::OsString]) -> ! {
    use std::os::windows::process::CommandExt;
    #[link(name = "kernel32")]
    extern "system" {
        fn GenerateConsoleCtrlEvent(event: u32, group: u32) -> i32;
    }
    if args[0] == "interrupt-console" {
        run(Command::new(env::current_exe().unwrap())
            .creation_flags(0x10) // CREATE_NEW_CONSOLE
            .arg("send-interrupt")
            .args(&args[1..]));
    }
    let mut child = Command::new(&args[1])
        .args(&args[2..])
        .creation_flags(0x200) // CREATE_NEW_PROCESS_GROUP
        .spawn()
        .unwrap();
    for _ in 0..1200 {
        if std::path::Path::new(env!("TEST_READY")).exists() {
            // CTRL_BREAK_EVENT addresses only the native process group just created.
            assert_ne!(unsafe { GenerateConsoleCtrlEvent(1, child.id()) }, 0);
            break;
        }
        if let Some(status) = child.try_wait().unwrap() {
            std::process::exit(status.code().unwrap_or(1));
        }
        thread::sleep(Duration::from_millis(50));
    }
    std::process::exit(child.wait().unwrap().code().unwrap_or(1));
}
fn main() {
    let mut args: Vec<_> = env::args_os().skip(1).collect();
    let exe = env::current_exe().unwrap();
    #[cfg(windows)]
    if args.first().is_some_and(|a| a == "measure-native") {
        measure_native(&args);
    }
    #[cfg(windows)]
    if args
        .first()
        .is_some_and(|a| a == "interrupt-console" || a == "send-interrupt")
    {
        interrupt_in_private_console(&args);
    }
    if exe.file_stem().unwrap() == "git" {
        if fs::read_to_string(env!("TEST_BEHAVIOR")).is_ok_and(|b| b == "capture-interrupt")
            && args.windows(2).any(|pair| pair[0] == "cat-file" && pair[1] == "blob")
        {
            fs::write(env!("TEST_READY"), "reading committed archive").unwrap();
            thread::sleep(Duration::from_secs(60));
        }
        run(Command::new(env!("TEST_GIT")).args(args));
    }
    if exe
        .file_stem()
        .unwrap()
        .to_string_lossy()
        .ends_with("-probe")
    {
        let kind = fs::read_to_string(env!("TEST_BEHAVIOR")).unwrap();
        let pi = exe.file_stem().unwrap() == "pi-probe";
        if args.first().is_some_and(|a| a == "--version") {
            println!(
                "{}",
                if kind == "print-old" {
                    "0.1.0"
                } else if pi {
                    "0.79.0"
                } else {
                    "2.1.296"
                }
            );
        } else if args.first().is_some_and(|a| a == "--help") {
            println!(
                "--safe-mode --setting-sources --strict-mcp-config --disallowedTools --tools --thinking --print --no-approve --no-session --no-context-files --no-extensions --no-skills --no-prompt-templates --no-themes --no-tools"
            );
        } else {
            fs::write(env!("TEST_READY"), "started").unwrap();
            if kind == "print-timeout" {
                thread::sleep(Duration::from_secs(30));
            }
            std::process::exit(124);
        }
        return;
    }
    if args.first().is_some_and(|a| a == "descendant") {
        thread::sleep(Duration::from_secs(4));
        fs::write(env!("TEST_ORPHAN"), "escaped").unwrap();
        return;
    }
    let behavior = fs::read_to_string(env!("TEST_BEHAVIOR")).unwrap();
    let vendor_command = || {
        let mut cmd = Command::new(env!("TEST_CODEX"));
        if behavior.starts_with("login-") {
            let origin = env!("TEST_URL").strip_suffix("/v1").unwrap();
            cmd.args(["-c",&format!("chatgpt_base_url=\"{origin}/backend-api/\"")]);
            cmd.env("CODEX_REFRESH_TOKEN_URL_OVERRIDE",format!("{origin}/oauth/token"));
        }
        cmd
    };
    // On Linux the production preflight runs the selected installation in the
    // minimal sandbox. Qualify the real installed executable at its own path.
    if behavior.starts_with("login-") && !args.iter().any(|a| a == "exec") {
        let home = std::path::PathBuf::from(env::var_os("CODEX_HOME").unwrap());
        assert!(!home.join("auth.json").exists(), "credentialed Codex preflight");
        assert!(!home.join("config.toml").exists(), "configured Codex preflight");
        assert!(env::var_os("CODEX_API_KEY").is_none());
    }
    if args.first().is_some_and(|a| a == "sandbox") {
        let i = args.iter().position(|s| s == "--").unwrap();
        args[i + 1] = env!("TEST_CODEX").into();
        let observed = vendor_command()
            .args(args)
            .output()
            .unwrap();
        std::io::stdout().write_all(&observed.stdout).unwrap();
        let mut log = fs::File::create(env!("TEST_DIAG")).unwrap();
        log.write_all(b"sandbox preflight: ").unwrap();
        log.write_all(&observed.stderr).unwrap();
        std::process::exit(observed.status.code().unwrap_or(1));
    }
    if !args.iter().any(|a| a == "exec") {
        fs::write(env!("TEST_DIAG"), "preflight").unwrap();
        let status = vendor_command()
            .args(args)
            .status()
            .unwrap();
        fs::write(env!("TEST_DIAG"), format!("preflight {status}")).unwrap();
        std::process::exit(status.code().unwrap_or(1));
    }
    fs::write(env!("TEST_DIAG"), "exec").unwrap();
    if behavior == "login-file" || behavior == "login-subscription" || behavior.ends_with("-saved") {
        assert!(env::var_os("CODEX_API_KEY").is_none());
    } else { assert_eq!(env::var("CODEX_API_KEY").unwrap(), "fixture"); }
    if let Some(case) = behavior.strip_prefix("login-namespace-") {
        let store = case.split_once('-').unwrap().0;
        use std::path::Path;
        let fixture_root = Path::new(env!("TEST_BEHAVIOR")).parent().unwrap();
        let external = fixture_root.join("operator-home").join(".codex").canonicalize().unwrap();
        let active = std::path::PathBuf::from(env::var_os("CODEX_HOME").unwrap()).canonicalize().unwrap();
        assert_eq!(active, external);
        let store_flag = format!("cli_auth_credentials_store=\"{store}\"");
        assert!(args.iter().any(|a| a == store_flag.as_str()));
        assert!(args.iter().any(|a| a == "--ignore-user-config"));
        assert!(args.iter().any(|a| a == "--ignore-rules"));
        let schema = args.iter().position(|a| a == "--output-schema").unwrap();
        let runtime = Path::new(&args[schema + 1]).parent().unwrap();
        for key in ["HOME", "USERPROFILE"] {
            assert_eq!(std::path::PathBuf::from(env::var_os(key).unwrap()), runtime.join("home"));
        }
        assert_eq!(env::current_dir().unwrap().canonicalize().unwrap(), runtime.join("workspace").canonicalize().unwrap());
        for (key, dir) in [("sqlite_home", "state"), ("log_dir", "log")] {
            let quoted = runtime.join(dir).to_string_lossy().replace('\\', "\\\\");
            let flag = format!("{key}=\"{quoted}\"");
            assert!(args.iter().any(|arg| arg == flag.as_str()));
        }
        if matches!(store, "keyring" | "auto") {
            fs::write(env!("TEST_READY"), store).unwrap();
            std::process::exit(1);
        }
        assert_eq!(store, "ephemeral");
    } else if behavior.starts_with("login-") {
        let private = std::path::PathBuf::from(env::var_os("CODEX_HOME").unwrap());
        assert!(fs::symlink_metadata(private.join("auth.json")).unwrap().file_type().is_symlink());
        assert!(!private.join("config.toml").exists());
    }
    assert!(env::var_os("AUTOREVIEW_UNRELATED_SECRET").is_none());
    assert!(env::split_paths(&env::var_os("PATH").unwrap()).all(|d| {
        ["python", "python3", "python.exe", "python3.exe"]
            .iter()
            .all(|p| !d.join(p).exists())
    }));
    if behavior == "access-retry" {
        assert!(args.iter().any(|a| a == "service_tier=\"flex\""));
    }
    if behavior == "auth-terminal" || behavior == "auth-repeated" {
        if behavior == "auth-terminal" {
            print!(r#"{{"type":"error","message":"invalid "#);
            io::stdout().flush().unwrap();
            thread::sleep(Duration::from_millis(100));
            println!(r#"API key"}}"#);
        } else {
            for _ in 0..3 { eprintln!("401 Unauthorized"); }
        }
        thread::sleep(Duration::from_secs(60));
        return;
    }
    if behavior == "timeout" || behavior == "interrupt" {
        if behavior == "timeout" {
            print!("unterminated-synthetic-row");
            io::stdout().flush().unwrap();
        }
        io::stdin().read_to_end(&mut Vec::new()).unwrap();
        Command::new(&exe).arg("descendant").spawn().unwrap();
        fs::write(env!("TEST_READY"), "started").unwrap();
        thread::sleep(Duration::from_secs(30));
        return;
    }
    if behavior == "stream-stalled" {
        Command::new(&exe).arg("descendant").spawn().unwrap();
        println!("{{\"type\":\"item.completed\",\"item\":{{\"type\":\"agent_message\",\"text\":\"{}\"}}}}", "x".repeat(2_000_000));
        io::stdout().flush().unwrap();
        fs::write(env!("TEST_READY"), "large row written").unwrap();
        thread::sleep(Duration::from_secs(30));
        return;
    }
    let schema = args.iter().position(|a| a == "--output-schema").unwrap() + 1;
    let runtime = std::path::Path::new(&args[schema]).parent().unwrap();
    fs::write(env!("TEST_RUNTIME"), runtime.to_str().unwrap()).unwrap();
    if behavior == "multi-omit-final" {
        // Preserve a genuine completed event, but send its last message elsewhere.
        let index = args
            .iter()
            .position(|a| a == "--output-last-message")
            .unwrap()
            + 1;
        args[index] = std::path::Path::new(&args[index])
            .with_file_name("fixture-last.json")
            .into();
    }
    let mut cmd = vendor_command();
    cmd.args(["-c", &format!("openai_base_url=\"{}\"", env!("TEST_URL"))]);
    cmd.args(args);
    if behavior == "stream" {
        eprintln!("diagnostic canary: unstructured-trace-canary");
        run(&mut cmd);
    }
    let observed = cmd.stdin(std::process::Stdio::inherit()).output().unwrap();
    if behavior == "malformed-billed" {
        println!("invalid JSON before the CLI's billed completion");
    }
    if behavior == "access-retry" && !observed.status.success() {
        // Deliver the actual denied attempt's diagnostics only on stderr.
        // The successful fallback has stdout, so its stage is distinguishable.
        std::io::stderr().write_all(&observed.stdout).unwrap();
        std::io::stderr().write_all(&observed.stderr).unwrap();
    } else {
        std::io::stdout().write_all(&observed.stdout).unwrap();
    }
    let mut diagnostics = fs::File::create(env!("TEST_DIAG")).unwrap();
    diagnostics.write_all(&observed.stdout).unwrap();
    diagnostics.write_all(&observed.stderr).unwrap();
    if behavior == "multi-exit-final" && observed.status.success() {
        std::process::exit(23);
    }
    std::process::exit(observed.status.code().unwrap_or(1));
}
