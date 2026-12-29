//! Exercise signed prompt admission and plain native dispatch against a temporary store.
use super::*;
use neoism_agent_core::{PermissionAction, PermissionRule};
use neoism_agent_service_api::daemon_credential::{DaemonCredentialClaims, issue};

async fn run(state: &AppState, sid: &str, name: &str) {
    state.inner.session_coordinator.install_run(sid, crate::state::SessionRun {
        id: name.into(), started_at: now_millis(), cancel: Default::default(),
    }).await;
}

async fn turn(state: &AppState, neo: &SessionInfo, token: &str) -> Id {
    let sid = neo.id.as_str();
    let id = Id::ascending(IdKind::Message);
    let mut req = request(Method::POST, &format!("/v2/sessions/{sid}/prompt"), Some(json!({
        "messageId":id, "agent":"neo", "delivery":"steer", "parts":[{"type":"text","text":id.as_str()}]
    })));
    req.headers_mut().insert("authorization", format!("Bearer {token}").parse().unwrap());
    assert!(app(state.clone()).oneshot(req).await.unwrap().status().is_success());
    assert_eq!(crate::session_queue::drain_with_last_prompt(state, sid).await, (1, Some(id.clone())));
    let step = crate::provider_stream_message::start_assistant_step(state, &neo.id, sid, &id,
        &neo.directory, now_millis(), "primary".into(), "neo".into(), "stub".into(), "neoism".into(), true)
        .await.unwrap();
    step.assistant_id
}

async fn dispatch(state: &AppState, neo: &SessionInfo, aid: &Id, input: &Value, rules: &[PermissionRule]) -> Result<(), String> {
    crate::tool_runtime::execute_tool_call_with_permission_wait(state, &neo.id, aid,
        &neo.directory, rules.to_vec(), "cabinet", "session_message", input.clone()).await.map(|_| ())
}

#[tokio::test]
async fn signed_conversation() {
    let home = tempfile::tempdir().unwrap();
    let key = "isolated-cabinet-conversation";
    if std::env::var_os("NEOISM_CABINET_TEST_CHILD").is_none() {
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "tests::cabinet_conversation::signed_conversation", "--nocapture"])
            .env_clear().env("HOME", home.path()).env("XDG_RUNTIME_DIR", home.path())
            .env("TMPDIR", home.path()).env("TMP", home.path()).env("TEMP", home.path())
            .env("NEOISM_AGENT_STATE_DIR", home.path()).env("NEOISM_DAEMON_TOKEN", key)
            .env("NEOISM_CABINET_TEST_CHILD", "1").status().unwrap();
        assert!(status.success());
        return;
    }
    let token = issue(&DaemonCredentialClaims::system_workflow((now_millis()/1000) as i64, 60).unwrap(), key.as_bytes()).unwrap();
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("agent.json"), r#"{"model":"neoism/stub"}"#).unwrap();
    let services = crate::standard_services().with_config(std::sync::Arc::new(
        neoism_agent_service_api::StandardConfigSourceService::new(dir.path()),
    ));
    let db = dir.path().join("agent.db");
    let state = AppState::open_database_with_services(&db, services.clone()).await.unwrap();
    let neo = crate::neo::session(&state, None).await.unwrap();
    let sid = neo.id.as_str();
    let mut selected = store_test_session(&neoism_agent_core::new_session_id(), now_millis());
    selected.directory = dir.path().join("Neoism").to_string_lossy().into_owned();
    selected.title = "Release".into();
    selected.agent = Some("build".into());
    state.inner.store.insert_session(&selected).await.unwrap();
    let mut other = selected.clone();
    other.id = neoism_agent_core::new_session_id();
    state.inner.store.insert_session(&other).await.unwrap();
    let rules = ["enable_cabinet", "appoint", selected.id.as_str(), "list"].map(|pattern| PermissionRule {
        permission: "session_message".into(), pattern: pattern.into(), action: PermissionAction::Allow,
    });
    let input = json!({"action":"appoint", "target":selected.id, "directory":selected.directory,
        "role":"Minister of Releases", "description":"Verify releases"});
    run(&state, sid, "first").await;
    let enable = turn(&state, &neo, &token).await;
    dispatch(&state, &neo, &enable, &json!({"action":"enable_cabinet"}), &rules).await.unwrap();
    let failed = turn(&state, &neo, &token).await;
    let mut denied = rules.clone();
    denied[2].action = PermissionAction::Deny;
    assert!(dispatch(&state, &neo, &failed, &input, &denied).await.is_err());
    drop(state);

    let state = AppState::open_database_with_services(&db, services.clone()).await.unwrap();
    run(&state, sid, "second").await;
    assert!(dispatch(&state, &neo, &failed, &input, &rules).await.is_err());
    let idle = turn(&state, &neo, &token).await;
    let fresh = turn(&state, &neo, &token).await;
    assert!(dispatch(&state, &neo, &idle, &input, &rules).await.is_err());
    let catalog = state.inner.store.cabinet(None, None).await.unwrap();
    assert!(catalog.enabled && catalog.items.is_empty());
    dispatch(&state, &neo, &fresh, &input, &rules).await.unwrap();
    assert!(dispatch(&state, &neo, &fresh, &input, &rules).await.is_err());
    drop(state);

    let state = AppState::open_database_with_services(&db, services.clone()).await.unwrap();
    let catalog = state.inner.store.cabinet(None, None).await.unwrap();
    let [saved] = catalog.items.as_slice() else { panic!("expected one appointment") };
    assert_eq!(saved.session_id, selected.id.as_str());
    assert_eq!(saved.directory, selected.directory);
    assert_eq!(saved.minister.name, "Minister of Releases");
    assert_eq!(saved.minister.responsibility, "Verify releases");
    run(&state, sid, "third").await;
    let edit = turn(&state, &neo, &token).await;
    let rename = json!({"action":"appoint","target":selected.id,"directory":selected.directory,"role":"Publisher"});
    dispatch(&state, &neo, &edit, &rename, &rules).await.unwrap();
    drop(state);

    let state = AppState::open_database_with_services(&db, services).await.unwrap();
    let mut expected = saved.clone();
    expected.minister.name = "Publisher".into();
    assert_eq!(state.inner.store.cabinet(None, None).await.unwrap().items, vec![expected]);
}