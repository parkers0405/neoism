use neoism_protocol::agent::{HistoryMessage, HistoryOutputKind};
use neoism_workspace_domain::agent::{history::history_from_part, icon::AgentKind};
use serde_json::json;

fn part(state: serde_json::Value) -> HistoryMessage {
    history_from_part(&json!({"id":"call", "type":"tool", "tool":"todowrite", "state":state})).unwrap()
}

fn roundtrip(message: HistoryMessage) -> HistoryMessage {
    serde_json::from_slice(&serde_json::to_vec(&message).unwrap()).unwrap()
}

fn full() -> HistoryMessage {
    part(json!({"status":"completed", "input":{"todos":[{"content":"First", "status":"completed"}]}}))
}

#[test]
fn todos_transport_empty_clear_and_missing_metadata_remain_distinct() {
    let full = full();
    let clear = part(json!({"status":"completed", "input":{"todos":[]}}));
    let metadata = part(json!({"status":"completed"}));
    assert_eq!(full.output_kind, Some(HistoryOutputKind::Todos));
    assert_eq!(clear.output_kind, Some(HistoryOutputKind::Todos));
    assert_eq!(metadata.output_kind, Some(HistoryOutputKind::Text));
    assert_eq!(roundtrip(full).todos[0].content, "First");
    assert_eq!(roundtrip(clear).output_kind, Some(HistoryOutputKind::Todos));
    assert_eq!(roundtrip(metadata).output_kind, Some(HistoryOutputKind::Text));
}

#[test]
fn todos_transport_recursive_output_kind_and_legacy_default() {
    let mut parent = part(json!({"status":"completed"}));
    parent.composition_children = vec![part(json!({"status":"completed", "input":{"todos":[]}}))];
    let lowered = roundtrip(parent);
    assert_eq!(lowered.composition_children[0].output_kind, Some(HistoryOutputKind::Todos));

    let mut legacy = serde_json::to_value(full()).unwrap();
    legacy.as_object_mut().unwrap().remove("output_kind");
    let legacy: HistoryMessage = serde_json::from_value(legacy).unwrap();
    assert_eq!(legacy.output_kind, None);
    assert!(serde_json::to_value(&legacy).unwrap().get("output_kind").is_none());
    assert_eq!(roundtrip(legacy).todos[0].content, "First");
}

#[test]
fn task_agent_identity_survives_recursive_history_transport() {
    let mut messages = Vec::new();
    let kinds = [AgentKind::Claude, AgentKind::Codex, AgentKind::OpenCode, AgentKind::Neoism,
        AgentKind::Antigravity, AgentKind::Cursor, AgentKind::Grok, AgentKind::Kiro, AgentKind::Fx];
    for kind in kinds {
        let message = history_from_part(&json!({
            "id": kind.id(), "type": "tool", "tool": "task",
            "state": {
                "status": "completed",
                "metadata": {"agent": kind.id()},
                "input": {"description": "Unbranded task", "subagent_type": "explore"}
            }
        })).unwrap();
        assert_eq!(message.agent_kind.as_deref(), Some(kind.id()));
        assert_eq!(serde_json::to_value(&message).unwrap()["agent_kind"], kind.id());
        messages.push(message);
    }

    let mut parent = messages.remove(0);
    parent.composition_children = messages;
    let mapped = roundtrip(parent.clone());
    assert_eq!(mapped.agent_kind.as_deref(), Some("claude"));
    assert_eq!(mapped, parent);
}

#[test]
fn legacy_task_history_without_agent_identity() {
    let legacy = json!({
        "id": "legacy-task", "role": "Assistant", "kind": "Tool", "tool": "task",
        "title": "Claude Codex OpenCode", "text": "openai/codex"
    });
    let message: HistoryMessage = serde_json::from_value(legacy.clone()).unwrap();
    assert_eq!(message.agent_kind, None);
    assert!(serde_json::to_value(&message).unwrap().get("agent_kind").is_none());
    assert_eq!(roundtrip(message).agent_kind, None);
}