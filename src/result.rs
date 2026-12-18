use serde_json::Value;
use std::io;

fn report(value: Value) -> Option<Value> {
    value.get("findings")?;
    Some(value)
}

fn is_terminal(event: &Value) -> bool {
    event["type"] == "result"
        || event.get("result").is_some()
        || event.get("structured_output").is_some()
}

fn terminal_report(mut event: Value) -> io::Result<Value> {
    let result = if !event["structured_output"].is_null() {
        report(event["structured_output"].take())
    } else {
        match event["result"].take() {
            Value::String(text) => candidate(&text),
            value => report(value),
        }
    };
    result.ok_or_else(|| io::Error::other("invalid final terminal event"))
}

fn candidate(text: &str) -> Option<Value> {
    // Some CLIs serialize the completion as a JSON string or put it inside a
    // Markdown fence. Unwrap iteratively so nested strings use no call stack.
    let mut current = std::borrow::Cow::Borrowed(text);
    loop {
        let body = current.trim();
        let normalized;
        let body = if body.starts_with("```") {
            // The released Markdown fence reader uses Python splitlines().
            // Apply that contract only to fences. JSONL splits on literal LF.
            let breaks = [
                '\r', '\u{b}', '\u{c}', '\u{1c}', '\u{1d}', '\u{1e}', '\u{85}', '\u{2028}',
                '\u{2029}',
            ];
            let body = if body.contains(breaks) {
                normalized = body.replace("\r\n", "\n").replace(breaks, "\n");
                normalized.as_str()
            } else {
                body
            };
            let (_, rest) = body.split_once('\n')?;
            let (json, end) = rest.rsplit_once('\n')?;
            if end.trim() != "```" {
                return None;
            }
            json.trim()
        } else {
            body
        };
        match serde_json::from_str(body).ok()? {
            Value::String(s) => current = s.into(),
            object => return report(object),
        }
    }
}

#[derive(Default)]
struct Events {
    terminal: Option<Value>,
    last_text: Option<Value>,
    assistant_text: Option<Value>,
    fragments: String,
}

impl Events {
    fn observe(&mut self, event: Value) {
        if is_terminal(&event) {
            // A malformed last terminal still supersedes all earlier messages.
            self.terminal = Some(event);
            self.last_text = None;
            self.assistant_text = None;
            self.fragments.clear();
            return;
        }
        if self.terminal.is_some() {
            return;
        }
        let part = event.pointer("/part/text").and_then(Value::as_str);
        if let Some(text) = part {
            self.fragments.push_str(text);
        }
        for text in [
            part,
            event.pointer("/data/content").and_then(Value::as_str),
            event["text"].as_str(),
            event["finalText"].as_str(),
            if event["type"] == "text" { part } else { None },
        ]
        .into_iter()
        .flatten()
        {
            if let Some(parsed) = candidate(text) {
                self.last_text = Some(parsed);
            }
        }
        if let Some(content) = event.pointer("/message/content").and_then(Value::as_array) {
            for item in content {
                if item["type"] == "text" {
                    if let Some(value) = item["text"].as_str().and_then(candidate) {
                        self.assistant_text = Some(value);
                    }
                }
            }
        }
    }

    fn finish(self) -> io::Result<Value> {
        if let Some(event) = self.terminal {
            return terminal_report(event);
        }
        candidate(&self.fragments)
            .or(self.last_text)
            .or(self.assistant_text)
            .ok_or_else(|| io::Error::other("no structured review result"))
    }
}

/// Decode the payload selected by a successful, qualified adapter. Execution
/// status, Amp attestation, OpenClaw model checks and finding scope have other
/// owners. A decoded object alone never establishes a completed review.
pub fn decode(input: &str) -> io::Result<Value> {
    let text = input.trim();
    // Genuine streamed completions normally end with their authoritative
    // record. A whole JSON object on the last line cannot be the closing
    // fragment of a valid multiline JSON document.
    if let Some((_, tail)) = text.rsplit_once('\n') {
        let tail = tail.trim();
        if tail.starts_with('{') && tail.ends_with('}') {
            if let Ok(event) = serde_json::from_str(tail) {
                if is_terminal(&event) {
                    return terminal_report(event);
                }
            }
        }
    }
    let mut events = Events::default();
    match serde_json::from_str(text) {
        Ok(object @ Value::Object(_)) if object.get("findings").is_some() => return Ok(object),
        Ok(Value::Array(mut items)) => {
            if let Some(index) = items.iter().rposition(is_terminal) {
                return terminal_report(items.swap_remove(index));
            }
            items.into_iter().for_each(|item| events.observe(item));
        }
        Ok(object) => events.observe(object),
        Err(_) => {
            // Split JSONL only on literal LF. Unicode line separators can be
            // part of a JSON string in a valid provider response.
            for value in text
                .split('\n')
                .filter_map(|line| serde_json::from_str(line.trim()).ok())
            {
                events.observe(value);
            }
            if events.terminal.is_none()
                && events.last_text.is_none()
                && events.assistant_text.is_none()
            {
                if let Some(value) = candidate(text) {
                    return Ok(value);
                }
            }
        }
    }
    events.finish()
}
