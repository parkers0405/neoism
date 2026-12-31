//! Terminal provider notices are transcript rows, not transient activity or global modals.
use super::{HistoryMessage, HistoryMessageKind as Kind, Role, Session};
use serde_json::Value;

pub(super) fn is_notice(row: &HistoryMessage) -> bool {
    row.kind == Kind::System && matches!(row.title.as_str(), "Agent error" | "No reply")
}

pub(super) fn summary(text: &str) -> String {
    text.trim().chars().take(512).map(|c| if c.is_control() { ' ' } else { c }).collect()
}

pub(super) fn remove_superseded_failures(messages: &mut Vec<HistoryMessage>) -> bool {
    let mut prompt = "";
    let mut superseded = std::collections::HashSet::new();
    for m in messages.iter() {
        if m.kind == Kind::User { prompt = &m.id; }
        if m.id.starts_with("agent-outcome:") && m.title == "Agent error" {
            superseded.insert(format!("session-error:{prompt}"));
        }
    }
    let before = messages.len();
    messages.retain(|m| !superseded.contains(&m.id));
    messages.len() != before
}

impl Session {
    pub(super) fn show_failure(&mut self, kind: &str, properties: &Value) -> bool {
        let info = &properties["info"];
        let (error, assistant) = if kind == "message.updated" {
            if info["role"] != "assistant" || info["error"].is_null() { return false; }
            (&info["error"], info["id"].as_str())
        } else {
            (&properties["error"], None)
        };
        if error["interrupted"] == true || error["name"] == "MessageAbortedError" { return false; }
        let reason = [error, &error["message"], &error["data"]["message"], &properties["message"]]
            .into_iter().filter_map(Value::as_str).map(str::trim).find(|s| !s.is_empty())
            .unwrap_or("The request failed without an error message.");
        if reason == "Session aborted" { return false; }

        // The queue can report the same failure after the assistant update. Its
        // event has no message ID. Prefer the assistant identity shared with history.
        let start = self.messages.iter().rposition(|m| m.kind == Kind::User);
        let tail = &self.messages[start.map_or(0, |i| i + 1)..];
        let id = if let Some(id) = assistant {
            format!("agent-outcome:{id}")
        } else {
            if tail.iter().any(|m| is_notice(m) && m.title == "Agent error" && !m.id.starts_with("session-error:")) {
                return false;
            }
            format!("session-error:{}", start.map_or("", |i| self.messages[i].id.as_str()))
        };
        if assistant.is_some() && let Some(row) = tail.iter().find(|m| m.id.starts_with("session-error:")) {
            let old = row.id.clone();
            self.messages.retain(|m| m.id != old);
            self.invalidate_message_positions();
        }
        self.upsert_message(HistoryMessage {
            id, role: Role::System, kind: Kind::System, author: None, sender: None,
            title: "Agent error".into(), text: summary(reason), status: String::new(), tool: String::new(),
            agent_kind: None, tool_batch_id: None, mcp: None, composition_children: Vec::new(),
            output_kind: None, lang: String::new(), line_offset: None, detail: String::new(),
            todos: Vec::new(), usage: None, attachments: Vec::new(), created_at: 0,
        });
        self.structure += 1;
        self.set_retry_warning(None);
        true
    }
}