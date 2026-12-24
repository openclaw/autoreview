use crate::capture;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::env;
use std::fs::{self, File};
use std::io;
use std::path::Path;

const INSTRUCTIONS: &[u8] = include_bytes!("../skills/autoreview/SKILL.md");
const POWERSHELL: &[u8] = include_bytes!("../skills/autoreview/scripts/autoreview.ps1");
const HELPER: &str = if cfg!(windows) {
    "scripts/autoreview.exe"
} else {
    "scripts/autoreview"
};

pub fn build_info(digest: &str) -> Value {
    json!({"name":"autoreview","version":env!("CARGO_PKG_VERSION"),
        "source_revision":match env!("AUTOREVIEW_SOURCE_REVISION") { "" => None, r => Some(r) },
        "target":env!("AUTOREVIEW_TARGET"),"executable_sha256":digest,
        "os":env::consts::OS,"arch":env::consts::ARCH})
}
fn digest(path: &Path) -> io::Result<String> {
    capture::hash_stream(File::open(path)?, |_| {}).map(|(_, sha)| sha)
}
fn manifest(executable: &str) -> Value {
    json!({"schema_version":1,"build":build_info(executable),"entrypoint":HELPER,
        "files":{"SKILL.md":hex::encode(Sha256::digest(INSTRUCTIONS)),
            "scripts/autoreview.ps1":hex::encode(Sha256::digest(POWERSHELL)),
            (HELPER):executable}})
}

// Verify with an independently selected executable, including Cargo builds
// whose bytes may differ from the release archives at the same source commit.
pub fn verify(dir: &Path) -> io::Result<Value> {
    let info = manifest(&digest(&env::current_exe()?)?);
    let stored: Value = serde_json::from_reader(File::open(dir.join("skill.json"))?)?;
    if stored != info {
        return Err(io::Error::other(
            "skill identity differs from the selected executable",
        ));
    }
    for (name, expected) in info["files"].as_object().unwrap() {
        let path = dir.join(name);
        #[cfg(unix)]
        if name == HELPER {
            use std::os::unix::fs::PermissionsExt;
            if path.metadata()?.permissions().mode() & 0o111 == 0 {
                return Err(io::Error::other(
                    "installed skill helper lacks execute permission",
                ));
            }
        }
        if !path.is_file() || digest(&path)? != expected.as_str().unwrap() {
            return Err(io::Error::other(format!(
                "installed skill file differs: {name}"
            )));
        }
    }
    Ok(info)
}

fn versioned(dir: &Path, sha: &str) -> std::path::PathBuf {
    dir.parent().unwrap().join(".autoreview-versions").join(sha)
}
fn verify_selection(dir: &Path, link: bool) -> io::Result<Value> {
    let info = verify(dir)?;
    let stored = dir.symlink_metadata()?.is_symlink();
    if stored != link
        || (link
            && dir.canonicalize()?
                != versioned(dir, info["build"]["executable_sha256"].as_str().unwrap())
                    .canonicalize()?)
    {
        return Err(io::Error::other(
            "skill directory already has a different installation selection",
        ));
    }
    Ok(info)
}
fn publish(stage: &Path, dir: &Path) -> io::Result<()> {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        use rustix::fs::{CWD, RenameFlags, renameat_with};
        Ok(renameat_with(CWD, stage, CWD, dir, RenameFlags::NOREPLACE)?)
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        fs::rename(stage, dir)
    }
}

pub fn export(dir: &Path, link: bool) -> io::Result<Value> {
    if !dir.is_absolute() || dir.file_name().is_none() {
        return Err(io::Error::other(
            "skill destination must be an absolute directory path",
        ));
    }
    if dir.try_exists()? {
        return verify_selection(dir, link);
    }
    let parent = dir.parent().unwrap();
    fs::create_dir_all(parent)?;
    let stage = tempfile::Builder::new()
        .prefix(".autoreview-skill-")
        .tempdir_in(parent)?;
    let executable = env::current_exe()?.canonicalize()?;
    if link {
        // Package managers may replace their bin path in place. Publish a
        // directory link to a content-addressed copy so a later reinstall
        // cannot run a different binary with the old skill instructions.
        let store = versioned(dir, &digest(&executable)?);
        let pending = stage.path().join("selection");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&store, &pending)?;
        #[cfg(windows)]
        std::os::windows::fs::symlink_dir(&store, &pending)?;
        let receipt = export(&store, false)?;
        return match publish(&pending, dir) {
            Ok(()) => Ok(receipt),
            Err(_) if dir.is_dir() => verify_selection(dir, true),
            Err(e) => Err(e),
        };
    }
    fs::create_dir(stage.path().join("scripts"))?;
    fs::write(stage.path().join("SKILL.md"), INSTRUCTIONS)?;
    fs::write(stage.path().join("scripts/autoreview.ps1"), POWERSHELL)?;
    fs::copy(&executable, stage.path().join(HELPER))?;
    let receipt = manifest(&digest(&executable)?);
    fs::write(
        stage.path().join("skill.json"),
        serde_json::to_vec_pretty(&receipt)?,
    )?;
    verify(stage.path())?;
    // Publish a complete directory. A concurrent exporter of this exact
    // build may win. A different populated installation is never replaced.
    match publish(stage.path(), dir) {
        Ok(()) => {
            let _ = stage.keep();
            Ok(receipt)
        }
        Err(_) if dir.is_dir() => verify_selection(dir, link),
        Err(err) => Err(err),
    }
}
