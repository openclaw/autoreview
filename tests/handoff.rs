#[cfg(unix)]
mod posix {
    use serde_json::{Value, json};
    use std::fs;
    use std::os::unix::fs::{PermissionsExt, symlink};
    use std::path::{Path, PathBuf};
    use std::process::{Command, Output};
    use tempfile::{TempDir, tempdir};

    const RUN: &str = "ab0123456789abcdef0123456789abcd";
    const HASH: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

    struct Exchange {
        parent: TempDir,
        dir: PathBuf,
    }

    impl Exchange {
        fn new() -> Self {
            let parent = tempdir().unwrap();
            let dir = parent.path().join("exchange");
            fs::create_dir(&dir).unwrap();
            for path in [parent.path(), &dir] {
                fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
            }
            fs::write(dir.join(".lock"), []).unwrap();
            fs::write(
                dir.join("1.request.json"),
                json!({
                    "run_id": RUN, "pass": 1, "prompt_sha256": HASH,
                })
                .to_string(),
            )
            .unwrap();
            Self { parent, dir }
        }

        fn spool(&self) -> PathBuf {
            self.parent
                .path()
                .join(format!("exchange.{RUN}.1.response.json"))
        }

        fn submit(&self, spool: &Path) -> Output {
            Command::new(env!("CARGO_BIN_EXE_autoreview"))
                .current_dir(self.parent.path())
                .args(["--native-submit"])
                .arg(&self.dir)
                .arg(spool)
                .output()
                .unwrap()
        }
    }

    fn response() -> Value {
        json!({"run_id":RUN,"pass":1,"prompt_sha256":HASH,"status":"done","output":"review ✓"})
    }

    #[test]
    fn commits_exact_spool_bytes_once() {
        let exchange = Exchange::new();
        let spool = exchange.spool();
        let raw = serde_json::to_vec_pretty(&response()).unwrap();
        fs::write(&spool, &raw).unwrap();
        assert!(exchange.submit(&spool).status.success());
        assert!(!spool.exists());
        let ready: Value =
            serde_json::from_slice(&fs::read(exchange.dir.join("1.ready")).unwrap()).unwrap();
        assert_eq!(ready, json!({"run_id":RUN,"pass":1,"bytes":raw.len()}));
        let other = response().to_string();
        fs::write(&spool, other).unwrap();
        assert!(!exchange.submit(&spool).status.success());
        assert!(!spool.exists());
        assert_eq!(fs::read(exchange.dir.join("1.result.json")).unwrap(), raw);
    }

    #[test]
    fn concurrent_collectors_have_one_winner() {
        let exchange = Exchange::new();
        let spool = exchange.spool();
        let raw = response().to_string();
        fs::write(&spool, &raw).unwrap();
        let children: Vec<_> = (0..4)
            .map(|_| {
                Command::new(env!("CARGO_BIN_EXE_autoreview"))
                    .arg("--native-submit")
                    .arg(&exchange.dir)
                    .arg(&spool)
                    .stderr(std::process::Stdio::null())
                    .spawn()
                    .unwrap()
            })
            .collect();
        let winners = children
            .into_iter()
            .map(|mut child| child.wait().unwrap())
            .filter(|status| status.success())
            .count();
        assert_eq!(winners, 1);
        assert_eq!(
            fs::read_to_string(exchange.dir.join("1.result.json")).unwrap(),
            raw
        );
        assert!(exchange.dir.join("1.ready").exists());
        assert!(!spool.exists());
    }

    #[test]
    fn invalid_or_late_submission_releases_only_its_spool() {
        for case in [
            "cross-run",
            "wrong-pass",
            "wrong-digest",
            "over-limit",
            "truncated",
            "retired",
        ] {
            let exchange = Exchange::new();
            let spool = exchange.spool();
            let mut value = response();
            match case {
                "cross-run" => value["run_id"] = "other".into(),
                "wrong-pass" => value["pass"] = 2.into(),
                "wrong-digest" => value["prompt_sha256"] = "other".into(),
                "retired" => fs::remove_dir_all(&exchange.dir).unwrap(),
                _ => {}
            }
            let bytes = match case {
                "over-limit" => vec![b' '; 2_000_001],
                "truncated" => b"{".to_vec(),
                _ => serde_json::to_vec(&value).unwrap(),
            };
            fs::write(&spool, bytes).unwrap();
            assert!(!exchange.submit(&spool).status.success(), "{case}");
            assert!(!spool.exists(), "{case}");
            assert!(!exchange.dir.join("1.ready").exists(), "{case}");
            assert!(!exchange.dir.join("1.submitted").exists(), "{case}");
            if case == "retired" {
                assert!(!exchange.dir.exists());
            }
        }
    }

    #[test]
    fn refuses_shared_parent_and_linked_input() {
        let exchange = Exchange::new();
        let spool = exchange.spool();
        let owned = exchange.parent.path().join("elsewhere");
        fs::write(&owned, response().to_string()).unwrap();
        symlink(&owned, &spool).unwrap();
        assert!(!exchange.submit(&spool).status.success());
        fs::remove_file(&spool).unwrap();
        fs::hard_link(&owned, &spool).unwrap();
        assert!(!exchange.submit(&spool).status.success());
        assert!(owned.exists());
        fs::remove_file(&spool).unwrap();
        fs::write(&spool, response().to_string()).unwrap();
        fs::set_permissions(exchange.parent.path(), fs::Permissions::from_mode(0o755)).unwrap();
        assert!(!exchange.submit(&spool).status.success());
        assert!(spool.exists());
        assert!(!exchange.dir.join("1.ready").exists());
    }
}

#[cfg(not(unix))]
#[test]
fn legacy_guest_protocol_reports_unsupported_custody() {
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_autoreview"))
        .args(["--native-submit", "handoff", "response"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(
        String::from_utf8(output.stderr)
            .unwrap()
            .contains("POSIX directory custody")
    );
    assert!(output.stdout.is_empty());
}
