pub fn message_blocks(message: &Value) -> Vec<NeoismAgentMessage> {
    message_blocks_with_start(message, message_info(message).as_ref(), None, None)
}

fn message_blocks_with_start(
    message: &Value,
    info: Option<&MessageInfo>,
    response_started_at: Option<u64>,
    tokens_per_second: Option<f64>,
) -> Vec<NeoismAgentMessage> {
    let role = match info {
        Some(MessageInfo::User(_)) => "user",
        Some(MessageInfo::Assistant(_)) => "assistant",
        None => "system",
    };
    let parts = message
        .get("parts")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);

    if role == "user" {
        if parts
            .iter()
            .any(|part| part.get("type").and_then(Value::as_str) == Some("compaction"))
        {
            return parts.iter()
                .filter(|part| part.get("type").and_then(Value::as_str) == Some("compaction"))
                .filter_map(part_block)
                .map(|mut marker| {
                    if let Some(MessageInfo::User(user)) = info {
                        marker.id = user.id.to_string();
                    }
                    marker
                })
                .collect();
        }
        let Some(MessageInfo::User(user)) = info else {
            return Vec::new();
        };
        let goal_notices = || {
            parts.iter()
                .filter(|part| {
                    part.get("type").and_then(Value::as_str) == Some("tool")
                        && part.get("tool").and_then(Value::as_str) == Some("goal_started")
                })
                .filter_map(part_block)
        };
        let text = parts
            .iter()
            .filter(|part| part.get("type").and_then(Value::as_str) == Some("text"))
            .filter_map(|part| part.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("\n")
            .trim()
            .to_string();
        let id = user.id.to_string();
        let images = parts
            .iter()
            .filter(|part| {
                part.get("type").and_then(Value::as_str) == Some("file")
                    && part
                        .get("mime")
                        .and_then(Value::as_str)
                        .is_some_and(|mime| mime.starts_with("image/"))
            })
            .filter_map(image_from_part)
            .collect::<Vec<_>>();
        if text.is_empty() && images.is_empty() {
            return goal_notices().collect();
        }
        let system = user.system.as_deref().unwrap_or("");
        if is_background_task_completion(system, &id) {
            // Injected as a user-role turn so the model sees the captured
            // output, but the user didn't send it. Map it to the durable
            // completion card (NOT a user bubble, and not a hidden system
            // notice) so the card the live event painted survives every
            // history refresh under the same identity.
            return std::iter::once(background_completion_card(&id, &text))
                .chain(goal_notices()).collect();
        }
        let sender = sender_profile(&message["info"]);
        let message = if is_peer_message(system, &id) {
            peer_message_notice(&text, &id, system, user.author.as_deref())
        } else if user.author.as_deref() == Some(neoism_agent_core::UserMessage::NEO_TASK_AUTHOR) {
            neo_notice(&text)
        } else if is_subtask_completion_text(system, &id, &text) {
            agent_message_system("Subagent", text)
        } else {
            agent_message_user(text)
        };
        let mut message = message;
        message.images = images;
        message.id = id;
        // Shared-session author (wired): the agent-server stamps the true
        // sender's display name onto the user message `info` under the key
        // `author` (from `PromptRequest.author` in `session_prompt::
        // append_prompt`), so a peer's prompt shows THEIR presence orb + name
        // on history reload. Absent (older client, or the local sender's own
        // message) → `None`, and the renderer falls back to the local
        // presence name / "You".
        if message.author.is_none() { message.author = user.author.clone(); }
        if message.kind == NeoismAgentMessageKind::User { message.sender = sender; }
        return std::iter::once(message).chain(goal_notices()).collect();
    }

    if role == "assistant" && is_compaction_summary_message(parts) {
        // Keep normal reasoning part identities on snapshot/reconnect. The
        // summary remains one message-keyed row after the reasoning trace.
        // The start marker owns the divider; summary and reasoning stay hidden.
        let mut blocks = parts
            .iter()
            .filter(|part| part.get("type").and_then(Value::as_str) == Some("reasoning"))
            .filter_map(part_block)
            .map(|mut block| {
                block.tool = "compaction_reasoning".to_string();
                block
            })
            .collect::<Vec<_>>();
        let text = parts
            .iter()
            .filter(|part| part.get("type").and_then(Value::as_str) == Some("text"))
            .filter_map(|part| part.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("\n");
        if text.is_empty() {
            if let Some(error) = info
                .and_then(|info| match info {
                    MessageInfo::Assistant(assistant) => assistant.error.as_ref(),
                    MessageInfo::User(_) => None,
                })
                .and_then(assistant_error_message)
            {
                blocks.push(agent_message_system("Agent error", error));
                return blocks;
            }
        }
        let mut block = NeoismAgentMessage::compaction(text, "summary");
        block.id = match info {
            Some(MessageInfo::Assistant(assistant)) => assistant.id.to_string(),
            _ => parts
                .iter()
                .find(|part| part.get("type").and_then(Value::as_str) == Some("text"))
                .and_then(|part| part.get("id"))
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
        };
        blocks.push(block);
        return blocks;
    }

    let mut blocks = parts.iter().filter_map(part_block).collect::<Vec<_>>();
    if let Some(MessageInfo::Assistant(assistant)) = info {
        normalize_assistant_reasoning_order(&mut blocks);
        if let Some(footer) =
            assistant_response_footer(assistant, response_started_at, tokens_per_second)
        {
            if let Some(answer) = blocks
                .iter_mut()
                .rfind(|block| block.kind == NeoismAgentMessageKind::Assistant)
            {
                answer.status = footer;
            }
        }
        // Show a run that ended in a TERMINAL error. Transient errors retry
        // silently (see session_retry) and, if they recover, leave no
        // `info.error` — so nothing shows and the run just keeps going. An
        // `info.error` is present only when the error was fatal (non-retryable)
        // or a transient one that exhausted every retry — exactly the
        // "errors that have to stop", which the user DOES want to see. Render
        // it here so it's visible even from a reloaded snapshot (the live
        // `session.error` broadcast is lost if the SSE dropped when it fired).
        if let Some(text) = assistant.error.as_ref().and_then(assistant_error_message) {
            let mut row = agent_message_system("Agent error", text);
            row.id = format!("agent-outcome:{}", assistant.id);
            blocks.push(row);
        } else if assistant.time.completed.is_some()
            && assistant.error.as_ref().is_none_or(Value::is_null)
            && assistant.provider_id != "external"
            && assistant.mode != "neo"
            && assistant.agent != "neo"
            && empty_provider_reply(parts, assistant.finish.as_deref())
        {
            let mut row = agent_message_system("No reply", "The provider finished without returning a reply.");
            row.id = format!("agent-outcome:{}", assistant.id);
            blocks.push(row);
        }
    }
    blocks
}

// Only a complete envelope can establish this: message.updated can precede
// the final text part, and idle alone says nothing about a provider response.
fn empty_provider_reply(parts: &[Value], finish: Option<&str>) -> bool {
    let reason = finish.or_else(|| parts.iter().rev()
        .find(|p| p["type"] == "step-finish")
        .and_then(|p| p["reason"].as_str()));
    matches!(reason, Some("stop" | "length" | "content-filter"))
        && parts.iter().all(|part| match part["type"].as_str() {
            Some("reasoning" | "step-start" | "step-finish") => true,
            Some("text") => part["text"].as_str().is_some_and(|s| s.trim().is_empty()),
            _ => false,
        })
}

#[cfg(test)]
#[test]
fn provider_outcome_requires_a_completed_empty_response_or_terminal_error() {
    let mut envelope = json!({
        "info": {"role":"assistant", "id":"msg_response", "sessionId":"ses_chat", "parentId":"msg_request",
            "mode":"build", "agent":"build", "modelId":"model", "providerId":"test",
            "time":{"created":1}, "path":{"cwd":"/", "root":"/"}, "cost":0,
            "tokens":{"input":1,"output":0,"reasoning":0,"cache":{"read":0,"write":0}}},
        "parts":[{"type":"step-finish","reason":"stop"}]
    });
    let outcome = |message: &Value| message_blocks(message).into_iter()
        .find(|m| m.id == "agent-outcome:msg_response");
    assert!(outcome(&envelope).is_none());
    envelope["info"]["time"]["completed"] = json!(2);
    assert_eq!(outcome(&envelope).unwrap().title, "No reply");
    envelope["info"]["finish"] = json!("tool-calls");
    assert!(outcome(&envelope).is_none());
    envelope["info"]["finish"] = json!("stop");
    envelope["parts"] = json!([{"type":"text", "text":"Answer"}]);
    assert!(outcome(&envelope).is_none());
    envelope["info"]["error"] = json!({"message":"Session aborted", "interrupted":true});
    assert!(outcome(&envelope).is_none());
    envelope["info"]["error"] = json!({"message":"Provider declined"});
    let row = outcome(&envelope).unwrap();
    assert_eq!(row.title, "Agent error");
    assert_eq!(row.text, "Provider declined");
}

fn assistant_response_footer(
    assistant: &AssistantMessage,
    response_started_at: Option<u64>,
    tokens_per_second: Option<f64>,
) -> Option<String> {
    let intermediate_tool_step = assistant
        .finish
        .as_deref()
        .is_some_and(|finish| matches!(finish, "tool-calls" | "unknown"));
    if intermediate_tool_step && assistant.error.as_ref().is_none_or(Value::is_null) {
        return None;
    }
    let completed = assistant.time.completed?;
    let created = response_started_at.unwrap_or(assistant.time.created);
    let agent = Some(display_agent_name(if assistant.agent.is_empty() {
        &assistant.mode
    } else {
        &assistant.agent
    }))
    .filter(|value| !value.is_empty())?;
    let placeholder = assistant.provider_id == "external"
        && (assistant.model_id.eq_ignore_ascii_case(&assistant.agent)
            || assistant.model_id.eq_ignore_ascii_case(&assistant.mode));
    let model = if placeholder {
        String::new()
    } else {
        display_model_name(&assistant.model_id)
    };
    let duration = display_response_duration(completed.saturating_sub(created));
    let throughput = tokens_per_second
        .map(|value| format!(" · {value:.1} tok/s"))
        .unwrap_or_default();
    let model_segment = if model.is_empty() {
        String::new()
    } else {
        format!(" · {model}")
    };
    Some(format!("{agent}{model_segment} · {duration}{throughput}"))
}

fn turn_tokens_per_second(
    infos: &[Option<MessageInfo>],
    chronological_indices: &[usize],
    assistant_position: usize,
) -> Option<f64> {
    let assistant_index = *chronological_indices.get(assistant_position)?;
    if !matches!(infos.get(assistant_index)?, Some(MessageInfo::Assistant(_))) {
        return None;
    }
    let turn_start = chronological_indices[..=assistant_position]
        .iter()
        .rposition(|index| matches!(&infos[*index], Some(MessageInfo::User(_))))?;
    let mut output = 0_u64;
    let mut duration_ms = 0_u64;
    let mut steps = 0_usize;
    for index in &chronological_indices[turn_start + 1..=assistant_position] {
        let Some(MessageInfo::Assistant(assistant)) = &infos[*index] else {
            continue;
        };
        let streamed = assistant.time.streamed?;
        output = output.saturating_add(assistant.tokens.output);
        duration_ms =
            duration_ms.saturating_add(streamed.saturating_sub(assistant.time.created));
        steps += 1;
    }
    (steps > 0 && output > 0 && duration_ms > 0)
        .then_some(output as f64 / (duration_ms as f64 / 1_000.0))
}

fn display_agent_name(value: &str) -> String {
    value
        .split(|ch: char| ch == '-' || ch == '_' || ch.is_whitespace())
        .filter(|part| !part.is_empty())
        .map(capitalize_word)
        .collect::<Vec<_>>()
        .join(" ")
}

fn display_model_name(value: &str) -> String {
    let value = value.rsplit('/').next().unwrap_or(value);
    if let Some(rest) = value
        .strip_prefix("gpt-")
        .or_else(|| value.strip_prefix("GPT-"))
    {
        let mut parts = rest.split(['-', '_']).filter(|part| !part.is_empty());
        let Some(version) = parts.next() else {
            return "GPT".to_string();
        };
        let suffix = parts.map(capitalize_word).collect::<Vec<_>>().join(" ");
        return if suffix.is_empty() {
            format!("GPT-{version}")
        } else {
            format!("GPT-{version} {suffix}")
        };
    }
    value
        .split(|ch: char| ch == '-' || ch == '_' || ch.is_whitespace())
        .filter(|part| !part.is_empty())
        .map(|part| match part.to_ascii_lowercase().as_str() {
            "gpt" => "GPT".to_string(),
            "api" => "API".to_string(),
            "ai" => "AI".to_string(),
            _ if part.chars().all(|ch| ch.is_ascii_digit() || ch == '.') => {
                part.to_string()
            }
            _ => capitalize_word(part),
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn capitalize_word(value: &str) -> String {
    let mut chars = value.chars();
    let Some(first) = chars.next() else {
        return String::new();
    };
    first.to_uppercase().chain(chars).collect()
}

fn display_response_duration(milliseconds: u64) -> String {
    if milliseconds < 1_000 {
        return format!("{milliseconds}ms");
    }
    if milliseconds < 60_000 {
        return format!("{:.1}s", milliseconds as f64 / 1_000.0);
    }
    if milliseconds < 3_600_000 {
        let minutes = milliseconds / 60_000;
        let seconds = (milliseconds % 60_000) / 1_000;
        return format!("{minutes}m {seconds}s");
    }
    if milliseconds < 86_400_000 {
        let hours = milliseconds / 3_600_000;
        let minutes = (milliseconds % 3_600_000) / 60_000;
        return format!("{hours}h {minutes}m");
    }
    let days = milliseconds / 86_400_000;
    let hours = (milliseconds % 86_400_000) / 3_600_000;
    format!("{days}d {hours}h")
}

/// Extract a human-readable message from an assistant `info.error`, tolerating
/// the shapes it can take: a plain string, `{message}`, `{data:{message}}`, or
/// `{name, data:{message}}`. Returns `None` for an absent/empty error or cancellation.
fn assistant_error_message(error: &Value) -> Option<String> {
    if error.get("name").and_then(Value::as_str) == Some("MessageAbortedError")
        || error["interrupted"] == true
    {
        return None;
    }
    [
        Some(error),
        error.get("message"),
        error.pointer("/data/message"),
    ]
    .into_iter()
    .flatten()
    .filter_map(Value::as_str)
    .map(str::trim)
    .find(|text| !text.is_empty())
    .map(str::to_string)
}

fn normalize_assistant_reasoning_order(blocks: &mut Vec<NeoismAgentMessage>) {
    let mut index = 0;
    while index < blocks.len() {
        if blocks[index].kind != NeoismAgentMessageKind::Reasoning {
            index += 1;
            continue;
        }
        let Some(insert_at) = blocks[..index]
            .iter()
            .rposition(|message| message.kind == NeoismAgentMessageKind::Assistant)
        else {
            index += 1;
            continue;
        };
        let assistant = blocks.remove(insert_at);
        let reasoning_index = index.saturating_sub(1);
        blocks.insert(reasoning_index + 1, assistant);
        index += 1;
    }
}

fn is_compaction_summary_message(parts: &[Value]) -> bool {
    parts.iter().any(|part| {
        part.get("type").and_then(Value::as_str) == Some("compaction")
            && part
                .get("summary")
                .and_then(Value::as_bool)
                .unwrap_or(false)
    })
}