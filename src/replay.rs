use crate::{commit::Repository, review};
use indexmap::IndexMap;
use serde::Deserialize;
use serde_json::{Value, json};
use std::fs::File;
use std::io::{self, BufReader, Write};
use std::path::Path;
use std::sync::atomic::AtomicUsize;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Plan {
    old: String,
    new: String,
    cases: IndexMap<String, Vec<String>>,
}

fn score(report: &Value, expected: &[String]) -> io::Result<Value> {
    let findings = report["findings"]
        .as_array()
        .ok_or_else(|| io::Error::other("review report lacks findings"))?;
    let fields: Vec<_> = findings
        .iter()
        .flat_map(|finding| {
            [
                &finding["title"],
                &finding["body"],
                &finding["code_location"]["file_path"],
                &finding["priority"],
                &finding["category"],
            ]
        })
        .filter_map(Value::as_str)
        .map(caseless::default_case_fold_str)
        .collect();
    let (matched, unmatched): (Vec<_>, Vec<_>) = expected.iter().partition(|label| {
        let folded = caseless::default_case_fold_str(label);
        fields.iter().any(|field| field.contains(&folded))
    });
    Ok(
        json!({"status":report["review_status"],"findings":findings.len(),
        "matched_text":matched,"unmatched_text":unmatched}),
    )
}

pub fn plan_path(args: &[String]) -> io::Result<&Path> {
    let invalid = || {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "expected autoreview replay <plan.json> or --replay <plan.json> [--engine codex]",
        )
    };
    if let [path] = args {
        if !path.starts_with("--") && !path.trim().is_empty() {
            return Ok(path.as_ref());
        }
    }
    let mut path = None;
    let mut engine = None;
    let mut rest = args.iter();
    while let Some(arg) = rest.next() {
        let (flag, value) = match arg.split_once('=') {
            Some(pair) => pair,
            None => (
                arg.as_str(),
                rest.next()
                    .filter(|v| !crate::option_token(v))
                    .ok_or_else(invalid)?
                    .as_str(),
            ),
        };
        match flag {
            "--replay" if path.is_none() && !value.trim().is_empty() => {
                path = Some(Path::new(value))
            }
            "--engine" if engine.is_none() && value == "codex" => engine = Some(value),
            _ => return Err(invalid()),
        }
    }
    path.ok_or_else(invalid)
}

pub fn run(path: &Path, signal: &AtomicUsize, output: &mut impl Write) -> io::Result<u8> {
    let plan: Plan = serde_json::from_reader(BufReader::new(File::open(path)?))?;
    if plan.cases.is_empty() {
        return Err(io::Error::other("replay needs at least one commit"));
    }
    let repo = Repository::open(&std::env::current_dir()?)?;
    // Validate the entire plan before starting paid reviews. A tag object can
    // have a full hexadecimal ID but resolve to a different commit.
    for (commit, expected) in &plan.cases {
        if !crate::commit::oid_ok(commit) || repo.pin(commit)? != *commit {
            return Err(io::Error::other(
                "each replay case requires a full commit ID",
            ));
        }
        if expected.iter().any(|label| label.trim().is_empty()) {
            return Err(io::Error::other("expected finding text must be nonblank"));
        }
    }
    for (commit, expected) in &plan.cases {
        let mut comparison = json!({"commit":commit});
        for (variant, prompt) in [("old", &plan.old), ("new", &plan.new)] {
            writeln!(output, "== {commit} {variant} ==")?;
            output.flush()?;
            let dir = tempfile::Builder::new()
                .prefix("autoreview-replay.")
                .tempdir()?;
            let report = dir.path().join("report.json");
            let destination = report
                .to_str()
                .ok_or_else(|| io::Error::other("invalid replay report path"))?;
            // Keep long prompts in this process. OS argument limits differ
            // across targets and the instruction may begin with a flag.
            let instruction = format!("--prompt={prompt}");
            let args = [
                "--mode",
                "commit",
                "--commit",
                commit,
                "--engine",
                "codex",
                "--codex-no-fallback",
                "--no-web-search",
                "--max-priority",
                "P3",
                "--max-review-passes",
                "1",
                &instruction,
                "--json-output",
                destination,
            ]
            .map(str::to_owned);
            let exit = review::run(&args, signal, output)?;
            if !matches!(exit, 0 | 1) || !report.is_file() {
                eprintln!(
                    "{commit} {variant}: incomplete review. Check the error above and rerun this case."
                );
                return Ok(exit.max(1));
            }
            let observed = serde_json::from_reader(BufReader::new(File::open(report)?))?;
            comparison[variant] = score(&observed, expected)?;
            dir.close()?;
        }
        writeln!(output, "{comparison}")?;
    }
    Ok(0)
}
