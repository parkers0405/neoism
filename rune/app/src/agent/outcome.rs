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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::App;
    use neoism_protocol::agent::AgentServerMessage as M;
    use serde_json::json;

    fn event(kind: &str, properties: Value) -> M {
        M::SessionEvent { session_id: "normal".into(), kind: kind.into(), properties }
    }

    #[test]
    fn provider_failure_survives_idle_and_history_once() {
        let mut app = App::new();
        app.load_fixture("normal", "Normal", "[]");
        app.set_streaming("normal", true);
        let failure = || event("message.updated", json!({"info": {
            "role":"assistant", "id":"a", "finish":"error", "error":{"message":"Provider declined"}
        }}));
        assert!(app.apply_agent(failure()));
        app.apply_agent(failure());
        app.apply_agent(event("session.error", json!({"error":{"code":"prompt.failed","message":"wrapped"}})));
        app.apply_agent(M::SessionIdle { session_id: "normal".into() });
        let rows = &app.sessions["normal"].messages;
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].id, "agent-outcome:a");
        assert_eq!(rows[0].text, "Provider declined");
        app.apply_agent(M::HistoryChunk { session_id:"normal".into(), messages: rows.clone(), next_cursor:None });
        let rows = &app.sessions["normal"].messages;
        assert_eq!(rows.len(), 1);
        assert_eq!(crate::agent::timeline::row_items(rows, 1, false).len(), 1);
        assert_eq!(crate::agent::focus::row_items(rows, 1, false, false, &Default::default()).len(), 1);
    }

    #[test]
    fn queue_failure_is_scoped_and_abort_or_idle_is_not_a_failure() {
        let mut app = App::new();
        app.load_fixture("normal", "Normal", "[]");
        app.load_fixture("other", "Other", "[]");
        app.apply_agent(event("message.updated", json!({"info":{"role":"assistant","error":{"message":"Session aborted","interrupted":true}}})));
        app.apply_agent(M::SessionIdle {session_id:"normal".into()});
        assert!(app.sessions["normal"].messages.is_empty());
        app.apply_agent(event("session.error", json!({"error":{"message":"Bad\nrequest", "details":{"private":"ignored"}}})));
        assert_eq!(app.sessions["normal"].messages[0].text, "Bad request");
        assert!(app.sessions["other"].messages.is_empty());
        let mut saved = app.sessions["normal"].messages[0].clone();
        saved.id = "agent-outcome:recovered".into();
        app.apply_agent(M::HistoryChunk {session_id:"normal".into(), messages:vec![saved], next_cursor:None});
        assert_eq!(app.sessions["normal"].messages.len(), 1);
        assert_eq!(app.sessions["normal"].messages[0].id, "agent-outcome:recovered");
    }

    #[test]
    fn completed_without_reply_stays_visible_when_reasoning_folds() {
        use crate::agent::timeline::RowItem;
        let mut app = App::new();
        app.load_fixture("normal", "Normal", "[]");
        app.apply_agent(event("message.updated", json!({"info":{"role":"assistant","finish":"stop"}})));
        assert!(app.sessions["normal"].messages.is_empty(), "the final text may still be in flight");
        let row = |id, kind, title, text| serde_json::from_value(json!({
            "id": id, "kind": kind, "role": "System", "title": title, "text": text
        })).unwrap();
        app.apply_agent(M::HistoryChunk {session_id:"normal".into(), next_cursor:None, messages:vec![
            row("reason", "Reasoning", "Thinking", "Trace"),
            row("usage", "System", "Context", "10 tokens"),
            row("agent-outcome:a", "System", "No reply", "The provider finished without returning a reply."),
        ]});
        let rows = &app.sessions["normal"].messages;
        assert_eq!(crate::agent::timeline::row_items(rows, 3, false), vec![RowItem::Message(2)]);
        assert_eq!(crate::agent::focus::row_items(rows, 3, false, false, &Default::default()),
            vec![RowItem::Work(0, 3), RowItem::Message(2)]);
    }
}