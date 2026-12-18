use serde_json::{Value, json};
use std::io::Write;
use std::process::{Command, Output, Stdio};

fn run(input: &[u8], model: Option<&str>) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_autoreview"));
    cmd.arg("openclaw-completion");
    if let Some(model) = model {
        cmd.args(["--model", model]);
    }
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(input).unwrap();
    child.wait_with_output().unwrap()
}

#[test]
fn returns_only_final_from_the_selected_successful_model() {
    let envelope =
        json!({"ok":true,"status":"ok","provider":"fixture","model":"reviewer","final":"terminal"});
    for model in [None, Some("reviewer"), Some("fixture/reviewer")] {
        let output = run(&serde_json::to_vec(&envelope).unwrap(), model);
        assert!(output.status.success());
        let actual: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(
            actual,
            json!({"final":"terminal","effective_model":"fixture/reviewer"})
        );
    }
    for (key, value) in [
        ("model", json!("different")),
        ("ok", json!(false)),
        ("status", json!("failed")),
        ("final", json!("   ")),
        ("provider", json!("other")),
    ] {
        let mut invalid = envelope.clone();
        invalid[key] = value;
        invalid["payloads"] = json!([{"text":"old report"}]);
        let output = run(
            &serde_json::to_vec(&invalid).unwrap(),
            Some("fixture/reviewer"),
        );
        assert!(!output.status.success());
        assert!(output.stdout.is_empty());
    }
}

#[test]
fn completion_budget_counts_encoded_utf8_bytes() {
    let mut exact = serde_json::to_vec(&json!({"ok":true,"status":"ok","final":"📄"})).unwrap();
    exact.resize(2_000_000, b' ');
    assert!(run(&exact, None).status.success());
    exact.push(b' ');
    let too_large = run(&exact, None);
    assert!(!too_large.status.success());
    assert!(too_large.stdout.is_empty());
}
