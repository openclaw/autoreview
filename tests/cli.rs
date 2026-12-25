use sha2::{Digest, Sha256};
use std::fs;
use std::path::Path;
use std::process::{Command, Output};
use tempfile::{TempDir, tempdir};

fn autoreview(repo: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_autoreview"))
        .current_dir(repo)
        .args(args)
        .output()
        .unwrap()
}

fn git(repo: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .current_dir(repo)
        .args([
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.invalid",
            "-c",
            "commit.gpgSign=false",
            "-c",
            "core.autocrlf=false",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout)
        .unwrap()
        .trim_end()
        .to_owned()
}

fn fixture(contents: &[u8], format: &str) -> TempDir {
    let directory = tempdir().unwrap();
    let repo = directory.path();
    git(
        repo,
        &["init", "--quiet", &format!("--object-format={format}")],
    );
    fs::create_dir(repo.join("nested")).unwrap();
    fs::write(repo.join("nested/report [draft].txt"), contents).unwrap();
    git(repo, &["add", "--all"]);
    git(repo, &["commit", "-qm", "fixture"]);
    directory
}

fn manifest(repo: &Path, revision: &str, file: &str) -> serde_json::Value {
    let out = autoreview(repo, &["capture", "--commit", revision, "--path", file]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).unwrap()
}

#[test]
fn version_hashes_the_executing_file_outside_a_repository() {
    let directory = tempdir().unwrap();
    let output = autoreview(directory.path(), &["--version"]);
    let bytes = fs::read(env!("CARGO_BIN_EXE_autoreview")).unwrap();
    let digest = hex::encode(Sha256::digest(bytes));
    assert!(output.status.success());
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        format!("autoreview source-sha256:{digest}\n")
    );
    let info: serde_json::Value =
        serde_json::from_slice(&autoreview(directory.path(), &["--build-info"]).stdout).unwrap();
    assert_eq!(info["executable_sha256"], digest);
    assert_eq!(info["version"], env!("CARGO_PKG_VERSION"));
}

#[test]
fn help_and_missing_values_stop_before_repository_or_reviewer_access() {
    let dir = tempdir().unwrap();
    for args in [
        vec!["--help"],
        vec!["-h"],
        vec!["--engine", "claude", "--help"],
    ] {
        let out = autoreview(dir.path(), &args);
        assert!(out.status.success());
        let usage = String::from_utf8(out.stdout).unwrap();
        for control in [
            "--model",
            "--no-tools",
            "--max-priority",
            "--engine-timeout-seconds",
            "harness --fixture benign",
        ] {
            assert!(usage.contains(control), "missing {control} in help");
        }
    }
    for args in [
        ["--prompt", "--dry-run"],
        ["--dataset", "--no-web-search"],
        ["--prompt", "-h"],
        ["--prompt", "--"],
    ] {
        let out = autoreview(dir.path(), &args);
        assert_eq!(out.status.code(), Some(2));
        assert!(
            String::from_utf8(out.stderr)
                .unwrap()
                .contains(&format!("missing value for {}", args[0]))
        );
    }
    for value in ["-", "-1", "-.5", "-one literal phrase"] {
        assert!(
            autoreview(dir.path(), &["--prompt", value, "--help"])
                .status
                .success()
        );
    }
    assert!(
        autoreview(dir.path(), &["--prompt=--dry-run", "--help"])
            .status
            .success()
    );
    let first = autoreview(dir.path(), &["--version"]);
    let last = autoreview(dir.path(), &["--mode", "local", "--version"]);
    assert!(last.status.success());
    assert_eq!(first.stdout, last.stdout);
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
}

#[test]
fn captures_pinned_bytes_in_both_git_object_formats() {
    let original: Vec<u8> = (0_u8..=255).cycle().take(1024 * 1024 + 7).collect();
    let name = "nested/report [draft].txt";
    for format in ["sha1", "sha256"] {
        let directory = fixture(&original, format);
        let repo = directory.path();
        let commit = git(repo, &["rev-parse", "HEAD"]);
        let blob = git(repo, &["rev-parse", &format!("HEAD:{name}")]);
        fs::write(repo.join(name), "different staged bytes\n").unwrap();
        git(repo, &["add", "--all"]);
        fs::write(repo.join(name), "different working bytes\n").unwrap();
        let actual = manifest(&repo.join("nested"), &commit, name);
        assert_eq!(
            actual,
            serde_json::json!({
                "commit":commit, "blob":blob, "path":name, "mode":"100644",
                "bytes":original.len(), "sha256":hex::encode(Sha256::digest(&original))
            })
        );
    }
}

#[test]
fn empty_committed_file_and_failure_paths_are_distinct() {
    let directory = fixture(b"", "sha1");
    let repo = directory.path();
    let file = "nested/report [draft].txt";
    let actual = manifest(repo, "HEAD", file);
    assert_eq!(actual["bytes"], 0);
    assert_eq!(actual["sha256"], hex::encode(Sha256::digest([])));
    for (revision, path) in [
        ("HEAD", "nested"),
        ("HEAD", "absent"),
        ("missing-ref", file),
        ("HEAD", "../outside"),
        ("HEAD", "/outside"),
        ("HEAD", "nested/*.txt"),
    ] {
        let result = autoreview(repo, &["capture", "--path", path, "--commit", revision]);
        assert!(!result.status.success(), "{revision} {path}");
        assert!(result.stdout.is_empty());
    }
    let review = autoreview(repo, &["--mode", "local"]);
    assert!(!review.status.success());
    assert!(review.stdout.is_empty());
}

#[test]
fn symlink_tree_entry_is_rejected_even_when_checkout_materializes_it_as_text() {
    let directory = fixture(b"target\n", "sha1");
    let repo = directory.path();
    let blob = git(repo, &["rev-parse", "HEAD:nested/report [draft].txt"]);
    git(
        repo,
        &[
            "update-index",
            "--add",
            "--cacheinfo",
            &format!("120000,{blob},alias"),
        ],
    );
    git(repo, &["commit", "-qm", "link fixture"]);
    let result = autoreview(repo, &["capture", "--commit", "HEAD", "--path", "alias"]);
    assert!(!result.status.success());
    assert!(result.stdout.is_empty());
}

#[test]
fn native_commit_refuses_unsupported_input_before_launch() {
    let directory = tempdir().unwrap();
    let repo = directory.path().join("repo");
    fs::create_dir(&repo).unwrap();
    git(&repo, &["init", "--template="]);
    let status = directory.path().join("status.json");
    for (name, body) in [
        ("settings.secret.txt", "SECRET_FIXTURE\0"),
        ("binary.js", "\0\u{0001}"),
    ] {
        fs::write(repo.join(name), body).unwrap();
        git(&repo, &["add", "--", name]);
        git(&repo, &["commit", "-qm", "unsupported input"]);
        fs::write(&status, "old clean status").unwrap();
        let out = autoreview(
            &repo,
            &[
                "--mode",
                "commit",
                "--codex-bin",
                "missing-reviewer",
                "--status-output",
                status.to_str().unwrap(),
            ],
        );
        assert!(!out.status.success());
        let err = String::from_utf8(out.stderr).unwrap();
        assert!(err.contains("binary"), "{err}");
        assert!(!err.contains("SECRET_FIXTURE"));
        assert!(!status.exists());
    }
}

#[test]
fn native_commit_refuses_output_aliases_before_clearing_status() {
    let directory = tempdir().unwrap();
    let repo = directory.path().join("repo");
    fs::create_dir(&repo).unwrap();
    git(&repo, &["init", "--template="]);
    let json = directory.path().join("report.json");
    let status = directory.path().join("status.json");
    fs::write(&json, "prior report").unwrap();
    fs::hard_link(&json, &status).unwrap();
    let out = autoreview(
        &repo,
        &[
            "--mode",
            "commit",
            "--json-output",
            json.to_str().unwrap(),
            "--status-output",
            status.to_str().unwrap(),
        ],
    );
    assert!(!out.status.success());
    assert!(String::from_utf8(out.stderr).unwrap().contains("distinct"));
    assert_eq!(fs::read(&status).unwrap(), b"prior report");
}

#[test]
fn native_commit_serializes_writers_and_rejects_filesystem_aliases() {
    let base = tempdir().unwrap();
    let repo = base.path().join("repo");
    fs::create_dir(&repo).unwrap();
    git(&repo, &["init", "--template="]);
    let status = base.path().join("status.json");
    fs::write(&status, b"prior").unwrap();
    let lock = fs::File::create(base.path().join(".status.json.autoreview.lock")).unwrap();
    fs2::FileExt::try_lock_exclusive(&lock).unwrap();
    let out = autoreview(
        &repo,
        &[
            "--mode",
            "commit",
            "--status-output",
            status.to_str().unwrap(),
        ],
    );
    assert!(String::from_utf8(out.stderr).unwrap().contains("in use"));
    assert_eq!(fs::read(&status).unwrap(), b"prior");
    let a = base.path().join("é.json");
    let b = base.path().join("e\u{301}.json");
    fs::write(&a, "probe").unwrap();
    let aliases = b.exists();
    fs::remove_file(&a).unwrap();
    if aliases {
        let out = autoreview(
            &repo,
            &[
                "--mode",
                "commit",
                "--json-output",
                a.to_str().unwrap(),
                "--status-output",
                b.to_str().unwrap(),
            ],
        );
        assert!(String::from_utf8(out.stderr).unwrap().contains("distinct"));
    }
}

#[test]
fn installed_skill_is_bound_to_its_binary_and_is_never_overwritten() {
    let root = tempdir().unwrap();
    let dest = root.path().join("selected skill");
    let dir = dest.to_str().unwrap();
    let export = || autoreview(root.path(), &["skill", "export", "--dir", dir]);
    let verify = || autoreview(root.path(), &["skill", "verify", "--dir", dir]);
    assert!(export().status.success());
    assert_eq!(export().stdout, verify().stdout);
    #[cfg(unix)]
    {
        let verified = autoreview(root.path(), &["guest", "verify", dir]);
        assert!(verified.status.success());
        assert_eq!(verified.stdout, b"autoreview-exec-v1");
    }
    let saved = fs::read(dest.join("SKILL.md")).unwrap();
    fs::write(dest.join("SKILL.md"), b"obsolete instructions").unwrap();
    assert!(!verify().status.success());
    #[cfg(unix)]
    assert!(
        !autoreview(root.path(), &["guest", "verify", dir])
            .status
            .success()
    );
    assert!(!export().status.success());
    assert_eq!(
        fs::read(dest.join("SKILL.md")).unwrap(),
        b"obsolete instructions"
    );
    fs::write(dest.join("SKILL.md"), saved).unwrap();
    let info: serde_json::Value = serde_json::from_slice(&verify().stdout).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let exe = dest.join(info["entrypoint"].as_str().unwrap());
        fs::set_permissions(&exe, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(!verify().status.success());
        assert!(!export().status.success());
        fs::set_permissions(exe, fs::Permissions::from_mode(0o755)).unwrap();
    }
    fs::remove_file(dest.join(info["entrypoint"].as_str().unwrap())).unwrap();
    assert!(!verify().status.success());
    #[cfg(unix)]
    {
        let link = root.path().join("linked skill");
        let path = link.to_str().unwrap();
        let original = root.path().join("cargo-install");
        fs::copy(env!("CARGO_BIN_EXE_autoreview"), &original).unwrap();
        assert!(
            Command::new(&original)
                .args(["skill", "export", "--dir", path, "--symlink"])
                .output()
                .unwrap()
                .status
                .success()
        );
        assert!(link.symlink_metadata().unwrap().is_symlink());
        fs::write(original, b"reinstalled in place").unwrap();
        assert!(
            Command::new(link.join("scripts/autoreview"))
                .arg("--version")
                .output()
                .unwrap()
                .status
                .success()
        );
        assert!(
            autoreview(root.path(), &["skill", "verify", "--dir", path])
                .status
                .success()
        );
    }
}
