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
    prompt_step(state,neo,token,"Appoint the release chat as Minister of Releases").await
}

async fn prompt_step(state: &AppState, neo: &SessionInfo, token: &str, text: &str) -> Id {
    let sid = neo.id.as_str();
    let id = Id::ascending(IdKind::Message);
    let mut req = request(Method::POST, &format!("/v2/sessions/{sid}/prompt"), Some(json!({
        "messageId":id, "agent":neo.agent, "delivery":"steer", "parts":[{"type":"text","text":text}]
    })));
    req.headers_mut().insert("authorization", format!("Bearer {token}").parse().unwrap());
    assert!(app(state.clone()).oneshot(req).await.unwrap().status().is_success());
    assert_eq!(crate::session_queue::drain_with_last_prompt(state, sid).await, (1, Some(id.clone())));
    let step = crate::provider_stream_message::start_assistant_step(state, &neo.id, sid, &id,
        &neo.directory, now_millis(), "primary".into(), neo.agent.clone().unwrap(), "stub".into(), "neoism".into(), true)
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
    let task = crate::neo::delegate(&state, &neo, &json!({
        "directory":dir.path(), "description":"Build hillside gnome homes"
    })).await.unwrap();
    assert_eq!(task.extra["neoSessionId"], json!(neo.id));
    assert_eq!(task.extra[crate::caller::DIRECTORY_PREFIXES_EXTRA_KEY], json!([task.directory]));
    let original_access = crate::session_messaging::independent_recipient(&neo, &task);
    let sid = neo.id.as_str();
    let mut selected = store_test_session(&neoism_agent_core::new_session_id(), now_millis());
    selected.directory = dir.path().join("Neoism").to_string_lossy().into_owned();
    selected.title = "Release".into();
    selected.agent = Some("build".into());
    selected.model = model_ref_from_config("neoism/stub");
    state.inner.store.insert_session(&selected).await.unwrap();
    let mut other = selected.clone();
    other.id = neoism_agent_core::new_session_id();
    state.inner.store.insert_session(&other).await.unwrap();
    let rules = ["appoint", selected.id.as_str(), "list"].map(|pattern| PermissionRule {
        permission: "session_message".into(), pattern: pattern.into(), action: PermissionAction::Allow,
    });
    let input = json!({"action":"appoint", "target":selected.id, "directory":selected.directory,
        "role":"Minister of Releases", "description":"Verify releases"});
    run(&state, sid, "first").await;
    let failed = turn(&state, &neo, &token).await;
    let mut denied = rules.clone();
    denied[1].action = PermissionAction::Deny;
    assert!(dispatch(&state, &neo, &failed, &input, &denied).await.is_err());
    drop(state);

    let state = AppState::open_database_with_services(&db, services.clone()).await.unwrap();
    run(&state, sid, "second").await;
    assert!(dispatch(&state, &neo, &failed, &input, &rules).await.is_err());
    let idle = turn(&state, &neo, &token).await;
    let fresh = turn(&state, &neo, &token).await;
    assert!(dispatch(&state, &neo, &idle, &input, &rules).await.is_err());
    let catalog = state.cabinet(None, None).await.unwrap();
    assert!(catalog.enabled && catalog.items.is_empty());
    dispatch(&state, &neo, &fresh, &input, &rules).await.unwrap();
    assert!(dispatch(&state, &neo, &fresh, &input, &rules).await.is_err());
    drop(state);

    let state = AppState::open_database_with_services(&db, services.clone()).await.unwrap();
    let catalog = state.cabinet(None, None).await.unwrap();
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

    let state = AppState::open_database_with_services(&db, services.clone()).await.unwrap();
    let mut expected = saved.clone();
    expected.minister.name = "Publisher".into();
    assert_eq!(state.cabinet(None, None).await.unwrap().items, vec![expected]);
    drop(state);
    for office in ["minister", "governor"] {
    let state = AppState::open_database_with_services(&db, services.clone()).await.unwrap();
    let before = state.inner.store.get_session(task.id.as_str()).await.unwrap().unwrap();
    run(&state, sid, "title").await;
    let step = prompt_step(&state, &neo, &token, &format!("Appoint Build hillside gnome homes as {office} of Housing")).await;
    let mut allowed = rules.clone();
    allowed[1].pattern = task.id.to_string();
    let mut appoint = json!({"action":"appoint","office":office,"directory":task.directory,"role":"Housing"});
    if office == "minister" { appoint["target"] = json!(task.id); }
    else { appoint["target_title"] = json!(task.title); }
    dispatch(&state, &neo, &step, &appoint, &allowed).await.unwrap();
    drop(state);
    let state = AppState::open_database_with_services(&db, services.clone()).await.unwrap();
    let titles = state.cabinet(Some(&neo), None).await.unwrap();
    let entries = if office == "minister" { titles.items } else { titles.governors };
    let entry = entries.iter().find(|e| e.session_id == task.id.as_str()).unwrap();
    assert_eq!(entry.minister.name, "Housing");
    let mut edit = json!({"directory":task.directory,"session_id":task.id});
    edit[office] = json!(entry.minister);
    edit[office]["name"] = json!("Homes");
    let auth = issue(&DaemonCredentialClaims::cabinet((now_millis()/1000) as i64, 60).unwrap(), key.as_bytes()).unwrap();
    let post = async |state: &AppState, body: Value| {
        let mut req = request(Method::POST, "/cabinet", Some(body));
        req.headers_mut().insert("authorization", format!("Bearer {auth}").parse().unwrap());
        app(state.clone()).oneshot(req).await.unwrap().status()
    };
    let mut clear = edit.clone();
    clear[office] = Value::Null;
    assert!(post(&state, clear.clone()).await.is_success());
    assert!(post(&state, edit.clone()).await.is_success());
    edit[office]["name"] = json!("Gnome Homes");
    assert!(post(&state, edit.clone()).await.is_success());
    let mut updated = state.inner.store.get_session(task.id.as_str()).await.unwrap().unwrap();
    assert_eq!(json!(updated), json!(before));
    updated.time.updated += 1;
    state.inner.store.update_session(&updated).await.unwrap();
    drop(state);
    let state = AppState::open_database_with_services(&db, services.clone()).await.unwrap();
    let titles = state.cabinet(None, None).await.unwrap();
    let entries = if office == "minister" { titles.items } else { titles.governors };
    assert!(entries.iter().any(|e| e.session_id == task.id.as_str() && json!(e.minister) == edit[office]));
    let stored = state.inner.store.get_session(task.id.as_str()).await.unwrap().unwrap();
    assert_eq!(json!(stored), json!(updated));
    assert!(crate::state::cabinet::governor(&state, &stored).await.unwrap().is_none());
    assert_eq!(crate::session_messaging::independent_recipient(&neo, &stored), original_access);
    assert!(!crate::session_messaging::independent_recipient(&other, &stored));
    assert!(crate::state::cabinet::profile_context(&state, &stored).await.is_none());
    run(&state, sid, "remove-title").await;
    let remove = prompt_step(&state, &neo, &token, &format!("Remove the {office} title from Build hillside gnome homes")).await;
    dispatch(&state, &neo, &remove, &json!({"action":"appoint","office":office,"target":task.id,
        "directory":task.directory,"remove":true}), &allowed).await.unwrap();
    assert_eq!(state.cabinet(None,None).await.unwrap().items.len(), 1);
    }
    let state = AppState::open_database_with_services(&db, services).await.unwrap();
    governor_conversation(&state, &neo, &other, &selected, &token).await;
}

async fn governor_conversation(state: &AppState, neo: &SessionInfo, gov: &SessionInfo, local: &SessionInfo, token: &str) {
    use crate::state::cabinet::Change;
    let store = &state.inner.store;
    let assignment = |profile| Change::Governor { session_id:gov.id.to_string(), directory:gov.directory.clone(), governor:profile };
    let profile = state.cabinet(None,None).await.unwrap().items.remove(0).minister;
    let rules = ["session_message", "session_message_wake"].map(|permission| PermissionRule { permission:permission.into(),pattern:"*".into(),action:PermissionAction::Allow });
    run(state,neo.id.as_str(),"personal").await;
    let mut another = gov.clone();
    another.id = neoism_agent_core::new_session_id();
    another.title = "Second".into();
    store.insert_session(&another).await.unwrap();
    for (chat, text) in [(gov,"Make Release the Governor"),(&another,"Add Second as another Governor here")] {
        let step = prompt_step(state,neo,token,text).await;
        let mut input = json!({"action":"appoint","office":"governor","target":chat.id,"directory":chat.directory});
        if chat.id == another.id { input["role"] = json!("Governor of Second"); }
        dispatch(state,neo,&step,&input,&rules).await.unwrap();
    }
    let roster = state.cabinet(Some(neo),None).await.unwrap().governors;
    assert_eq!(roster.len(),2);
    assert!(roster.iter().any(|g| g.session_id == gov.id.as_str() && g.minister.name == "Governor of Neoism"));
    assert!(roster.iter().any(|g| g.session_id == another.id.as_str() && g.minister.name == "Governor of Second"));
    let mut candidate = local.clone();
    candidate.id = neoism_agent_core::new_session_id();
    candidate.title = "Release candidate".into();
    store.insert_session(&candidate).await.unwrap();
    let mut foreign = candidate.clone();
    foreign.id = neoism_agent_core::new_session_id();
    foreign.directory.push_str("/sub");
    foreign.title = "DO NOT EXPOSE".into();
    store.insert_session(&foreign).await.unwrap();
    state.change_cabinet(Change::Assignment { session_id:foreign.id.to_string(), directory:foreign.directory.clone(), minister:Some(profile.clone()) }).await.unwrap();
    run(state, gov.id.as_str(), "governor").await;
    let aid = turn(state, gov, token).await;
    let call = async |input: Value| crate::tool_runtime::execute_tool_call_with_permission_wait(state, &gov.id, &aid, &gov.directory, rules.to_vec(), "governor", "session_message", input).await;
    let appoint = |chat:&SessionInfo| json!({"action":"appoint","target":chat.id,"directory":chat.directory,"role":"Publisher"});
    assert!(call(appoint(&foreign)).await.is_err());
    assert!(call(appoint(gov)).await.is_err());
    let mut escalated = appoint(&candidate);
    escalated["office"] = json!("governor");
    assert!(call(escalated).await.is_err());
    call(json!({"action":"appoint","target_title":candidate.title,"directory":gov.directory,"role":"Publisher"})).await.unwrap();
    let list = json!({"action":"list","cabinet_query":"Publisher","limit":1});
    let first = call(list.clone()).await.unwrap();
    assert!(!first.output.contains(foreign.id.as_str()) && !first.output.contains(&foreign.title));
    let first = first.metadata.unwrap();
    assert!(first["cabinet_next"].is_string());
    let mut next = list.clone();
    next["cabinet_after"] = first["cabinet_next"].clone();
    let second = call(next.clone()).await.unwrap().metadata.unwrap();
    assert_ne!(second["cabinet"],first["cabinet"]);
    assert_eq!(second["cabinet"][0]["directory"],gov.directory);
    assert!(second["cabinet_next"].is_null());
    assert!(call(json!({"action":"list","directory":foreign.directory})).await.is_err());
    let send = |chat:&SessionInfo| json!({"action":"send","target":chat.id,"message":"Review the release","delegate":true,"wake":true});
    assert!(call(send(&foreign)).await.is_err());
    assert!(call(send(neo)).await.is_err());
    run(state, local.id.as_str(), "minister").await;
    call(send(local)).await.unwrap();
    state.change_cabinet(assignment(None)).await.unwrap();
    assert!(call(send(&candidate)).await.is_err());
    assert!(call(next.clone()).await.is_err());
    state.change_cabinet(assignment(Some(profile))).await.unwrap();
    assert!(call(next).await.is_err());
    assert!(call(send(&candidate)).await.is_err());
    let step = prompt_step(state,neo,token,"Have the release Governor coordinate the checklist").await;
    dispatch(state,neo,&step,&send(gov),&rules).await.unwrap();
    let consume = async |chat:&SessionInfo| {
        let sid = chat.id.as_str();
        let (count, prompt) = crate::session_queue::drain_with_last_prompt(state,sid).await;
        assert_eq!(count,1);
        let prompt = prompt.unwrap();
        let step = crate::provider_stream_message::start_assistant_step(state,&chat.id,sid,&prompt,&chat.directory,
            now_millis(),"primary".into(),"build".into(),"stub".into(),"neoism".into(),true).await.unwrap();
        let answer = step.live_message.lock().await.clone();
        (step.assistant_id,prompt,answer)
    };
    let (job,_,_) = consume(gov).await;
    assert!(dispatch(state,gov,&job,&appoint(&candidate),&rules).await.is_err());
    assert!(dispatch(state,gov,&job,&send(&another),&rules).await.is_err());
    assert!(dispatch(state,gov,&job,&send(&foreign),&rules).await.is_err());
    run(state,candidate.id.as_str(),"leaf").await;
    let cancel = state.inner.session_coordinator.active_run(neo.id.as_str()).await.unwrap().cancel;
    cancel.store(true,std::sync::atomic::Ordering::SeqCst);
    assert!(dispatch(state,gov,&job,&send(&candidate),&rules).await.is_err());
    cancel.store(false,std::sync::atomic::Ordering::SeqCst);
    dispatch(state,gov,&job,&send(&candidate),&rules).await.unwrap();
    let finish = async |chat:&SessionInfo, request:Id, mut answer:neoism_agent_core::MessageWithParts| {
        let sid = chat.id.as_str();
        let MessageInfo::Assistant(a) = &mut answer.info else { panic!() };
        a.finish = Some("stop".into());
        a.time.completed = Some(now_millis());
        answer.parts = store.latest_user_message(sid).await.unwrap().unwrap().parts;
        let Part::Text(t) = &mut answer.parts[0] else { panic!() };
        t.text = "Checklist verified".into();
        let run = state.inner.session_coordinator.active_run(sid).await.unwrap();
        crate::session_messaging::reply_to_delegation(state,sid,&run.id,&request,&answer,&rules).await.unwrap();
    };
    let (worker,prompt,answer) = consume(&candidate).await;
    assert!(dispatch(state,&candidate,&worker,&send(gov),&rules).await.is_err());
    finish(&candidate,prompt,answer).await;
    let (result,prompt,answer) = consume(gov).await;
    assert!(dispatch(state,gov,&result,&send(&candidate),&rules).await.is_err());
    finish(gov,prompt,answer).await;
    assert_eq!(store.queued_prompt_count(neo.id.as_str()).await.unwrap(),1);
    let aid = prompt_step(state,gov,token,"Start a Build worker for the checklist").await;
    let task = async |args:Value| crate::tool_runtime::execute_tool_call_with_permission_wait(state,&gov.id,&aid,&gov.directory,
        vec![PermissionRule { permission:"task".into(),pattern:"build".into(),action:PermissionAction::Allow }],"worker","task",args).await;
    assert!(task(json!({"directory":foreign.directory,"prompt":"Check"})).await.is_err());
    let worker = task(json!({"prompt":"Check the checklist","description":"Review release"})).await.unwrap().metadata.unwrap();
    let child = store.get_session(worker["sessionId"].as_str().unwrap()).await.unwrap().unwrap();
    assert_eq!(child.directory,gov.directory);
    assert_eq!(child.parent_id.as_ref(),Some(&gov.id));
    assert_eq!(child.agent.as_deref(),Some("build"));
}