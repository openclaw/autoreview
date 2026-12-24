use crate::commit::Repository;
use std::io;
use unicode_normalization::UnicodeNormalization;

fn invalid() -> io::Error {
    io::Error::other("Codex route requires an exact API hostname without scheme, port or path")
}

pub fn normalize(value: &str) -> io::Result<String> {
    if value.is_empty()
        || value
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || "/\\@?#%[]".contains(c))
    {
        return Err(invalid());
    }
    if let Ok(ip) = value.parse::<std::net::IpAddr>() {
        return Ok(ip.to_string());
    }
    let name = value
        .strip_suffix('.')
        .unwrap_or(value)
        .nfc()
        .collect::<String>()
        .to_lowercase();
    // IDNA2003 maps some names (including sharp s) to another DNS label.
    // The release refuses those aliases. Keep the round trip exact even
    // though the installed client's resolver uses modern UTS #46.
    let ascii = idna::domain_to_ascii_strict(&name).map_err(|_| invalid())?;
    if !name.is_ascii()
        && (caseless::default_case_fold_str(&name) != name
            || idna::domain_to_unicode(&ascii).0 != name)
    {
        return Err(invalid());
    }
    if ascii.len() > 253
        || ascii.split('.').any(|label| {
            label.is_empty()
                || label.len() > 63
                || label.starts_with('-')
                || label.ends_with('-')
                || !label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
    {
        return Err(invalid());
    }
    Ok(ascii.to_ascii_lowercase())
}

fn configured_host(value: &str) -> Option<String> {
    let rest = value
        .split_once("://")
        .map(|(_, s)| s)
        .or_else(|| value.strip_prefix("//"))?;
    let authority = rest.split(['/', '?', '#']).next()?.rsplit('@').next()?;
    let host = if let Some(literal) = authority.strip_prefix('[') {
        literal.split_once(']')?.0
    } else {
        authority.split(':').next()?
    };
    normalize(
        &percent_encoding::percent_decode_str(host)
            .decode_utf8()
            .ok()?,
    )
    .ok()
}

pub fn provider<'a>(config: &'a toml::Table, host: &str) -> io::Result<&'a str> {
    let mut matches = config
        .get("model_providers")
        .and_then(toml::Value::as_table)
        .into_iter()
        .flatten()
        .filter(|(_, p)| {
            p.get("base_url")
                .and_then(toml::Value::as_str)
                .and_then(configured_host)
                .as_deref()
                == Some(host)
        });
    let first = matches.next();
    if let (Some((name, _)), None) = (first, matches.next()) {
        Ok(name)
    } else {
        Err(io::Error::other(
            "API hostname must match exactly one configured provider",
        ))
    }
}

#[cfg(unix)]
pub fn trusted_config(repo: &Repository, source: &std::path::Path) -> io::Result<()> {
    use std::os::unix::fs::MetadataExt;
    use std::path::PathBuf;
    let original = std::env::var_os("CODEX_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::home_dir().map(|d| d.join(".codex")))
        .ok_or_else(|| io::Error::other("unavailable external Codex home"))?;
    if !original.is_absolute() || original.canonicalize()? != source {
        return Err(io::Error::other(
            "hostname route requires the selected external configuration",
        ));
    }
    super::codex_provider::check_ancestry(repo, &original.join("config.toml"), |info| {
        let trusted_owner =
            matches!(info.uid(), 0) || info.uid() == rustix::process::getuid().as_raw();
        let shared_temp = info.uid() == 0 && info.is_dir() && info.mode() & 0o1000 != 0;
        if !trusted_owner || (!info.is_symlink() && info.mode() & 0o022 != 0 && !shared_temp) {
            return Err(io::Error::other(
                "hostname route requires user-owned configuration without writable ancestry",
            ));
        }
        Ok(())
    })?;
    if !source.join("config.toml").metadata()?.is_file() {
        return Err(io::Error::other(
            "hostname route requires a regular config.toml",
        ));
    }
    Ok(())
}

#[cfg(windows)]
pub fn trusted_config(_: &Repository, _: &std::path::Path) -> io::Result<()> {
    Err(io::Error::other(
        "hostname route requires POSIX configuration ownership checks",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn hostname_selection_preserves_the_released_dns_boundary() {
        for (a, b) in [
            ("GATEWAY.Example.", "gateway.example"),
            ("BÜCHER.example", "xn--bcher-kva.example"),
            ("bu\u{308}cher.example.", "xn--bcher-kva.example"),
            ("0:0:0:0:0:0:0:1", "::1"),
        ] {
            assert_eq!(normalize(a).unwrap(), b)
        }
        for v in [
            "faß.example",
            "a..b",
            "a.example..",
            "host:443",
            "gate%77ay.example",
            "[::1]",
            "-a.local",
        ] {
            assert!(normalize(v).is_err(), "{v}")
        }
        assert_eq!(
            configured_host("https://%67ateway.example:443/v1").as_deref(),
            Some("gateway.example")
        );
    }
}
