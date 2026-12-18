use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeSet;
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
        if let Some(a) = f.source_attribution {
            if !matches!(a.target.as_str(), "index" | "working_tree")
                || !matches!(a.side.as_str(), "present" | "removed")
                || a.column == 0
                || a.record_id.is_empty()
                || a.source_id.is_empty()
                || a.excerpt.is_empty()
            {
                return Err(invalid());
            }
            value["source_attribution"] = Value::Null;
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
        } else if f.priority.as_str() > threshold {
            filtered.push(value);
        } else {
            kept.push(value);
        }
    }
    let incomplete = provider.review_completion == "incomplete" || !rejected.is_empty();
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
