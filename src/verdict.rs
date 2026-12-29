use crate::local::Record;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::Path;
use std::sync::atomic::AtomicUsize;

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

fn attribution_error(
    a: Option<&Attribution>,
    record: &Record,
    line: u64,
    signal: &AtomicUsize,
) -> io::Result<Option<&'static str>> {
    let Some(a) = a else {
        return Ok(Some("mixed path requires explicit source attribution"));
    };
    if a.record_id != record.id {
        return Ok(Some("mixed source record identity does not match"));
    }
    let index = a.target == "index";
    let removed = a.side == "removed";
    let source = record.source(index, removed);
    if a.source_id != source.id {
        return Ok(Some("target/side source identity does not match"));
    }
    let Some(body) = &source.body else {
        return Ok(Some("anchor refers to an absent source"));
    };
    let row = if removed {
        let transition = if index {
            &record.index_removed
        } else {
            &record.working_removed
        };
        let Some(row) = transition.row(line, body, signal)? else {
            return Ok(Some(
                "anchor is not a genuinely removed line of this transition",
            ));
        };
        row
    } else {
        let Some(row) = body.line(line, signal)? else {
            return Ok(Some("source anchor line is out of range"));
        };
        row
    };
    Ok((!row.matches_excerpt(a.column, &a.excerpt, signal)?)
        .then_some("source anchor excerpt does not match exactly at line/column"))
}

fn text(s: &str, max: usize) -> bool {
    !s.is_empty() && s.chars().count() <= max
}
pub fn priority(s: &str) -> bool {
    matches!(s, "P0" | "P1" | "P2" | "P3")
}

pub struct SourceScope<'a> {
    pub mixed: &'a BTreeMap<String, Record>,
    pub records: &'a BTreeSet<String>,
    pub signal: &'a AtomicUsize,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum IncompleteReason {
    ProviderIncomplete,
    ScopeRejectedFindings,
    AttributionRejectedFindings,
    MissingRequiredFindings,
}

pub struct ClassifiedPass {
    report: Value,
    incomplete_reasons: Vec<IncompleteReason>,
}

impl ClassifiedPass {
    pub fn is_complete(&self) -> bool {
        self.incomplete_reasons.is_empty()
    }
}

pub fn classify(
    payload: &[u8],
    repo: &Path,
    paths: &BTreeSet<String>,
    scope: SourceScope<'_>,
    threshold: &str,
    single_line_paths: &BTreeSet<String>,
) -> io::Result<ClassifiedPass> {
    let SourceScope {
        mixed,
        records,
        signal,
    } = scope;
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
        if let Some(a) = &f.source_attribution
            && (!matches!(a.target.as_str(), "index" | "working_tree")
                || !matches!(a.side.as_str(), "present" | "removed")
                || a.column == 0)
        {
            return Err(invalid());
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
        if !paths.contains(&path)
            || (single_line_paths.contains(&path)
                && (f.code_location.line != 1 || !value["source_attribution"].is_null()))
        {
            rejected.push(value);
            continue;
        }
        if let Some(record) = mixed.get(&path) {
            let reason = if records.contains(&record.id) {
                attribution_error(
                    f.source_attribution.as_ref(),
                    record,
                    f.code_location.line,
                    signal,
                )?
            } else {
                Some("mixed source record was not supplied to this pass")
            };
            if let Some(reason) = reason {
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
    let incomplete_reasons = [
        (provider.review_completion == "incomplete")
            .then_some(IncompleteReason::ProviderIncomplete),
        (!rejected.is_empty()).then_some(IncompleteReason::ScopeRejectedFindings),
        (!attribution_rejected.is_empty()).then_some(IncompleteReason::AttributionRejectedFindings),
    ]
    .into_iter()
    .flatten()
    .collect();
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
        report["available_source_records"] = json!(records);
    }
    Ok(ClassifiedPass {
        report,
        incomplete_reasons,
    })
}

fn bounded(value: String, max: usize) -> String {
    if value.chars().count() <= max {
        return value;
    }
    let tail = "\n\n[truncated]";
    let mut out: String = value.chars().take(max - tail.len()).collect();
    out.push_str(tail);
    out
}

fn missing_required(passes: &[ClassifiedPass], required: &[String]) -> Vec<String> {
    let mut missing: Vec<_> = required.iter().map(|s| (s, s.to_lowercase())).collect();
    let mut window = String::new();
    for finding in passes
        .iter()
        .flat_map(|pass| pass.report["findings"].as_array().unwrap())
    {
        let Some(max) = missing.iter().map(|(_, s)| s.len()).max() else {
            break;
        };
        // Retain only the suffix that could match across the JSON row
        // separator. The serialized text is ASCII, including Unicode escapes.
        window.drain(..window.len().saturating_sub(max.saturating_sub(1)));
        if !window.is_empty() {
            window.push('\n');
        }
        let mut row = crate::wire::encode(finding);
        row.make_ascii_lowercase();
        window.push_str(std::str::from_utf8(&row).expect("ASCII JSON"));
        missing.retain(|(_, s)| !window.contains(s.as_str()));
    }
    missing.into_iter().map(|(s, _)| s.clone()).collect()
}

pub struct Verdict {
    pub report: Value,
    pub exit: u8,
    pub incomplete_reasons: BTreeSet<IncompleteReason>,
}

pub fn finish(
    mut passes: Vec<ClassifiedPass>,
    labels: Option<&[&str]>,
    expect: bool,
    required: &[String],
    usage: &Value,
) -> Verdict {
    let total = passes.len();
    let missing = missing_required(&passes, required);
    let mut incomplete_reasons: BTreeSet<_> = passes
        .iter()
        .flat_map(|pass| pass.incomplete_reasons.iter().copied())
        .collect();
    if !missing.is_empty() {
        incomplete_reasons.insert(IncompleteReason::MissingRequiredFindings);
    }
    let incomplete = !incomplete_reasons.is_empty();
    let mut report = if total == 1 && passes[0].report.get("available_source_records").is_none() {
        passes.pop().unwrap().report
    } else {
        let mut merged = Vec::<Value>::new();
        let mut ordinary = BTreeSet::new();
        let mut source_groups = BTreeMap::new();
        let mut audit = Vec::with_capacity(total);
        let mut summary = vec![];
        let mut incorrect = false;
        let mut confidence = 1.0_f64;
        for (i, ClassifiedPass { report, .. }) in passes.into_iter().enumerate() {
            let label = labels.map_or_else(
                || format!("chunk {}/{}", i + 1, total),
                |names| names[i].to_owned(),
            );
            summary.push(format!(
                "{label}: {} finding(s)",
                report["findings"].as_array().unwrap().len()
            ));
            incorrect |= report["overall_correctness"] == "patch is incorrect";
            confidence = confidence.min(report["overall_confidence"].as_f64().unwrap());
            // Keep all observations of the same frozen source anchor in the audit.
            for mut f in report["findings"].as_array().unwrap().iter().cloned() {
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
                        f["body"] = json!(bounded(
                            format!("{label}:\n\n{}", f["body"].as_str().unwrap()),
                            2000
                        ));
                        merged.push(f);
                    }
                    continue;
                }
                let observation = json!({"pass":label,"title":f["title"],"priority":f["priority"],"confidence":f["confidence"]});
                let body = f["body"].clone();
                let group = (
                    f["code_location"].to_string(),
                    f["category"].to_string(),
                    f["source_attribution"].to_string(),
                );
                if let Some(&index) = source_groups.get(&group) {
                    let existing: &mut Value = &mut merged[index];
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
                    source_groups.insert(group, merged.len());
                    f["claim_variants"] = json!([{"body":body,"observations":[observation]}]);
                    merged.push(f);
                }
            }

            audit.push(json!({"label":label,"report":report}));
        }
        let mut result = if total == 1 {
            audit[0]["report"].clone()
        } else {
            json!({"overall_correctness":if incorrect || !merged.is_empty() {"patch is incorrect"} else {"patch is correct"},
                "overall_explanation":bounded(format!("Review passes returned. {}. See preserved pass reports for provider conclusions.", summary.join(", ")), 3000),
                "overall_confidence":confidence})
        };
        for field in [
            "scope_rejected_findings",
            "priority_filtered_findings",
            "attribution_rejected_findings",
        ] {
            let kept: Vec<_> = audit
                .iter()
                .filter_map(|p| p["report"][field].as_array())
                .flatten()
                .collect();
            if !kept.is_empty() {
                result[field] = json!(kept);
            }
        }
        result["findings"] = json!(merged);
        result["pass_reports"] = Value::Array(audit);
        result
    };
    let findings = !report["findings"].as_array().unwrap().is_empty();
    let incorrect = report["overall_correctness"] == "patch is incorrect";
    let status = if incomplete {
        "incomplete"
    } else if findings {
        "findings"
    } else if report.get("priority_filtered_findings").is_some() {
        "filtered"
    } else if incorrect {
        "incorrect"
    } else {
        "scoped-clean"
    };
    if !missing.is_empty() {
        report["missing_required_findings"] = json!(missing);
    }
    report["review_status"] = json!(status);
    if !usage.is_null() {
        report["usage"] = usage.clone();
    }
    let exit = if incomplete {
        2
    } else if expect {
        u8::from(!findings)
    } else {
        u8::from(findings || incorrect)
    };
    Verdict {
        report,
        exit,
        incomplete_reasons,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn duplicate_ordinary_observations_keep_first_finding_and_each_provider_conclusion() {
        let finding = json!({"code_location":{"file_path":"a.js","line":3},
            "category":"regression","title":"Threshold Changed", "body":"First observation","source_attribution":null});
        let pass = |f: Value, confidence| ClassifiedPass {
            report: json!({"findings":[f.clone()],"provider_report":{"findings":[f]},
                "overall_explanation":"Provider conclusion", "overall_confidence":confidence,"overall_correctness":"patch is correct"}),
            incomplete_reasons: vec![],
        };
        let first = pass(finding.clone(), 0.9);
        let mut duplicate = finding;
        duplicate["title"] = json!(" threshold  CHANGED ");
        duplicate["body"] = json!("Second observation");
        let second = pass(duplicate, 0.6);
        let Verdict {
            report: result,
            exit,
            ..
        } = finish(vec![first, second], None, true, &[], &Value::Null);
        assert_eq!(exit, 0);
        assert_eq!(result["findings"].as_array().unwrap().len(), 1);
        assert_eq!(
            result["findings"][0]["body"],
            "chunk 1/2:\n\nFirst observation"
        );
        assert_eq!(result["overall_correctness"], "patch is incorrect");
        assert_eq!(result["overall_confidence"], 0.6);
        assert_eq!(
            result["pass_reports"][1]["report"]["provider_report"]["findings"][0]["body"],
            "Second observation"
        );
    }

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
                SourceScope {
                    mixed: &BTreeMap::new(),
                    records: &BTreeSet::new(),
                    signal: &AtomicUsize::new(0),
                },
                p,
                &Default::default(),
            )
            .map(|pass| finish(vec![pass], None, expect, &[], &Value::Null))
        };
        let Verdict { report, exit, .. } = check(&input, "P0", false).unwrap();
        assert_eq!(report["review_status"], "filtered");
        assert_eq!(exit, 1);
        assert_eq!(report["provider_report"]["findings"], input["findings"]);
        let Verdict { report, exit, .. } = check(&input, "P3", true).unwrap();
        assert_eq!(report["review_status"], "findings");
        assert_eq!(exit, 0);
        let mut invalid = input.clone();
        invalid["findings"][0]["code_location"]["line"] = json!(0);
        assert!(check(&invalid, "P0", false).is_err());
        invalid["findings"][0]["code_location"] = json!({"file_path":"outside.js","line":1});
        let Verdict { report, exit, .. } = check(&invalid, "P0", true).unwrap();
        assert_eq!(report["review_status"], "incomplete");
        assert_eq!(exit, 2);
        assert_eq!(
            report["scope_rejected_findings"].as_array().unwrap().len(),
            1
        );
    }
}
