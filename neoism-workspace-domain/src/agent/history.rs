use super::{api_mapping, state};
use neoism_protocol::agent::{
    HistoryAttachment, HistoryMessage, HistoryMessageKind, Role, TodoItem, Usage,
};
use serde_json::Value;

/// Creation is the original start, never a completion or last-update time.
pub fn part_created_at(part: &Value) -> Option<u64> {
    part.pointer("/time/start")
        .and_then(Value::as_u64)
        .or_else(|| part.pointer("/state/time/start").and_then(Value::as_u64))
}

pub fn history_from_part(part: &Value) -> Option<HistoryMessage> {
    // Same shared part expansion the desktop renders live SSE parts
    // through — tool cards get status/title/detail/todos instead of a
    // bare output string, so the web timeline streams with desktop
    // fidelity.
    api_mapping::part_block(part).map(|block| {
        let mut message = history_from_agent_message(block);
        message.created_at = part_created_at(part).unwrap_or(0);
        message
    })
}

/// Lower a shared timeline block into the wire `HistoryMessage`.
/// The two structs mirror each other field-for-field (the protocol
/// struct was modelled on `NeoismAgentMessage`), except role and creation
/// time. Derive the role here; callers restore creation time from the raw
/// part/envelope because the pane block does not retain it.
pub fn history_from_agent_message(message: state::NeoismAgentMessage) -> HistoryMessage {
    use super::state::NeoismAgentMessageKind as PaneKind;
    use super::state::NeoismAgentOutputKind as PaneOutput;
    use neoism_protocol::agent::HistoryOutputKind;
    let (kind, role) = match message.kind {
        PaneKind::User => (HistoryMessageKind::User, Role::User),
        PaneKind::Assistant => (HistoryMessageKind::Assistant, Role::Assistant),
        PaneKind::Reasoning => (HistoryMessageKind::Reasoning, Role::Assistant),
        PaneKind::Tool => (HistoryMessageKind::Tool, Role::Assistant),
        PaneKind::System => (HistoryMessageKind::System, Role::System),
        PaneKind::Subtask => (HistoryMessageKind::Subtask, Role::Assistant),
        PaneKind::Compaction => (HistoryMessageKind::Compaction, Role::System),
    };
    HistoryMessage {
        id: message.id,
        role,
        kind,
        output_kind: Some(match message.output_kind {
            PaneOutput::Text => HistoryOutputKind::Text,
            PaneOutput::Code => HistoryOutputKind::Code,
            PaneOutput::Todos => HistoryOutputKind::Todos,
        }),
        author: message.author,
        sender: message.sender.filter(|profile| profile.valid()),
        title: message.title,
        text: message.text,
        status: message.status,
        tool: message.tool,
        agent_kind: message.agent_kind.map(|kind| kind.id().to_owned()),
        tool_batch_id: message.tool_batch_id,
        mcp: message.mcp.as_ref().map(|mcp| mcp.to_wire()),
        composition_children: message
            .composition_children
            .into_iter()
            .map(history_from_agent_message)
            .collect(),
        lang: message.lang,
        line_offset: message.line_offset.map(|offset| offset as u32),
        detail: message.detail,
        todos: message
            .todos
            .into_iter()
            .map(|todo| TodoItem {
                status: todo.status,
                content: todo.content,
            })
            .collect(),
        usage: message.usage.map(|usage| Usage {
            input: usage.input,
            output: usage.output,
            reasoning: usage.reasoning,
            cache_read: usage.cache_read,
            cache_write: usage.cache_write,
            total: usage.total,
            cost_micros: usage.cost_micros,
            context_limit: usage.context_limit,
        }),
        attachments: message
            .images
            .into_iter()
            .map(|image| HistoryAttachment {
                filename: image.filename,
                url: image.url.to_string(),
                mime: image.mime,
            })
            .collect(),
        created_at: 0,
    }
}