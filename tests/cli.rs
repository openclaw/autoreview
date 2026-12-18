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
    let digest = format!("{:x}", Sha256::digest(bytes));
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
                "bytes":original.len(), "sha256":format!("{:x}",Sha256::digest(&original))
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
    assert_eq!(actual["sha256"], format!("{:x}", Sha256::digest([])));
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
