pub fn part_block(part: &Value) -> Option<NeoismAgentMessage> {
    let id = part
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let kind = part.get("type").and_then(Value::as_str)?;
    let mut message = match kind {
        // Parts carry no role of their own; the agent-server tags the
        // user-prompt parts it broadcasts with `role: "user"` so
        // remote viewers render them as user bubbles, not assistant
        // text.
        "text" if part.get("role").and_then(Value::as_str) == Some("user") => {
            // A user-role part carrying a runtime-notification `system` marker
            // (stamped by the agent-server on background-job / subagent
            // completion prompts) is NOT a human turn — render it as a system
            // notice, not a user bubble, live. History reload does the same in
            // `message_blocks`.
            let system = part.get("system").and_then(Value::as_str).unwrap_or("");
            let message_id = part
                .get("messageID")
                .or_else(|| part.get("messageId"))
                .and_then(Value::as_str)
                .unwrap_or("");
            if let Some(text) = part.get("text").and_then(Value::as_str) {
                // Both completion cards return EARLY on purpose: the tail of
                // this function rewrites `message.id` to the parent message
                // id for any user-role text part, which would clobber the
                // card's durable identity and break the replace-in-place
                // contract with `message_blocks`.
                let fallback_id = if message_id.is_empty() {
                    id.as_str()
                } else {
                    message_id
                };
                if is_background_task_completion(system, message_id) {
                    // Same durable completion card as `message_blocks` — the
                    // live broadcast and the history reload must agree on the
                    // card's identity so refreshes replace instead of wipe.
                    return Some(background_completion_card(fallback_id, text));
                }
            }
            part.get("text").and_then(Value::as_str).map(|text| {
                if is_peer_message(system, message_id) {
                    peer_message_notice(text, message_id, system, part.get("author").and_then(Value::as_str))
                } else if part.get("author").and_then(Value::as_str) == Some(neoism_agent_core::UserMessage::NEO_TASK_AUTHOR) {
                    neo_notice(text)
                } else if is_subtask_completion_text(system, message_id, text) {
                    // Hidden system notice, same as `message_blocks`. It must
                    // be classified this way on the FIRST frame; anything
                    // visible here gets torn away by the next refresh.
                    agent_message_system("Subagent", text)
                } else {
                    agent_message_user(text)
                }
            })
        }
        "text"
            if part
                .get("compactionSummary")
                .and_then(Value::as_bool)
                .unwrap_or(false) =>
        {
            part.get("text")
                .and_then(Value::as_str)
                .map(|text| NeoismAgentMessage::compaction(text.to_string(), "summary"))
        }
        "text" => part
            .get("text")
            .and_then(Value::as_str)
            .map(agent_message_assistant),
        "reasoning" => part
            .get("text")
            .and_then(Value::as_str)
            .map(agent_message_reasoning),
        "compaction"
            if part
                .get("summary")
                .and_then(Value::as_bool)
                .unwrap_or(false) =>
        {
            Some(NeoismAgentMessage::compaction(
                String::new(),
                part.get("reason")
                    .and_then(Value::as_str)
                    .unwrap_or("summary"),
            ))
        }
        "compaction" => {
            let mut marker = NeoismAgentMessage::compaction(String::new(), "");
            marker.tool = "compaction_boundary".into();
            Some(marker)
        }
        "agent" => part.get("name").and_then(Value::as_str).map(|name| {
            agent_message_subtask(format!("Agent({name})"), format!("@{name}"))
        }),
        "subtask" => Some(subtask_block(part)),
        "tool" if part.get("tool").and_then(Value::as_str) == Some("goal_started") => {
            goal_started_block(part)
        }
        "tool" => Some(tool_block(part)),
        "file"
            if part
                .get("mime")
                .and_then(Value::as_str)
                .is_some_and(|mime| mime.starts_with("image/")) =>
        {
            image_from_part(part).map(|image| {
                let mut message =
                    if part.get("role").and_then(Value::as_str) == Some("user") {
                        if part.get("author").and_then(Value::as_str) == Some(neoism_agent_core::UserMessage::NEO_TASK_AUTHOR) {
                            neo_notice("")
                        } else {
                            agent_message_user("")
                        }
                    } else {
                        agent_message_assistant("")
                    };
                message.images.push(image);
                message
            })
        }
        "file" => {
            let url = part.get("url").and_then(Value::as_str)?;
            let filename = part
                .get("filename")
                .and_then(Value::as_str)
                .unwrap_or("Generated file");
            Some(agent_message_system("File", format!("{filename}\n{url}")))
        }
        "step-finish" => step_finish_block(part),
        _ => None,
    }?;
    if kind == "compaction"
        || part
            .get("compactionSummary")
            .and_then(Value::as_bool)
            .unwrap_or(false)
    {
        if let Some(message_id) = part
            .get("messageID")
            .or_else(|| part.get("messageId"))
            .or_else(|| part.get("message_id"))
            .and_then(Value::as_str)
        {
            message.id = message_id.to_string();
            return Some(message);
        }
    }
    // Shared-session author (wired): the agent-server stamps the true
    // sender's display name onto each broadcast user part under the key
    // `author`, next to `role: "user"` (see `session_prompt::append_prompt`),
    // so a remote peer's LIVE prompt renders THEIR presence orb + name. Absent
    // (older client, or the local sender's own optimistic echo) → `None` and
    // the local presence name is used as the fallback seed.
    if message.kind == NeoismAgentMessageKind::User {
        message.sender = sender_profile(part);
        message.author = part
            .get("author")
            .and_then(Value::as_str)
            .map(str::to_string);
        tracing::info!(
            target: "neoism::author",
            author = ?message.author,
            "live user part received (author=None means the SENDER's client didn't stamp it — usually an older build; a real name means it flowed through)"
        );
    }
    // History collapses a user turn into one row keyed by the parent message
    // id. The server broadcasts its text and image-file parts separately;
    // both must carry that same identity or the image becomes a duplicate
    // user card. Text also covers runtime/system notices injected as
    // user-role turns. Non-image file notices remain independent cards.
    let originated_as_user_part = part.get("role").and_then(Value::as_str)
        == Some("user")
        && (kind == "text" || message.kind == NeoismAgentMessageKind::User || message.tool == "neo_message");
    message.id = if originated_as_user_part {
        part.get("messageID")
            .or_else(|| part.get("messageId"))
            .or_else(|| part.get("message_id"))
            .and_then(Value::as_str)
            .filter(|message_id| !message_id.trim().is_empty())
            .unwrap_or(&id)
            .to_string()
    } else {
        id
    };
    Some(message)
}

fn goal_started_block(part: &Value) -> Option<NeoismAgentMessage> {
    let state = part.get("state")?;
    if state.get("status").and_then(Value::as_str) != Some("completed")
        || !(part.pointer("/metadata/transcriptOnly").and_then(Value::as_bool) == Some(true)
            || state.pointer("/metadata/transcriptOnly").and_then(Value::as_bool) == Some(true))
    {
        return None;
    }
    let mut notice = agent_message_system(
        "Goal Started",
        state.get("output").and_then(Value::as_str).unwrap_or_default(),
    );
    notice.tool = "goal_started".to_string();
    notice.status = "completed".to_string();
    Some(notice)
}

fn image_from_part(part: &Value) -> Option<NeoismAgentImage> {
    let url = part.get("url").and_then(Value::as_str)?.to_string();
    let mime = part.get("mime").and_then(Value::as_str)?.to_string();
    Some(NeoismAgentImage {
        filename: part
            .get("filename")
            .and_then(Value::as_str)
            .unwrap_or("image")
            .to_string(),
        url: url.into(),
        mime,
    })
}

fn subtask_block(part: &Value) -> NeoismAgentMessage {
    let agent = part.get("agent").and_then(Value::as_str).unwrap_or("agent");
    let description = part
        .get("description")
        .and_then(Value::as_str)
        .filter(|text| !text.trim().is_empty())
        .unwrap_or(agent);
    let prompt = part.get("prompt").and_then(Value::as_str).unwrap_or("");
    agent_message_subtask(
        format!("Task({description})"),
        format!("@{agent}\n{prompt}").trim().to_string(),
    )
}
