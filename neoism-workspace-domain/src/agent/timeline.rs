fn agent_message_new(
    kind: NeoismAgentMessageKind,
    text: impl Into<String>,
) -> NeoismAgentMessage {
    NeoismAgentMessage {
        id: String::new(),
        kind,
        title: String::new(),
        text: text.into(),
        status: String::new(),
        tool: String::new(),
        tool_batch_id: None,
        agent_kind: None,
        mcp: None,
            composition_children: Vec::new(),
            composition_child: false,
        output_kind: NeoismAgentOutputKind::Text,
        lang: String::new(),
        line_offset: None,
        todos: Vec::new(),
        detail: String::new(),
        usage: None,
        author: None,
        sender: None,
        images: Vec::new(),
    }
}

fn agent_message_user(text: impl Into<String>) -> NeoismAgentMessage {
    agent_message_new(NeoismAgentMessageKind::User, text)
}

fn agent_message_assistant(text: impl Into<String>) -> NeoismAgentMessage {
    agent_message_new(NeoismAgentMessageKind::Assistant, text)
}

fn agent_message_reasoning(text: impl Into<String>) -> NeoismAgentMessage {
    let mut message = agent_message_new(NeoismAgentMessageKind::Reasoning, text);
    message.title = "Thinking".to_string();
    message
}

fn agent_message_tool(
    title: impl Into<String>,
    text: impl Into<String>,
    status: impl Into<String>,
    tool: impl Into<String>,
    output_kind: NeoismAgentOutputKind,
    lang: impl Into<String>,
    todos: Vec<NeoismAgentTodo>,
) -> NeoismAgentMessage {
    let mut message = agent_message_new(NeoismAgentMessageKind::Tool, text);
    message.title = title.into();
    message.status = status.into();
    message.tool = tool.into();
    message.output_kind = output_kind;
    message.lang = lang.into();
    message.todos = todos;
    message
}

fn agent_message_subtask(
    title: impl Into<String>,
    text: impl Into<String>,
) -> NeoismAgentMessage {
    let mut message = agent_message_new(NeoismAgentMessageKind::Subtask, text);
    message.title = title.into();
    message
}

fn agent_message_system(
    title: impl Into<String>,
    text: impl Into<String>,
) -> NeoismAgentMessage {
    let mut message = agent_message_new(NeoismAgentMessageKind::System, text);
    message.title = title.into();
    message
}

pub fn message_blocks_from_response(
    messages: &[Value],
    newest_first: bool,
) -> Vec<NeoismAgentMessage> {
    // Measure an answer from its parent user prompt, rather than from the
    // instant the provider-side assistant record opened. Build the lookup
    // before ordering the response so this works in either message order.
    let infos = messages.iter().map(message_info).collect::<Vec<_>>();
    let user_created = infos
        .iter()
        .filter_map(|info| match info {
            Some(MessageInfo::User(user)) => {
                Some((user.id.to_string(), user.time.created))
            }
            _ => None,
        })
        .collect::<HashMap<_, _>>();
    // Background completion replies are parented to a synthetic runtime user
    // message, not the human request that launched the task. Recover that
    // durable origin through the parent task part so the final footer measures
    // the whole user-visible operation (including the subagent wait).
    let task_origins = messages
        .iter()
        .zip(&infos)
        .filter_map(|(message, info)| match info {
            Some(MessageInfo::Assistant(assistant)) => Some((message, assistant)),
            _ => None,
        })
        .flat_map(|(message, assistant)| {
            let created = user_created.get(assistant.parent_id.as_str()).copied();
            message
                .get("parts")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(move |part| {
                    Some((task_session_id_from_part(part)?, created?))
                })
        })
        .collect::<HashMap<_, _>>();
    let runtime_origins =
        messages
            .iter()
            .zip(&infos)
            .filter_map(|(message, info)| {
                let Some(MessageInfo::User(user)) = info else {
                    return None;
                };
                if !user.system.as_deref().is_some_and(|system| {
                    system.contains(SUBTASK_COMPLETION_SYSTEM_MARKER)
                }) {
                    return None;
                }
                let message_id = user.id.to_string();
                let origin = message
                    .get("parts")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(|part| part.get("text").and_then(Value::as_str))
                    .flat_map(task_ids_from_completion_text)
                    .filter_map(|task_id| task_origins.get(task_id).copied())
                    .min()?;
                Some((message_id, origin))
            })
            .collect::<HashMap<_, _>>();
    let mut indexes = (0..messages.len()).collect::<Vec<_>>();
    if newest_first {
        indexes.reverse();
    }
    let mut out = Vec::new();
    for (position, &index) in indexes.iter().enumerate() {
        let message = &messages[index];
        let tokens_per_second = turn_tokens_per_second(&infos, &indexes, position);
        let response_started_at = match &infos[index] {
            Some(MessageInfo::Assistant(assistant)) => runtime_origins
                .get(assistant.parent_id.as_str())
                .or_else(|| user_created.get(assistant.parent_id.as_str()))
                .copied(),
            _ => None,
        };
        out.extend(message_blocks_with_start(
            message,
            infos[index].as_ref(),
            response_started_at,
            tokens_per_second,
        ));
    }
    out
}

fn task_session_id_from_part(part: &Value) -> Option<String> {
    if part.get("type").and_then(Value::as_str) != Some("tool")
        || part.get("tool").and_then(Value::as_str) != Some("task")
    {
        return None;
    }
    let state = part.get("state").unwrap_or(&Value::Null);
    resolved_task_session_id(state, part.get("metadata")).map(str::to_owned)
}

fn resolved_task_session_id<'a>(
    state: &'a Value,
    part_metadata: Option<&'a Value>,
) -> Option<&'a str> {
    for metadata in [state.get("metadata"), part_metadata].into_iter().flatten() {
        if let Some(session_id) = metadata
            .get("sessionId")
            .or_else(|| metadata.get("sessionID"))
            .or_else(|| metadata.get("session_id"))
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty())
        {
            return Some(session_id);
        }
    }
    state
        .get("output")
        .and_then(Value::as_str)
        .and_then(|output| task_ids_from_completion_text(output).next())
}

fn task_ids_from_completion_text(text: &str) -> impl Iterator<Item = &str> {
    text.lines().filter_map(|line| {
        line.trim()
            .strip_prefix("task_id:")
            .and_then(|value| value.trim().split_whitespace().next())
            .filter(|value| !value.is_empty())
    })
}
