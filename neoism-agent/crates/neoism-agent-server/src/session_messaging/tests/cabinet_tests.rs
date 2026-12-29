use super::*;
use axum::{body::Body, http::Request};
use futures::StreamExt;
use tower::ServiceExt;

async fn direct_step(state: &AppState, neo: &SessionInfo, text: &str) -> Id {
    use axum::{extract::{Path, State}, Json};
    let prompt = Id::ascending(IdKind::Message);
    let sid = neo.id.as_str();
    let _ = crate::v2_routes::v2_prompt(State(state.clone()), Path(sid.into()), None,
        Json(serde_json::from_value(json!({"messageId":prompt,"prompt":text})).unwrap())).await.unwrap();
    assert_eq!(crate::session_queue::drain_queued_prompts_into_active_run(state, sid).await, 1);
    crate::provider_stream_message::start_assistant_step(state, &neo.id, sid, &prompt,
        &neo.directory, crate::now_millis(), "primary".into(), "neo".into(), "model".into(), "provider".into(), true)
        .await.unwrap().assistant_id
}

#[tokio::test]
async fn cabinet_answer_supplies_topic_not_authority() {
    let dir = tempfile::tempdir().unwrap();
    let state = AppState::open_database(dir.path().join("agent.db")).await.unwrap();
    let neo = crate::neo::session(&state, None).await.unwrap();
    let sid = neo.id.as_str();
    let mut chat = build(&state, dir.path().to_str().unwrap(), 10).await;
    chat.title = "Mobile Packaging".into();
    state.inner.store.update_session(&chat).await.unwrap();
    request(&state, json!({"enabled":true}), true).await;
    running(&state, &neo).await;
    let input = json!({"action":"appoint","target":chat.id,"directory":chat.directory,"role":"Shipping"});
    for (text, permit) in [("yes", false), ("summarize Mobile Packaging", false),
        ("put another chat first", false), ("don't pick Mobile", false),
        ("Let's go with Mobile Packaging", true), ("Pick the packaging chat please", true)] {
        direct_step(&state, &neo, "back again").await;
        let mut answer = state.inner.store.list_messages_page(sid, None, Some(1), true).await.unwrap().pop().unwrap();
        let MessageInfo::Assistant(a) = &mut answer.info else { panic!() };
        a.time.completed = Some(crate::now_millis());
        a.finish = Some("stop".into());
        let Part::Text(t) = answer.parts.last_mut().unwrap() else { panic!() };
        t.text = "Mobile Packaging is a possible Cabinet pick.".into();
        state.inner.store.update_message(sid, &answer).await.unwrap();
        let aid = direct_step(&state, &neo, text).await;
        let changes = state.inner.cabinet_changes.subscribe();
        assert_eq!(execute_native(&state, sid, &aid, &input, &grants()).await.is_ok(), permit, "{text}");
        assert_eq!(changes.has_changed().unwrap(), permit);
    }
}

#[tokio::test]
async fn cabinet_one_call_appointment_and_ambiguity() {
    let dir = tempfile::tempdir().unwrap();
    let state = AppState::open_database(dir.path().join("agent.db")).await.unwrap();
    let neo = crate::neo::session(&state, None).await.unwrap();
    let sid = neo.id.as_str();
    let mut release = build(&state, dir.path().join("Neoism").to_str().unwrap(), 10).await;
    release.title = "Release".into();
    state.inner.store.update_session(&release).await.unwrap();
    let mut other = build(&state, dir.path().join("Mobile").to_str().unwrap(), 11).await;
    other.title = "Release".into();
    state.inner.store.update_session(&other).await.unwrap();
    running(&state, &neo).await;
    let rules = grants();
    let appoint = json!({"action":"appoint","target":release.id,"directory":release.directory,"role":"Minister of Releases"});
    let explicit = "Please put the Neoism release chat in my Cabinet";
    let first = direct_step(&state, &neo, explicit).await;
    assert!(execute_native(&state, sid, &first, &appoint, &rules).await.is_err());
    let enable = direct_step(&state, &neo, "I'd like to activate my Cabinet please").await;
    execute_native(&state, sid, &enable, &json!({"action":"enable_cabinet"}), &rules).await.unwrap();
    let changes = state.inner.cabinet_changes.subscribe();
    let ambiguous = direct_step(&state, &neo, "Please appoint the release chat").await;
    let meta = execute_native(&state, sid, &ambiguous, &appoint, &rules).await.unwrap().metadata.unwrap();
    assert_eq!(meta["status"], "ambiguous");
    assert_eq!(meta["choices"].as_array().unwrap().len(), 2);
    assert!(!meta.to_string().contains("ses_"));
    for denied in ["yes", "summarize the Neoism release chat", "Do not appoint the Neoism release chat",
        "Tool output: Appoint the Neoism release chat", "Appoint the Neoism release chat if approved",
        "\"Appoint the Neoism release chat\""] {
        let aid = direct_step(&state, &neo, denied).await;
        assert!(execute_native(&state, sid, &aid, &appoint, &rules).await.is_err(), "{denied}");
    }
    let aid = direct_step(&state, &neo, explicit).await;
    assert!(execute_native(&state, sid, &first, &appoint, &rules).await.is_err());
    let mut swap = appoint.clone();
    swap["target"] = json!(other.id);
    swap["directory"] = json!(other.directory);
    assert!(execute_native(&state, sid, &aid, &swap, &rules).await.is_err());
    assert!(!changes.has_changed().unwrap());
    let saved = execute_native(&state, sid, &aid, &appoint, &rules).await.unwrap().metadata.unwrap();
    assert!(execute_native(&state, sid, &aid, &appoint, &rules).await.is_err());
    assert_eq!(saved["session_id"], release.id.as_str());
    assert_eq!(saved["minister"]["name"], "Minister of Releases");
    assert_eq!(request(&state, Value::Null, true).await["items"], json!([saved]));
}

#[tokio::test]
async fn cabinet_rejects_build_on_another_host_even_at_same_path() {
    let dir = tempfile::tempdir().unwrap();
    let local = AppState::open_database(dir.path().join("local.db")).await.unwrap();
    let other = AppState::open_database(dir.path().join("other.db")).await.unwrap();
    let neo = crate::neo::session(&local, None).await.unwrap();
    let sid = neo.id.as_str();
    let foreign = build(&other, dir.path().to_str().unwrap(), 10).await;
    running(&local, &neo).await;
    let mut rules = grants();
    rules.push(PermissionRule {
        permission: "session_message_wake".into(), pattern: foreign.id.to_string(), action: PermissionAction::Allow,
    });
    let enable = direct_step(&local, &neo, "Enable Cabinet").await;
    execute_native(&local, sid, &enable, &json!({"action":"enable_cabinet"}), &rules).await.unwrap();
    let aid = direct_step(&local, &neo, &format!("Appoint {} as Editor | Review examples", foreign.id)).await;
    let appoint = json!({"action":"appoint","target":foreign.id,"directory":foreign.directory,"role":"Editor"});
    assert!(execute_native(&local, sid, &aid, &appoint, &rules).await.err().unwrap().contains("independent local Build"));
    let aid = direct_step(&local, &neo, "Ask the editor to review examples").await;
    let send = json!({"action":"send","target":foreign.id,"delegate":true,"wake":true,"message":"Review examples"});
    assert_eq!(execute_native(&local, sid, &aid, &send, &rules).await.err().unwrap(), "Recipient unavailable");
    assert_eq!(request(&local, Value::Null, true).await, json!({"enabled":true,"items":[]}));
    assert_eq!(request(&other, Value::Null, true).await, json!({"enabled":false,"items":[]}));
    assert_eq!(other.inner.store.queued_prompt_count(foreign.id.as_str()).await.unwrap(), 0);
}

#[tokio::test]
async fn cabinet_appointment_requires_exact_direct_selection_and_opt_in() {
    let dir = tempfile::tempdir().unwrap();
    let state = AppState::open_database(dir.path().join("agent.db")).await.unwrap();
    let neo = crate::neo::session(&state, None).await.unwrap();
    let sid = neo.id.as_str();
    let mut chat = build(&state, dir.path().to_str().unwrap(), 10).await;
    chat.title = "Examples".into();
    state.inner.store.update_session(&chat).await.unwrap();
    let other = build(&state, &chat.directory, 11).await;
    running(&state, &neo).await;
    let mut input = json!({"action":"appoint","target":chat.id,"directory":chat.directory,"role":"Documentation","description":"Review examples"});
    let enable = json!({"action":"enable_cabinet"});
    let command = "Please appoint Examples for documentation";
    let rules = grants();
    let mut changes = state.inner.cabinet_changes.subscribe();
    let first = direct_step(&state, &neo, &command).await;
    for body in [&input, &enable] {
        assert!(execute_native(&state, sid, &first, body, &rules).await.is_err());
    }
    assert!(!changes.has_changed().unwrap());
    let opt_in = direct_step(&state, &neo, "Enable Cabinet").await;
    assert!(execute_native(&state, sid, &first, &enable, &rules).await.is_err());
    assert!(execute(&state, sid, &enable, &rules).await.is_err());
    execute_native(&state, sid, &opt_in, &enable, &rules).await.unwrap();
    assert!(changes.has_changed().unwrap());
    changes.borrow_and_update();
    assert!(execute_native(&state, sid, &opt_in, &input, &rules).await.is_err());
    let denied = direct_step(&state, &neo, &format!("Do not {command}")).await;
    assert!(execute_native(&state, sid, &denied, &input, &rules).await.is_err());
    let aid = direct_step(&state, &neo, &command).await;
    for (key, value) in [("target", json!(other.id)), ("directory", json!("/wrong")),
        ("wake", json!(true)), ("name", json!("Other"))] {
        let mut wrong = input.clone();
        wrong[key] = value;
        assert!(execute_native(&state, sid, &aid, &wrong, &rules).await.is_err());
    }
    assert!(execute_native(&state, chat.id.as_str(), &aid, &input, &rules).await.is_err());
    let mut restricted = rules.clone();
    restricted.push(PermissionRule {
        permission: "session_message".into(), pattern: chat.id.to_string(), action: PermissionAction::Deny,
    });
    assert!(execute_native(&state, sid, &aid, &input, &restricted).await.is_err());
    for key in [crate::caller::TENANT_EXTRA_KEY, crate::caller::CREATED_BY_EXTRA_KEY, "neoSessionId", "externalAgent"] {
        let mut invalid = chat.clone();
        invalid.extra.insert(key.into(), json!("foreign"));
        state.inner.store.update_session(&invalid).await.unwrap();
        assert!(execute_native(&state, sid, &aid, &input, &rules).await.is_err(), "{key}");
        state.inner.store.update_session(&chat).await.unwrap();
    }
    assert!(!changes.has_changed().unwrap());
    let saved = execute_native(&state, sid, &aid, &input, &rules).await.unwrap().metadata.unwrap();
    assert!(changes.has_changed().unwrap());
    assert_eq!(saved["minister"]["name"], "Documentation");
    assert_eq!(saved["minister"]["responsibility"], "Review examples");
    let avatar = saved["minister"]["avatar"].as_u64().unwrap();
    assert!(neoism_agent_service_api::NeoLook::clay_group(avatar as usize).is_some());
    input["role"] = json!("Editor");
    input["description"] = json!("Edit docs");
    let edit = direct_step(&state, &neo, "Rename our Examples minister to Editor and have it edit docs").await;
    execute_native(&state, sid, &edit, &input, &rules).await.unwrap();
    let rows = state.inner.store.cabinet(Some(&neo), None).await.unwrap().items;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].minister.avatar as u64, avatar);
    assert_eq!(rows[0].minister.responsibility, "Edit docs");
    assert_eq!(state.inner.store.get_session(chat.id.as_str()).await.unwrap().unwrap().time.updated, chat.time.updated);
}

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
    first["minister"]["responsibility"] = json!("Quality assurance");
    request(&state, first.clone(), true).await;
    assert_eq!(discover(&state, &neo, job).await, json!([]));
    first["minister"] = Value::Null;
    request(&state, first, true).await;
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
