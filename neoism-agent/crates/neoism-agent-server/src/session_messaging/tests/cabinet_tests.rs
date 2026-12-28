use super::*;
use axum::{body::Body, http::Request};
use futures::StreamExt;
use tower::ServiceExt;

pub(super) async fn request(state: &AppState, change: Value, success: bool) -> Value {
    let get = change.is_null();
    let response = crate::app(state.clone())
        .oneshot(
            Request::builder()
                .method(if get { "GET" } else { "POST" })
                .uri("/cabinet")
                .header("content-type", "application/json")
                .body(Body::from(change.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    assert_eq!(
        status.is_success(),
        success,
        "{status}: {}",
        String::from_utf8_lossy(&bytes)
    );
    if success {
        serde_json::from_slice(&bytes).unwrap()
    } else {
        Value::Null
    }
}

async fn build(state: &AppState, directory: &str, updated: u64) -> SessionInfo {
    let mut chat = session(state, directory, None).await;
    chat.agent = Some("build".into());
    chat.time.updated = updated as _;
    state.inner.store.update_session(&chat).await.unwrap();
    chat
}

pub(super) fn assignment(chat: &SessionInfo) -> Value {
    json!({"session_id":chat.id,"directory":chat.directory,
        "minister":{"name":"Docs","responsibility":"Examples","avatar":40}})
}

async fn discover(state: &AppState, chat: &SessionInfo, input: Value) -> Value {
    execute(state, chat.id.as_str(), &input, &grants())
        .await
        .unwrap()
        .metadata
        .unwrap()["cabinet"]
        .clone()
}

fn by_id(mut items: Vec<Value>) -> Value {
    items.sort_by(|a, b| a["session_id"].as_str().cmp(&b["session_id"].as_str()));
    json!(items)
}

#[tokio::test]
async fn cabinet_search_is_current_paged_scoped_and_read_only() {
    let dir = tempfile::tempdir().unwrap();
    let state = AppState::open_database(dir.path().join("agent.db")).await.unwrap();
    let neo = crate::neo::session(&state, None).await.unwrap();
    let here = dir.path().to_str().unwrap();
    let other = format!("{here}/orbit");
    let release = build(&state, here, 1).await;
    let docs = build(&state, here, 2).await;
    let twin = build(&state, &other, 3).await;
    let _ordinary = build(&state, here, 4).await;
    request(&state, json!({"enabled":true}), true).await;
    let mut first = assignment(&release);
    first["minister"]["responsibility"] = json!("Release packaging");
    let mut second = assignment(&docs);
    second["minister"]["name"] = json!("Writer");
    let third = assignment(&twin);
    for item in [&first, &second, &third] { request(&state, item.clone(), true).await; }
    let before = state.inner.store.list_sessions().await.unwrap();
    let mut input = json!({"action":"list","limit":1});
    let mut pages = Vec::new();
    for _ in 0..3 {
        let meta = execute(&state, neo.id.as_str(), &input, &grants()).await.unwrap().metadata.unwrap();
        pages.push(meta["cabinet"][0].clone());
        if meta["cabinet_next"].is_null() { break; }
        input["cabinet_after"] = meta["cabinet_next"].clone();
    }
    assert_eq!(json!(pages), by_id(vec![first.clone(), second.clone(), third.clone()]));
    let search = |query: &str| json!({"action":"list","cabinet_query":query});
    let mut job = search("prepare the RELEASE");
    job["limit"] = json!(1);
    let meta = execute(&state, neo.id.as_str(), &job, &grants()).await.unwrap().metadata.unwrap();
    assert_ne!(meta["chats"][0]["session_id"], json!(release.id));
    assert_eq!(meta["cabinet"], json!([first]));
    assert_eq!(discover(&state, &neo, search("Docs")).await, by_id(vec![first.clone(), third.clone()]));
    assert_eq!(discover(&state, &neo, search("orbit")).await, json!([third]));
    assert_eq!(discover(&state, &neo, search("gardening")).await, json!([]));
    let mut exact = search("Docs");
    exact["directory"] = json!(here);
    assert_eq!(discover(&state, &neo, exact).await, json!([first]));
    assert_eq!(json!(state.inner.store.list_sessions().await.unwrap()), json!(before));
    for chat in [&release, &docs, &twin, &_ordinary] {
        assert_eq!(state.inner.store.queued_prompt_count(chat.id.as_str()).await.unwrap(), 0);
    }
    assert!(cabinet_index::check_assignment(&state, &neo, &release, Some(&json!(other))).await.is_err());
    assert!(cabinet_index::check_assignment(&state, &neo, &release, Some(&json!(here))).await.is_ok());
    first["minister"]["responsibility"] = json!("Quality assurance");
    request(&state, first.clone(), true).await;
    assert_eq!(discover(&state, &neo, job).await, json!([]));
    first["minister"] = Value::Null;
    request(&state, first, true).await;
    assert!(cabinet_index::check_assignment(&state, &neo, &release, Some(&json!(here))).await.is_err());
    assert_eq!(discover(&state, &neo, search("quality")).await, json!([]));
    state.shutdown().await.unwrap();
}

#[tokio::test]
async fn persistent_opt_in_exact_routing_and_order() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("agent.db");
    let state = AppState::open_database(path.clone()).await.unwrap();
    let neo = crate::neo::session(&state, None).await.unwrap();
    let here = dir.path().to_str().unwrap();
    let other = format!("{here}/nested");
    let a = build(&state, here, 10).await;
    let b = build(&state, here, 20).await;
    let c = build(&state, &other, 30).await;
    let before = state.inner.store.list_sessions().await.unwrap();
    let list = json!({"action":"list"});
    assert_eq!(
        request(&state, Value::Null, true).await,
        json!({"enabled":false,"items":[]})
    );
    request(&state, assignment(&a), false).await;
    assert!(discover(&state, &neo, list.clone()).await.is_null());
    let mut events = crate::app(state.clone())
        .oneshot(
            Request::builder()
                .uri("/v2/session-catalog/events?scope=all")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap()
        .into_body()
        .into_data_stream();
    request(&state, json!({"enabled":true}), true).await;
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while let Some(chunk) = events.next().await {
            if String::from_utf8_lossy(&chunk.unwrap()).contains("cabinet.changed") {
                return;
            }
        }
        panic!("catalog closed before invalidation");
    })
    .await
    .unwrap();
    drop(events);
    for chat in [&c, &b, &a] {
        request(&state, assignment(chat), true).await;
    }
    let mut edited = assignment(&a);
    edited["minister"]["name"] = json!("Examples editor");
    edited["minister"]["responsibility"] = json!(" ");
    request(&state, edited.clone(), true).await;
    edited["minister"]["responsibility"] = json!(a.title);
    let snapshot = request(&state, Value::Null, true).await;
    assert_eq!(
        snapshot["items"],
        json!([assignment(&c), assignment(&b), edited])
    );
    assert_eq!(
        json!(state.inner.store.list_sessions().await.unwrap()),
        json!(before)
    );
    state.shutdown().await.unwrap();
    drop(state);
    let state = AppState::open_database(path.clone()).await.unwrap();
    assert_eq!(request(&state, Value::Null, true).await, snapshot);
    assert_eq!(
        discover(&state, &neo, list.clone()).await,
        by_id(snapshot["items"].as_array().unwrap().clone())
    );
    assert_eq!(
        discover(&state, &neo, json!({"action":"list","directory":here})).await,
        by_id(vec![assignment(&b), edited.clone()])
    );
    assert!(discover(&state, &a, list.clone()).await.is_null());
    state
        .inner
        .store
        .configure_session_messaging(b.id.as_str(), false)
        .await
        .unwrap();
    assert_eq!(
        discover(&state, &neo, list.clone()).await,
        by_id(vec![assignment(&c), edited.clone()])
    );
    request(&state, json!({"enabled":false}), true).await;
    state.shutdown().await.unwrap();
    drop(state);
    let state = AppState::open_database(path).await.unwrap();
    assert!(discover(&state, &neo, list).await.is_null());
    assert_eq!(
        request(&state, Value::Null, true).await,
        json!({"enabled":false,"items":[]})
    );
    assert_eq!(
        request(&state, json!({"enabled":true}), true).await,
        snapshot
    );
    state.shutdown().await.unwrap();
}

#[tokio::test]
async fn scoped_and_hosted_credentials_cannot_manage_or_subscribe() {
    use crate::state::cabinet::{can_receive_invalidation, get, post, Change};
    use axum::{extract::State, Extension, Json};
    let dir = tempfile::tempdir().unwrap();
    let state = AppState::open_database(dir.path().join("agent.db"))
        .await
        .unwrap();
    let mut claims = crate::caller::CallerClaims {
        subject: crate::neo::OWNER.into(),
        workspace_id: None,
        tenant_id: "local".into(),
        directory_prefixes: vec![],
        hosted: true,
        max_sessions: None,
        max_artifacts: None,
        max_artifact_bytes: None,
        artifact_retention_days: None,
        requests_per_minute: None,
        max_in_flight: None,
        resolved: None,
        worker: None,
    };
    for i in 0..3 {
        if i == 1 {
            claims.hosted = false;
            claims.workspace_id = Some("w".into());
        }
        if i == 2 {
            claims.workspace_id = None;
            claims.subject =
                neoism_agent_service_api::daemon_credential::SYSTEM_WORKFLOW_SUBJECT
                    .into();
        }
        assert_eq!(can_receive_invalidation(&state, Some(&claims)), i == 2);
        assert!(get(State(state.clone()), Some(Extension(claims.clone())))
            .await
            .is_err());
        assert!(post(
            State(state.clone()),
            Some(Extension(claims.clone())),
            Json(Change::Setting { enabled: true })
        )
        .await
        .is_err());
    }
    state.shutdown().await.unwrap();
}

#[tokio::test]
async fn reject_ineligible_stale_and_malformed_assignments() {
    let dir = tempfile::tempdir().unwrap();
    let state = AppState::open_database(dir.path().join("agent.db"))
        .await
        .unwrap();
    let here = dir.path().to_str().unwrap();
    let mut a = build(&state, here, 10).await;
    request(&state, json!({"enabled":true}), true).await;
    let mut child = session(&state, here, Some(&a)).await;
    child.agent = Some("build".into());
    state.inner.store.update_session(&child).await.unwrap();
    request(&state, assignment(&child), false).await;
    let mut external = build(&state, here, 20).await;
    external
        .extra
        .insert("externalAgent".into(), json!("other"));
    state.inner.store.update_session(&external).await.unwrap();
    request(&state, assignment(&external), false).await;
    request(
        &state,
        assignment(&crate::neo::session(&state, None).await.unwrap()),
        false,
    )
    .await;
    let mut invalid = assignment(&a);
    invalid["minister"]["avatar"] = json!(9999);
    request(&state, invalid, false).await;
    request(&state, assignment(&a), true).await;
    request(&state, json!({"directory":here,"session_id":a.id}), false).await;
    let clear = json!({"directory":here,"session_id":a.id,"minister":null});
    assert_eq!(
        request(&state, clear.clone(), true).await["items"],
        json!([])
    );
    request(&state, assignment(&a), true).await;
    a.directory = format!("{here}/moved");
    state.inner.store.update_session(&a).await.unwrap();
    request(&state, clear, false).await;
    a.directory = here.into();
    state.inner.store.update_session(&a).await.unwrap();
    assert_eq!(request(&state, Value::Null, true).await["items"], json!([]));
    state.shutdown().await.unwrap();
}
