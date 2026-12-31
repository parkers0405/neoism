//! Compact context-gathering runs, without losing the original calls or transcript boundaries.

use neoism_protocol::agent::{HistoryMessage, HistoryMessageKind, HistoryOutputKind};

/// Show the live turn's trace; settled turns retain messages and explicit user content.
pub fn visible(message: &HistoryMessage, index: usize, live_from: usize) -> bool {
    if crate::agent::outcome::is_notice(message) { return true; }
    if message.kind == HistoryMessageKind::Reasoning && message.text.trim().is_empty()
        && matches!(message.title.trim(), "" | "Thinking") { return false; }
    let tool = message.tool.as_str();
    if message.text.trim_start().starts_with("Subagent finished.")
        || (tool == "background_task_result" && message.id.starts_with("background-task-"))
        || message.id == "todos-snapshot"
        || matches!(tool, "compaction_reasoning" | "compaction_summary")
    {
        return false;
    }
    if message.kind == HistoryMessageKind::Tool && tool == "user_shell" {
        return true;
    }
    if is_todos(message) {
        return !message.todos.is_empty();
    }
    if live_subagent(message) { return true; }
    match message.kind {
        HistoryMessageKind::Compaction | HistoryMessageKind::User | HistoryMessageKind::Assistant => true,
        HistoryMessageKind::System => tool == "location_notice" || message.title == "Goal Started"
            || crate::agent::neo_message(message)
            || (tool == crate::agent::WORKFLOW_NOTICE && !message.text.is_empty()),
        HistoryMessageKind::Reasoning | HistoryMessageKind::Tool | HistoryMessageKind::Subtask => index >= live_from,
    }
}

pub(crate) fn live_subagent(message: &HistoryMessage) -> bool {
    (message.kind == HistoryMessageKind::Subtask || (message.kind == HistoryMessageKind::Tool && message.tool == "task"))
        && matches!(message.status.as_str(), "pending" | "running" | "streaming")
}

pub fn is_todos(message: &HistoryMessage) -> bool {
    message.kind == HistoryMessageKind::Tool
        && (message.output_kind == Some(HistoryOutputKind::Todos) || (message.output_kind.is_none() && !message.todos.is_empty()))
}

/// The row starting at `start` when it folds a run: `(end exclusive, synthetic message)`.
pub fn group_at(messages: &[HistoryMessage], start: usize) -> Option<(usize, HistoryMessage)> {
    let end = group_end(messages, start)?;
    let calls: Vec<_> = messages[start..end].iter().filter(|m| groupable_read(m)).cloned().collect();
    Some((end, read_group(&calls)))
}

/// Row-list discovery only checks metadata, never parses output or diff payloads.
pub fn group_end(messages: &[HistoryMessage], start: usize) -> Option<usize> {
    messages.get(start).filter(|m| groupable_read(m))?;
    let mut end = start + 1;
    for (index, message) in messages.iter().enumerate().skip(start + 1) {
        if groupable_read(message) {
            end = index + 1;
        } else if !visible(message, index, 0)
            || (message.kind == HistoryMessageKind::Assistant && message.text.trim().is_empty() && message.attachments.is_empty()) {
            continue;
        } else { break; }
    }
    Some(end)
}

/// Count calls, not matching files. Original messages remain available to child disclosures.
pub fn read_group(tools: &[HistoryMessage]) -> HistoryMessage {
    let (mut reads, mut searches, mut lists) = (0, 0, 0);
    for tool in tools {
        match read_family(&tool.tool) {
            Some("Read") => reads += 1,
            Some("List") => lists += 1,
            _ => searches += 1,
        }
    }
    let counts = [(reads, "read", "reads"), (searches, "search", "searches"), (lists, "list", "lists")]
        .into_iter().filter(|(n, ..)| *n > 0)
        .map(|(n, one, many)| format!("{n} {}", if n == 1 { one } else { many }))
        .collect::<Vec<_>>().join(", ");
    let settled = tools.iter().all(|t| matches!(t.status.trim().to_ascii_lowercase().as_str(), "completed" | "success" | "done"));
    let title = format!("{} context · {counts}", if settled { "Gathered" } else { "Gathering" });
    let first = &tools[0];
    let mut result = synthetic(first, format!("{}..", first.id), title, String::new(), if settled { "completed" } else { "running" }, "tool_group", String::new());
    result.composition_children = tools.to_vec();
    result
}

fn groupable_read(m: &HistoryMessage) -> bool {
    m.kind == HistoryMessageKind::Tool
        && !is_todos(m)
        && m.todos.is_empty()
        && m.attachments.is_empty()
        && m.composition_children.is_empty()
        && visible(m, 0, 0)
        && matches!(m.status.trim().to_ascii_lowercase().as_str(), "pending" | "running" | "streaming" | "completed" | "success" | "done")
        && read_family(&m.tool).is_some()
}

pub fn read_family(tool: &str) -> Option<&'static str> {
    let normalized: String = tool.chars().filter(|c| !matches!(c, '_' | '-' | '.')).flat_map(char::to_lowercase).collect();
    match normalized.as_str() {
        "read" | "readfile" | "view" | "cat" => Some("Read"),
        "grep" | "ripgrep" | "rg" | "multigrep" => Some("Grep"),
        "glob" | "find" | "ffffindfiles" => Some("Glob"),
        "list" | "ls" => Some("List"),
        "search" => Some("Search"),
        _ => None,
    }
}

pub(super) fn read_label(m: &HistoryMessage) -> String {
    let title = m.title.trim();
    if title.is_empty() {
        return m.tool.clone();
    }
    let target = title.split_once('(').and_then(|(_, target)| target.strip_suffix(')')).unwrap_or(title).replace(['\r', '\n', '\t'], " ");
    format!("{} · {target}", read_family(&m.tool).unwrap_or("Tool"))
}

fn synthetic(base: &HistoryMessage, id: String, title: String, text: String, status: &str, tool: &str, detail: String) -> HistoryMessage {
    HistoryMessage {
        id, title, text, detail,
        status: status.into(),
        tool: tool.into(),
        kind: HistoryMessageKind::Tool,
        output_kind: Some(HistoryOutputKind::Text),
        composition_children: Vec::new(),
        todos: Vec::new(),
        attachments: Vec::new(),
        mcp: None,
        agent_kind: None,
        ..base.clone()
    }
}
