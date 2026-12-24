use serde_json::Value;
use std::io;

pub fn tuning(raw: &[String], speed: Option<&str>, model: &str) -> io::Result<Vec<String>> {
    let mut overrides = Vec::new();
    let mut has_tier = false;
    let tier_for_model = |tier: &str| {
        model == "gpt-6.3-astra"
            && matches!(
                tier.trim_matches(['"', '\'']).to_ascii_lowercase().as_str(),
                "ultrafast" | "flex"
            )
    };
    for item in raw.iter().map(|v| v.trim()).filter(|v| !v.is_empty()) {
        let (key, value) = item
            .split_once('=')
            .ok_or_else(|| io::Error::other("Codex tuning expects key=value"))?;
        let (key, value) = (key.trim(), value.trim());
        if value.is_empty() {
            return Err(io::Error::other("Codex tuning value is empty"));
        }
        match key {
            "service_tier" => {
                has_tier = true;
                if tier_for_model(value) {
                    overrides.push("service_tier=\"default\"".into());
                    continue;
                }
            }
            "app_server.max_input_text_chars" => {
                if value.starts_with('0')
                    || !value.bytes().all(|b| b.is_ascii_digit())
                    || !value
                        .parse::<u32>()
                        .is_ok_and(|n| (1..=4_194_304).contains(&n))
                {
                    return Err(io::Error::other(
                        "Codex input limit must be a decimal integer from 1 to 4194304",
                    ));
                }
            }
            "hide_agent_reasoning"
            | "model_auto_compact_token_limit"
            | "model_auto_compact_token_limit_scope"
            | "model_context_window"
            | "model_reasoning_effort"
            | "model_reasoning_summary"
            | "model_verbosity"
            | "personality"
            | "plan_mode_reasoning_effort"
            | "show_raw_agent_reasoning"
            | "tool_output_token_limit" => {}
            "model_provider" => {}
            _ => return Err(io::Error::other("unsupported Codex tuning key")),
        }
        overrides.push(format!("{key}={value}"));
    }
    if let Some(speed) = speed.or((!has_tier).then_some("ultrafast")) {
        let mut tier = speed.trim().to_ascii_lowercase();
        if !matches!(tier.as_str(), "fast" | "ultrafast" | "flex" | "default") {
            return Err(io::Error::other("invalid Codex service tier"));
        }
        if tier_for_model(&tier) {
            tier = "default".into();
        }
        overrides.push(format!("service_tier=\"{tier}\""));
    }
    crate::codex_provider::selector(&overrides)?;
    Ok(overrides)
}

pub fn fallback(model: &str, defaulted: bool) -> &'static str {
    if defaulted {
        return "gpt-6.1-sol";
    }
    match model {
        "gpt-6.1-sol" => "gpt-6-sol",
        "gpt-6-sol" => "gpt-6-luna",
        "gpt-5.6-sol" => "gpt-5.6-terra",
        _ => "",
    }
}

const AUTH_TRANSIENT: &[&str] = &[
    "401 unauthorized",
    "http 401",
    "status code 401",
    "authentication failed",
];
const AUTH_TERMINAL: &[&str] = &[
    "not logged in. run `codex login` or set codex_api_key",
    "refresh_token_reused",
    "refresh token has already been used",
    "token_expired",
    "missing bearer",
    "invalid api key",
    "your access token could not be refreshed because your refresh token has expired. please log out and sign in again.",
    "your access token could not be refreshed because your refresh token was already used. please log out and sign in again.",
    "your access token could not be refreshed because your refresh token was revoked. please log out and sign in again.",
    "your access token could not be refreshed. please log out and sign in again.",
];

// Assistant and tool events can quote the same errors from the candidate.
// Only plain stderr and CLI error events can stop or retry an attempt.
fn any_diagnostic(row: &[u8], plain: bool, mut predicate: impl FnMut(&str) -> bool) -> bool {
    let Ok(text) = std::str::from_utf8(row) else {
        return false;
    };
    let text = text.trim();
    if !text.starts_with('{') {
        return plain && predicate(text);
    }
    let Ok(event) = serde_json::from_str::<Value>(text) else {
        return false;
    };
    matches!(event["type"].as_str(), Some("error" | "turn.failed"))
        && [
            &event["message"],
            &event["error"],
            &event["error"]["message"],
        ]
        .iter()
        .filter_map(|v| v.as_str())
        .any(predicate)
}

#[derive(Default)]
pub struct AuthStop {
    recent: std::collections::VecDeque<std::time::Instant>,
}
impl AuthStop {
    pub fn observe(&mut self, row: &[u8], plain: bool, now: std::time::Instant) -> bool {
        let mut recoverable = false;
        if any_diagnostic(row, plain, |message| {
            let lower = message.to_ascii_lowercase();
            recoverable |= AUTH_TRANSIENT.iter().any(|s| lower.contains(s));
            AUTH_TERMINAL.iter().any(|s| lower.contains(s))
        }) {
            return true;
        }
        if recoverable {
            while self
                .recent
                .front()
                .is_some_and(|&t| now.duration_since(t) > std::time::Duration::from_secs(60))
            {
                self.recent.pop_front();
            }
            self.recent.push_back(now);
        }
        self.recent.len() >= 3
    }
}

pub fn model_access_failure(stdout: &[u8], stderr: &[u8], model: &str) -> bool {
    let access = [
        "does not exist or you do not have access",
        "do not have access to",
        "don't have access to",
        "does not appear in the list of models available to your account",
        "not supported when using codex",
    ];
    let model = model.to_lowercase();
    let mut denied = false;
    for (bytes, plain) in [(stderr, true), (stdout, false)] {
        for row in bytes.split(|&b| b == b'\n') {
            if any_diagnostic(row, plain, |message| {
                let lower = message.to_lowercase();
                denied |= lower.contains(&model) && access.iter().any(|s| lower.contains(s));
                AUTH_TRANSIENT
                    .iter()
                    .chain(AUTH_TERMINAL.iter())
                    .any(|s| lower.contains(s))
            }) {
                return false;
            }
        }
    }
    denied
}

pub fn auth_route_failure(stdout: &[u8], stderr: &[u8]) -> bool {
    [(stderr, true), (stdout, false)]
        .into_iter()
        .any(|(bytes, plain)| {
            bytes.split(|&b| b == b'\n').any(|row| {
                any_diagnostic(row, plain, |message| {
                    let lower = message.to_ascii_lowercase();
                    lower.contains("not supported when using codex with a chatgpt account")
                        || AUTH_TRANSIENT
                            .iter()
                            .chain(AUTH_TERMINAL.iter())
                            .any(|s| lower.contains(s))
                })
            })
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_authentication_and_subscription_refusals_authorize_a_provider_change() {
        let subscription = "The model is not supported when using Codex with a ChatGPT account.";
        let event = |kind: &str, message: &str| {
            serde_json::json!({"type":kind,"message":message}).to_string()
        };
        assert!(auth_route_failure(
            event("error", subscription).as_bytes(),
            b""
        ));
        assert!(auth_route_failure(b"", b"HTTP 401"));
        assert!(!auth_route_failure(
            event("item.completed", subscription).as_bytes(),
            b""
        ));
        assert!(!auth_route_failure(b"invalid api key", b""));
        assert!(!auth_route_failure(
            event("error", "model does not exist or you do not have access").as_bytes(),
            b""
        ));
    }

    #[test]
    fn authentication_recovery_counts_complete_diagnostics_in_a_rolling_minute() {
        let mut stop = AuthStop::default();
        let start = std::time::Instant::now();
        let later = start + std::time::Duration::from_secs(61);
        assert!(!stop.observe(b"invalid API key", false, start));
        assert!(!stop.observe(
            br#"{"type":"item.completed","message":"invalid API key"}"#,
            false,
            start
        ));
        assert!(!stop.observe(b"http 401", true, start));
        assert!(!stop.observe(b"http 401", true, later));
        assert!(!stop.observe(b"http 401", true, later));
        assert!(stop.observe(
            br#"{"type":"turn.failed","error":{"message":"authentication failed"}}"#,
            false,
            later
        ));
    }

    #[test]
    fn dedicated_speed_wins_over_raw_tier_and_input_size_is_bounded() {
        let raw = vec!["service_tier='flex'".into()];
        assert_eq!(tuning(&raw, None, "other").unwrap(), raw);
        assert_eq!(
            tuning(&raw, Some("FaSt"), "other").unwrap().last().unwrap(),
            "service_tier=\"fast\""
        );
        assert_eq!(
            tuning(&raw, None, "gpt-6.3-astra").unwrap(),
            ["service_tier=\"default\""]
        );
        for s in [
            "app_server.max_input_text_chars=4194305",
            "app_server.max_input_text_chars=+2",
            "model_provider=invalid.id",
            "unsafe=x",
        ] {
            assert!(tuning(&[s.into()], None, "").is_err());
        }
    }

    #[test]
    fn model_access_is_authorized_only_by_reviewer_diagnostics() {
        let model = "fixture-model";
        let denial = "You do not have access to fixture-model";
        let error =
            serde_json::json!({"type":"turn.failed","error":{"message":denial}}).to_string();
        let assistant =
            serde_json::json!({"type":"item.completed","item":{"text":denial}}).to_string();
        assert!(model_access_failure(error.as_bytes(), b"", model));
        assert!(model_access_failure(b"", denial.as_bytes(), model));
        let auth = serde_json::json!({"type":"error","message":"Your access token could not be refreshed because your refresh token was already used. Please log out and sign in again."});
        assert!(!model_access_failure(
            format!("{error}\n{auth}").as_bytes(),
            b"",
            model
        ));
        assert!(!model_access_failure(assistant.as_bytes(), b"", model));
        assert!(!model_access_failure(denial.as_bytes(), b"", model));
        assert!(!model_access_failure(
            error.as_bytes(),
            b"invalid API key",
            model
        ));
        assert!(!model_access_failure(
            error.as_bytes(),
            b"",
            "different-model"
        ));
    }
}
