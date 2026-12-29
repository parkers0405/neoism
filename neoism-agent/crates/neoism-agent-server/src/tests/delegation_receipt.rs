use super::*;
use crate::session_messaging::{execute_native, DELEGATED};
use neoism_agent_core::{PermissionAction, PermissionRule};
use neoism_agent_service_api::daemon_credential::{issue, DaemonCredentialClaims};

#[tokio::test]
async fn idle_build_receipt() {
    let dir = tempfile::tempdir().unwrap();
    let key = "isolated-receipt-key";
    if std::env::var_os("NEOISM_RECEIPT_CHILD").is_none() {
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "tests::delegation_receipt::idle_build_receipt", "--nocapture"])
            .env_clear().env("HOME", dir.path()).env("XDG_RUNTIME_DIR", dir.path())
            .env("TMP", dir.path()).env("TEMP", dir.path())
            .env("NEOISM_AGENT_STATE_DIR", dir.path()).env("NEOISM_DAEMON_TOKEN", key)
            .env("NEOISM_RECEIPT_CHILD", "1").status().unwrap();
        assert!(status.success());
        return;
    }
    std::fs::write(dir.path().join("agent.json"), r#"{"model":"neoism/stub"}"#).unwrap();
    let services = crate::standard_services().with_config(std::sync::Arc::new(
        neoism_agent_service_api::StandardConfigSourceService::new(dir.path()),
    ));
    let state = AppState::open_database_with_services(dir.path().join("agent.db"), services.clone()).await.unwrap();
    let neo = crate::neo::session(&state, None).await.unwrap();
    let sid = neo.id.as_str();
    // Model a desktop bootstrap repair after the server captured its inherited key.
    use neoism_agent_service_api::daemon_credential::{canonical_daemon_token_path, agent_signing_key};
    let path = canonical_daemon_token_path();
    assert!(path.starts_with(std::env::var_os("XDG_RUNTIME_DIR").unwrap()));
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, "recovered-fixture").unwrap();
    let signing = agent_signing_key().unwrap();
    assert_ne!(signing, key);
    let token = issue(&DaemonCredentialClaims::system_workflow((now_millis()/1000) as i64, 60).unwrap(), signing.as_bytes()).unwrap();
    // Own the worker so the second prompt is deterministically consumed as a steer.
    assert!(state.inner.session_coordinator.wake(sid).await);
    for id in ["msg_rune_100", "msg_rune_101"] {
        let mut req = request(Method::POST, &format!("/v2/sessions/{sid}/prompt"), Some(json!({
            "messageId":id,"agent":"neo","delivery":"steer","parts":[{"type":"text","text":"Update examples"}]
        })));
        req.headers_mut().insert("authorization", format!("Bearer {token}").parse().unwrap());
        assert!(app(state.clone()).oneshot(req).await.unwrap().status().is_success());
    }
    let (row, prompt, delivery, saved) = state.inner.store.peek_prompt_admission(sid, false).await.unwrap().unwrap();
    let last = crate::session_prompt::append_prompt_admission(&state, sid, prompt, true, Some((&row, saved, &delivery))).await.unwrap();
    let MessageInfo::Assistant(step) = last.info else { panic!() };
    assert_eq!(step.parent_id.as_str(), "msg_rune_101");
    drop(state);
    let state = AppState::open_database_with_services(dir.path().join("agent.db"), services.clone()).await.unwrap();
    assert_eq!(crate::neo::session(&state, None).await.unwrap().id, neo.id);
    assert!(state.inner.direct_prompt.lock().await.is_none());
    state.inner.session_coordinator.install_run(sid, crate::state::SessionRun {
        id: "isolated".into(), started_at: 0, cancel: Default::default(),
    }).await;
    tokio::time::timeout(Duration::from_secs(15), release_chat_routing(&state, &neo, &token, dir.path())).await.unwrap();
    let mut selected = store_test_session(&neoism_agent_core::new_session_id(), now_millis());
    selected.directory = dir.path().join("Neoism").to_string_lossy().into_owned();
    selected.title = "Launch the iOS-Optimized Neoism Desktop App".into();
    selected.agent = Some("build".into());
    selected.model = model_ref_from_config("neoism/stub");
    state.inner.store.insert_session(&selected).await.unwrap();
    let rules = ["appoint", selected.id.as_str(), "list"].map(|pattern| PermissionRule {
        permission: "session_message".into(), pattern: pattern.into(), action: PermissionAction::Allow,
    });
    let setup = app(state.clone()).oneshot(request(Method::POST, "/cabinet", Some(json!({"enabled":true})))).await.unwrap();
    assert!(setup.status().is_success());
    assert!(state.inner.store.cabinet(None, None).await.unwrap().items.is_empty());
    let mut saved = Value::Null;
    for (n, text) in ["whats up we are back and updated", "make the IOS optimized chat our first thing"].into_iter().enumerate() {
        let id = Id::ascending(IdKind::Message);
        let mut req = request(Method::POST, &format!("/v2/sessions/{sid}/prompt"), Some(json!({
            "messageId":id,"agent":"neo","delivery":"steer","parts":[{"type":"text","text":text}]
        })));
        req.headers_mut().insert("authorization", format!("Bearer {token}").parse().unwrap());
        assert!(app(state.clone()).oneshot(req).await.unwrap().status().is_success());
        assert_eq!(crate::session_queue::drain_queued_prompts_into_active_run(&state, sid).await, 1);
        let step = crate::provider_stream_message::start_assistant_step(&state, &neo.id, sid, &id,
            &neo.directory, now_millis(), "primary".into(), "neo".into(), "model".into(), "provider".into(), true).await.unwrap();
        if n == 0 {
            let mut answer = step.live_message.lock().await.clone();
            let MessageInfo::Assistant(a) = &mut answer.info else { panic!() };
            a.time.completed = Some(now_millis());
            a.finish = Some("stop".into());
            let Part::Text(t) = answer.parts.last_mut().unwrap() else { panic!() };
            t.text = format!("Cabinet is enabled. The release chat is {} in Neoism.", selected.title);
            assert!(state.inner.store.update_message(sid, &answer).await.unwrap());
            continue;
        }
        let input = json!({"action":"appoint","target":selected.id,"directory":selected.directory,"role":"Minister of Releases"});
        let result = crate::tool_runtime::execute_tool_call_with_permission_wait(&state, &neo.id, &step.assistant_id,
            &neo.directory, rules.to_vec(), "cabinet", "session_message", input).await.unwrap();
        saved = serde_json::from_str(&result.output).unwrap();
    }
    assert_eq!(saved["session_id"], selected.id.as_str());
    assert_eq!(saved["minister"]["name"], "Minister of Releases");
    assert_eq!(saved["minister"]["responsibility"], selected.title);
    drop(state);
    let state = AppState::open_database_with_services(dir.path().join("agent.db"), services).await.unwrap();
    assert!(state.inner.direct_prompt.lock().await.is_none());
    let roster = crate::session_messaging::execute(&state, sid, &json!({"action":"list"}), &rules)
        .await.unwrap().metadata.unwrap();
    assert_eq!(roster["cabinet"], json!([saved]));
    state.inner.session_coordinator.install_run(sid, crate::state::SessionRun {
        id: "after-appointment".into(), started_at: 0, cancel: Default::default(),
    }).await;
    let text = "Ask Build to update examples.\nOnly after the patch lands.";
    use base64::{engine::general_purpose::STANDARD, Engine};
    let mut png = std::io::Cursor::new(Vec::new());
    image_rs::RgbImage::new(3, 4).write_to(&mut png, image_rs::ImageFormat::Png).unwrap();
    let url = format!("data:image/png;base64,{}", STANDARD.encode(png.get_ref()));
    for (route, signed) in [("mobile-prompt", true), ("prompt", true), ("mobile-prompt", false), ("prompt", false)] {
        let build = if signed && route == "prompt" {
            state.inner.store.get_session(roster["cabinet"][0]["session_id"].as_str().unwrap()).await.unwrap().unwrap()
        } else {
            let mut build = store_test_session(&neoism_agent_core::new_session_id(), now_millis());
            build.directory = dir.path().to_string_lossy().into_owned();
            build.agent = Some("build".into());
            build.model = model_ref_from_config("neoism/stub");
            state.inner.store.insert_session(&build).await.unwrap();
            build
        };
        let tid = build.id.as_str();
        let rules = ["session_message", "session_message_wake"].map(|permission| PermissionRule {
            permission: permission.into(), pattern: tid.into(), action: PermissionAction::Allow,
        });
        let id = Id::ascending(IdKind::Message);
        let mut body = json!({"messageId":id,"author":"Phone","parts":[{"type":"text","text":text}],"delivery":"steer"});
        if route == "mobile-prompt" {
            body["parts"].as_array_mut().unwrap().push(json!({"type":"file","filename":"shot.png","mime":"image/png","url":url}));
        }
        if signed {
            let mut req = request(Method::POST, &format!("/v2/sessions/{sid}/{route}"), Some(body));
            req.headers_mut().insert("authorization", format!("Bearer {token}").parse().unwrap());
            let response = app(state.clone()).oneshot(req).await.unwrap();
            assert!(response.status().is_success(), "{}", response.status());
        } else {
            use axum::{extract::{Path, State}, Json};
            let payload = Json(serde_json::from_value(body).unwrap());
            let _ = if route == "prompt" {
                crate::v2_routes::v2_prompt(State(state.clone()), Path(sid.into()), None, payload).await
            } else {
                crate::v2_routes::v2_mobile_prompt(State(state.clone()), Path(sid.into()), None, payload).await
            }.unwrap();
        }
        assert_eq!(crate::session_queue::drain_queued_prompts_into_active_run(&state, sid).await, 1);
        let aid = crate::provider_stream_message::start_assistant_step(&state, &neo.id, sid, &id,
            &neo.directory, now_millis(), "primary".into(), "neo".into(), "model".into(), "provider".into(), true).await.unwrap().assistant_id;
        let mut input = json!({"action":"send","target":tid,"message":"Update examples only after the patch lands","delegate":true,"wake":true});
        let source = crate::attachments::list(&state, sid, 0).await.unwrap()["images"][0]["reference"].clone();
        if route == "mobile-prompt" {
            input["image_indices"] = json!([1]);
            let mut denied = input.clone();
            denied["delegate"] = json!(false);
            assert!(execute_native(&state, sid, &aid, &denied, &rules).await.is_err());
        } else if signed {
            input["image_references"] = json!([source]);
        }
        let send = || execute_native(&state, sid, &aid, &input, &rules);
        let result = send().await;
        eprintln!("{route} signed={signed}: {:?}", result.as_ref().err());
        if !signed && route == "mobile-prompt" {
            assert_eq!(result.err().unwrap(), "Requires the current direct personal Neo turn");
            assert!(state.inner.store.list_queued_prompt_entries(tid).await.unwrap().is_empty());
            continue;
        }
        result.unwrap();
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let messages = state.inner.store.list_messages(tid).await.unwrap();
                if messages.iter().any(|m| matches!(&m.info, MessageInfo::Assistant(a) if a.time.completed.is_some() && a.error.is_none())) { break; }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }).await.unwrap();
        let messages = state.inner.store.list_messages(tid).await.unwrap();
        let rendered = crate::message_model::provider_messages(&messages);
        if signed {
            let images = crate::attachments::list(&state, tid, 0).await.unwrap();
            let key = images["images"][0]["reference"].as_str().unwrap();
            assert_eq!(images["images"][0]["source"], "peer");
            assert_eq!(&crate::attachments::resolve(&state, tid, key).await.unwrap().1, png.get_ref());
            assert!(crate::attachments::resolve(&state, tid, source.as_str().unwrap()).await.is_err());
            assert!(rendered.iter().any(|m| m.attachments.iter().any(|a| a.url == url)));
        }
        let receipts: Vec<_> = rendered.iter().filter_map(|m| m.content.strip_prefix(DELEGATED)).collect();
        assert_eq!(receipts.len(), 1);
        let envelope: Value = serde_json::from_str(receipts[0]).unwrap();
        assert_eq!(envelope["recipient_session_id"], tid);
        assert_eq!(envelope["sender_session_id"], sid);
        assert_eq!(envelope["message"], input["message"]);
        assert!(envelope.get("user_authorization").is_none());
        assert!(!receipts[0].contains("Ask Build"));
        assert!(state.inner.store.list_queued_prompt_entries(tid).await.unwrap().is_empty());
        let catalog = || async {
            let row = state.inner.store.catalog_session(tid).await.unwrap().unwrap();
            crate::catalog_activity::project_one(&state, row).await.unwrap().neo_completed
        };
        tokio::time::timeout(Duration::from_secs(5), async {
            while !catalog().await { tokio::time::sleep(Duration::from_millis(20)).await; }
        }).await.expect("idle Neo wake in an existing chat should auto-read");
        let replies = state.inner.store.list_queued_prompt_entries(sid).await.unwrap();
        assert_eq!(replies.len(), 1);
        let reply = &replies[0].0;
        assert!(!reply.no_reply && reply.author.is_none());
        assert_eq!(reply.system.as_deref(), Some(crate::session_messaging::SYSTEM));
        let neoism_agent_core::PromptPart::Text { text } = &reply.parts[0] else { panic!() };
        let result: Value = serde_json::from_str(text).unwrap();
        assert_eq!(result["sender_session_id"], tid);
        assert_eq!(result["recipient_session_id"], sid);
        assert_eq!(result["wake"], true);
        assert!(result.get("delegation").is_none() && result.get("request_reply").is_none());
        assert_eq!(crate::session_queue::drain_queued_prompts_into_active_run(&state, sid).await, 1);
        assert!(send().await.is_err(), "the result is not a new direct user turn");
        crate::session_prompt::append_prompt(&state, tid, serde_json::from_value(json!({
            "author":"Neo", "model":{"providerId":"neoism", "modelId":"stub"},
            "parts":[{"type":"text", "text":"Continue manually"}]
        })).unwrap(), true).await.unwrap();
        assert!(!catalog().await, "display name alone must not suppress a human turn");
        assert!(state.inner.store.list_queued_prompt_entries(sid).await.unwrap().is_empty());
    }
}

async fn release_chat_routing(state: &AppState, neo: &SessionInfo, token: &str, root: &std::path::Path) {
    use crate::tool_runtime::execute_tool_call_with_permission_wait as tool;
    let sid = neo.id.as_str();
    let mut chat = store_test_session(&neoism_agent_core::new_session_id(), now_millis());
    chat.directory = root.to_string_lossy().into_owned();
    chat.agent = Some("build".into());
    chat.title = "Pinned release chat".into();
    state.inner.store.insert_session(&chat).await.unwrap();
    let tid = chat.id.as_str();
    state.inner.session_coordinator.install_run(tid, crate::state::SessionRun {
        id: "fixture-recipient".into(), started_at: 0, cancel: Default::default(),
    }).await;
    let rules = [("session_message", "list"), ("session_message", tid), ("session_message_wake", tid)]
        .map(|(permission, pattern)| PermissionRule { permission: permission.into(), pattern: pattern.into(), action: PermissionAction::Allow });
    let change = |body| app(state.clone()).oneshot(request(Method::POST, "/cabinet", Some(body)));
    let appointment = json!({"session_id":tid,"directory":chat.directory,
        "minister":{"name":"Release","responsibility":"Packaging","avatar":40}});
    for (n, status) in ["disabled", "no_matches", "matches"].into_iter().enumerate() {
        if n == 1 { assert!(change(json!({"enabled":true})).await.unwrap().status().is_success()); }
        if n == 2 { assert!(change(appointment.clone()).await.unwrap().status().is_success()); }
        let id = Id::parse(IdKind::Message, format!("msg_rune_20{n}")).unwrap();
        let mut req = request(Method::POST, &format!("/v2/sessions/{sid}/prompt"), Some(json!({
            "messageId":id,"agent":"neo","delivery":"steer","parts":[{"type":"text","text":"Ask the release chat to review the checklist"}]
        })));
        req.headers_mut().insert("authorization", format!("Bearer {token}").parse().unwrap());
        assert!(app(state.clone()).oneshot(req).await.unwrap().status().is_success());
        assert_eq!(crate::session_queue::drain_queued_prompts_into_active_run(state, sid).await, 1);
        let step = || crate::provider_stream_message::start_assistant_step(state, &neo.id, sid, &id,
            &neo.directory, now_millis(), "primary".into(), "neo".into(), "model".into(), "provider".into(), true);
        let lookup = step().await.unwrap().assistant_id;
        let list = json!({"action":"list","cabinet_query":"release","directory":chat.directory});
        let result = tool(state, &neo.id, &lookup, &neo.directory, rules.to_vec(), "discover", "session_message", list).await.unwrap();
        let rows: Value = serde_json::from_str(&result.output).unwrap();
        assert_eq!(rows["cabinet_status"], status);
        let row = rows["chats"].as_array().unwrap().iter().find(|r| r["session_id"] == tid).unwrap();
        assert_eq!(row["delegation"], if n == 2 { "minister" } else { "ordinary" });
        if n == 2 {
            let filtered = execute_native(state, sid, &lookup, &json!({"action":"list","directory":"/other"}), &rules).await.unwrap().metadata.unwrap();
            assert_eq!(filtered["cabinet_status"], "no_matches");
            assert!(filtered["chats"].as_array().unwrap().iter().any(|r| r["session_id"] == tid && r["delegation"] == "minister"));
        }
        let aid = step().await.unwrap().assistant_id;
        let mut send = json!({"action":"send","delegate":true,"wake":true,"request_reply":true,
            "target":row["session_id"],"message":"Review the checklist"});
        let attempt = async |body: &Value| execute_native(state, sid, &aid, body, &rules).await;
        let mut mistaken = send.clone();
        mistaken["directory"] = json!("/wrong");
        assert!(attempt(&mistaken).await.err().unwrap().contains("does not match"));
        if n != 1 { send["directory"] = row["directory"].clone(); }
        assert_eq!(execute_native(state, sid, &lookup, &send, &rules).await.err().unwrap(), "Requires the current direct personal Neo turn");
        if n == 0 {
            let original = state.inner.store.latest_user_message(sid).await.unwrap().unwrap();
            let mut synthetic = original.clone();
            let Part::Text(part) = &mut synthetic.parts[0] else { panic!() };
            part.synthetic = Some(true);
            state.inner.store.update_message(sid, &synthetic).await.unwrap();
            assert_eq!(attempt(&send).await.err().unwrap(), "Requires the current direct personal Neo turn");
            state.inner.store.update_message(sid, &original).await.unwrap();
            let run = state.inner.session_coordinator.active_run(sid).await.unwrap();
            run.cancel.store(true, std::sync::atomic::Ordering::SeqCst);
            assert_eq!(attempt(&send).await.err().unwrap(), "Requires the current direct personal Neo turn");
            run.cancel.store(false, std::sync::atomic::Ordering::SeqCst);
        }
        assert_eq!(state.inner.store.queued_prompt_count(tid).await.unwrap(), 0);
        tool(state, &neo.id, &aid, &neo.directory, rules.to_vec(), "handoff", "session_message", send.clone()).await.unwrap();
        if n == 2 {
            assert!(change(json!({"session_id":tid,"directory":chat.directory,"minister":null})).await.unwrap().status().is_success());
            attempt(&send).await.unwrap();
        }
        assert_eq!(crate::session_queue::drain_queued_prompts_into_active_run(state, tid).await, 1);
        let task = state.inner.store.latest_user_message(tid).await.unwrap().unwrap();
        let Part::Text(text) = &task.parts[0] else { panic!() };
        let envelope: Value = serde_json::from_str(&text.text).unwrap();
        assert_eq!(envelope["request_reply"], true);
        assert_eq!(envelope["delegation"], true);
        assert!(envelope.get("user_authorization").is_none());
    }
    assert!(change(json!({"session_id":tid,"directory":chat.directory,"minister":null})).await.unwrap().status().is_success());
    assert!(change(json!({"enabled":false})).await.unwrap().status().is_success());
}