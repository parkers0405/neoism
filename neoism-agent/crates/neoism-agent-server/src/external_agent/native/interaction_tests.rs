use super::*;
use neoism_agent_core::CreateSessionRequest;

async fn fixture() -> (AppState, Arc<NativeProjector>, PathBuf) {
    let directory = std::env::temp_dir().join(format!("neoism-native-messaging-{}", Id::ascending(IdKind::Event)));
    std::fs::create_dir_all(directory.join(".agent")).unwrap();
    std::fs::write(directory.join(".agent/agent.json"), json!({"dangerouslySkipPermissions": false}).to_string()).unwrap();
    let state = AppState::open_database(directory.join("agent.sqlite3")).await.unwrap();
    let mut session = crate::session_routes::create_session_in_directory(&state, directory.to_str().unwrap(),
        CreateSessionRequest { parent_id: None, title: Some("Native messaging test".into()),
            agent: None, model: None, permission: None, workspace_id: None,
            external_provider: None, external_options: None }, BTreeMap::new()).await.unwrap();
    session.extra.insert("externalAgent".into(), json!({"provider":"codex","runtime":"codex-app-server"}));
    state.inner.store.update_session(&session).await.unwrap();
    let step = start_assistant_step(&state, &session.id, session.id.as_str(), &Id::ascending(IdKind::Message),
        &session.directory, now_millis(), "native".into(), "codex".into(), String::new(), "codex".into(), false)
        .await.unwrap();
    let projector = NativeProjector::new(&state, &session, ExternalRuntime::Codex, &step, Arc::new(AtomicBool::new(false)));
    (state, projector, directory)
}

#[tokio::test]
async fn ask_raises_a_prompt_that_finish_cancels_without_touching_turn_cancellation() {
    let (state, projector, directory) = fixture().await;
    let pending = projector.clone();
    let call = tokio::spawn(async move {
        pending.interaction("session.message", &json!({"input":{"action":"list"},"operationId":"7"})).await
    });
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while state.inner.permissions.read().await.is_empty() {
        assert!(!call.is_finished(), "Ask must prompt, not fail or auto-allow");
        assert!(tokio::time::Instant::now() < deadline, "Ask must surface a permission prompt");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let prompt = state.inner.permissions.read().await.values().next().cloned().unwrap();
    assert_eq!(prompt.permission, "session_message");
    assert_eq!(prompt.session_id, projector.data.lock().await.root.session.id.as_str());

    // The turn completes while background provider work may continue.
    projector.finish("completed").await.unwrap();
    let error = tokio::time::timeout(Duration::from_secs(5), call).await.unwrap().unwrap().unwrap_err();
    assert!(error.contains("turn ended"), "{error}");
    assert!(!projector.cancellation.load(Ordering::SeqCst), "normal cancellation must stay untouched");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while !state.inner.permissions.read().await.is_empty() || !state.inner.permission_waiters.read().await.is_empty() {
        assert!(tokio::time::Instant::now() < deadline, "permission waiter outlived the finished turn");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    // Later calls (e.g. from background provider work) are refused without prompting.
    let late = projector.interaction("session.message", &json!({"input":{"action":"list"}})).await.unwrap_err();
    assert!(late.contains("active Neoism turn"), "{late}");
    assert!(state.inner.permissions.read().await.is_empty());
    // configure never reaches the backend through the native bridge.
    let (_fresh_state, fresh, other) = fixture().await;
    assert!(fresh.interaction("session.message", &json!({"input":{"action":"configure","enabled":true}})).await
        .unwrap_err().contains("user-only"));
    let _ = std::fs::remove_dir_all(directory);
    let _ = std::fs::remove_dir_all(other);
}
