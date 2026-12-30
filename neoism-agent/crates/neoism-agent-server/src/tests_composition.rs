use super::*;
use axum::{
    extract::{Path, State},
    Json,
};

async fn setup() -> (
    AppState,
    SessionInfo,
    crate::workspace_runtime::PluginGenerationLease,
) {
    let root = std::env::temp_dir().join(format!(
        "neoism-composition-{}",
        Id::ascending(IdKind::Event)
    ));
    std::fs::create_dir_all(&root).unwrap();
    super::enable_permission_prompts(&root);
    std::fs::write(root.join("target.txt"), "before\n").unwrap();
    let state = AppState::open_database(root.join("agent.sqlite3"))
        .await
        .unwrap();
    let mut session: SessionInfo = response_json(
        app(state.clone())
            .oneshot(request(
                Method::POST,
                &format!("/v2/sessions?directory={}", root.display()),
                Some(json!({"model":{"providerID":"neoism","id":"stub"}})),
            ))
            .await
            .unwrap(),
    )
    .await;
    session.model = Some(neoism_agent_core::ModelRef {
        id: "stub".into(),
        provider_id: "neoism".into(),
        connection_id: None,
        variant: None,
    });
    state.inner.store.update_session(&session).await.unwrap();
    let snapshot = state
        .workspace_runtime(&session.directory)
        .await
        .unwrap()
        .snapshot();
    (state, session, snapshot)
}
fn allow() -> Vec<PermissionRule> {
    vec![PermissionRule {
        permission: "*".into(),
        pattern: "*".into(),
        action: PermissionAction::Allow,
    }]
}
async fn compose(
    state: &AppState,
    session: &SessionInfo,
    snapshot: crate::workspace_runtime::PluginGenerationLease,
    permissions: Vec<PermissionRule>,
    code: &str,
) -> crate::tool::ToolExecutionResult {
    crate::tool_runtime::execute_tool_call_in_generation(
        state,
        &session.id,
        &Id::ascending(IdKind::Message),
        &session.directory,
        permissions,
        "parent-compose",
        "compose",
        json!({"code":code}),
        snapshot,
    )
    .await
    .unwrap()
}

#[tokio::test]
async fn ordinary_compose_preserves_full_depth_in_result_and_metadata() {
    let (state, session, snapshot) = setup().await;
    let result = compose(&state, &session, snapshot, allow(),
        "let v=42; for(let i=0;i<256;i++) v=i%2?[v]:{c:v}; return JSON.parse(JSON.stringify(v));").await;
    assert!(!result.is_error(), "{}", result.output);
    let mut node = &result.metadata.as_ref().unwrap()["composition"]["value"];
    for _ in 0..128 { node = &node[0]["c"]; }
    assert_eq!(node, 42);
    assert!(result.output.contains(&format!("{}42{}", "[{\"c\":".repeat(128), "}]".repeat(128))));
}

#[tokio::test]
async fn durable_composition_reopens_database_and_never_replays_an_edit() {
    let (state, session, snapshot) = setup().await;
    let root = std::path::Path::new(&session.directory);
    let result = crate::tool_runtime::execute_tool_call_in_generation(
        &state,
        &session.id,
        &Id::ascending(IdKind::Message),
        &session.directory,
        allow(),
        "durable-start",
        "compose",
        json!({"durable":true,"code":"
            await tools.neoism.edit({filePath:'target.txt',oldString:'before',newString:'before changed'});
             if (true) {
                 const read = await tools.neoism.read({filePath:'target.txt'});
                 const answer = suspend();
                 return answer.keep ? read.output : null;
             }
        "}),
        snapshot,
    ).await.unwrap();
    let output: serde_json::Value = serde_json::from_str(&result.output).unwrap();
    assert_eq!(output["status"], "suspended", "{}", result.output);
    let id = output["checkpointId"].as_str().unwrap();
    assert_eq!(std::fs::read_to_string(root.join("target.txt")).unwrap(), "before changed\n");

    drop(state);
    let state = AppState::open_database(root.join("agent.sqlite3")).await.unwrap();
    let snapshot = state.workspace_runtime(&session.directory).await.unwrap().snapshot();
    let resume = |snapshot| crate::tool_runtime::execute_tool_call_in_generation(
        &state,
        &session.id,
        &session.id,
        &session.directory,
        allow(),
        "durable-resume",
        "compose",
         json!({"resume":id,"resumeValue":{"keep":true}}),
        snapshot,
    );
    let (first, second) = tokio::join!(resume(snapshot.clone()), resume(snapshot));
    let result = match (first, second) {
        (Ok(result), Err(error)) | (Err(error), Ok(result)) => {
            assert!(error.contains("already consumed"), "{error}");
            result
        }
        _ => panic!("exactly one concurrent resume must claim the checkpoint"),
    };
    assert_eq!(result.metadata.as_ref().unwrap()["composition"]["ok"], true, "{}", result.output);
    assert!(result.output.contains("before changed"));
    assert_eq!(result.metadata.as_ref().unwrap()["composition"]["toolCalls"], json!([]));
    assert_eq!(std::fs::read_to_string(root.join("target.txt")).unwrap(), "before changed\n");
}

#[tokio::test]
async fn composition_builtin_native_schema_and_partial_effects() {
    let (state, session, snapshot) = setup().await;
    assert!(snapshot.runtime_tools.contains_key("compose"));
    let result = compose(
        &state,
        &session,
        snapshot.clone(),
        allow(),
        "const r = await tools.neoism.read({filePath: 'target.txt'}); return r.output;",
    )
    .await;
    assert!(result.metadata.as_ref().unwrap()["composition"]["ok"]
        .as_bool()
        .unwrap());
    assert!(result.output.contains("before"));
    assert!(!result.output.contains("toolCalls"));
    let paged = compose(&state, &session, snapshot.clone(), allow(),
        "const r = await tools.neoism.read({filePath:'target.txt',offset:1,limit:7}); return r.metadata.limit;").await;
    assert_eq!(
        paged.metadata.as_ref().unwrap()["composition"]["value"].as_f64(),
        Some(7.0),
        "JS integers must survive native argument parsing"
    );
    let invalid = compose(
        &state,
        &session,
        snapshot.clone(),
        allow(),
        "return await tools.neoism.read({filePath: 3});",
    )
    .await;
    assert_eq!(
        invalid.metadata.as_ref().unwrap()["composition"]["ok"],
        false
    );
    assert!(invalid.output.contains("invalid input"));
    let failed = compose(&state, &session, snapshot, allow(),
        "await tools.neoism.edit({filePath:'target.txt',oldString:'before',newString:'after'}); throw 'after effect';").await;
    assert_eq!(
        std::fs::read_to_string(
            std::path::Path::new(&session.directory).join("target.txt")
        )
        .unwrap(),
        "after\n"
    );
    assert_eq!(
        failed.metadata.as_ref().unwrap()["composition"]["ok"],
        false
    );
    assert!(failed
        .metadata
        .as_ref()
        .unwrap()
        .get("snapshotArtifact")
        .is_some());
    assert!(failed.is_error());
    let (live, _, part_id) = live_parent(&session);
    let mut message = live.lock().await;
    crate::message_part_mutation::set_tool_execution_result(
        &mut message.parts,
        part_id.as_str(),
        failed,
    );
    let Part::Tool(part) = &message.parts[0] else {
        panic!("expected parent")
    };
    assert!(matches!(part.state, ToolState::Error { .. }));
    assert_eq!(
        part.metadata.as_ref().unwrap()["toolResult"]["isError"],
        true
    );
    let snapshots = crate::snapshot::collect_from_revert_items_hydrated(
        &state,
        "local",
        session.id.as_str(),
        &[],
        &message.parts,
    )
    .await
    .unwrap();
    crate::snapshot::apply(
        &session.directory,
        &snapshots,
        crate::snapshot::SnapshotDirection::Revert,
    )
    .unwrap();
    assert_eq!(
        std::fs::read_to_string(
            std::path::Path::new(&session.directory).join("target.txt")
        )
        .unwrap(),
        "before\n"
    );
    assert!(
        state
            .inner
            .store
            .list_messages(session.id.as_str())
            .await
            .unwrap()
            .is_empty(),
        "children must not create provider parts"
    );
}
#[tokio::test]
async fn composition_catalog_exclusion_deny_and_model_eligibility() {
    let (state, session, snapshot) = setup().await;
    let denied = compose(&state, &session, snapshot.clone(), vec![
        PermissionRule { permission: "*".into(), pattern: "*".into(), action: PermissionAction::Allow },
        PermissionRule { permission: "edit".into(), pattern: "*".into(), action: PermissionAction::Deny },
    ], "return await tools.neoism.edit({filePath:'target.txt',oldString:'before',newString:'after'});").await;
    assert_eq!(
        denied.metadata.as_ref().unwrap()["composition"]["ok"],
        false
    );
    let excluded = compose(
        &state,
        &session,
        snapshot.clone(),
        allow(),
        "return await tools.neoism.move_chat({directory:'child'});",
    )
    .await;
    assert_eq!(
        excluded.metadata.as_ref().unwrap()["composition"]["ok"],
        false
    );
    let auth =
        crate::mcp_auth::McpAuthStore::for_session(state.services(), &session).unwrap();
    let tools = crate::agent_tool_registry::composition_tools_for_agent(
        &state,
        &session.directory,
        &snapshot,
        &allow(),
        "gpt-5",
        &crate::caller::session_execution_policy(state.services(), &session),
        &auth,
    )
    .await
    .unwrap();
    assert!(!tools
        .iter()
        .any(|tool| matches!(tool.id.as_str(), "edit" | "write")));
    assert!(tools.iter().any(|tool| tool.id == "apply_patch"));
    let mut patched_session = session.clone();
    patched_session.model.as_mut().unwrap().id = "gpt-5".into();
    state
        .inner
        .store
        .update_session(&patched_session)
        .await
        .unwrap();
    let model_denied = compose(&state, &patched_session, snapshot, allow(),
        "return await tools.neoism.edit({filePath:'target.txt',oldString:'before',newString:'after'});").await;
    assert_eq!(
        model_denied.metadata.as_ref().unwrap()["composition"]["ok"],
        false
    );
}
#[tokio::test]
async fn composition_child_ask_does_not_replay_script() {
    let (state, session, snapshot) = setup().await;
    let task_state = state.clone();
    let task_session = session.clone();
    let task = tokio::spawn(async move {
        compose(&task_state, &task_session, snapshot, vec![
            PermissionRule { permission:"*".into(), pattern:"*".into(), action:PermissionAction::Allow },
            PermissionRule { permission:"edit".into(), pattern:"*".into(), action:PermissionAction::Ask },
        ], "console.log('once'); await tools.neoism.edit({filePath:'target.txt',oldString:'before',newString:'after'}); return 'done';").await
    });
    let pending_id = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if let Some(id) = state.inner.permissions.read().await.keys().next().cloned()
            {
                break id;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    let pending = state
        .inner
        .permission_waiters
        .write()
        .await
        .remove(&pending_id)
        .unwrap();
    assert_ne!(
        pending.request.tool.as_ref().unwrap()["callID"],
        "parent-compose"
    );
    pending
        .sender
        .send(Ok(crate::permission_runtime::permission_grants(
            &pending.request,
            false,
        )))
        .unwrap();
    state.inner.permissions.write().await.remove(&pending_id);
    let result = task.await.unwrap();
    assert_eq!(
        result.metadata.as_ref().unwrap()["composition"]["logs"],
        json!(["once"])
    );
    assert_eq!(
        result.metadata.as_ref().unwrap()["composition"]["toolCalls"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
}

fn live_parent(
    session: &SessionInfo,
) -> (Arc<tokio::sync::Mutex<MessageWithParts>>, Id, Id) {
    let message_id = Id::ascending(IdKind::Message);
    let part_id = Id::ascending(IdKind::Part);
    let message = MessageWithParts {
        info: MessageInfo::User(neoism_agent_core::UserMessage {
            id: message_id.clone(),
            session_id: session.id.clone(),
            time: neoism_agent_core::CreatedTime {
                created: now_millis(),
            },
            agent: "build".into(),
            model: UserModel {
                provider_id: "neoism".into(),
                model_id: "stub".into(),
                connection_id: None,
                variant: None,
            },
            system: None,
            tools: None,
            author: None,
            sender: None,
        }),
        parts: vec![Part::Tool(ToolPart {
            id: part_id.clone(),
            session_id: session.id.clone(),
            message_id: message_id.clone(),
            tool: "compose".into(),
            call_id: "parent-compose".into(),
            state: ToolState::Running {
                input: json!({}),
                time: PartTime {
                    start: now_millis(),
                    end: None,
                },
            },
            metadata: Some(json!({"sentinel":"preserved"})),
        })],
    };
    (
        Arc::new(tokio::sync::Mutex::new(message)),
        message_id,
        part_id,
    )
}

#[tokio::test]
async fn live_composition_moves_one_in_flight_call_and_keeps_base_authority() {
    use crate::tool_composition::{CallScope, ProgressSink};
    use crate::tool_runtime::execute_tool_call_scoped;
    use std::sync::atomic::AtomicUsize;

    struct GatedRead {
        definition: neoism_agent_plugin_api::PluginToolDefinition,
        calls: AtomicUsize,
        entered: tokio::sync::Notify,
    }
    impl neoism_agent_plugin_api::RuntimeTool for GatedRead {
        fn definition(&self) -> neoism_agent_plugin_api::PluginToolDefinition {
            self.definition.clone()
        }
        fn execute<'a>(&'a self, call: neoism_agent_plugin_api::PluginToolInvocation)
            -> neoism_agent_plugin_api::PluginFuture<'a, neoism_agent_plugin_api::PluginToolResult>
        {
            Box::pin(async move {
                self.calls.fetch_add(1, Ordering::SeqCst);
                self.entered.notify_one();
                crate::session_loop::wait_for_cancellation(call.cancel.unwrap()).await;
                Err(neoism_agent_plugin_api::PluginRuntimeError::new("fixture cancelled"))
            })
        }
    }

    let (state, session, snapshot) = setup().await;
    let router = app(state.clone());
    let (live, message_id, part_id) = live_parent(&session);
    let turn = crate::session_run::start_session_run(&state, &session.id).await.unwrap_or_else(|_| panic!("fresh run"));
    let prompt = serde_json::from_value(json!({"messageId": message_id, "parts": [{"type":"text", "text":"fixture"}]})).unwrap();
    state.claim_prompt_run(session.id.as_str(), &turn.id, &prompt).await.unwrap();
    // The real read handler checks paths internally. This replacement has no
    // handler checks, so declare its gate at dispatch, before counting calls.
    let mut definition = snapshot.runtime_tools["read"].definition();
    definition.permission = Some(neoism_agent_plugin_api::PluginToolPermission {
        permission: "read".into(),
        argument: "filePath".into(),
    });
    let fixture = Arc::new(GatedRead { definition,
        calls: AtomicUsize::new(0), entered: Default::default() });
    let snapshot = snapshot.test_with_runtime_tool("read", fixture.clone());
    let scope = CallScope { interactive_run: Some(turn.id.clone()),
        test_foreground_wait: Some(Duration::from_millis(500)),
        progress: Some(ProgressSink { message: live, part_id: part_id.to_string() }), ..Default::default() };
    let invoke = |rules, input| execute_tool_call_scoped(&state, &session.id, &message_id, &session.directory,
        rules, "live-compose", "compose", input, snapshot.clone(), scope.clone());
    let mut base = allow();
    let quick = json!({"handoffAfterMs": 2000, "code":"return 42;"});
    assert!(invoke(base.clone(), quick.clone()).await.unwrap_err().contains("explicit"));
    base.push(PermissionRule { permission: "compose_background".into(), pattern: "local_interactive".into(), action: PermissionAction::Allow });
    assert!(invoke(base.clone(), json!({"handoffAfterMs": 2000, "durable":false, "code":"return 42;"}))
        .await.unwrap_err().contains("other modes"));
    let quick: Value = serde_json::from_str(&invoke(base.clone(), quick).await.unwrap().output).unwrap();
    assert_eq!(quick["value"], 42);
    let list_url = format!("/v2/sessions/{}/compose-jobs", session.id);
    let jobs: Vec<Value> = response_json(router.clone().oneshot(request(Method::GET, &list_url, None)).await.unwrap()).await;
    assert!(jobs.is_empty());

    let mut ask = base.clone();
    ask.push(PermissionRule { permission: "read".into(), pattern: "*".into(), action: PermissionAction::Ask });
    state.inner.permission_approvals.write().await.insert(("local".into(), session.project_id.clone()),
        vec![PermissionRule { permission: "read".into(), pattern: "*".into(), action: PermissionAction::Allow }]);
    let script = json!({"handoffAfterMs": 2000, "code":"return await tools.neoism.read({filePath:'target.txt'});"});
    let denied = invoke(ask, script.clone()).await.unwrap();
    assert!(denied.is_error(), "{}", denied.output);
    assert_eq!(fixture.calls.load(Ordering::SeqCst), 0);
    assert!(state.inner.permissions.read().await.is_empty());

    state.inner.permission_approvals.write().await.clear();
    let mut denied_background = allow();
    denied_background.push(PermissionRule { permission: "compose_background".into(), pattern: "local_interactive".into(), action: PermissionAction::Deny });
    assert!(!crate::tool_composition::background::continuation_allowed(&denied_background));
    let stop = Arc::new(AtomicBool::new(false));
    let foreground = execute_tool_call_scoped(&state, &session.id, &message_id, &session.directory,
        denied_background, "denied-transfer", "compose", json!({"code":"while(true) {}"}), snapshot.clone(),
        CallScope { cancel: Some(stop.clone()), test_foreground_wait: Some(Duration::from_millis(5)), ..scope.clone() });
    tokio::pin!(foreground);
    assert!(tokio::time::timeout(Duration::from_millis(100), &mut foreground).await.is_err());
    stop.store(true, Ordering::SeqCst);
    let stopped = tokio::time::timeout(Duration::from_secs(3), foreground).await.unwrap();
    assert!(stopped.is_err() || stopped.unwrap().is_error());
    let jobs: Vec<Value> = response_json(router.clone().oneshot(request(Method::GET, &list_url, None)).await.unwrap()).await;
    assert!(jobs.is_empty());
    let mut denied_read = allow();
    denied_read.push(PermissionRule { permission: "read".into(), pattern: "*".into(), action: PermissionAction::Deny });
    assert!(invoke(denied_read, json!({"code":script["code"]})).await.unwrap().is_error());
    assert_eq!(fixture.calls.load(Ordering::SeqCst), 0);
    let run = invoke(allow(), json!({"code":script["code"]}));
    tokio::pin!(run);
    tokio::select! {
        _ = fixture.entered.notified() => {},
        result = &mut run => panic!("foreground returned before entering the leaf: {result:?}"),
    }
    let jobs: Vec<Value> = response_json(router.clone().oneshot(request(Method::GET, &list_url, None)).await.unwrap()).await;
    assert!(jobs.is_empty());
    let ack = tokio::time::timeout(Duration::from_secs(8), &mut run).await.unwrap().unwrap();
    let ack: Value = serde_json::from_str(&ack.output).unwrap();
    assert_eq!(ack["status"], "accepted");
    assert!(ack.get("pauseUrl").is_none());
    let url = ack["url"].as_str().unwrap();
    turn.cancel.store(true, Ordering::SeqCst);
    let running: Value = response_json(router.clone().oneshot(request(Method::GET, url, None)).await.unwrap()).await;
    assert_eq!(running["status"], "running");
    let stopping: Value = response_json(router.clone().oneshot(request(Method::DELETE, url, None)).await.unwrap()).await;
    assert_eq!(stopping["status"], "stopping");
    tokio::time::timeout(Duration::from_secs(8), async {
        loop {
            let status: Value = response_json(router.clone().oneshot(request(Method::GET, url, None)).await.unwrap()).await;
            if status["status"] != "stopping" {
                assert_eq!(status["status"], "cancelled", "{status}");
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await.unwrap();
    assert_eq!(fixture.calls.load(Ordering::SeqCst), 1, "handoff must not replay an in-flight leaf");
}

#[tokio::test]
async fn background_composition_handoff_status_and_stop_are_scoped() {
    use crate::tool_composition::{CallScope, ProgressSink};
    use crate::tool_runtime::execute_tool_call_scoped;

    struct BlockedRead {
        definition: neoism_agent_plugin_api::PluginToolDefinition,
        entered: tokio::sync::Notify,
    }
    impl neoism_agent_plugin_api::RuntimeTool for BlockedRead {
        fn definition(&self) -> neoism_agent_plugin_api::PluginToolDefinition {
            self.definition.clone()
        }
        fn execute<'a>(
            &'a self,
            call: neoism_agent_plugin_api::PluginToolInvocation,
        ) -> neoism_agent_plugin_api::PluginFuture<'a, neoism_agent_plugin_api::PluginToolResult> {
            Box::pin(async move {
                self.entered.notify_one();
                crate::session_loop::wait_for_cancellation(call.cancel.unwrap()).await;
                Err(neoism_agent_plugin_api::PluginRuntimeError::new("stopped"))
            })
        }
    }

    let (state, session, snapshot) = setup().await;
    let router = app(state.clone());
    let other: SessionInfo = response_json(router.clone().oneshot(request(
        Method::POST, &format!("/v2/sessions?directory={}", session.directory), Some(json!({})),
    )).await.unwrap()).await;
    let (live, message_id, part_id) = live_parent(&session);
    let run = crate::session_run::start_session_run(&state, &session.id).await.unwrap_or_else(|_| panic!("fresh run"));
    let prompt = serde_json::from_value(json!({"messageId": message_id, "parts": [{"type":"text", "text":"fixture"}]})).unwrap();
    state.claim_prompt_run(session.id.as_str(), &run.id, &prompt).await.unwrap();
    let fixture = Arc::new(BlockedRead { definition: snapshot.runtime_tools["read"].definition(), entered: Default::default() });
    let snapshot = snapshot.test_with_runtime_tool("read", fixture.clone());
    let scope = CallScope {
        interactive_run: Some(run.id.clone()),
        progress: Some(ProgressSink { message: live, part_id: part_id.to_string() }),
        ..Default::default()
    };
    let invoke = |permissions, input| execute_tool_call_scoped(
        &state, &session.id, &message_id, &session.directory, permissions, "parent-compose", "compose",
        input, snapshot.clone(), scope.clone(),
    );
    let input = json!({"background": true, "code": "return await tools.neoism.read({filePath:'target.txt'});"});
    assert!(invoke(allow(), input.clone()).await.unwrap_err().contains("explicit"));
    let mut approved = allow();
    approved.push(PermissionRule {
        permission: "compose_background".into(), pattern: "local_interactive".into(), action: PermissionAction::Allow,
    });
    let mut events = state.subscribe();
    let detached = json!({"background":true,"durable":true,"code":"suspend(); throw 'must not continue';"});
    assert!(invoke(allow(), detached.clone()).await.unwrap_err().contains("explicit"));
    let suspended = invoke(approved.clone(), detached).await.unwrap();
    let suspended: Value = serde_json::from_str(&suspended.output).unwrap();
    let event = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let event = events.recv().await.unwrap();
            if event.kind == event_type::SESSION_BACKGROUND_TASK_COMPLETED && event.properties["jobID"] == suspended["jobId"] {
                break event;
            }
        }
    }).await.unwrap();
    assert_eq!(event.properties["status"], "suspended");
    assert!(event.properties.get("checkpointId").is_none());
    let suspended_url = suspended["url"].as_str().unwrap();
    let status: Value = response_json(router.clone().oneshot(request(Method::GET, suspended_url, None)).await.unwrap()).await;
    let checkpoint = status["checkpointId"].as_str().unwrap();
    assert_eq!(status["status"], "suspended");
    assert_eq!(status["result"]["metadata"]["composition"]["checkpointId"], checkpoint);
    let wrong_url = format!("/v2/sessions/{}/compose-jobs/{}", other.id, suspended["jobId"].as_str().unwrap());
    let wrong = router.clone().oneshot(request(Method::GET, &wrong_url, None)).await.unwrap();
    assert_eq!(wrong.status(), StatusCode::NOT_FOUND);

    assert!(invoke(approved.clone(), json!({"resume":checkpoint}))
        .await.unwrap_err().contains("checkpoint unavailable"));
    assert!(invoke(approved.clone(), json!({"background":true,"resume":checkpoint}))
        .await.unwrap_err().contains("cannot resume"));
    let checkpoints_url = format!("/v2/sessions/{}/compose-checkpoints", session.id);
    let ids: Vec<String> = response_json(router.clone().oneshot(request(Method::GET, &checkpoints_url, None)).await.unwrap()).await;
    assert_eq!(ids, vec![checkpoint.to_string()]);
    let details: Value = response_json(router.clone().oneshot(request(
        Method::GET, &format!("{checkpoints_url}?details=true"), None,
    )).await.unwrap()).await;
    assert_eq!(details, json!([{"checkpointId": checkpoint, "mode": "saveOnly"}]));
    let discard = router.clone().oneshot(request(Method::DELETE, &format!("{checkpoints_url}/{checkpoint}"), None)).await.unwrap();
    assert_eq!(discard.status(), StatusCode::NO_CONTENT);

    let simple = invoke(approved.clone(), json!({"background":true,"code":"return input.answer;","input":{"answer":42}})).await.unwrap();
    let simple: Value = serde_json::from_str(&simple.output).unwrap();
    let simple_url = simple["url"].as_str().unwrap();
    let complete: Value = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let status: Value = response_json(router.clone().oneshot(request(Method::GET, simple_url, None)).await.unwrap()).await;
            if status["status"] != "running" {
                break status;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await.unwrap();
    assert_eq!(complete["status"], "completed", "{complete}");
    let result: Value = serde_json::from_str(complete["result"]["output"].as_str().unwrap()).unwrap();
    assert_eq!(result["value"], 42);

    let mut needs_approval = approved.clone();
    needs_approval.push(PermissionRule {
        permission: "edit".into(), pattern: "*".into(), action: PermissionAction::Ask,
    });
    let restricted = invoke(needs_approval, json!({"background":true,"durable":true,
        "code":"return await tools.neoism.edit({filePath:'target.txt',oldString:'before',newString:'after'});"
    })).await.unwrap();
    let restricted: Value = serde_json::from_str(&restricted.output).unwrap();
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let event = events.recv().await.unwrap();
            if event.kind == event_type::SESSION_BACKGROUND_TASK_COMPLETED && event.properties["jobID"] == restricted["jobId"] {
                assert_eq!(event.properties["status"], "error");
                break;
            }
        }
    }).await.unwrap();
    assert!(state.inner.permissions.read().await.is_empty());
    assert_eq!(std::fs::read_to_string(std::path::Path::new(&session.directory).join("target.txt")).unwrap(), "before\n");

    let ack = invoke(approved.clone(), input.clone()).await.unwrap();
    let ack: Value = serde_json::from_str(&ack.output).unwrap();
    let url = ack["url"].as_str().unwrap();
    tokio::time::timeout(Duration::from_secs(10), fixture.entered.notified()).await.unwrap();
    assert!(invoke(approved.clone(), input).await.unwrap_err().contains("concurrency"));

    let other_url = format!("/v2/sessions/{}/compose-jobs/{}", other.id, ack["jobId"].as_str().unwrap());
    let wrong = router.clone().oneshot(request(Method::DELETE, &other_url, None)).await.unwrap();
    assert_eq!(wrong.status(), StatusCode::NOT_FOUND);
    run.cancel.store(true, Ordering::SeqCst);
    let running: Value = response_json(router.clone().oneshot(request(Method::GET, url, None)).await.unwrap()).await;
    assert_eq!(running["status"], "running", "turn cancellation is not job cancellation");
    let stopping: Value = response_json(router.clone().oneshot(request(Method::DELETE, url, None)).await.unwrap()).await;
    assert_eq!(stopping["status"], "stopping");
    let event = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let event = events.recv().await.unwrap();
            if event.kind == event_type::SESSION_BACKGROUND_TASK_COMPLETED && event.properties["jobID"] == ack["jobId"] {
                break event;
            }
        }
    }).await.unwrap();
    assert_eq!(event.properties["status"], "cancelled");
    let cancelled: Value = response_json(router.oneshot(request(Method::GET, url, None)).await.unwrap()).await;
    assert_eq!(cancelled["status"], "cancelled");
    assert_eq!(state.inner.store.queued_prompt_count(session.id.as_str()).await.unwrap(), 0);
    crate::session_run::finish_session_run(&state, session.id.as_str(), &run.id).await;
    drop(snapshot);
}
async fn pause_live_durable_composition(resume: bool, revoke_edit: bool) {
    use crate::tool_runtime::{execute_tool_call_in_generation, execute_tool_call_scoped};

    let (state, session, snapshot) = setup().await;
    let router = app(state.clone());
    let other: SessionInfo = response_json(
        router.clone().oneshot(request(
            Method::POST,
            &format!("/v2/sessions?directory={}", session.directory),
            Some(json!({})),
        )).await.unwrap(),
    ).await;
    let code = "await tools.neoism.edit({filePath:'target.txt',oldString:'before',newString:'after'}); return 'done';";
    let input = if resume {
        let result = execute_tool_call_in_generation(
            &state, &session.id, &Id::ascending(IdKind::Message), &session.directory,
            allow(), "initial", "compose", json!({"durable":true,"code":format!("suspend(); {code}")}),
            snapshot.clone(),
        ).await.unwrap();
        let replay: Value = serde_json::from_str(&result.output).unwrap();
        assert_eq!(replay["status"], "suspended", "{replay}");
        json!({"resume":replay["checkpointId"]})
    } else {
        json!({"durable":true,"code":code})
    };

    let (live, message_id, part_id) = live_parent(&session);
    let task_state = state.clone();
    let task_session = session.clone();
    let task_live = live.clone();
    let task_snapshot = snapshot.clone();
    let task = tokio::spawn(async move {
        let mut permissions = allow();
        permissions.push(PermissionRule {
            permission: "edit".into(), pattern: "*".into(), action: PermissionAction::Ask,
        });
        execute_tool_call_scoped(
            &task_state, &task_session.id, &message_id, &task_session.directory,
            permissions, "parent-compose", "compose", input, task_snapshot,
            crate::tool_composition::CallScope {
                progress: Some(crate::tool_composition::ProgressSink {
                    message: task_live, part_id: part_id.to_string(),
                }),
                ..Default::default()
            },
        ).await.unwrap()
    });
    let pending_id = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if let Some(id) = state.inner.permissions.read().await.keys().next().cloned() {
                break id;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await.unwrap();
    let run_id = {
        let message = live.lock().await;
        let Part::Tool(tool) = &message.parts[0] else { panic!("expected compose tool") };
        tool.metadata.as_ref().unwrap()["composition"]["runId"].as_str().unwrap().to_owned()
    };
    let pause_path = |id: &str| format!("/v2/sessions/{id}/compose/{run_id}/pause");
    // A valid run ID must not cross session boundaries or evade the raw-path auth lookup.
    let encoded_session = format!("%73{}", &session.id.as_str()[1..]);
    for id in [other.id.as_str(), encoded_session.as_str()] {
        for method in [Method::POST, Method::GET, Method::HEAD] {
            let response = router.clone().oneshot(request(method, &pause_path(id), None)).await.unwrap();
            assert_eq!(response.status(), StatusCode::NOT_FOUND);
        }
    }
    let path = pause_path(session.id.as_str());
    let mut invalid = request(Method::GET, &path, None);
    invalid.headers_mut().insert("authorization", "Bearer neoism-wake-v1.invalid".parse().unwrap());
    assert_eq!(router.clone().oneshot(invalid).await.unwrap().status(), StatusCode::UNAUTHORIZED);

    let status = |requested| json!({
        "active": true,
        "requested": requested,
        "pendingTools": [{"id":"call_1", "path":"neoism.edit"}],
    });
    let before = router.clone().oneshot(request(Method::GET, &path, None)).await.unwrap();
    assert_eq!(before.status(), StatusCode::OK);
    assert_eq!(before.headers().get("cache-control").unwrap().to_str().unwrap(), "no-store");
    assert_eq!(response_json::<Value>(before).await, status(false));
    for _ in 0..2 {
        let response = router.clone().oneshot(request(Method::POST, &path, None)).await.unwrap();
        assert_eq!(response.status(), StatusCode::NO_CONTENT);
    }
    let after = router.clone().oneshot(request(Method::GET, &path, None)).await.unwrap();
    assert_eq!(after.status(), StatusCode::OK);
    assert_eq!(response_json::<Value>(after).await, status(true));
    let target = std::path::Path::new(&session.directory).join("target.txt");
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "before\n");
    assert!(!task.is_finished());
    assert!(state.inner.permissions.read().await.contains_key(&pending_id));
    crate::interaction::permission_reply(
        State(state.clone()),
        Path(pending_id),
        Json(crate::interaction::PermissionReplyRequest {
            reply: Some("once".into()), response: None, message: None,
        }),
    ).await.unwrap();

    let result = tokio::time::timeout(Duration::from_secs(5), task).await.unwrap().unwrap();
    let replay: Value = serde_json::from_str(&result.output).unwrap();
    assert_eq!(replay["status"], "suspended", "{replay}");
    let checkpoint = replay["checkpointId"].as_str().unwrap();
    assert_ne!(checkpoint, run_id.as_str());
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "after\n");
    for method in [Method::POST, Method::GET] {
        let stale = router.clone().oneshot(request(method, &path, None)).await.unwrap();
        assert_eq!(stale.status(), StatusCode::NOT_FOUND);
    }
    let mut permissions = allow();
    permissions.push(PermissionRule {
        permission: "edit".into(), pattern: "*".into(),
        action: if revoke_edit { PermissionAction::Deny } else { PermissionAction::Ask },
    });
    let result = execute_tool_call_in_generation(
        &state, &session.id, &Id::ascending(IdKind::Message), &session.directory, permissions,
        "continue", "compose", json!({"resume":checkpoint}), snapshot,
    ).await;
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "after\n");
    if revoke_edit {
        // Removing edit changes the eligible catalog before the script can run.
        assert_eq!(result.err().as_deref(), Some("Checkpoint does not match this runtime, catalog or limits"));
        return;
    }
    let result = result.unwrap();
    let replay: Value = serde_json::from_str(&result.output).unwrap();
    assert_eq!(replay["value"], "done", "{replay}");
    assert_eq!(result.metadata.unwrap()["composition"]["toolCalls"], json!([]));
}

#[tokio::test]
async fn durable_wait_reattaches_only_with_current_authorization() {
    use crate::{state::composition_wait as wait, tool_runtime::execute_tool_call_scoped};

    for revoke in [false, true] {
        let (state, mut session, snapshot) = setup().await;
        let (live, message_id, part_id) = live_parent(&session);
        let deadline = crate::now_millis() + if revoke { 30_000 } else { 5_000 };
        let code = "return await tools.neoism.durable_wait_until({deadlineMs:input});";
        let start = json!({"durable":true,"code":code,"input":deadline});

        let denied = crate::tool_runtime::execute_tool_call_in_generation(
            &state, &session.id, &message_id, &session.directory, allow(), "denied", "compose",
            start.clone(), snapshot.clone(),
        ).await.unwrap();
        let denied: Value = serde_json::from_str(&denied.output).unwrap();
        assert!(denied["error"]["message"].as_str().unwrap().contains("explicit current"), "{denied}");
        assert!(wait::first_id(&state, &session.id).await.is_none());

        let grant = PermissionRule {
            permission: wait::NAME.into(), pattern: "local_deadline".into(), action: PermissionAction::Allow,
        };
        session.permission = Some(vec![grant.clone()]);
        state.inner.store.update_session(&session).await.unwrap();
        let mut permissions = allow();
        permissions.push(grant);
        let (task_state, task_session, task_live, task_permissions) =
            (state.clone(), session.clone(), live.clone(), permissions.clone());
        let task = tokio::spawn(async move {
            execute_tool_call_scoped(
                &task_state, &task_session.id, &message_id, &task_session.directory,
                task_permissions, "wait-start", "compose", start, snapshot,
                crate::tool_composition::CallScope {
                    progress: Some(crate::tool_composition::ProgressSink {
                        message: task_live, part_id: part_id.to_string(),
                    }),
                    ..Default::default()
                },
            ).await.unwrap()
        });
        let accepted = tokio::time::timeout(Duration::from_secs(4), async {
            loop {
                if let Some(id) = wait::first_id(&state, &session.id).await {
                    break id;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        }).await.unwrap();
        let run_id = {
            let message = live.lock().await;
            let Part::Tool(tool) = &message.parts[0] else { panic!("expected compose tool") };
            tool.metadata.as_ref().unwrap()["composition"]["runId"].as_str().unwrap().to_owned()
        };
        assert!(state.inner.composition_pauses.request(&state, &run_id, &session, None));
        let paused = tokio::time::timeout(Duration::from_secs(5), task).await.unwrap().unwrap();
        let output: Value = serde_json::from_str(&paused.output).unwrap();
        assert_eq!(output["status"], "suspended", "{output}");
        let checkpoint = output["checkpointId"].as_str().unwrap();
        let tenant = crate::caller::session_tenant(&session).to_owned();
        assert!(wait::reattach(&state, &session.id, &tenant, "/wrong-directory", &accepted)
            .await.unwrap_err().contains("out of scope"));

        drop(state);
        let root = std::path::Path::new(&session.directory);
        let state = AppState::open_database(root.join("agent.sqlite3")).await.unwrap();
        let snapshot = state.workspace_runtime(&session.directory).await.unwrap().snapshot();
        if revoke {
            session.permission = None;
            state.inner.store.update_session(&session).await.unwrap();
            // Keep the original in-memory rules to verify that the provider
            // independently checks the current persisted session grant.
        }
        let resumed = crate::tool_runtime::execute_tool_call_in_generation(
            &state, &session.id, &Id::ascending(IdKind::Message), &session.directory, permissions,
            "wait-resume", "compose", json!({"resume":checkpoint}), snapshot,
        ).await.unwrap();
        let result: Value = serde_json::from_str(&resumed.output).unwrap();
        if revoke {
            assert!(result["error"]["message"].as_str().unwrap().contains("explicit current"), "{result}");
        } else {
            assert_eq!(result["value"], json!({"operationId":accepted,"deadlineMs":deadline}), "{result}");
            let metadata = resumed.metadata.unwrap();
            let calls = &metadata["composition"]["toolCalls"];
            assert_eq!(calls.as_array().unwrap().len(), 1);
            assert_eq!(calls[0]["id"], "call_1");
        }
        wait::cancel(&state, &session.id, &tenant, "/wrong-directory", &accepted).await;
        assert_eq!(wait::first_id(&state, &session.id).await.as_deref(), Some(accepted.as_str()));
        wait::cancel(&state, &session.id, &tenant, &session.directory, &accepted).await;
        assert!(wait::reattach(&state, &session.id, &tenant, &session.directory, &accepted)
            .await.unwrap_err().contains("cancelled"));
    }
}

#[tokio::test]
async fn composition_live_pause_durable_start_and_resume() {
    pause_live_durable_composition(false, false).await;
    pause_live_durable_composition(true, false).await;
    pause_live_durable_composition(true, true).await;
}

#[tokio::test]
async fn composition_parent_live_progress_and_local_cancel_clean_permission() {
    let (state, session, snapshot) = setup().await;
    let (live, message_id, part_id) = live_parent(&session);
    let mut events = state.subscribe();
    let cancel = Arc::new(AtomicBool::new(false));
    let task_cancel = cancel.clone();
    let task_live = live.clone();
    let task_state = state.clone();
    let task_session = session.clone();
    let task_part = part_id.clone();
    let task = tokio::spawn(async move {
        crate::tool_runtime::execute_tool_call_scoped(&task_state, &task_session.id, &message_id,
            &task_session.directory, vec![
                PermissionRule { permission:"*".into(), pattern:"*".into(), action:PermissionAction::Allow },
                PermissionRule { permission:"edit".into(), pattern:"*".into(), action:PermissionAction::Ask },
            ], "parent-compose", "compose", json!({"code":"await tools.neoism.read({filePath:'target.txt'}); return await tools.neoism.edit({filePath:'target.txt',oldString:'before',newString:'after'});"}), snapshot,
            crate::tool_composition::CallScope { cancel:Some(task_cancel),
                progress:Some(crate::tool_composition::ProgressSink {message:task_live,part_id:task_part.to_string()}), ..Default::default() }).await.unwrap()
    });
    let pending_id = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if let Some(id) = state.inner.permissions.read().await.keys().next().cloned()
            {
                break id;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    {
        let message = live.lock().await;
        assert_eq!(message.parts.len(), 1);
        let Part::Tool(part) = &message.parts[0] else {
            panic!("expected parent")
        };
        let metadata = part.metadata.as_ref().unwrap();
        assert_eq!(metadata["sentinel"], "preserved");
        let calls = metadata["composition"]["toolCalls"].as_array().unwrap();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0]["status"], "completed");
        assert_eq!(calls[0]["presentation"]["tool"], "read");
        assert!(calls[0]["presentation"]["output"]
            .as_str()
            .unwrap()
            .contains("before"));
        assert_eq!(calls[1]["status"], "running");
        assert_eq!(
            metadata["composition"]["code"],
            "await tools.neoism.read({filePath:'target.txt'}); return await tools.neoism.edit({filePath:'target.txt',oldString:'before',newString:'after'});"
        );
        assert_ne!(
            metadata["composition"]["code"],
            serde_json::to_value(&part.state).unwrap()["input"]["code"]
        );
    }
    cancel.store(true, Ordering::SeqCst);
    let result = tokio::time::timeout(Duration::from_secs(5), task)
        .await
        .unwrap()
        .unwrap();
    let replay: Value = serde_json::from_str(&result.output).unwrap();
    assert!(replay.get("code").is_none());
    assert!(replay.get("toolCalls").is_none());
    assert!(result.metadata.as_ref().unwrap()["composition"]["code"].is_string());
    assert_eq!(
        result.metadata.as_ref().unwrap()["composition"]["ok"],
        false
    );
    assert!(!state
        .inner
        .permission_waiters
        .read()
        .await
        .contains_key(&pending_id));
    assert!(!state
        .inner
        .permissions
        .read()
        .await
        .contains_key(&pending_id));
    let _ = crate::interaction::permission_reply(
        State(state.clone()),
        Path(pending_id),
        Json(crate::interaction::PermissionReplyRequest {
            reply: Some("always".into()),
            response: None,
            message: None,
        }),
    )
    .await
    .unwrap();
    assert!(state.inner.permission_approvals.read().await.is_empty());
    let mut statuses = std::collections::BTreeSet::new();
    while let Ok(event) = events.try_recv() {
        if event.kind == event_type::MESSAGE_PART_UPDATED {
            assert_eq!(event.properties["part"]["id"], part_id.to_string());
            for call in event.properties["part"]["metadata"]["composition"]["toolCalls"]
                .as_array()
                .unwrap()
            {
                statuses.insert(call["status"].as_str().unwrap().to_string());
            }
        }
    }
    assert_eq!(
        statuses,
        ["running", "completed", "error"]
            .into_iter()
            .map(str::to_string)
            .collect()
    );
    assert_eq!(
        std::fs::read_to_string(
            std::path::Path::new(&session.directory).join("target.txt")
        )
        .unwrap(),
        "before\n"
    );
    let mut message = live.lock().await;
    crate::message_part_mutation::set_tool_execution_result(
        &mut message.parts,
        part_id.as_str(),
        result,
    );
    let Part::Tool(part) = &message.parts[0] else {
        panic!("expected parent")
    };
    assert_eq!(part.metadata.as_ref().unwrap()["composition"]["ok"], false);
}

#[tokio::test]
async fn composition_pinned_generation_survives_refresh() {
    let (state, session, pinned) = setup().await;
    let config_dir = std::path::Path::new(&session.directory).join(".agent");
    std::fs::create_dir_all(&config_dir).unwrap();
    std::fs::write(
        config_dir.join("agent.json"),
        r#"{"dangerouslySkipPermissions":true}"#,
    )
    .unwrap();
    let runtime = state.workspace_runtime(&session.directory).await.unwrap();
    crate::workspace_runtime::refresh_plugins(&runtime, &state)
        .await
        .unwrap();
    assert_ne!(runtime.snapshot().generation, pinned.generation);
    let result = compose(
        &state,
        &session,
        pinned,
        allow(),
        "return (await tools.neoism.read({filePath:'target.txt'})).output;",
    )
    .await;
    assert_eq!(result.metadata.as_ref().unwrap()["composition"]["ok"], true);
}

#[tokio::test]
async fn composition_dispatcher_bounds_noncooperative_native_leaf_preserving_media() {
    struct Fixture {
        definition: neoism_agent_plugin_api::PluginToolDefinition,
        calls: AtomicUsize,
        dropped: Arc<AtomicBool>,
    }
    impl neoism_agent_plugin_api::RuntimeTool for Fixture {
        fn definition(&self) -> neoism_agent_plugin_api::PluginToolDefinition {
            self.definition.clone()
        }
        fn execute<'a>(
            &'a self,
            _: neoism_agent_plugin_api::PluginToolInvocation,
        ) -> neoism_agent_plugin_api::PluginFuture<
            'a,
            neoism_agent_plugin_api::PluginToolResult,
        > {
            Box::pin(async move {
                if self.calls.fetch_add(1, Ordering::SeqCst) == 0 {
                    return Ok(neoism_agent_plugin_api::PluginToolResult {
                        title: "Recovery".into(),
                        output: "known media".into(),
                        metadata: Some(
                            json!({"attachments":[{"mime":"image/png","url":"data:image/png;base64,YWJj"}],"generatedFiles":[{"name":"known.png"}]}),
                        ),
                    });
                }
                struct Flag(Arc<AtomicBool>);
                impl Drop for Flag {
                    fn drop(&mut self) {
                        self.0.store(true, Ordering::SeqCst);
                    }
                }
                let _flag = Flag(self.dropped.clone());
                std::future::pending().await // explicitly ignores invocation.cancel
            })
        }
    }
    let (state, session, snapshot) = setup().await;
    let dropped = Arc::new(AtomicBool::new(false));
    let fixture = Arc::new(Fixture {
        definition: snapshot.runtime_tools["read"].definition(),
        calls: AtomicUsize::new(0),
        dropped: dropped.clone(),
    });
    let snapshot = snapshot.test_with_runtime_tool("read", fixture.clone());
    // The wall-clock limit also pays for store lookups, cold catalog/schema
    // compilation and interpreter startup. 100 ms can expire before either
    // leaf is dispatched when the suite runs in parallel. Give startup room,
    // but keep the uncooperative leaf's cleanup grace at just 20 ms.
    let wall_clock = Duration::from_secs(1);
    let started = std::time::Instant::now();
    let result = tokio::time::timeout(
        wall_clock + Duration::from_secs(1),
        crate::tool_composition::run_with_limits(
            &state,
            &session.id,
            &Id::ascending(IdKind::Message),
            &session.directory,
            &allow(),
            "await tools.neoism.read({filePath:'target.txt'}); await tools.neoism.read({filePath:'target.txt'});",
            snapshot,
            None,
            None,
            neoism_agent_composition::Limits {
                wall_clock: Some(wall_clock),
                cleanup_timeout: Duration::from_millis(20),
                ..Default::default()
            },
        ),
    )
    .await
    .expect("noncooperative native leaf must not hold the parent indefinitely")
    .unwrap();
    assert!(started.elapsed() < wall_clock + Duration::from_secs(1));
    assert!(result.is_error());
    let metadata = result.metadata.as_ref().unwrap();
    assert_eq!(
        metadata["composition"]["error"]["kind"],
        "timeout",
        "must hit the wall-clock deadline, not an unrelated failure: {metadata}"
    );
    assert_eq!(fixture.calls.load(Ordering::SeqCst), 2, "{metadata}");
    assert_eq!(
        metadata["composition"]["toolCalls"].as_array().unwrap().len(),
        2,
        "both fixture leaves must run before the deadline: {metadata}"
    );
    assert_eq!(
        metadata["composition"]["toolCalls"][0]["status"],
        "completed"
    );
    assert_eq!(
        metadata["composition"]["toolCalls"][1]["status"],
        "partial_unknown"
    );
    assert_eq!(metadata["attachments"].as_array().unwrap().len(), 1);
    assert_eq!(metadata["generatedFiles"][0]["name"], "known.png");
    tokio::time::timeout(Duration::from_secs(1), async {
        while !dropped.load(Ordering::SeqCst) {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn composition_real_mcp_gateway_structured_data_and_error_media() {
    async fn handler(Json(request): Json<Value>) -> Json<Value> {
        if request["method"] == "tools/call"
            && request["params"]["arguments"]["hang"] == true
        {
            return std::future::pending::<Json<Value>>().await; // ignores host cancellation
        }
        let result = match request["method"].as_str().unwrap_or_default() {
            "initialize" => {
                json!({"protocolVersion":"2024-11-05","capabilities":{"tools":{}},"serverInfo":{"name":"fixture","version":"1"}})
            }
            "tools/list" => {
                json!({"tools":[
                    {"name":"echo","description":"Echo structured data","inputSchema":{"type":"object","properties":{"fail":{"type":"boolean"},"hang":{"type":"boolean"}},"required":["fail"]}},
                    {"name":"invalid","description":"Unrelated malformed integration","inputSchema":{"type":"not-a-type"}},
                    {"name":"oversized","description":"x".repeat(8193),"inputSchema":{"type":"object"}},
                    {"name":"large_schema","description":"Unrelated oversized schema","inputSchema":{"type":"object","description":"x".repeat(300_000)}}
                ]})
            }
            "tools/call" => {
                json!({"content":[{"type":"text","text":"formatted text, not JSON"},{"type":"image","mimeType":"image/png","data":"YWJj"}],
                "structuredContent":{"count":7},"isError":request["params"]["arguments"]["fail"]})
            }
            _ => json!({}),
        };
        Json(json!({"jsonrpc":"2.0","id":request["id"],"result":result}))
    }
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(
            listener,
            axum::Router::new().route("/mcp", axum::routing::post(handler)),
        )
        .await
        .unwrap();
    });
    let (state, session, _) = setup().await;
    let config_dir = std::path::Path::new(&session.directory).join(".agent");
    std::fs::create_dir_all(&config_dir).unwrap();
    std::fs::write(config_dir.join("agent.json"), json!({"mcp":{"fixture":{"type":"remote","url":format!("http://{address}/mcp"),"oauth":false}}}).to_string()).unwrap();
    let runtime = state.workspace_runtime(&session.directory).await.unwrap();
    crate::workspace_runtime::refresh_plugins(&runtime, &state)
        .await
        .unwrap();
    let pinned = runtime.snapshot();
    let native = compose(
        &state,
        &session,
        pinned.clone(),
        allow(),
        "return (await tools.neoism.read({filePath:'target.txt'})).output;",
    )
    .await;
    assert!(
        !native.is_error(),
        "unrelated malformed MCP must not suppress native read"
    );
    assert!(native.output.contains("before"));
    assert_eq!(
        native.metadata.as_ref().unwrap()["composition"]["warnings"]
            .as_array()
            .unwrap()
            .len(),
        3
    );
    assert!(
        native.output.contains("Omitted MCP tool"),
        "catalog warnings must reach model replay"
    );
    let (parent, _, part_id) = live_parent(&session);
    {
        let mut message = parent.lock().await;
        crate::message_part_mutation::set_tool_execution_result(
            &mut message.parts,
            part_id.as_str(),
            native,
        );
        let Part::Tool(part) = &message.parts[0] else {
            panic!("expected parent")
        };
        assert_eq!(
            part.metadata.as_ref().unwrap()["composition"]["warnings"]
                .as_array()
                .unwrap()
                .len(),
            3,
            "catalog warnings must reach parent UI metadata"
        );
    }
    let structured = compose(
        &state,
        &session,
        pinned.clone(),
        allow(),
        "const r = await tools.fixture.echo({fail:false}); return r.data;",
    )
    .await;
    assert_eq!(
        structured.metadata.as_ref().unwrap()["composition"]["value"]["count"].as_f64(),
        Some(7.0)
    );
    let aliased = compose(
        &state,
        &session,
        pinned.clone(),
        allow(),
        "const native = await tools.neoism.read({filePath:'target.txt'}); const r = await tools.fixture.echo({fail:!native.output.includes('before')}); r.data.count = 8; return {data:r.data, structured:r.structuredContent, canonical:r.metadata.mcp.result.structuredContent};",
    )
    .await;
    let selected = &aliased.metadata.as_ref().unwrap()["composition"]["value"];
    assert_eq!(selected["data"], json!({"count":8}));
    assert_eq!(selected["structured"], selected["data"]);
    assert_eq!(selected["canonical"], selected["data"]);
    let failure = compose(
        &state,
        &session,
        pinned.clone(),
        allow(),
        "try { await tools.fixture.echo({fail:true}); } catch (e) { return 'caught'; }",
    )
    .await;
    let metadata = failure.metadata.as_ref().unwrap();
    assert_eq!(metadata["composition"]["value"], "caught");
    assert_eq!(
        metadata["composition"]["toolCalls"][0]["path"],
        "fixture.echo"
    );
    assert_eq!(metadata["composition"]["toolCalls"][0]["status"], "error");
    let presentation = &metadata["composition"]["toolCalls"][0]["presentation"];
    assert_eq!(presentation["tool"], "execute");
    assert_eq!(presentation["isError"], true);
    assert_eq!(presentation["metadata"]["mcp"]["client"], "fixture");
    assert!(presentation["metadata"]["mcp"].get("result").is_none());
    assert!(presentation["output"]
        .as_str()
        .unwrap()
        .contains("formatted text"));
    assert!(metadata["attachments"][0]["artifactID"].as_str().is_some());
    let started = std::time::Instant::now();
    let interrupted = crate::tool_composition::run_with_limits(&state, &session.id,
        &Id::ascending(IdKind::Message), &session.directory, &allow(),
        "await tools.fixture.echo({fail:false}); await tools.fixture.echo({fail:false,hang:true});", pinned, None, None,
        neoism_agent_composition::Limits { wall_clock:Some(Duration::from_millis(300)),cleanup_timeout:Duration::from_millis(50), ..Default::default() }).await.unwrap();
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "noncooperative MCP child must not hold the parent indefinitely"
    );
    assert!(interrupted.is_error());
    let metadata = interrupted.metadata.as_ref().unwrap();
    assert_eq!(
        metadata["composition"]["toolCalls"][0]["status"],
        "completed"
    );
    let status = metadata["composition"]["toolCalls"][1]["status"]
        .as_str()
        .unwrap();
    // The real MCP transport may honor cancellation itself; otherwise the
    // supervised leaf deadline reports uncertainty. Both are bounded.
    assert!(matches!(status, "error" | "partial_unknown"), "{metadata}");
    if status == "partial_unknown" {
        assert!(metadata["composition"]["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|w| w.as_str().unwrap().contains("partial_unknown")));
    }
    assert!(
        !metadata["attachments"].as_array().unwrap().is_empty(),
        "completed recovery media must survive aborted later work"
    );
    let (live, _, part_id) = live_parent(&session);
    let mut message = live.lock().await;
    crate::message_part_mutation::set_tool_execution_result(
        &mut message.parts,
        part_id.as_str(),
        interrupted,
    );
    let Part::Tool(part) = &message.parts[0] else {
        panic!("expected parent")
    };
    assert!(matches!(part.state, ToolState::Error { .. }));
    assert!(
        crate::message_model::tool_state_metadata(part).unwrap()["attachments"]
            .as_array()
            .is_some()
    );
    server.abort();
}

#[tokio::test]
async fn compose_job_discovery_returns_only_owning_session_metadata() {
    use crate::tool_composition::background::{Launch, Owner, Work};
    use std::sync::atomic::AtomicBool;

    let (state, session, snapshot) = setup().await;
    let router = app(state.clone());
    let collection = format!("/v2/sessions/{}/compose-jobs", session.id);
    let other: SessionInfo = response_json(
        router.clone().oneshot(request(
            Method::POST,
            &format!("/v2/sessions?directory={}", session.directory),
            Some(json!({})),
        )).await.unwrap(),
    ).await;

    let empty = router.clone().oneshot(request(Method::GET, &collection, None)).await.unwrap();
    assert_eq!(empty.headers()[axum::http::header::CACHE_CONTROL], "no-store");
    assert!(response_json::<Vec<Value>>(empty).await.is_empty());

    let directory = crate::workspace_runtime::canonical_location(&session.directory);
    let ack = Launch {
        owner: Owner::new(&state, &session, directory.to_str().unwrap()).unwrap(),
        message: Id::ascending(IdKind::Message),
        model: "stub".into(),
        permissions: allow(),
        snapshot,
        work: Work::Start { code: "return 'private result';".into(), input: None, durable: false, wait: None },
    }.start(&state, "", &AtomicBool::new(false), |_| Ok(())).await.unwrap();
    let ack: Value = serde_json::from_str(&ack.output).unwrap();
    let job_url = ack["url"].as_str().unwrap();
    let job: Value = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let response = router.clone().oneshot(request(Method::GET, job_url, None)).await.unwrap();
            let job: Value = response_json(response).await;
            if job.get("finishedAt").is_some() {
                break job;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await.unwrap();
    assert_eq!(job["status"], "completed", "{job}");
    assert!(job["result"]["output"].as_str().unwrap().contains("private result"));

    let response = router.clone().oneshot(request(Method::GET, &collection, None)).await.unwrap();
    assert_eq!(response.headers()[axum::http::header::CACHE_CONTROL], "no-store");
    assert_eq!(response_json::<Value>(response).await, json!([{
        "jobId": ack["jobId"], "status": "completed",
        "startedAt": job["startedAt"], "finishedAt": job["finishedAt"],
    }]));

    let other_collection = format!("/v2/sessions/{}/compose-jobs", other.id);
    let response = router.oneshot(request(Method::GET, &other_collection, None)).await.unwrap();
    assert!(response_json::<Vec<Value>>(response).await.is_empty());
}

#[tokio::test]
async fn background_wait_checkpoint_resumes_the_original_wait_after_reopen() {
    use crate::{state::composition_wait as wait, tool_composition::{CallScope, ProgressSink}};
    use neoism_agent_core::UserModel;

    async fn turn(state: &AppState, session: &SessionInfo) -> (Id, CallScope) {
        let (message, id, part) = live_parent(session);
        let run = crate::session_run::start_session_run(state, &session.id).await.unwrap_or_else(|_| panic!("fresh run"));
        let prompt = serde_json::from_value(json!({"messageId": id, "parts": [{"type":"text", "text":"fixture"}]})).unwrap();
        state.claim_prompt_run(session.id.as_str(), &run.id, &prompt).await.unwrap();
        (id, CallScope {
            interactive_run: Some(run.id.clone()),
            interactive_model: Some(UserModel { provider_id: "neoism".into(), model_id: "stub".into(), connection_id: None, variant: None }),
            progress: Some(ProgressSink { message, part_id: part.to_string() }),
            ..Default::default()
        })
    }

    async fn outcome(router: &axum::Router, ack: &Value) -> Value {
        tokio::time::timeout(Duration::from_secs(20), async {
            loop {
                let status: Value = response_json(router.clone().oneshot(request(Method::GET, ack["url"].as_str().unwrap(), None)).await.unwrap()).await;
                if status.get("finishedAt").is_some() { return status; }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }).await.unwrap()
    }

    let (state, mut session, snapshot) = setup().await;
    let grants = vec![
        PermissionRule { permission: "compose_background".into(), pattern: "local_interactive".into(), action: PermissionAction::Allow },
        PermissionRule { permission: wait::NAME.into(), pattern: "local_deadline".into(), action: PermissionAction::Allow },
    ];
    session.permission = Some(grants.clone());
    state.inner.store.update_session(&session).await.unwrap();
    let mut rules = allow();
    rules.extend(grants);
    let (message, scope) = turn(&state, &session).await;
    let start = |input: Value| crate::tool_runtime::execute_tool_call_scoped(
        &state, &session.id, &message, &session.directory, rules.clone(), "wait-start", "compose", input, snapshot.clone(), scope.clone(),
    );
    let router = app(state.clone());
    let rejected = start(json!({"backgroundWait":true, "code":"return await tools.neoism.read({filePath:'target.txt'});"})).await.unwrap();
    let rejected = outcome(&router, &serde_json::from_str(&rejected.output).unwrap()).await;
    assert_eq!(rejected["status"], "error", "{rejected}");
    let legacy = start(json!({"background":true,"durable":true,"code":"suspend();"})).await.unwrap();
    let legacy = outcome(&router, &serde_json::from_str(&legacy.output).unwrap()).await;
    let legacy_id = legacy["checkpointId"].as_str().unwrap();

    let deadline = crate::now_millis() + 12_000;
    let started = start(json!({"backgroundWait":true,"input":deadline,
        "code":"return await tools.neoism.durable_wait_until({deadlineMs:input});"})).await.unwrap();
    let started: Value = serde_json::from_str(&started.output).unwrap();
    let operation = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Some(id) = wait::first_id(&state, &session.id).await { break id; }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }).await.unwrap();
    let pause = router.clone().oneshot(request(Method::POST, started["pauseUrl"].as_str().unwrap(), None)).await.unwrap();
    assert_eq!(pause.status(), StatusCode::NO_CONTENT);
    let suspended = outcome(&router, &started).await;
    assert_eq!(suspended["status"], "suspended", "{suspended}");
    let id = suspended["checkpointId"].as_str().unwrap();
    assert!(start(json!({"backgroundWait":true,"resume":id})).await.unwrap_err().contains("from this turn"));
    crate::session_run::finish_session_run(&state, session.id.as_str(), scope.interactive_run.as_deref().unwrap()).await;
    drop(router);
    drop(state);

    let state = AppState::open_database(std::path::Path::new(&session.directory).join("agent.sqlite3")).await.unwrap();
    let snapshot = state.workspace_runtime(&session.directory).await.unwrap().snapshot();
    let (message, scope) = turn(&state, &session).await;
    let resume = |input: Value, rules: Vec<PermissionRule>, scope: CallScope| crate::tool_runtime::execute_tool_call_scoped(
        &state, &session.id, &message, &session.directory, rules, "wait-resume", "compose", input, snapshot.clone(), scope,
    );
    let narrow = json!({"backgroundWait":true,"resume":id});
    assert!(resume(json!({"resume":id}), rules.clone(), scope.clone()).await.unwrap_err().contains("checkpoint unavailable"));
    assert!(resume(json!({"backgroundWait":true,"resume":legacy_id}), rules.clone(), scope.clone()).await.unwrap_err().contains("unavailable"));
    assert!(resume(narrow.clone(), rules.clone(), CallScope::default()).await.unwrap_err().contains("active interactive"));
    let mut reordered = rules.clone();
    reordered.swap(1, 2);
    assert!(resume(narrow.clone(), reordered, scope.clone()).await.unwrap_err().contains("authority changed"));
    let mut other_model = scope.clone();
    other_model.interactive_model.as_mut().unwrap().connection_id = Some("different".into());
    assert!(resume(narrow.clone(), rules.clone(), other_model).await.unwrap_err().contains("authority changed"));
    let router = app(state.clone());
    let checkpoints = format!("/v2/sessions/{}/compose-checkpoints", session.id);
    let listed: Vec<String> = response_json(router.clone().oneshot(request(Method::GET, &checkpoints, None)).await.unwrap()).await;
    assert!(listed.iter().any(|entry| entry == id));

    let resumed = resume(narrow.clone(), rules.clone(), scope.clone()).await.unwrap();
    let resumed = outcome(&router, &serde_json::from_str(&resumed.output).unwrap()).await;
    assert_eq!(resumed["status"], "completed", "{resumed}");
    let output: Value = serde_json::from_str(resumed["result"]["output"].as_str().unwrap()).unwrap();
    assert_eq!(output["value"]["operationId"], operation);
    assert_eq!(output["value"]["deadlineMs"].as_f64(), Some(deadline as f64));
    assert!(resume(narrow, rules, scope).await.unwrap_err().contains("already claimed"));
    let listed: Vec<String> = response_json(router.oneshot(request(Method::GET, &checkpoints, None)).await.unwrap()).await;
    assert_eq!(listed, vec![legacy_id.to_owned()]);
}
