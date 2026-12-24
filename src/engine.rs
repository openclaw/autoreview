use serde_json::{Value, json};
use std::io;
use std::path::Path;

pub const AMP_MAX_CHARS: usize = 2_000_000;

fn agent_restrictions(agent: &Value, defaults: bool) -> io::Result<Value> {
    if !agent.is_null() && !agent.is_object() {
        return Err(io::Error::other("invalid OpenClaw agent section"));
    }
    let mut policy = json!({"skills":[], "contextInjection":"never"});
    // A string selects one model. Overriding it with an object would lose
    // the operator's primary, so clear fallbacks only on an object/default.
    if agent["model"].is_object() || (defaults && agent["model"].is_null()) {
        policy["model"] = json!({"fallbacks":[]});
    }
    Ok(policy)
}

fn tool_restrictions(tools: &Value) -> io::Result<Value> {
    if !tools.is_null() && !tools.is_object() {
        return Err(io::Error::other("invalid OpenClaw tools section"));
    }
    let empty = json!({"allow":[], "alsoAllow":[]});
    let mut policy = empty.clone();
    policy["sandbox"] = json!({"tools":empty});
    if !tools["byProvider"].is_null() {
        let providers = tools["byProvider"]
            .as_object()
            .ok_or_else(|| io::Error::other("invalid OpenClaw provider tool map"))?;
        if !providers.is_empty() {
            policy["byProvider"] = Value::Object(
                providers
                    .keys()
                    .map(|name| (name.clone(), empty.clone()))
                    .collect(),
            );
        }
    }
    Ok(policy)
}

pub fn openclaw_policy(sections: Value) -> io::Result<Value> {
    if !sections["agents"].is_object() || !sections["tools"].is_object() {
        return Err(io::Error::other(
            "expected OpenClaw agents and tools sections",
        ));
    }
    let agents = &sections["agents"];
    let mut result = json!({"defaults":agent_restrictions(&agents["defaults"],true)?});
    if !agents["entries"].is_null() {
        let entries = agents["entries"]
            .as_object()
            .ok_or_else(|| io::Error::other("invalid OpenClaw agent entries"))?;
        if !entries.is_empty() {
            let mut restricted = serde_json::Map::new();
            for (name, agent) in entries {
                if !agent.is_object() {
                    return Err(io::Error::other("invalid OpenClaw agent entry"));
                }
                let mut entry = agent_restrictions(agent, false)?;
                entry["nativeRuntimeConsent"] = json!([]);
                entry["tools"] = tool_restrictions(&agent["tools"])?;
                restricted.insert(name.clone(), entry);
            }
            result["entries"] = Value::Object(restricted);
        }
    }
    let mut tools = tool_restrictions(&sections["tools"])?;
    tools["deny"] = json!(["*"]);
    tools["toolSearch"] = json!(false);
    tools["codeMode"] = json!({"enabled":false});
    Ok(json!({"agents":result, "tools":tools}))
}

pub fn openclaw_completion(bytes: &[u8], selected: Option<&str>) -> io::Result<Value> {
    let invalid = || io::Error::other("invalid OpenClaw terminal completion");
    if bytes.len() > 2_000_000 {
        return Err(invalid());
    }
    let mut envelope: Value = serde_json::from_slice(bytes).map_err(|_| invalid())?;
    if envelope["ok"] != true
        || envelope["status"] != "ok"
        || envelope["final"]
            .as_str()
            .is_none_or(|s| s.trim().is_empty())
    {
        return Err(invalid());
    }
    let model = envelope["model"].as_str();
    let effective = envelope["provider"]
        .as_str()
        .zip(model)
        .filter(|(p, m)| !p.trim().is_empty() && !m.trim().is_empty())
        .map(|(p, m)| format!("{p}/{m}"));
    if let Some(expected) = selected {
        let actual = if expected.contains('/') {
            effective.as_deref()
        } else {
            model
        };
        if actual != Some(expected) {
            return Err(invalid());
        }
    }
    // Only the validated terminal content crosses into the common parser.
    // Envelope diagnostics or interim payloads can contain private input.
    Ok(json!({"final":envelope["final"].take(), "effective_model":effective}))
}

pub fn amp_attestation(input: &str, workspace: &Path) -> io::Result<bool> {
    let invalid = || io::Error::other("invalid Amp adapter stream");
    if input.chars().count() > AMP_MAX_CHARS {
        return Err(invalid());
    }
    let mut lines = input.split('\n').map(str::trim).filter(|s| !s.is_empty());
    let mut events = Vec::with_capacity(6);
    for kind in ["system", "user", "assistant", "user", "assistant", "result"] {
        let event: Value =
            serde_json::from_str(lines.next().ok_or_else(invalid)?).map_err(|_| invalid())?;
        if event["type"] != kind || !event["parent_tool_use_id"].is_null() {
            return Err(invalid());
        }
        if event["message"].is_object() {
            let role = if kind == "assistant" {
                "assistant"
            } else {
                "user"
            };
            let blocks = event
                .pointer("/message/content")
                .and_then(Value::as_array)
                .ok_or_else(invalid)?;
            if event.pointer("/message/role").and_then(Value::as_str) != Some(role)
                || blocks.iter().any(|b| {
                    !matches!(
                        b["type"].as_str(),
                        Some("thinking" | "text" | "tool_result" | "tool_use")
                    )
                })
            {
                return Err(invalid());
            }
        }
        events.push(event);
    }
    let init = &events[0];
    let cwd = init["cwd"].as_str().ok_or_else(invalid)?;
    if lines.next().is_some()
        || init["subtype"] != "init"
        || init["tools"] != json!(["autoreview_generate"])
        || init["mcp_servers"] != json!([])
        || (Path::new(cwd) != workspace
            && std::fs::canonicalize(cwd).map_err(|_| invalid())? != workspace.canonicalize()?)
    {
        return Err(invalid());
    }
    if events[1]["message"]["content"]
        != json!([{"type":"text","text":"Run the isolated autoreview adapter."}])
    {
        return Err(invalid());
    }
    // Exactly one invocation is authorized. Tie its result to the actual call
    // ID and accept only the adapter's fixed acknowledgement or sanitized error.
    let calls = events[2]["message"]["content"]
        .as_array()
        .ok_or_else(invalid)?;
    if calls
        .iter()
        .any(|b| !matches!(b["type"].as_str(), Some("thinking" | "tool_use")))
    {
        return Err(invalid());
    }
    let mut tools = calls.iter().filter(|b| b["type"] == "tool_use");
    let call = tools.next().ok_or_else(invalid)?;
    let call_id = call["id"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(invalid)?;
    if tools.next().is_some() || call["name"] != "autoreview_generate" || call["input"] != json!({})
    {
        return Err(invalid());
    }
    let blocks = events[3]["message"]["content"]
        .as_array()
        .ok_or_else(invalid)?;
    let [reply] = blocks.as_slice() else {
        return Err(invalid());
    };
    if reply["type"] != "tool_result" || reply["tool_use_id"].as_str() != Some(call_id) {
        return Err(invalid());
    }
    let succeeded = reply["is_error"] == false;
    if succeeded && reply["content"] != "Adapter completed."
        || !succeeded
            && !matches!(
                reply["content"].as_str(),
                Some("Autoreview generation failed." | "Error: Autoreview generation failed.")
            )
    {
        return Err(invalid());
    }
    if let Some(final_blocks) = events[4]["message"]["content"].as_array() {
        if final_blocks
            .iter()
            .any(|b| !matches!(b["type"].as_str(), Some("text" | "thinking")))
        {
            return Err(invalid());
        }
    }
    if events[5]["subtype"] != "success" || events[5]["is_error"] != false {
        return Err(invalid());
    }
    Ok(succeeded)
}

#[cfg(unix)]
pub fn amp_result(
    input: &str,
    runtime: &Path,
    exit_code: i32,
) -> io::Result<Result<String, &'static str>> {
    use crate::private::{READ, bounded, owned_file, private_directory};
    use rustix::fs::{AtFlags, Mode, OFlags, open, openat, statat};
    use std::os::unix::fs::PermissionsExt;

    if exit_code == 124 {
        return Ok(Err("engine_failed"));
    }
    if input.chars().count() > AMP_MAX_CHARS {
        return Ok(Err("invalid_report"));
    }
    let dir = open(runtime, READ | OFlags::DIRECTORY, Mode::empty())?;
    private_directory(&dir)?;
    let workspace = openat(&dir, "empty", READ | OFlags::DIRECTORY, Mode::empty())?;
    private_directory(&workspace)?;
    let succeeded = amp_attestation(input, &runtime.join("empty"))?;
    let read_private = |name: &str, max: usize| -> io::Result<String> {
        let file = owned_file(&dir, name)?;
        if file.metadata()?.permissions().mode() & 0o077 != 0 {
            return Err(io::Error::other("Amp output file must be private"));
        }
        let bytes = bounded(&file, max as u64 * 4)?;
        let mut text = String::from_utf8(bytes)
            .map_err(|_| io::Error::other("invalid UTF-8 in Amp output"))?;
        if text.contains('\r') {
            text = text.replace("\r\n", "\n").replace('\r', "\n");
        }
        if text.chars().count() > max {
            return Err(io::Error::other("Amp output exceeds the character limit"));
        }
        Ok(text)
    };
    // The process has exited. Its private error takes precedence over any
    // report left in the runtime, even if the outer turn acknowledged success.
    match statat(&dir, "review-error.txt", AtFlags::SYMLINK_NOFOLLOW) {
        Err(rustix::io::Errno::NOENT) => {}
        Err(err) => return Err(err.into()),
        Ok(_) => {
            read_private("review-error.txt", 4000)?;
            return Ok(Err("engine_failed"));
        }
    }
    if !succeeded || exit_code != 0 {
        return Ok(Err("engine_failed"));
    }
    Ok(Ok(read_private("review-result.json", AMP_MAX_CHARS)?))
}
