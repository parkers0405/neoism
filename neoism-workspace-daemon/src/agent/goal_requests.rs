use super::{http_delete, http_get_json, http_post_json, percent_encode, AgentInner};
use serde_json::{json, Value};

pub(super) fn command_arguments(text: &str) -> Option<&str> {
    let rest = text.trim().strip_prefix("/goal")?;
    (rest.is_empty() || rest.starts_with(char::is_whitespace)).then(|| rest.trim())
}

pub(super) async fn execute(
    inner: &AgentInner,
    session_id: &str,
    arguments: &str,
) -> Result<Value, String> {
    execute_with_prompt(inner, session_id, arguments, None).await
}

pub(super) async fn execute_with_prompt(
    inner: &AgentInner,
    session_id: &str,
    arguments: &str,
    supplied_prompt: Option<Value>,
) -> Result<Value, String> {
    let path = format!("/v2/plugins/dev.neoism.goals/{}", percent_encode(session_id));
    let (verb, tail) = arguments
        .split_once(char::is_whitespace)
        .map(|(verb, tail)| (verb, tail.trim()))
        .unwrap_or((arguments, ""));
    let verb = verb.to_ascii_lowercase();
    if tail.is_empty() && matches!(verb.as_str(), "" | "show" | "read" | "status") {
        return http_get_json(inner, &path).await;
    }
    if tail.is_empty() && matches!(verb.as_str(), "clear" | "off") {
        http_delete(inner, &path).await?;
        return Ok(json!({ "goal": null }));
    }
    let pause = tail.is_empty() && verb == "pause";
    let resume = tail.is_empty() && verb == "resume";
    let text = if pause || resume {
        let current = http_get_json(inner, &path).await?;
        goal_text(&current)?.to_string()
    } else if verb == "set" {
        if tail.is_empty() {
            return Err("usage: /goal set <goal>".into());
        }
        tail.to_string()
    } else {
        arguments.to_string()
    };
    // Snapshot the selected session configuration before saving/admitting work.
    // SlashCommand carries no model override; SetModel/SetAgent persist these
    // selections on the session. Never substitute a hardcoded agent or model.
    let session = if pause {
        Value::Null
    } else {
        http_get_json(inner, &format!("/v2/sessions/{}", percent_encode(session_id))).await?
    };
    let saved = http_post_json(inner, &path, &json!({ "text": text, "paused": pause })).await?;
    if !pause {
        let text = goal_text(&saved)?;
        if saved.pointer("/goal/paused").and_then(Value::as_bool) == Some(true)
            || saved.pointer("/goal/status").and_then(Value::as_str) != Some("active")
        {
            return Err("Goal was saved but is not active; no work was started".into());
        }
        let mut prompt = prompt_request(&session, text)?;
        if let Some(supplied) = supplied_prompt {
            // New-thread pending text may arrive through SubmitPrompt rather
            // than SlashCommand. Preserve its idempotency key and current UI
            // selections, but never send the slash text to the model or make
            // a second admission through the ordinary SubmitPrompt path.
            for key in ["messageId", "agent", "model", "author", "sender", "parts"] {
                if let Some(value) = supplied.get(key) {
                    prompt[key] = value.clone();
                }
            }
            prompt["parts"][0]["text"] = json!(text);
        }
        // Async admission acknowledges the durable queue commit, not the full
        // generation. Do not retry here: the stable message ID belongs to this
        // one invocation, and the queue worker owns recovery after admission.
        http_post_json(
            inner,
            &format!("/v2/sessions/{}/prompt-async", percent_encode(session_id)),
            &prompt,
        )
        .await
        .map_err(|error| format!("Goal saved, but work could not be started: {error}"))?;
    }
    Ok(saved)
}

fn goal_text(value: &Value) -> Result<&str, String> {
    value
        .pointer("/goal/text")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .ok_or_else(|| "No saved goal; use /goal <goal> first".to_string())
}

fn prompt_request(session: &Value, text: &str) -> Result<Value, String> {
    let mut prompt = json!({
        "messageId": format!("msg_goal_{}", uuid::Uuid::new_v4()),
        "delivery": "queue",
        "parts": [{ "type": "text", "text": text }],
    });
    if let Some(agent) = session.get("agent").and_then(Value::as_str) {
        prompt["agent"] = json!(agent);
    }
    if let Some(model) = session.get("model").filter(|model| !model.is_null()) {
        let mut model = model.clone();
        let fields = model.as_object_mut().ok_or("Invalid selected session model")?;
        if let Some(id) = fields.remove("id") {
            fields.insert("modelId".to_string(), id);
        }
        if !fields.get("providerId").is_some_and(Value::is_string)
            || !fields.get("modelId").is_some_and(Value::is_string)
        {
            return Err("Invalid selected session model".into());
        }
        prompt["model"] = model;
    }
    Ok(prompt)
}