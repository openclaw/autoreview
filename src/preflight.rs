// The OpenClaw advisory contains locally established facts only. Provider
// prose and findings stay in the authoritative human and structured reports.
use serde::Serialize;
use serde_json::Value;
use std::{env, fs::File, io};

pub fn valid_repo(repo: &str) -> bool {
    let valid = |s: &str| {
        !s.is_empty()
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
    };
    repo.len() <= 256
        && repo
            .split_once('/')
            .is_some_and(|(owner, name)| valid(owner) && valid(name))
}

pub fn version() -> io::Result<String> {
    let (_, hash) = crate::capture::hash_stream(File::open(env::current_exe()?)?, |_| {})?;
    Ok(format!("source-{}", &hash[..12]))
}

#[derive(Serialize)]
struct Tool<'a> {
    name: &'a str,
    version: &'a str,
}
#[derive(Serialize)]
struct Advisory<'a> {
    v: u8,
    repo: &'a str,
    base: &'a str,
    head: &'a str,
    tool: Tool<'a>,
    completion: &'a str,
    summary: String,
}

pub fn block(
    repo: &str,
    base: &str,
    head: &str,
    version: &str,
    threshold: &str,
    report: &Value,
) -> io::Result<String> {
    let count = |key: &str| report[key].as_array().map_or(0, Vec::len);
    let lower = if threshold == "P3" {
        ""
    } else {
        "lower priorities not assessed; "
    };
    let status = report["review_status"].as_str().unwrap();
    let summary = format!(
        "Threshold {threshold}; {lower}status {status}; accepted {}; priority-filtered {}; scope/attribution-rejected {}; missing-required {}. Self-reported; see native report.",
        count("findings"),
        count("priority_filtered_findings"),
        count("scope_rejected_findings") + count("attribution_rejected_findings"),
        count("missing_required_findings")
    );
    let advisory = Advisory {
        v: 1,
        repo,
        base,
        head,
        tool: Tool {
            name: "autoreview",
            version,
        },
        completion: if status == "incomplete" {
            "partial"
        } else {
            "complete"
        },
        summary,
    };
    let json = serde_json::to_string(&advisory)?
        .replace('<', "\\u003c")
        .replace('>', "\\u003e")
        .replace('&', "\\u0026");
    let block = format!("<!-- openclaw-preflight:v1\n{json}\n-->");
    if advisory.summary.len() > 512 || block.len() > 4096 {
        return Err(io::Error::other("preflight advisory exceeds its bound"));
    }
    Ok(block)
}
