use super::*;

#[tokio::test]
async fn streamed_tool_call_executes_builtin_and_completes_part() {
    let root = std::env::temp_dir().join(format!(
        "neoism-agent-tool-call-{}",
        Id::ascending(IdKind::Event)
    ));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("input.txt"), "tool output").unwrap();
    let state = AppState::open_database(root.join("agent.sqlite3"))
        .await
        .unwrap();
    let session_id = Id::ascending(IdKind::Session);
    let message_id = Id::ascending(IdKind::Message);
    let part_id = Id::ascending(IdKind::Part);
    let mut parts = Vec::new();
    set_tool_running(
        &mut parts,
        part_id.clone(),
        &session_id,
        &message_id,
        "call_1".to_string(),
        "read".to_string(),
        json!({ "filePath": "input.txt" }),
    );

    let result = execute_tool_call(
        &state,
        root.to_str().unwrap(),
        vec![PermissionRule {
            permission: "*".to_string(),
            pattern: "*".to_string(),
            action: neoism_agent_core::PermissionAction::Allow,
        }],
        "read",
        json!({ "filePath": "input.txt" }),
    )
    .await
    .unwrap();
    let part = set_tool_completed(
        &mut parts,
        part_id.as_str(),
        result.output,
        result.title,
        result.metadata.unwrap(),
    )
    .unwrap();

    let Part::Tool(tool) = part else {
        panic!("expected tool part")
    };
    let ToolState::Completed { output, title, .. } = tool.state else {
        panic!("expected completed state")
    };
    assert!(title.contains("Read input.txt"));
    assert!(output.contains("1: tool output"));

    let _ = std::fs::remove_dir_all(root);
}

#[tokio::test]
async fn streamed_tool_call_respects_wildcard_deny_permission() {
    let root = std::env::temp_dir().join(format!(
        "neoism-agent-tool-deny-{}",
        Id::ascending(IdKind::Event)
    ));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("input.txt"), "secret").unwrap();
    let state = AppState::open_database(root.join("agent.sqlite3"))
        .await
        .unwrap();

    let error = execute_tool_call(
        &state,
        root.to_str().unwrap(),
        vec![PermissionRule {
            permission: "*".to_string(),
            pattern: "*".to_string(),
            action: neoism_agent_core::PermissionAction::Deny,
        }],
        "read",
        json!({ "filePath": "input.txt" }),
    )
    .await
    .unwrap_err();
    assert!(error.contains("permission read"));
    assert!(error.contains("denied"));

    let _ = std::fs::remove_dir_all(root);
}
