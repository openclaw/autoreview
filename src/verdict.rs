use crate::local::Record;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::Path;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Provider {
    findings: Vec<Finding>,
    overall_correctness: String,
    overall_explanation: String,
    overall_confidence: f64,
    review_completion: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Finding {
    title: String,
    body: String,
    priority: String,
    confidence: f64,
    category: String,
    code_location: Location,
    source_attribution: Option<Attribution>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Location {
    file_path: String,
    line: u64,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Attribution {
    target: String,
    record_id: String,
    source_id: String,
    side: String,
    column: u64,
    excerpt: String,
}

fn attribution_error(a: Option<&Attribution>, record: &Record, line: u64) -> Option<&'static str> {
    let Some(a) = a else {
        return Some("mixed path requires explicit source attribution");
    };
    if a.record_id != record.id {
        return Some("mixed source record identity does not match");
    }
    let index = a.target == "index";
    let removed = a.side == "removed";
    let source = record.source(index, removed);
    if a.source_id != source.id {
        return Some("target/side source identity does not match");
    }
    let Some(body) = source.body.as_deref() else {
        return Some("anchor refers to an absent source");
    };
    let row = if removed {
        let lines = if index {
            &record.index_removed
        } else {
            &record.working_removed
        };
        let Some(row) = lines.get(&line) else {
            return Some("anchor is not a genuinely removed line of this transition");
        };
        row.as_str()
    } else if body.is_empty() && line == 1 {
        ""
    } else {
        let Some(row) = usize::try_from(line - 1)
            .ok()
            .and_then(|n| body.split_terminator('\n').nth(n))
        else {
            return Some("source anchor line is out of range");
        };
        row
    };
    if a.excerpt.is_empty() {
        return (!(row.is_empty() && a.column == 1))
            .then_some("source anchor excerpt does not match exactly at line/column");
    }
    let offset = usize::try_from(a.column - 1)
        .ok()
        .and_then(|n| row.char_indices().nth(n).map(|(byte, _)| byte));
    if a.excerpt.contains('\n') || !offset.is_some_and(|i| row[i..].starts_with(&a.excerpt)) {
        Some("source anchor excerpt does not match exactly at line/column")
    } else {
        None
    }
}

fn text(s: &str, max: usize) -> bool {
    !s.is_empty() && s.chars().count() <= max
}
pub fn priority(s: &str) -> bool {
    matches!(s, "P0" | "P1" | "P2" | "P3")
}

pub fn classify(
    payload: &[u8],
    repo: &Path,
    paths: &BTreeSet<String>,
    mixed: &BTreeMap<String, Record>,
    threshold: &str,
    expect: bool,
    usage: &Value,
) -> io::Result<(Value, u8)> {
    let provider: Provider = serde_json::from_slice(payload)?;
    let mut report: Value = serde_json::from_slice(payload)?;
    let invalid = || io::Error::other("invalid terminal review report");
    if !matches!(
        provider.review_completion.as_str(),
        "complete" | "incomplete"
    ) || !matches!(
        provider.overall_correctness.as_str(),
        "patch is correct" | "patch is incorrect"
    ) || !text(&provider.overall_explanation, 3000)
        || !(0.0..=1.0).contains(&provider.overall_confidence)
    {
        return Err(invalid());
    }
    report.as_object_mut().unwrap().remove("review_completion");
    report["provider_report"] = report.clone();
    let original = report["findings"].as_array_mut().unwrap();
    let mut kept = vec![];
    let mut rejected = vec![];
    let mut filtered = vec![];
    let mut attribution_rejected = vec![];
    for (f, mut value) in provider.findings.into_iter().zip(original.drain(..)) {
        if !text(&f.title, 140)
            || !text(&f.body, 2000)
            || !priority(&f.priority)
            || !(0.0..=1.0).contains(&f.confidence)
            || !matches!(
                f.category.as_str(),
                "bug" | "security" | "regression" | "test_gap" | "maintainability"
            )
            || f.code_location.line == 0
            || f.code_location.file_path.is_empty()
        {
            return Err(invalid());
        }
        if let Some(a) = &f.source_attribution {
            if !matches!(a.target.as_str(), "index" | "working_tree")
                || !matches!(a.side.as_str(), "present" | "removed")
                || a.column == 0
            {
                return Err(invalid());
            }
        }
        let raw = f.code_location.file_path.replace('\\', "/");
        if raw.split('/').any(|p| p == "..") {
            return Err(invalid());
        }
        let raw = Path::new(&raw);
        let rel = if raw.is_absolute() {
            raw.strip_prefix(repo).map_err(|_| invalid())?
        } else {
            raw
        };
        let path = rel
            .components()
            .map(|p| p.as_os_str().to_string_lossy())
            .collect::<Vec<_>>()
            .join("/");
        if path.contains(':') || path.is_empty() {
            return Err(invalid());
        }
        value["code_location"]["file_path"] = json!(path);
        if !paths.contains(&path) {
            rejected.push(value);
            continue;
        }
        if let Some(record) = mixed.get(&path) {
            if let Some(reason) =
                attribution_error(f.source_attribution.as_ref(), record, f.code_location.line)
            {
                value["attribution_rejection_reason"] = json!(reason);
                attribution_rejected.push(value);
                continue;
            }
        } else if f.source_attribution.is_some() {
            value["source_attribution"] = Value::Null;
        }
        if f.priority.as_str() > threshold {
            filtered.push(value);
        } else {
            kept.push(value);
        }
    }
    let incomplete = provider.review_completion == "incomplete"
        || !rejected.is_empty()
        || !attribution_rejected.is_empty();
    let findings = !kept.is_empty();
    let incorrect = provider.overall_correctness == "patch is incorrect";
    let status = if incomplete {
        "incomplete"
    } else if findings {
        "findings"
    } else if !filtered.is_empty() {
        "filtered"
    } else if incorrect {
        "incorrect"
    } else {
        "scoped-clean"
    };
    report["findings"] = json!(kept);
    if !rejected.is_empty() {
        report["scope_rejected_findings"] = json!(rejected);
    }
    if !filtered.is_empty() {
        report["priority_filtered_findings"] = json!(filtered);
    }
    if !attribution_rejected.is_empty() {
        report["attribution_rejected_findings"] = json!(attribution_rejected);
    }
    if !mixed.is_empty() {
        let mut ids: Vec<_> = mixed.values().map(|r| &r.id).collect();
        ids.sort();
        report["available_source_records"] = json!(ids);
        let label = "chunk 1/1";
        report["pass_reports"] = json!([{"label":label,"report":report.clone()}]);
        // Keep all observations of the same frozen source anchor in the audit.
        let mut merged: Vec<Value> = vec![];
        let mut ordinary = BTreeSet::new();
        for mut f in report["findings"].as_array_mut().unwrap().drain(..) {
            if f["source_attribution"].is_null() {
                let path = f["code_location"]["file_path"].as_str().unwrap().to_owned();
                let line = f["code_location"]["line"].as_u64().unwrap();
                let category = f["category"].as_str().unwrap().to_owned();
                let title = f["title"]
                    .as_str()
                    .unwrap()
                    .to_lowercase()
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ");
                if ordinary.insert((path, line, category, title)) {
                    let mut body = format!("{label}:\n\n{}", f["body"].as_str().unwrap());
                    if body.chars().count() > 2000 {
                        let tail = "\n\n[truncated]";
                        body = body.chars().take(2000 - tail.len()).collect();
                        body.push_str(tail);
                    }
                    f["body"] = json!(body);
                    merged.push(f);
                }
                continue;
            }
            let observation = json!({"pass":label,"title":f["title"],"priority":f["priority"],"confidence":f["confidence"]});
            let body = f["body"].clone();
            if let Some(existing) = merged.iter_mut().find(|old| {
                old["code_location"] == f["code_location"]
                    && old["category"] == f["category"]
                    && old["source_attribution"] == f["source_attribution"]
            }) {
                if f["priority"].as_str() < existing["priority"].as_str() {
                    existing["priority"] = f["priority"].clone();
                }
                if f["confidence"].as_f64() < existing["confidence"].as_f64() {
                    existing["confidence"] = f["confidence"].clone();
                }
                let variants = existing["claim_variants"].as_array_mut().unwrap();
                if let Some(v) = variants.iter_mut().find(|v| v["body"] == body) {
                    v["observations"].as_array_mut().unwrap().push(observation);
                } else {
                    variants.push(json!({"body":body,"observations":[observation]}));
                }
            } else {
                f["claim_variants"] = json!([{"body":body,"observations":[observation]}]);
                merged.push(f);
            }
        }
        report["findings"] = json!(merged);
    }
    report["review_status"] = json!(status);
    report["usage"] = usage.clone();
    let exit = if incomplete {
        2
    } else if expect {
        u8::from(!findings)
    } else {
        u8::from(findings || incorrect)
    };
    Ok((report, exit))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn findings_follow_pass_scope_and_severity_after_validation() {
        let input = json!({"review_completion":"complete","overall_correctness":"patch is incorrect",
            "overall_confidence":0.9,"overall_explanation":"threshold changed",
            "findings":[{"title":"threshold","body":"impact","priority":"P2","category":"regression","confidence":1,
                "code_location":{"file_path":"changed.js","line":7},"source_attribution":null}]});
        let paths = BTreeSet::from(["changed.js".to_owned()]);
        let check = |v: &Value, p, expect| {
            classify(
                &serde_json::to_vec(v).unwrap(),
                Path::new("."),
                &paths,
                &BTreeMap::new(),
                p,
                expect,
                &Value::Null,
            )
        };
        let (report, exit) = check(&input, "P0", false).unwrap();
        assert_eq!(report["review_status"], "filtered");
        assert_eq!(exit, 1);
        assert_eq!(report["provider_report"]["findings"], input["findings"]);
        let (report, exit) = check(&input, "P3", true).unwrap();
        assert_eq!(report["review_status"], "findings");
        assert_eq!(exit, 0);
        let mut invalid = input.clone();
        invalid["findings"][0]["code_location"]["line"] = json!(0);
        assert!(check(&invalid, "P0", false).is_err());
        invalid["findings"][0]["code_location"] = json!({"file_path":"outside.js","line":1});
        let (report, exit) = check(&invalid, "P0", true).unwrap();
        assert_eq!(report["review_status"], "incomplete");
        assert_eq!(exit, 2);
        assert_eq!(
            report["scope_rejected_findings"].as_array().unwrap().len(),
            1
        );
    }
}
