use std::{env, fs, io};

fn main() {
    println!("cargo:rerun-if-env-changed=AUTOREVIEW_BUILD_REVISION");
    println!("cargo:rerun-if-changed=build.rs");
    let target = env::var("TARGET").expect("Cargo supplies the target triple");
    println!("cargo:rustc-env=AUTOREVIEW_TARGET={target}");

    // Cargo supplies VCS metadata in the source crate. An archive rebuilt
    // inside an unrelated repository must never inherit that repository's HEAD.
    let revision = match fs::read(".cargo_vcs_info.json") {
        Ok(bytes) => {
            println!("cargo:rerun-if-changed=.cargo_vcs_info.json");
            let vcs: serde_json::Value =
                serde_json::from_slice(&bytes).expect("invalid packaged Cargo VCS metadata");
            if vcs.pointer("/git/dirty").and_then(|v| v.as_bool()) == Some(true) {
                None
            } else {
                vcs.pointer("/git/sha1")
                    .and_then(|v| v.as_str())
                    .map(str::to_owned)
            }
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            env::var("AUTOREVIEW_BUILD_REVISION").ok()
        }
        Err(err) => panic!("cannot read packaged Cargo VCS metadata: {err}"),
    };
    if let Some(sha) = &revision {
        assert!(
            matches!(sha.len(), 40 | 64) && sha.bytes().all(|c| c.is_ascii_hexdigit()),
            "invalid build source revision"
        );
    }
    println!(
        "cargo:rustc-env=AUTOREVIEW_SOURCE_REVISION={}",
        revision.unwrap_or_default()
    );
}
