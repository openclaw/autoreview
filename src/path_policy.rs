use regex::Regex;
use std::sync::LazyLock;

// Keep the shipped v0.12.0 distinction between tracked source and newly
// discovered files. The same path can have different roles in local review.
static STORE_DIR: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
    r"(?i)^(?:.*[._-])?(?:secrets?|credentials?|service[-_]?account|private[-_]?key|api[-_]?key)(?:[._-].*)?$"
).unwrap()
});
static DATA_NAME: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
    r"(?i)^(?:[^/]*[._-])?(?:secrets?|credentials?|service[-_]?account|private[-_]?key|api[-_]?key|tokens?)(?:[._-][^/]*)?\.(?:json|ya?ml|toml|ini|conf|config|txt|csv|sql\.gz)$"
).unwrap()
});
static STORE_NAME: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)^(?:secrets?|credentials?|service[-_]?account|private[-_]?key|api[-_]?key|tokens?)$",
    )
    .unwrap()
});
static LOOSE_NAME: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(?:secret|token|credential|service[-_]?account|private[-_]?key|api[-_]?key)")
        .unwrap()
});
static DESIGN_TOKEN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)^design[-_]?tokens?\.json$").unwrap());
static RFC: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[0-9]{4}-[a-z0-9]+(?:-[a-z0-9]+)*$").unwrap());

pub const OMITTED: &str = "[security-sensitive review material omitted before model review]";

pub fn canonical(path: &str) -> bool {
    !path.contains('\\')
        && !path.chars().any(char::is_control)
        && path
            .split('/')
            .all(|p| !matches!(p, "" | "." | "..") && !p.eq_ignore_ascii_case(".git"))
}

fn env_name(name: &str, tracked: bool, last: bool) -> bool {
    if tracked
        && last
        && matches!(
            name,
            ".env.example"
                | ".env.sample"
                | ".env.template"
                | ".env_example"
                | ".env_sample"
                | ".env_template"
                | ".env-example"
                | ".env-sample"
                | ".env-template"
        )
    {
        return false;
    }
    name == ".env"
        || name.starts_with(".env.")
        || name.starts_with(".env-")
        || name.starts_with(".env_")
}

fn openssh_private_key(name: &str) -> bool {
    // Branch capture uses the same suffix test before it attaches an image.
    if crate::images::Format::from_path(name).is_some() {
        return false;
    }
    let without_pub = name.strip_suffix(".pub").unwrap_or(name);
    let stem = without_pub
        .rsplit_once('.')
        .map(|(stem, _)| stem)
        .unwrap_or(without_pub);
    let folded = stem.replace('-', "_");
    matches!(
        folded.as_str(),
        "id_rsa" | "id_dsa" | "id_ecdsa" | "id_ed25519"
    )
}

fn sensitive_name(name: &str, tracked: bool) -> bool {
    classified_name(name, tracked, false)
}

fn classified_name(name: &str, tracked: bool, leaf: bool) -> bool {
    if env_name(name, tracked, true) || matches!(name, ".netrc" | ".git-credentials") {
        return true;
    }
    // OpenSSH names apply to the file, not to a parent directory.
    if (leaf && openssh_private_key(name))
        || name
            .rsplit_once('.')
            .is_some_and(|(_, s)| matches!(s, "pem" | "p12" | "pfx" | "key"))
    {
        return true;
    }
    if tracked {
        STORE_NAME.is_match(name) || DATA_NAME.is_match(name)
    } else {
        LOOSE_NAME.is_match(name)
    }
}

fn source_extension(name: &str) -> bool {
    std::path::Path::new(name)
        .extension()
        .and_then(|s| s.to_str())
        .is_some_and(|s| {
            matches!(
                s,
                "c" | "cc"
                    | "cpp"
                    | "cs"
                    | "go"
                    | "h"
                    | "hpp"
                    | "java"
                    | "js"
                    | "jsx"
                    | "kt"
                    | "mjs"
                    | "php"
                    | "py"
                    | "rb"
                    | "rs"
                    | "sh"
                    | "swift"
                    | "ts"
                    | "tsx"
                    | "vue"
            )
        })
}

fn document(parts: &[&str]) -> bool {
    let [a, b, dir, file] = parts else {
        return false;
    };
    if matches!(
        (*a, *b, *dir),
        ("docs", "flows", "credential-source-egress")
            | (
                "docs",
                "reference",
                "repository-credentials" | "credential-sources"
            )
            | ("specs", "rfcs", "0023-egress-proxy-credential-lifecycle")
    ) && file.ends_with(".md")
        && !classified_name(&file.to_ascii_lowercase(), false, true)
    {
        return true;
    }
    if !matches!((*a, *b), ("specs" | "docs", "rfcs"))
        || !RFC.is_match(dir)
        || !matches!(
            *file,
            "README.md" | "index.md" | "contracts.md" | "design.md" | "security.md"
        )
    {
        return false;
    }
    let title = dir
        .split('-')
        .map(|s| {
            if matches!(s, "credentials" | "credential") {
                "source"
            } else {
                s
            }
        })
        .collect::<Vec<_>>()
        .join("-");
    !sensitive_name(&title, false)
}

// Supplied evidence always excludes private storage. Committed context may
// use the tracked source-name exceptions, with exact blob pins handled by
// the context reader for the three explicitly reviewed paths.
pub fn evidence_sensitive(path: &str, committed: bool) -> bool {
    if sensitive(path, committed, true) {
        return true;
    }
    if !committed {
        return false;
    }
    let lower = path.to_lowercase();
    let parts: Vec<_> = lower.split('/').collect();
    parts.iter().any(|p| matches!(*p, "private" | ".docker"))
        || parts[..parts.len() - 1]
            .iter()
            .any(|p| STORE_NAME.is_match(p) && !matches!(*p, "token" | "tokens"))
}

pub fn sensitive(path: &str, tracked: bool, regular: bool) -> bool {
    let parts: Vec<_> = path.split('/').collect();
    let lower = path.to_lowercase();
    let policy_path = if tracked {
        lower
            .strip_suffix(".json.gz")
            .map(|prefix| format!("{prefix}.json"))
    } else {
        None
    };
    let lowered: Vec<_> = policy_path
        .as_deref()
        .unwrap_or(&lower)
        .split('/')
        .collect();
    let (name, dirs) = lowered.split_last().unwrap();
    let name = *name;
    if lowered.iter().any(|p| {
        matches!(*p, ".aws" | ".azure" | ".gnupg" | ".ssh")
            || !tracked && matches!(*p, "private" | ".docker")
    }) || lowered.windows(2).any(|pair| pair == [".config", "gcloud"])
        || lowered.ends_with(&[".docker", "config.json"])
    {
        return true;
    }
    let credential_dir = dirs.iter().any(|d| STORE_DIR.is_match(d));
    let skill_doc = matches!(name, "agents.md" | "claude.md" | "skill.md")
        && (dirs.first() == Some(&"skills")
            || dirs
                .windows(2)
                .any(|pair| pair == [".agents", "skills"] || pair == [".claude", "skills"]));
    if credential_dir
        && (!tracked || !(source_extension(name) || skill_doc || regular && document(&parts)))
    {
        return true;
    }
    if lowered
        .iter()
        .any(|part| matches!(*part, "token" | "tokens"))
    {
        let normalized = name
            .strip_suffix(".json.gz")
            .map(|prefix| format!("{prefix}.json"));
        let leaf = normalized.as_deref().unwrap_or(name);
        let (stem, ext) = leaf
            .strip_suffix(".sql.gz")
            .map(|s| (s, "sql.gz"))
            .unwrap_or_else(|| leaf.rsplit_once('.').unwrap_or((leaf, "")));
        if matches!(
            stem,
            "access"
                | "account"
                | "auth"
                | "cache"
                | "credential"
                | "credentials"
                | "device"
                | "id"
                | "prod"
                | "production"
                | "refresh"
                | "secret"
                | "secrets"
                | "session"
                | "store"
                | "token"
                | "tokens"
                | "user"
        ) && matches!(
            ext,
            "" | "conf"
                | "config"
                | "csv"
                | "dat"
                | "db"
                | "enc"
                | "ini"
                | "json"
                | "jsonl"
                | "jwt"
                | "sqlite"
                | "sqlite3"
                | "sql.gz"
                | "txt"
                | "toml"
                | "yaml"
                | "yml"
        ) {
            return true;
        }
    }
    if !dirs.iter().any(|d| env_name(d, tracked, false)) && !classified_name(name, tracked, true) {
        return false;
    }
    if parts.len() == 3
        && parts[..2] == [".github", "workflows"]
        && (parts[2].ends_with(".yml") || parts[2].ends_with(".yaml"))
        && !openssh_private_key(name)
    {
        return false;
    }
    if !tracked
        && parts.last() == Some(&"CredentialFile.swift")
        && !dirs.iter().any(|d| sensitive_name(d, false))
    {
        return false;
    }
    !(DESIGN_TOKEN.is_match(name)
        && dirs.iter().all(|d| {
            matches!(
                *d,
                "design-token"
                    | "design-tokens"
                    | "design_token"
                    | "design_tokens"
                    | "token"
                    | "tokens"
            ) || !sensitive_name(d, tracked)
        }))
}

#[cfg(test)]
mod tests {
    use super::sensitive;
    use serde::Deserialize;

    #[derive(Deserialize)]
    struct ReleaseCases {
        release: String,
        helper_sha256: String,
        cases: Vec<(String, bool, bool, bool)>,
    }

    #[test]
    fn matches_released_path_policy_for_each_source_kind() {
        let reference: ReleaseCases =
            serde_json::from_str(include_str!("../tests/fixtures/path-policy.json")).unwrap();
        assert_eq!(reference.release, "v0.12.0");
        assert_eq!(
            reference.helper_sha256,
            "d4bb9f572407ede62c0a244ca37c4f32c0be511d04741a337e06603b9f8968cb"
        );
        for (path, tracked, nonregular, untracked) in reference.cases {
            assert_eq!(sensitive(&path, true, true), tracked, "tracked {path}");
            assert_eq!(
                sensitive(&path, true, false),
                nonregular,
                "nonregular {path}"
            );
            assert_eq!(sensitive(&path, false, true), untracked, "untracked {path}");
        }
    }

    #[test]
    fn hyphenated_openssh_private_key_names_are_sensitive() {
        for name in [
            "id_rsa",
            "id-rsa",
            "id-rsa.pub",
            "id_rsa.txt",
            "ID-ECDSA.txt",
            "notes/id-dsa.txt",
            "keys/id-ed25519.md",
            "id_ed25519.pub",
        ] {
            assert!(sensitive(name, true, true), "tracked {name}");
            assert!(sensitive(name, false, true), "untracked {name}");
        }
        assert!(!sensitive("readme.txt", true, true));
        assert!(!sensitive("tokenizer.py", true, true));
        for image in [
            "id-rsa.png",
            "id-ed25519.jpg",
            "id_dsa.jpeg",
            "id-ecdsa.webp",
        ] {
            assert!(!sensitive(image, true, true), "image {image}");
        }
        assert!(sensitive(".github/workflows/id-rsa.yml", true, true));
        assert!(sensitive(".github/workflows/id-ed25519.yaml", false, true));
        assert!(!sensitive(".github/workflows/secret-scan.yml", true, true));
        assert!(!sensitive(".github/workflows/ci.yml", true, true));
        assert!(sensitive("id-rsa.png.pub", true, true));
        assert!(!sensitive("fixtures/id-rsa/design-tokens.json", true, true));
        assert!(sensitive("fixtures/id-rsa/id-ed25519.txt", true, true));
    }
}
