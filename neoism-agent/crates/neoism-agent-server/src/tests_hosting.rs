use super::*;

#[cfg(unix)]
#[tokio::test]
async fn local_workflow_draft_is_scoped_paused_and_create_only() {
    use neoism_agent_service_api::daemon_credential::{issue, DaemonCredentialClaims, LOCAL_PROMPT_WORKFLOW_PATH, LOCAL_WORKFLOW_CATALOG_PATH};
    use std::{fs, os::unix::fs::symlink};
    let _guard = env_lock();
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let workspace = root.join("workspace");
    let outside = root.join("outside");
    fs::create_dir(&workspace).unwrap();
    fs::create_dir(&outside).unwrap();
    let previous = std::env::var_os("NEOISM_DAEMON_TOKEN");
    std::env::set_var("NEOISM_DAEMON_TOKEN", "draft-test-key");
    let state = AppState::open_database(root.join("agent.db")).await.unwrap();
    match previous {
        Some(value) => std::env::set_var("NEOISM_DAEMON_TOKEN", value),
        None => std::env::remove_var("NEOISM_DAEMON_TOKEN"),
    }
    let router = app(state.clone());
    let now = (now_millis() / 1000) as i64;
    let path = workspace.to_str().unwrap();
    let sign = |claims| issue(&claims, b"draft-test-key").unwrap();
    let manage = sign(DaemonCredentialClaims::local_prompt_workflow("workspace", path.into(), now, 60).unwrap());
    let read = sign(DaemonCredentialClaims::local_workflow_catalog("workspace", path.into(), now, 60).unwrap());
    let send = |token: &str, body: Option<Value>| {
        let mut req = match body {
            Some(body) => request(Method::POST, LOCAL_PROMPT_WORKFLOW_PATH, Some(body)),
            None => request(Method::GET, LOCAL_WORKFLOW_CATALOG_PATH, None),
        };
        for (key, value) in [("authorization", format!("Bearer {token}")), ("x-neoism-directory", path.into()), ("x-neoism-workspace-id", "workspace".into())] {
            req.headers_mut().insert(key, value.parse().unwrap());
        }
        router.clone().oneshot(req)
    };
    let prompt = json!({"operation":"draft", "definition":{
        "id":"review", "name":"Review", "prompt":"Review changes", "schedule":{"frequency":"daily", "time":"09:00"}
    }});
    let post = |body: Value| send(&manage, Some(body));
    assert_eq!(send(&read, Some(prompt.clone())).await.unwrap().status(), StatusCode::FORBIDDEN);
    for (key, value) in [
        ("active", json!(true)), ("id", json!("../escape")), ("directory", json!(outside)),
        ("permissions", json!({"bash":"allow"})), ("prompt", json!("")),
        ("schedule", json!({"frequency":"event","time":"09:00"})), ("approval", json!(true)),
    ] {
        let mut invalid = prompt.clone();
        invalid["definition"][key] = value;
        assert_eq!(post(invalid).await.unwrap().status(), StatusCode::BAD_REQUEST, "{key}");
    }
    let mut extra = prompt.clone();
    extra["source"] = json!(outside);
    assert_eq!(post(extra).await.unwrap().status(), StatusCode::BAD_REQUEST);
    let config = workspace.join(".neoism");
    let sources = config.join("workflows");
    symlink(&outside, &config).unwrap();
    assert_eq!(post(prompt.clone()).await.unwrap().status(), StatusCode::CONFLICT);
    assert!(!outside.join("workflows").exists());
    fs::remove_file(&config).unwrap();
    fs::create_dir(&config).unwrap();
    symlink(&outside, &sources).unwrap();
    assert_eq!(post(prompt.clone()).await.unwrap().status(), StatusCode::CONFLICT);
    assert!(!outside.join("review.md").exists());
    fs::remove_file(&sources).unwrap();
    fs::remove_dir(&config).unwrap();

    let mut event = prompt.clone();
    event["definition"]["id"] = json!("notice");
    event["definition"]["schedule"] = json!({"frequency":"event"});
    let direct = |id: &str, action: Value| {
        let mut body = prompt.clone();
        body["definition"]["id"] = json!(id);
        body["definition"]["prompt"] = json!("");
        body["definition"]["action"] = action;
        body
    };
    let shell = direct("shell", json!({"kind":"shell","command":"pwd"}));
    let code = direct("code", json!({"kind":"compose","code":"return 1;","toolIds":["docs"]}));
    let mut invalid = shell.clone();
    invalid["definition"]["schedule"] = json!({"frequency":"event"});
    assert_eq!(post(invalid).await.unwrap().status(), StatusCode::BAD_REQUEST);
    for mut body in [event.clone(), shell.clone(), code.clone()] {
        body["definition"]["conversation"] = json!({"sessionId":"ses_test"});
        assert_eq!(post(body).await.unwrap().status(), StatusCode::BAD_REQUEST);
    }
    for body in [prompt.clone(), event, shell, code] {
        let response = post(body.clone()).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK, "{body}");
        let result: Value = response_json(response).await;
        assert_eq!(result, json!({"id":body["definition"]["id"]}));
    }
    let catalog: Value = response_json(send(&read, None).await.unwrap()).await;
    let workflows = catalog["workflows"].as_array().unwrap();
    // Direct actions remain invisible to the prompt-only read credential.
    assert_eq!(workflows.len(), 2);
    assert_eq!(catalog["diagnostics"], json!([]));
    for id in ["shell", "code"] {
        let path = sources.join(format!("{id}.md"));
        let raw = fs::read_to_string(&path).unwrap();
        assert!(raw.contains("active: false"));
        let mut update = json!({"operation":"update", "id":id, "source":path, "revision":"sha256:test", "origin":null, "definition":prompt["definition"]});
        update["definition"]["id"] = json!(id);
        assert_eq!(post(update).await.unwrap().status(), StatusCode::NOT_FOUND);
        assert_eq!(fs::read_to_string(path).unwrap(), raw);
    }
    for entry in workflows {
        assert_eq!(entry["definition"]["active"], false);
        assert_eq!(entry["active"], false);
    }
    assert!(state.inner.store.list_workflows().await.unwrap().is_empty());
    assert!(crate::workflow::local_prompt_source(&state, workspace.clone(), "shell").await.is_err());
    let file = sources.join("review.md");
    let original = fs::read(&file).unwrap();
    let mut changed = prompt.clone();
    changed["definition"]["prompt"] = json!("replace");
    assert_eq!(post(changed.clone()).await.unwrap().status(), StatusCode::CONFLICT);
    assert_eq!(fs::read(&file).unwrap(), original);
    let other = workspace.join(".agent/workflow");
    fs::create_dir_all(&other).unwrap();
    fs::rename(&file, other.join("different.md")).unwrap();
    assert_eq!(post(changed.clone()).await.unwrap().status(), StatusCode::CONFLICT);
    fs::remove_file(other.join("different.md")).unwrap();
    symlink(outside.join("missing"), &file).unwrap();
    assert_eq!(post(changed).await.unwrap().status(), StatusCode::CONFLICT);
    assert!(file.is_symlink() && !outside.join("missing").exists());
}

#[cfg(unix)]
#[tokio::test]
async fn local_workflow_update_preserves_identity_and_fences_activation() {
    use neoism_agent_service_api::daemon_credential::{issue, DaemonCredentialClaims, LOCAL_PROMPT_WORKFLOW_PATH};
    use std::{fs, os::unix::fs::{symlink, MetadataExt, PermissionsExt}};
    let _guard = env_lock();
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let workspace = root.join("workspace");
    let sources = workspace.join(".agent/workflow");
    fs::create_dir_all(&sources).unwrap();
    let file = sources.join("different.md");
    let raw = "---\nid: review\nname: Review\nagent: reviewer\npermissions:\n  bash: deny\nschedule:\n  frequency: daily\n  time: '09:00'\n---\nReview changes\n";
    fs::write(&file, raw).unwrap();
    fs::set_permissions(&file, fs::Permissions::from_mode(0o640)).unwrap();
    let original = file.metadata().unwrap();
    let previous = std::env::var_os("NEOISM_DAEMON_TOKEN");
    std::env::set_var("NEOISM_DAEMON_TOKEN", "update-test-key");
    let state = AppState::open_database(root.join("agent.db")).await.unwrap();
    match previous {
        Some(value) => std::env::set_var("NEOISM_DAEMON_TOKEN", value),
        None => std::env::remove_var("NEOISM_DAEMON_TOKEN"),
    }
    let router = app(state.clone());
    let path = workspace.to_str().unwrap();
    let claims = DaemonCredentialClaims::local_prompt_workflow("workspace", path.into(), (now_millis() / 1000) as i64, 60).unwrap();
    let token = issue(&claims, b"update-test-key").unwrap();
    let post = |body: Value| {
        let mut req = request(Method::POST, LOCAL_PROMPT_WORKFLOW_PATH, Some(body));
        for (key, value) in [("authorization", format!("Bearer {token}")), ("x-neoism-directory", path.into()), ("x-neoism-workspace-id", "workspace".into())] {
            req.headers_mut().insert(key, value.parse().unwrap());
        }
        router.clone().oneshot(req)
    };
    for mode in [0o440, 0o1640, 0o640] {
        fs::set_permissions(&file, fs::Permissions::from_mode(mode)).unwrap();
        let catalog = crate::workflow::local_workspace_catalog(&state, workspace.clone()).await.unwrap();
        let row = &catalog["workflows"][0];
        assert_eq!(row["canEdit"], mode == 0o640);
        if mode != 0o640 {
            let mut cmd = json!({"operation":"delete","id":"review","source":file,"revision":format!("sha256:{}",row["sourceHash"].as_str().unwrap()),"origin":row["sourceOrigin"]});
            assert_eq!(post(cmd.clone()).await.unwrap().status(), StatusCode::FORBIDDEN);
            cmd["operation"] = json!("update");
            cmd["definition"] = json!({"id":"review","name":"Edited","prompt":"Changed","schedule":{"frequency":"daily"}});
            assert_eq!(post(cmd).await.unwrap().status(), StatusCode::FORBIDDEN);
            assert_eq!(fs::read_to_string(&file).unwrap(), raw);
        }
    }
    let source = crate::workflow::local_prompt_source(&state, workspace.clone(), "review").await.unwrap();
    let mut update = json!({"operation":"activate","id":"review","source":file,"revision":format!("sha256:{}",source.source_hash),"origin":source.local_origin});
    assert_eq!(post(update.clone()).await.unwrap().status(), StatusCode::OK);
    let id = crate::workflow::activation_id(path, "review");
    let epoch = state.inner.store.rune_prompt_pin(&id).await.unwrap().unwrap().0;
    update["operation"] = json!("update");
    update["definition"] = json!({"id":"review","name":"Edited","prompt":"New prompt","schedule":{"frequency":"daily","time":"10:00"}});
    for (key, value) in [("source", json!(root.join("other.md"))), ("revision", json!("sha256:bad")), ("origin", Value::Null), ("origin", json!("other"))] {
        let mut bad = update.clone();
        bad[key] = value;
        assert_eq!(post(bad).await.unwrap().status(), StatusCode::CONFLICT);
    }
    for (key, value) in [("id", json!("other")), ("prompt", json!("")), ("agent", json!("other")), ("active", json!(false)), ("action", json!({"kind":"shell","command":"pwd"}))] {
        let mut bad = update.clone();
        bad["definition"][key] = value;
        assert_eq!(post(bad).await.unwrap().status(), StatusCode::BAD_REQUEST);
    }
    assert!(state.inner.store.get_workflow(&id).await.unwrap().unwrap().active);
    assert_eq!(fs::read_to_string(&file).unwrap(), raw);
    let result: Value = response_json(post(update.clone()).await.unwrap()).await;
    assert_eq!(result, json!({"id":"review"}));
    assert_ne!(file.metadata().unwrap().ino(), original.ino());
    assert_eq!(file.metadata().unwrap().mode(), original.mode());
    let saved = crate::workflow::local_prompt_source(&state, workspace.clone(), "review").await.unwrap();
    assert_eq!(saved.source_path, source.source_path);
    let def = json!(saved.definition);
    assert_eq!(def["agent"], "reviewer");
    assert_eq!(def["permissions"]["bash"], "deny");
    assert_eq!(def["name"], "Edited");
    assert_eq!(def["prompt"], "New prompt");
    assert_eq!(def["schedule"]["time"], "10:00");
    assert_eq!(def["active"], false);
    let prior = state.inner.store.get_workflow(&id).await.unwrap().unwrap();
    assert!(!prior.active && prior.last_scheduled_at.is_none());
    assert_eq!(prior.source_hash, saved.source_hash);
    assert!(state.inner.store.rune_prompt_pin(&id).await.unwrap().unwrap().0 > epoch);
    assert_eq!(post(update.clone()).await.unwrap().status(), StatusCode::CONFLICT);
    update["revision"] = json!(format!("sha256:{}",saved.source_hash));
    update["origin"] = json!(saved.local_origin);
    update["definition"]["name"] = json!("Edited twice");
    assert_eq!(post(update.clone()).await.unwrap().status(), StatusCode::OK);
    let twice = crate::workflow::local_prompt_source(&state, workspace.clone(), "review").await.unwrap();
    assert_ne!(twice.source_hash, saved.source_hash);
    assert_eq!(state.inner.store.get_workflow(&id).await.unwrap().unwrap().source_hash, twice.source_hash);
    assert_eq!(json!(twice.definition)["permissions"]["bash"], "deny");
    update["revision"] = json!(format!("sha256:{}", twice.source_hash));
    update["origin"] = json!(twice.local_origin);
    let mut delete = json!({"operation":"delete","id":"review","source":file,"revision":update["revision"],"origin":update["origin"]});
    let outside = root.join("outside.md");
    fs::rename(&file, &outside).unwrap();
    let contents = fs::read(&outside).unwrap();
    fs::write(&file, &contents).unwrap();
    assert_eq!(post(update.clone()).await.unwrap().status(), StatusCode::CONFLICT);
    assert_eq!(post(delete.clone()).await.unwrap().status(), StatusCode::CONFLICT);
    fs::remove_file(&file).unwrap();
    symlink(&outside, &file).unwrap();
    assert_eq!(post(update).await.unwrap().status(), StatusCode::NOT_FOUND);
    assert_eq!(post(delete.clone()).await.unwrap().status(), StatusCode::NOT_FOUND);
    assert!(file.is_symlink());
    fs::remove_file(&file).unwrap();
    fs::hard_link(&outside, &file).unwrap();
    assert_eq!(post(delete.clone()).await.unwrap().status(), StatusCode::NOT_FOUND);
    fs::remove_file(&file).unwrap();
    fs::write(&file, &contents).unwrap();
    let current = crate::workflow::local_prompt_source(&state, workspace.clone(), "review").await.unwrap();
    delete["origin"] = json!(current.local_origin);
    let mut activate = delete.clone();
    activate["operation"] = json!("activate");
    assert_eq!(post(activate).await.unwrap().status(), StatusCode::OK);
    let active = state.inner.store.get_workflow(&id).await.unwrap().unwrap();
    let run = crate::workflow::claim_manual_run_with_trigger(&state, &active, "rune-manual").await.unwrap();
    let epoch = state.inner.store.rune_prompt_pin(&id).await.unwrap().unwrap().0;
    for (key, value) in [("source", json!(outside)), ("revision", json!("sha256:bad")), ("origin", Value::Null)] {
        let mut bad = delete.clone();
        bad[key] = value;
        assert_eq!(post(bad).await.unwrap().status(), StatusCode::CONFLICT);
    }
    assert!(state.inner.store.get_workflow(&id).await.unwrap().unwrap().active);
    assert_eq!(fs::read(&file).unwrap(), contents);
    let sibling = sources.join("notes.txt");
    fs::write(&sibling, "keep").unwrap();
    let result: Value = response_json(post(delete.clone()).await.unwrap()).await;
    assert_eq!(result, json!({"id":"review","deleted":true}));
    assert!(!file.exists());
    assert!(!state.inner.store.get_workflow(&id).await.unwrap().unwrap().active);
    assert!(state.inner.store.rune_prompt_pin(&id).await.unwrap().unwrap().0 > epoch);
    assert_eq!(state.inner.store.list_workflow_runs(&id, 50).await.unwrap()[0].id, run.id);
    assert_eq!(post(delete).await.unwrap().status(), StatusCode::NOT_FOUND);
    assert_eq!(fs::read_to_string(sibling).unwrap(), "keep");
    assert_eq!(fs::read(outside).unwrap(), contents);
}

#[cfg(unix)]
#[tokio::test]
async fn local_workflow_catalog_is_exact_signed_and_read_only() {
    use neoism_agent_service_api::daemon_credential::{issue, DaemonCredentialClaims, LOCAL_WORKFLOW_CATALOG_PATH as PATH};
    let _guard = env_lock();
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let workspace = root.join("workspace");
    let other = root.join("other");
    let sources = workspace.join(".agent/workflows");
    std::fs::create_dir_all(&sources).unwrap();
    std::fs::create_dir_all(&other).unwrap();
    let write = |path: &std::path::Path, id: &str| std::fs::write(path, format!("---\nid: {id}\nname: Test\nactive: true\nschedule:\n  frequency: daily\n  time: '09:00'\n---\nTest prompt\n")).unwrap();
    write(&sources.join("local.md"), "local-only");
    write(&other.join("secret.md"), "outside-secret");
    std::os::unix::fs::symlink(other.join("secret.md"), sources.join("linked.md")).unwrap();
    std::fs::hard_link(other.join("secret.md"), sources.join("hard-linked.md")).unwrap();
    let previous = std::env::var_os("NEOISM_DAEMON_TOKEN");
    std::env::set_var("NEOISM_DAEMON_TOKEN", "catalog-test-key");
    let state = AppState::open_database(root.join("agent.db")).await.unwrap();
    match previous {
        Some(value) => std::env::set_var("NEOISM_DAEMON_TOKEN", value),
        None => std::env::remove_var("NEOISM_DAEMON_TOKEN"),
    }
    let now = (now_millis() / 1000) as i64;
    let workspace_path = workspace.to_str().unwrap();
    let sign = |claims| issue(&claims, b"catalog-test-key").unwrap();
    let capability = sign(DaemonCredentialClaims::local_workflow_catalog("workspace", workspace_path.into(), now, 60).unwrap());
    let management = sign(DaemonCredentialClaims::local_prompt_workflow("workspace", workspace_path.into(), now, 60).unwrap());
    let legacy = sign(DaemonCredentialClaims::new("legacy", "workspace", "local", vec![workspace_path.into()], false, now, 60).unwrap());
    let hosted = sign(DaemonCredentialClaims::new("device:guest", "workspace", "workspace:workspace", vec![workspace_path.into()], true, now, 60).unwrap());
    let system = sign(DaemonCredentialClaims::system_workflow(now, 60).unwrap());
    let router = app(state.clone());
    let send = |token: &str, path: &str, method: Method, directory: &str, id: &str| {
        let mut req = request(method, path, None);
        for (key, value) in [("authorization", format!("Bearer {token}")), ("x-neoism-directory", directory.into()), ("x-neoism-workspace-id", id.into())] {
            req.headers_mut().insert(key, value.parse().unwrap());
        }
        router.clone().oneshot(req)
    };
    let allowed = send(&capability, PATH, Method::GET, workspace_path, "workspace").await.unwrap();
    assert_eq!(allowed.status(), StatusCode::OK);
    let catalog: Value = response_json(allowed).await;
    assert_eq!(catalog["workflows"].as_array().unwrap().len(), 1);
    assert_eq!(catalog["workflows"][0]["definition"]["id"], "local-only");
    assert_eq!(catalog["workflows"][0]["writable"], false);
    assert!(state.inner.store.list_workflows().await.unwrap().is_empty(), "a catalog read must not activate definitions");
    let child = workspace.join(".agent");
    let alias = workspace.join("..").join("workspace");
    for (token, path, method, directory, id) in [
        (&legacy, PATH, Method::GET, workspace_path, "workspace"),
        (&hosted, PATH, Method::GET, workspace_path, "workspace"),
        (&system, PATH, Method::GET, workspace_path, "workspace"),
        (&capability, PATH, Method::POST, workspace_path, "workspace"),
        (&capability, PATH, Method::HEAD, workspace_path, "workspace"),
        (&capability, PATH, Method::GET, workspace_path, "wrong"),
        (&capability, PATH, Method::GET, child.to_str().unwrap(), "workspace"),
        (&capability, PATH, Method::GET, alias.to_str().unwrap(), "workspace"),
        (&capability, PATH, Method::GET, other.to_str().unwrap(), "workspace"),
        (&capability, "/v2/plugins/dev.neoism.workflows/local-catalog?scope=installation", Method::GET, workspace_path, "workspace"),
        (&capability, "/v2/plugins/dev.neoism.workflows", Method::GET, workspace_path, "workspace"),
        (&capability, "/v2/plugins/dev.neoism.workflows/local-only/run", Method::POST, workspace_path, "workspace"),
        (&hosted, "/v2/plugins/dev.neoism.workflows", Method::GET, workspace_path, "workspace"),
    ] {
        let response = send(token, path, method.clone(), directory, id).await.unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN, "{method} {path}");
    }
    use neoism_agent_service_api::daemon_credential::LOCAL_PROMPT_WORKFLOW_PATH as MANAGE;
    let command = |token: &str, body: Value| {
        let mut req = request(Method::POST, MANAGE, Some(body));
        for (key, value) in [("authorization", format!("Bearer {token}")), ("x-neoism-directory", workspace_path.into()), ("x-neoism-workspace-id", "workspace".into())] {
            req.headers_mut().insert(key, value.parse().unwrap());
        }
        router.clone().oneshot(req)
    };
    let current = format!("sha256:{}", catalog["workflows"][0]["sourceHash"].as_str().unwrap());
    let source = sources.join("local.md");
    let data = |operation: &str, revision: &str, path: &std::path::Path| json!({"operation": operation, "revision": revision, "source": path, "id": "local-only"});
    for token in [&legacy, &hosted, &capability, &system] {
        assert_eq!(command(token, data("history", &current, &source)).await.unwrap().status(), StatusCode::FORBIDDEN);
        assert_eq!(command(token, data("delete", &current, &source)).await.unwrap().status(), StatusCode::FORBIDDEN);
    }
    assert_eq!(send(&management, PATH, Method::GET, workspace_path, "workspace").await.unwrap().status(), StatusCode::FORBIDDEN);
    let history = command(&management, data("history", &current, &source)).await.unwrap();
    assert_eq!(history.status(), StatusCode::OK);
    let history: Value = response_json(history).await;
    assert_eq!(history, json!({"runs": []}));
    let opened = command(&management, data("source", &current, &source)).await.unwrap();
    assert_eq!(opened.status(), StatusCode::OK);
    let opened: Value = response_json(opened).await;
    assert_eq!(opened["path"], ".agent/workflows/local.md");
    for operation in ["pause", "run", "delete"] {
        assert_eq!(command(&management, data(operation, "sha256:stale", &source)).await.unwrap().status(), StatusCode::CONFLICT);
        assert_eq!(command(&management, data(operation, &current, &other.join("secret.md"))).await.unwrap().status(), StatusCode::CONFLICT);
    }
    let source = crate::workflow::local_prompt_source(&state, workspace.clone(), "local-only").await.unwrap();
    let activation = crate::workflow::activation_id(workspace_path, "local-only");
    let projection = crate::workflow::WorkflowProjection {
        activation_id: activation.clone(), workflow_id: "local-only".into(), workspace_root: workspace_path.into(),
        source_path: source.source_path.clone(), source_hash: source.source_hash, definition: source.definition,
        active: true, activated_at: now_millis(), last_scheduled_at: None, updated: now_millis(),
    };
    state.inner.store.upsert_workflow(&projection).await.unwrap();
    let source = std::path::Path::new(&projection.source_path);
    assert_eq!(command(&management, data("pause", &current, source)).await.unwrap().status(), StatusCode::OK);
    assert!(!state.inner.store.get_workflow(&activation).await.unwrap().unwrap().active);
}

#[tokio::test]
async fn system_workflow_machine_catalog_without_adoption_and_guest_isolation() {
    let _guard = env_lock();
    let dir = std::env::temp_dir().join(format!(
        "system-workflow-{}",
        neoism_agent_core::new_session_id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let previous = std::env::var_os("NEOISM_DAEMON_TOKEN");
    std::env::set_var("NEOISM_DAEMON_TOKEN", "system-test-key");
    let state = AppState::open_database(dir.join("agent.db")).await.unwrap();
    match previous {
        Some(value) => std::env::set_var("NEOISM_DAEMON_TOKEN", value),
        None => std::env::remove_var("NEOISM_DAEMON_TOKEN"),
    }
    let mut local =
        store_test_session(&neoism_agent_core::new_session_id(), now_millis());
    local.directory = dir.to_string_lossy().into_owned();
    let mut foreign =
        store_test_session(&neoism_agent_core::new_session_id(), now_millis());
    foreign.directory = dir.join("other-project").to_string_lossy().into_owned();
    std::fs::create_dir_all(&foreign.directory).unwrap();
    foreign.extra.insert(
        crate::caller::TENANT_EXTRA_KEY.into(),
        json!("workspace:other"),
    );
    for session in [&local, &foreign] {
        state.inner.store.insert_session(session).await.unwrap();
        let message = store_test_message(&session.id, now_millis(), "machine history");
        state
            .inner
            .store
            .append_message(session.id.as_str(), &message)
            .await
            .unwrap();
    }
    // Production listen starts the catalog backfill; a bare test router does not.
    state.start_session_list_backfill();
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        while !state.inner.store.session_list_index_ready().await.unwrap() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("system workflow catalog index ready");
    let now = (now_millis() / 1000) as i64;
    let system = neoism_agent_service_api::daemon_credential::issue(
        &neoism_agent_service_api::daemon_credential::DaemonCredentialClaims::system_workflow(now, 60).unwrap(),
        b"system-test-key",
    ).unwrap();
    let guest = neoism_agent_service_api::daemon_credential::issue(
        &neoism_agent_service_api::daemon_credential::DaemonCredentialClaims::new(
            "device:visitor",
            "visitor",
            "workspace:visitor",
            vec![dir.to_string_lossy().into_owned()],
            true,
            now,
            60,
        )
        .unwrap(),
        b"system-test-key",
    )
    .unwrap();
    let signed = |token: &str, method: Method, path: &str, body: Option<Value>| {
        let mut req = request(method, path, body);
        req.headers_mut()
            .insert("authorization", format!("Bearer {token}").parse().unwrap());
        req
    };
    let app = app(state.clone());
    let listed = app
        .clone()
        .oneshot(signed(
            &system,
            Method::GET,
            "/v2/sessions?roots=true",
            None,
        ))
        .await
        .unwrap();
    assert_eq!(listed.status(), StatusCode::OK);
    let listed: Value = response_json(listed).await;
    let listed_text = listed.to_string();
    assert!(listed_text.contains(local.id.as_str()));
    assert!(listed_text.contains(foreign.id.as_str()));
    for path in [
        "/v2/config/defaults",
        "/v2/skills",
        "/v2/plugins/dev.neoism.mcp/catalog",
    ] {
        let path = format!("{path}?directory={}", std::env::temp_dir().to_string_lossy());
        let response = app.clone().oneshot(signed(&system, Method::GET, &path, None)).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK, "{path}");
        let denied = app.clone().oneshot(signed(&guest, Method::GET, &path, None)).await.unwrap();
        assert_eq!(denied.status(), StatusCode::FORBIDDEN, "{path}");
    }
    for path in [
        "/v2/providers",
        "/v2/providers/configured",
        "/v2/agents",
        "/v2/commands",
        "/v2/sessions/status",
    ] {
        let response = app
            .clone()
            .oneshot(signed(&system, Method::GET, path, None))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK, "{path}");
    }
    let projects = app
        .clone()
        .oneshot(signed(&system, Method::GET, "/v2/session-projects", None))
        .await
        .unwrap();
    assert_eq!(projects.status(), StatusCode::OK);
    let projects: Value = response_json(projects).await;
    assert!(projects["items"]
        .as_array()
        .unwrap()
        .iter()
        .any(|v| v["directory"] == local.directory));
    assert!(projects["items"]
        .as_array()
        .unwrap()
        .iter()
        .any(|v| v["directory"] == foreign.directory));
    for session in [&local, &foreign] {
        for path in [
            format!("/v2/sessions/{}", session.id),
            format!("/v2/sessions/{}/messages", session.id),
            format!("/v2/plugins/dev.neoism.goals/{}", session.id),
            format!("/v2/plugins/dev.neoism.subagents/sessions/{}/tasks", session.id),
        ] {
            assert_eq!(
                app.clone()
                    .oneshot(signed(&system, Method::GET, &path, None))
                    .await
                    .unwrap()
                    .status(),
                StatusCode::OK
            );
            let denied = app
                .clone()
                .oneshot(signed(&guest, Method::GET, &path, None))
                .await
                .unwrap();
            if path.ends_with("/tasks") && denied.status() == StatusCode::BAD_REQUEST {
                // Without a matching scoped plugin route, the hosted request
                // must fail the directory-scope guard before dispatch.
                let body = axum::body::to_bytes(denied.into_body(), 16 * 1024).await.unwrap();
                let denied: Value = serde_json::from_slice(&body).unwrap();
                assert_eq!(denied["code"], "auth.directory_scope_required", "{path}");
            } else {
                assert!(matches!(
                    denied.status(),
                    StatusCode::NOT_FOUND | StatusCode::FORBIDDEN
                ), "guest request to {path} returned {}", denied.status());
            }
        }
    }
    let created = app
        .clone()
        .oneshot(signed(
            &system,
            Method::POST,
            &format!("/v2/sessions?directory={}", dir.to_string_lossy()),
            Some(json!({"title":"remote UI chat"})),
        ))
        .await
        .unwrap();
    assert_eq!(created.status(), StatusCode::OK);
    let created: Value = response_json(created).await;
    assert!(created["workspaceID"].is_null());
    assert_eq!(
        app.clone()
            .oneshot(signed(
                &system,
                Method::GET,
                &format!("/v2/directories?path={}", dir.to_string_lossy()),
                None
            ))
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    for (method, path) in [
        (Method::GET, "/v2/config"),
        (Method::GET, "/v2/management/agents"),
        (Method::POST, "/v2/hosting/associate"),
        (Method::GET, "/v2/providers/openai/auth"),
        (Method::POST, "/v2/providers/openai/oauth/authorize"),
        (Method::POST, "/v2/plugins/dev.neoism.mcp/catalog"),
        (
            Method::GET,
            "/v2/plugins/dev.neoism.mcp/test/auth/callback?state=spoof",
        ),
    ] {
        assert_eq!(
            app.clone()
                .oneshot(signed(&system, method, path, None))
                .await
                .unwrap()
                .status(),
            StatusCode::FORBIDDEN,
            "{path}"
        );
    }
    // Catalog reads must not mutate/adopt pre-existing local history.
    assert_eq!(
        crate::caller::session_tenant(
            &state
                .inner
                .store
                .get_session(local.id.as_str())
                .await
                .unwrap()
                .unwrap()
        ),
        "local"
    );
    std::fs::remove_dir_all(dir).ok();
}

#[tokio::test]
async fn hosting_http_requires_operator_and_guests_read_same_history() {
    let _guard = env_lock();
    let dir = std::env::temp_dir().join(format!(
        "agent-host-http-{}",
        neoism_agent_core::new_session_id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let previous = std::env::var_os("NEOISM_DAEMON_TOKEN");
    std::env::set_var("NEOISM_DAEMON_TOKEN", "hosting-test-signing-key");
    let state = AppState::open_database(dir.join("agent.db")).await.unwrap();
    match previous {
        Some(value) => std::env::set_var("NEOISM_DAEMON_TOKEN", value),
        None => std::env::remove_var("NEOISM_DAEMON_TOKEN"),
    }
    let mut old = store_test_session(&neoism_agent_core::new_session_id(), now_millis());
    old.directory = dir.to_string_lossy().into_owned();
    state.inner.store.insert_session(&old).await.unwrap();
    let message = store_test_message(&old.id, now_millis(), "before hosting");
    state
        .inner
        .store
        .append_message(old.id.as_str(), &message)
        .await
        .unwrap();
    let artifact = neoism_agent_core::ArtifactInfo {
        id: "artifact_hosting_history".into(),
        filename: "old.txt".into(),
        media_type: "text/plain".into(),
        size: 3,
        sha256: "test".into(),
        created: now_millis(),
        session_id: Some(old.id.to_string()),
        download_url: String::new(),
    };
    state
        .inner
        .store
        .insert_artifact(&artifact, "local")
        .await
        .unwrap();
    let app = app(state.clone());
    let signed = |subject: &str, method: Method, path: &str| {
        let claims =
            neoism_agent_service_api::daemon_credential::DaemonCredentialClaims::new(
                subject,
                "http-host",
                "workspace:http-host",
                vec![dir.to_string_lossy().into_owned()],
                true,
                (now_millis() / 1000) as i64,
                60,
            )
            .unwrap();
        let token = neoism_agent_service_api::daemon_credential::issue(
            &claims,
            b"hosting-test-signing-key",
        )
        .unwrap();
        let mut req = request(method, path, None);
        req.headers_mut()
            .insert("authorization", format!("Bearer {token}").parse().unwrap());
        req.headers_mut()
            .insert("x-neoism-directory", dir.to_string_lossy().parse().unwrap());
        req
    };
    let guest_adoption = app
        .clone()
        .oneshot(signed(
            "device:guest",
            Method::POST,
            "/v2/hosting/associate",
        ))
        .await
        .unwrap();
    assert_eq!(guest_adoption.status(), StatusCode::FORBIDDEN);
    let adopted: Value = response_json(
        app.clone()
            .oneshot(signed(
                crate::hosting::HOST_ASSOCIATION_SUBJECT,
                Method::POST,
                "/v2/hosting/associate",
            ))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(adopted["workspaceId"], "http-host");
    state.start_session_list_backfill();
    tokio::time::timeout(Duration::from_secs(3), async {
        while !state.inner.store.session_list_index_ready().await.unwrap() {
            tokio::task::yield_now().await;
        }
    }).await.expect("hosted catalog index ready");
    // The guest's sidebar must discover an older shared chat, not merely be
    // able to read its history if the guest somehow already knows its ID.
    let listed = app.clone().oneshot(signed("device:guest", Method::GET, "/v2/sessions?roots=true")).await.unwrap();
    assert_eq!(listed.status(), StatusCode::OK);
    let listed: Value = response_json(listed).await;
    assert_eq!(listed["items"].as_array().unwrap().len(), 1);
    assert_eq!(listed["items"][0]["id"], old.id.as_str());
    let projects = app.clone().oneshot(signed("device:guest", Method::GET, "/v2/session-projects")).await.unwrap();
    assert_eq!(projects.status(), StatusCode::OK);
    let projects: Value = response_json(projects).await;
    assert_eq!(projects["items"][0]["directory"], old.directory);

    let mcp_catalog = app
        .clone()
        .oneshot(signed(
            "device:guest",
            Method::GET,
            "/v2/plugins/dev.neoism.mcp/catalog",
        ))
        .await
        .unwrap();
    assert_eq!(mcp_catalog.status(), StatusCode::OK);
    let mcp_catalog: Value = response_json(mcp_catalog).await;
    assert!(mcp_catalog.is_object());
    let mut child_request = signed("device:guest", Method::POST, "/v2/sessions");
    child_request
        .headers_mut()
        .insert("content-type", "application/json".parse().unwrap());
    *child_request.body_mut() = Body::from(
        json!({"parentId": old.id, "title": "continued child task"}).to_string(),
    );
    let child: SessionInfo =
        response_json(app.clone().oneshot(child_request).await.unwrap()).await;
    assert_eq!(child.parent_id, Some(old.id.clone()));
    assert_eq!(child.workspace_id.as_deref(), Some("http-host"));
    assert_eq!(
        state
            .inner
            .store
            .associate_host_directory(dir.to_str().unwrap(), "repeat-http-host")
            .await
            .unwrap(),
        "http-host"
    );
    let retrieved: neoism_agent_core::ArtifactInfo = response_json(
        app.clone()
            .oneshot(signed(
                "device:guest",
                Method::GET,
                "/v2/artifacts/artifact_hosting_history",
            ))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(retrieved.session_id, Some(old.id.to_string()));
    let attachments: Vec<neoism_agent_core::ArtifactInfo> = response_json(
        app.clone()
            .oneshot(signed(
                "device:guest",
                Method::GET,
                &format!("/v2/artifacts?sessionId={}", old.id),
            ))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(attachments.len(), 1);
    let history: neoism_agent_core::Page<MessageWithParts> = response_json(
        app.clone()
            .oneshot(signed(
                "device:guest",
                Method::GET,
                &format!("/v2/sessions/{}/messages", old.id),
            ))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(
        serde_json::to_value(history.items).unwrap(),
        json!([message])
    );

    // Joined peers must receive the same canonical history cursor as local
    // clients. Authorization remains session/workspace based on every page;
    // the cursor itself grants no access.
    let second = store_test_message(&old.id, now_millis() + 1, "after hosting");
    state
        .inner
        .store
        .append_message(old.id.as_str(), &second)
        .await
        .unwrap();
    let first_page: neoism_agent_core::Page<MessageWithParts> = response_json(
        app.clone()
            .oneshot(signed(
                "device:guest",
                Method::GET,
                &format!("/v2/sessions/{}/messages?order=desc&limit=1", old.id),
            ))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(first_page.items.len(), 1);
    assert_eq!(
        crate::message_id_of(&first_page.items[0]),
        crate::message_id_of(&second)
    );
    let cursor = first_page
        .cursor
        .next
        .expect("full page exposes an older cursor");
    let older_page: neoism_agent_core::Page<MessageWithParts> = response_json(
        app.clone()
            .oneshot(signed(
                "device:guest",
                Method::GET,
                &format!(
                    "/v2/sessions/{}/messages?order=desc&limit=1&cursor={cursor}",
                    old.id
                ),
            ))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(older_page.items.len(), 1);
    assert_eq!(
        crate::message_id_of(&older_page.items[0]),
        crate::message_id_of(&message)
    );
    let list: neoism_agent_core::Page<SessionInfo> = response_json(
        app.clone()
            .oneshot(signed("device:guest", Method::GET, "/v2/sessions"))
            .await
            .unwrap(),
    )
    .await;
    assert!(list.items.iter().any(|session| session.id == old.id));
    state.inner.store.close().await;
    let _ = std::fs::remove_dir_all(dir);
}

fn claims(
    root: &std::path::Path,
    workspace: &str,
    subject: &str,
) -> crate::caller::CallerClaims {
    crate::caller::CallerClaims {
        subject: subject.into(),
        workspace_id: Some(workspace.into()),
        tenant_id: format!("workspace:{workspace}"),
        directory_prefixes: vec![root.to_string_lossy().into_owned()],
        hosted: true,
        max_sessions: None,
        max_artifacts: None,
        max_artifact_bytes: None,
        artifact_retention_days: None,
        requests_per_minute: None,
        max_in_flight: None,
        resolved: None,
        worker: None,
    }
}

#[tokio::test]
async fn exact_directory_filters_associated_chats_before_project_page_limit() {
    use axum::extract::{Query, State};
    let dir = std::env::temp_dir().join(format!("exact-project-page-{}", neoism_agent_core::new_session_id()));
    let root = dir.join("repo");
    let nested = root.join("sub");
    std::fs::create_dir_all(&nested).unwrap();
    let path = dir.join("agent.db");
    let state = AppState::open_database(path.clone()).await.unwrap();
    state.start_session_list_backfill();
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        while !state.inner.store.session_list_index_ready().await.unwrap() {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    }).await.unwrap();
    let mut own_ids = std::collections::HashSet::new();
    let mut moved = Vec::new();
    for n in 0..12 {
        let mut session = store_test_session(&neoism_agent_core::new_session_id(), n + 1);
        session.directory = root.to_string_lossy().into_owned();
        state.inner.store.insert_session(&session).await.unwrap();
        if n < 6 { own_ids.insert(session.id.to_string()); } else { moved.push(session); }
    }
    state.inner.store.associate_host_directory(root.to_str().unwrap(), "exact-page-host").await.unwrap();
    for mut session in moved {
        session.directory = nested.to_string_lossy().into_owned();
        state.inner.store.update_session(&session).await.unwrap();
    }
    let uri: axum::http::Uri = format!("/v2/sessions?roots=true&limit=5&directory={}", root.display()).parse().unwrap();
    let broad_query = Query::<crate::SessionListQuery>::try_from_uri(&uri).unwrap().0;
    assert!(!broad_query.exact_directory, "existing callers default to broad matching");
    let broad = crate::v2_routes::v2_session_list(State(state.clone()), Query(broad_query), None).await.unwrap().0;
    assert_eq!(broad.items.len(), 5);
    assert!(broad.items.iter().all(|session| session.info.directory == nested.to_string_lossy()));
    let uri: axum::http::Uri = format!("{uri}&exact_directory=true").parse().unwrap();
    let exact_query = Query::<crate::SessionListQuery>::try_from_uri(&uri).unwrap().0;
    assert!(exact_query.exact_directory);
    let exact = crate::v2_routes::v2_session_list(State(state.clone()), Query(exact_query.clone()), None).await.unwrap().0;
    assert_eq!(exact.items.len(), 5);
    assert!(exact.items.iter().all(|session| own_ids.contains(session.info.id.as_str())));
    let mut next_query = exact_query;
    next_query.cursor = exact.cursor.next;
    assert!(next_query.cursor.is_some());
    let next = crate::v2_routes::v2_session_list(State(state.clone()), Query(next_query), None).await.unwrap().0;
    assert_eq!(next.items.len(), 1);
    assert!(own_ids.contains(next.items[0].info.id.as_str()));
    assert!(!exact.items.iter().any(|session| session.info.id == next.items[0].info.id));
    assert!(next.cursor.next.is_none());
    state.inner.store.close().await;
    cleanup_sqlite_files(&path);
}

#[tokio::test]
async fn session_projects_discovery_excludes_association_only_directory_names() {
    let dir = std::env::temp_dir().join(format!("project-associations-{}", neoism_agent_core::new_session_id()));
    let root = dir.join("repo");
    let nested = root.join("nested");
    std::fs::create_dir_all(&nested).unwrap();
    let path = dir.join("agent.db");
    let store = SessionStore::open(path.clone()).await.unwrap();
    let mut session = store_test_session(&neoism_agent_core::new_session_id(), 123);
    session.directory = root.to_string_lossy().into_owned();
    store.insert_session(&session).await.unwrap();
    store.associate_host_directory(root.to_str().unwrap(), "project-host").await.unwrap();
    // An associated chat can later save a nested working directory while the
    // sidebar still matches its original hosting namespace.
    session.directory = nested.to_string_lossy().into_owned();
    store.update_session(&session).await.unwrap();
    let mut local = claims(&root, "project-host", "local-operator");
    local.hosted = false;
    local.workspace_id = None;
    local.tenant_id = "local".into();
    assert_eq!(store.session_projects(crate::state::TenantQueryScope::LocalAll, Some(&local)).await.unwrap(), vec![
        (nested.to_string_lossy().into_owned(), 123),
    ]);
    assert_eq!(store.session_projects(crate::state::TenantQueryScope::LocalAll, None).await.unwrap(), vec![
        (nested.to_string_lossy().into_owned(), 123),
    ]);
    // Namespace aliases must never create groups, even for callers authorized
    // for the parent. A nested-only caller sees the same saved directory.
    local.directory_prefixes = vec![nested.to_string_lossy().into_owned()];
    assert_eq!(store.session_projects(crate::state::TenantQueryScope::LocalAll, Some(&local)).await.unwrap(), vec![
        (nested.to_string_lossy().into_owned(), 123),
    ]);
    cleanup_sqlite_files(&path);
}

#[tokio::test]
async fn hosting_preserves_local_family_and_reuses_namespace_without_stealing() {
    let dir = std::env::temp_dir().join(format!(
        "agent-hosting-{}",
        neoism_agent_core::new_session_id()
    ));
    let root = dir.join("repo");
    let other = dir.join("other");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir_all(&other).unwrap();
    let path = dir.join("agent.db");
    let store = SessionStore::open(path.clone()).await.unwrap();
    let mut old = store_test_session(&neoism_agent_core::new_session_id(), 123);
    old.directory = root.join(".").to_string_lossy().into_owned();
    let mut child = store_test_session(&neoism_agent_core::new_session_id(), 124);
    child.directory = old.directory.clone();
    child.parent_id = Some(old.id.clone());
    let mut unrelated = store_test_session(&neoism_agent_core::new_session_id(), 125);
    unrelated.directory = other.to_string_lossy().into_owned();
    let mut owned = store_test_session(&neoism_agent_core::new_session_id(), 126);
    owned.directory = old.directory.clone();
    owned.workspace_id = Some("different".into());
    owned.extra.insert(
        crate::caller::TENANT_EXTRA_KEY.into(),
        json!("workspace:different"),
    );
    for session in [&old, &child, &unrelated, &owned] {
        store.insert_session(session).await.unwrap();
    }
    let message = store_test_message(&old.id, 123, "original history");
    store
        .append_message(old.id.as_str(), &message)
        .await
        .unwrap();
    assert_eq!(
        store
            .associate_host_directory(root.to_str().unwrap(), "host-one")
            .await
            .unwrap(),
        "host-one"
    );
    let guest = claims(&root, "host-one", "device:guest");
    let host = claims(&root, "host-one", "local-operator");
    let mut local = host.clone();
    local.hosted = false;
    local.workspace_id = None;
    local.tenant_id = "local".into();
    let loaded = store.list_sessions().await.unwrap();
    let page = store
        .list_root_sessions_page(
            crate::state::TenantQueryScope::LocalAll,
            false,
            false,
            root.to_str(),
            None,
            None,
            None,
            None,
            Some(50),
        )
        .await
        .unwrap();
    // Discovery uses the same hydrated authorization as the root list. An
    // unrelated/foreign root cannot create a project or advance its activity.
    let projects = store
        .session_projects(crate::state::TenantQueryScope::LocalAll, Some(&local))
        .await
        .unwrap();
    assert_eq!(projects, vec![(root.to_string_lossy().into_owned(), 123)]);
    assert!(page
        .items
        .iter()
        .any(|session| session.id == old.id
            && crate::caller::allows_session(&guest, session)));
    assert_eq!(loaded.len(), 4);
    for id in [&old.id, &child.id] {
        let session = loaded.iter().find(|s| &s.id == id).unwrap();
        assert!(crate::caller::allows_session(&guest, session));
        assert!(crate::caller::allows_session(&host, session));
        assert!(crate::caller::allows_session(&local, session));
        assert_eq!(session.id, *id);
    }
    assert!(!crate::caller::allows_session(
        &guest,
        loaded.iter().find(|s| s.id == unrelated.id).unwrap()
    ));
    assert!(!crate::caller::allows_session(
        &guest,
        loaded.iter().find(|s| s.id == owned.id).unwrap()
    ));
    // A running adopted child may persist its projected namespace before its
    // parent writes again; repeat hosting must still recognize that family.
    let persisted_child = store.get_session(child.id.as_str()).await.unwrap().unwrap();
    store.update_session(&persisted_child).await.unwrap();
    assert_eq!(
        store
            .associate_host_directory(root.to_str().unwrap(), "host-again")
            .await
            .unwrap(),
        "host-one"
    );
    // A normal metadata write must not fork the history or lose local access.
    let mut saved = store.get_session(old.id.as_str()).await.unwrap().unwrap();
    saved.title = "continued by guest".into();
    store.update_session(&saved).await.unwrap();
    assert_eq!(
        store
            .associate_host_directory(root.join(".").to_str().unwrap(), "host-two")
            .await
            .unwrap(),
        "host-one"
    );
    assert!(crate::caller::allows_session(
        &local,
        &store.get_session(old.id.as_str()).await.unwrap().unwrap()
    ));
    assert_eq!(
        serde_json::to_value(store.list_messages(old.id.as_str()).await.unwrap())
            .unwrap(),
        json!([message])
    );
    assert_eq!(
        store
            .get_session(child.id.as_str())
            .await
            .unwrap()
            .unwrap()
            .parent_id,
        Some(old.id)
    );
    // Imported/user extras cannot forge the store's local-access marker.
    owned
        .extra
        .insert(crate::caller::HOST_LOCAL_ACCESS_KEY.into(), json!(true));
    store.update_session(&owned).await.unwrap();
    assert!(!crate::caller::allows_session(
        &local,
        &store.get_session(owned.id.as_str()).await.unwrap().unwrap()
    ));
    store.close().await;
    let reopened = SessionStore::open(path).await.unwrap();
    assert_eq!(
        reopened
            .associate_host_directory(root.to_str().unwrap(), "host-three")
            .await
            .unwrap(),
        "host-one"
    );
    reopened.close().await;
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn hosting_skips_entire_out_of_root_family_and_rehosts_eligible_history() {
    let _guard = env_lock();
    let dir = std::env::temp_dir().join(format!(
        "agent-host-filter-{}",
        neoism_agent_core::new_session_id()
    ));
    let root = dir.join("repo");
    let child_dir = root.join("task");
    std::fs::create_dir_all(&child_dir).unwrap();
    let path = dir.join("agent.db");
    let previous = std::env::var_os("NEOISM_DAEMON_TOKEN");
    std::env::set_var("NEOISM_DAEMON_TOKEN", "hosting-filter-test-key");
    let state = AppState::open_database(path.clone()).await.unwrap();
    match previous {
        Some(value) => std::env::set_var("NEOISM_DAEMON_TOKEN", value),
        None => std::env::remove_var("NEOISM_DAEMON_TOKEN"),
    }
    let store = &state.inner.store;
    let app = app(state.clone());
    let signed = |subject: &str, workspace: &str, method: Method, uri: &str| {
        let credential =
            neoism_agent_service_api::daemon_credential::DaemonCredentialClaims::new(
                subject,
                workspace,
                format!("workspace:{workspace}"),
                vec![root.to_string_lossy().into_owned()],
                true,
                (now_millis() / 1000) as i64,
                60,
            )
            .unwrap();
        let token = neoism_agent_service_api::daemon_credential::issue(
            &credential,
            b"hosting-filter-test-key",
        )
        .unwrap();
        let mut req = request(method, uri, None);
        req.headers_mut()
            .insert("authorization", format!("Bearer {token}").parse().unwrap());
        req.headers_mut().insert(
            "x-neoism-directory",
            root.to_string_lossy().parse().unwrap(),
        );
        req
    };
    let mut valid = store_test_session(&neoism_agent_core::new_session_id(), 123);
    valid.directory = root.to_string_lossy().into_owned();
    let mut valid_child = store_test_session(&neoism_agent_core::new_session_id(), 124);
    valid_child.parent_id = Some(valid.id.clone());
    valid_child.directory = child_dir.to_string_lossy().into_owned();
    let mut private = store_test_session(&neoism_agent_core::new_session_id(), 125);
    private.directory = valid.directory.clone();
    let mut private_inside =
        store_test_session(&neoism_agent_core::new_session_id(), 126);
    private_inside.parent_id = Some(private.id.clone());
    private_inside.directory = valid.directory.clone();
    let mut private_outside =
        store_test_session(&neoism_agent_core::new_session_id(), 127);
    private_outside.parent_id = Some(private.id.clone());
    // Mirrors a project-root conversation with a historical home-directory task.
    private_outside.directory = dir.to_string_lossy().into_owned();
    for session in [
        &valid,
        &valid_child,
        &private,
        &private_inside,
        &private_outside,
    ] {
        store.insert_session(session).await.unwrap();
    }
    let history = store_test_message(&private.id, 125, "private original history");
    store
        .append_message(private.id.as_str(), &history)
        .await
        .unwrap();
    let before = store.hosting_history_json_for_test().await.unwrap();
    for (id, session_id) in [
        ("eligible-artifact", Some(valid.id.to_string())),
        ("private-artifact", Some(private.id.to_string())),
        ("unattached-artifact", None),
    ] {
        store
            .insert_artifact(
                &neoism_agent_core::ArtifactInfo {
                    id: id.into(),
                    filename: "test.txt".into(),
                    media_type: "text/plain".into(),
                    size: 1,
                    sha256: "test".into(),
                    created: now_millis(),
                    session_id,
                    download_url: String::new(),
                },
                "local",
            )
            .await
            .unwrap();
    }
    let guest = claims(&root, "host-first", "device:guest");
    let mut local = guest.clone();
    local.hosted = false;
    local.workspace_id = None;
    local.tenant_id = "local".into();
    local.directory_prefixes = vec![dir.to_string_lossy().into_owned()];
    for requested in ["host-first", "host-next"] {
        let associated: Value = response_json(
            app.clone()
                .oneshot(signed(
                    crate::hosting::HOST_ASSOCIATION_SUBJECT,
                    requested,
                    Method::POST,
                    "/v2/hosting/associate",
                ))
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(associated["workspaceId"], "host-first");
        let artifacts: Vec<neoism_agent_core::ArtifactInfo> = response_json(
            app.clone()
                .oneshot(signed(
                    "device:guest",
                    "host-first",
                    Method::GET,
                    "/v2/artifacts",
                ))
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(artifacts.len(), 1);
        assert_eq!(artifacts[0].id, "eligible-artifact");
        for session in [&valid, &valid_child] {
            let loaded = store
                .get_session(session.id.as_str())
                .await
                .unwrap()
                .unwrap();
            assert!(crate::caller::allows_session(&guest, &loaded));
            assert_eq!(loaded.workspace_id.as_deref(), Some("host-first"));
            let hosted: SessionInfo = response_json(
                app.clone()
                    .oneshot(signed(
                        "device:guest",
                        "host-first",
                        Method::GET,
                        &format!("/v2/sessions/{}", session.id),
                    ))
                    .await
                    .unwrap(),
            )
            .await;
            assert_eq!(hosted.id, session.id);
            let wrong_namespace = app
                .clone()
                .oneshot(signed(
                    "device:guest",
                    "unrelated-workspace",
                    Method::GET,
                    &format!("/v2/sessions/{}", session.id),
                ))
                .await
                .unwrap();
            assert_eq!(wrong_namespace.status(), StatusCode::NOT_FOUND);
        }
        for session in [&private, &private_inside, &private_outside] {
            let loaded = store
                .get_session(session.id.as_str())
                .await
                .unwrap()
                .unwrap();
            assert!(!crate::caller::allows_session(&guest, &loaded));
            assert!(crate::caller::allows_session(&local, &loaded));
            assert!(loaded.workspace_id.is_none());
            let denied = app
                .clone()
                .oneshot(signed(
                    "device:guest",
                    "host-first",
                    Method::GET,
                    &format!("/v2/sessions/{}", session.id),
                ))
                .await
                .unwrap();
            assert!(matches!(
                denied.status(),
                StatusCode::FORBIDDEN | StatusCode::NOT_FOUND
            ));
            assert_eq!(
                serde_json::to_value(&loaded).unwrap(),
                serde_json::to_value(session).unwrap()
            );
        }
        let after = store.hosting_history_json_for_test().await.unwrap();
        assert_eq!(before, after, "hosting must not rewrite any history JSON");
        assert_eq!(
            serde_json::to_value(store.list_messages(private.id.as_str()).await.unwrap())
                .unwrap(),
            json!([history])
        );
    }
    store.close().await;
    let reopened = SessionStore::open(path).await.unwrap();
    assert_eq!(
        reopened
            .associate_host_directory(root.to_str().unwrap(), "host-after-restart")
            .await
            .unwrap(),
        "host-first"
    );
    assert!(reopened
        .get_session(private.id.as_str())
        .await
        .unwrap()
        .unwrap()
        .workspace_id
        .is_none());
    reopened.close().await;
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn hosting_revokes_existing_and_persisted_family_grants_after_local_continuation() {
    let _guard = env_lock();
    let dir = std::env::temp_dir().join(format!(
        "agent-host-revoke-{}",
        neoism_agent_core::new_session_id()
    ));
    let root_dir = dir.join("repo");
    std::fs::create_dir_all(&root_dir).unwrap();
    let db = dir.join("agent.db");
    let previous = std::env::var_os("NEOISM_DAEMON_TOKEN");
    std::env::set_var("NEOISM_DAEMON_TOKEN", "hosting-revoke-test-key");
    let state = AppState::open_database(db.clone()).await.unwrap();
    match previous {
        Some(value) => std::env::set_var("NEOISM_DAEMON_TOKEN", value),
        None => std::env::remove_var("NEOISM_DAEMON_TOKEN"),
    }
    let store = &state.inner.store;
    let app = app(state.clone());
    let signed = |subject: &str, workspace: &str, method: Method, uri: &str| {
        let claims =
            neoism_agent_service_api::daemon_credential::DaemonCredentialClaims::new(
                subject,
                workspace,
                format!("workspace:{workspace}"),
                vec![root_dir.to_string_lossy().into_owned()],
                true,
                (now_millis() / 1000) as i64,
                60,
            )
            .unwrap();
        let token = neoism_agent_service_api::daemon_credential::issue(
            &claims,
            b"hosting-revoke-test-key",
        )
        .unwrap();
        let mut req = request(method, uri, None);
        req.headers_mut()
            .insert("authorization", format!("Bearer {token}").parse().unwrap());
        req.headers_mut().insert(
            "x-neoism-directory",
            root_dir.to_string_lossy().parse().unwrap(),
        );
        req
    };
    let mut root = store_test_session(&neoism_agent_core::new_session_id(), 123);
    root.directory = root_dir.to_string_lossy().into_owned();
    let mut child = store_test_session(&neoism_agent_core::new_session_id(), 124);
    child.parent_id = Some(root.id.clone());
    child.directory = root.directory.clone();
    // A separate eligible family must remain served after the first is revoked.
    let mut safe = store_test_session(&neoism_agent_core::new_session_id(), 125);
    safe.directory = root.directory.clone();
    for session in [&root, &child, &safe] {
        store.insert_session(session).await.unwrap();
    }
    let message = store_test_message(&root.id, 123, "original local history");
    store
        .append_message(root.id.as_str(), &message)
        .await
        .unwrap();
    let adopted: Value = response_json(
        app.clone()
            .oneshot(signed(
                crate::hosting::HOST_ASSOCIATION_SUBJECT,
                "revocation-host",
                Method::POST,
                "/v2/hosting/associate",
            ))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(adopted["workspaceId"], "revocation-host");
    let initial: SessionInfo = response_json(
        app.clone()
            .oneshot(signed(
                "device:guest",
                "revocation-host",
                Method::GET,
                &format!("/v2/sessions/{}", root.id),
            ))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(initial.id, root.id);
    // Simulate a normal edit saving a hydrated overlay into historical JSON.
    let persisted = store.get_session(root.id.as_str()).await.unwrap().unwrap();
    store.update_session(&persisted).await.unwrap();
    // Exercise the actual local continuation path that inherits the parent's namespace.
    let mut continuation = request(
        Method::POST,
        "/v2/sessions",
        Some(json!({
            "parentId": root.id, "title": "local home-directory continuation",
        })),
    );
    continuation
        .headers_mut()
        .insert("x-neoism-directory", dir.to_string_lossy().parse().unwrap());
    let outside: SessionInfo =
        response_json(app.clone().oneshot(continuation).await.unwrap()).await;
    assert_eq!(outside.directory, dir.to_string_lossy());
    assert_eq!(outside.workspace_id.as_deref(), Some("revocation-host"));
    let children: neoism_agent_core::Page<SessionInfo> = response_json(
        app.clone()
            .oneshot(signed(
                "device:guest",
                "revocation-host",
                Method::GET,
                &format!("/v2/sessions/{}/children", root.id),
            ))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(
        children.items.len(),
        1,
        "each child must be authorized independently even before rehosting"
    );
    assert_eq!(children.items[0].id, child.id);
    for (id, session, tenant) in [
        ("revoked-local-artifact", &root, "local"),
        (
            "revoked-persisted-artifact",
            &root,
            "workspace:revocation-host",
        ),
        ("still-safe-artifact", &safe, "local"),
    ] {
        store
            .insert_artifact(
                &neoism_agent_core::ArtifactInfo {
                    id: id.into(),
                    filename: "original.txt".into(),
                    media_type: "text/plain".into(),
                    size: 1,
                    sha256: "test".into(),
                    created: now_millis(),
                    session_id: Some(session.id.to_string()),
                    download_url: String::new(),
                },
                tenant,
            )
            .await
            .unwrap();
    }
    let before = store.hosting_history_json_for_test().await.unwrap();
    for requested in ["revocation-next", "revocation-again"] {
        let adopted: Value = response_json(
            app.clone()
                .oneshot(signed(
                    crate::hosting::HOST_ASSOCIATION_SUBJECT,
                    requested,
                    Method::POST,
                    "/v2/hosting/associate",
                ))
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(adopted["workspaceId"], "revocation-host");
        for session in [&root, &child, &outside] {
            for suffix in ["", "/messages", "/children"] {
                let uri = format!("/v2/sessions/{}{suffix}", session.id);
                let denied = app
                    .clone()
                    .oneshot(signed("device:guest", "revocation-host", Method::GET, &uri))
                    .await
                    .unwrap();
                assert!(
                    matches!(
                        denied.status(),
                        StatusCode::NOT_FOUND | StatusCode::FORBIDDEN
                    ),
                    "revoked guest route {uri}"
                );
            }
            let local: SessionInfo = response_json(
                app.clone()
                    .oneshot(request(
                        Method::GET,
                        &format!("/v2/sessions/{}", session.id),
                        None,
                    ))
                    .await
                    .unwrap(),
            )
            .await;
            assert_eq!(local.id, session.id);
            assert!(local.workspace_id.is_none());
            assert_eq!(crate::caller::session_tenant(&local), "local");
        }
        let history: neoism_agent_core::Page<MessageWithParts> = response_json(
            app.clone()
                .oneshot(request(
                    Method::GET,
                    &format!("/v2/sessions/{}/messages", root.id),
                    None,
                ))
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(
            serde_json::to_value(history.items).unwrap(),
            json!([message])
        );
        let local_children: neoism_agent_core::Page<SessionInfo> = response_json(
            app.clone()
                .oneshot(request(
                    Method::GET,
                    &format!("/v2/sessions/{}/children", root.id),
                    None,
                ))
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(local_children.items.len(), 2);
        for id in ["revoked-local-artifact", "revoked-persisted-artifact"] {
            let uri = format!("/v2/artifacts/{id}");
            let denied = app
                .clone()
                .oneshot(signed("device:guest", "revocation-host", Method::GET, &uri))
                .await
                .unwrap();
            assert!(matches!(
                denied.status(),
                StatusCode::NOT_FOUND | StatusCode::FORBIDDEN
            ));
            let local: neoism_agent_core::ArtifactInfo = response_json(
                app.clone()
                    .oneshot(request(Method::GET, &uri, None))
                    .await
                    .unwrap(),
            )
            .await;
            assert_eq!(local.id, id);
        }
        let artifacts: Vec<neoism_agent_core::ArtifactInfo> = response_json(
            app.clone()
                .oneshot(signed(
                    "device:guest",
                    "revocation-host",
                    Method::GET,
                    "/v2/artifacts",
                ))
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(artifacts.len(), 1);
        assert_eq!(artifacts[0].id, "still-safe-artifact");
        let local_artifacts: Vec<neoism_agent_core::ArtifactInfo> = response_json(
            app.clone()
                .oneshot(request(Method::GET, "/v2/artifacts", None))
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(local_artifacts.len(), 3);
        let still_safe: SessionInfo = response_json(
            app.clone()
                .oneshot(signed(
                    "device:guest",
                    "revocation-host",
                    Method::GET,
                    &format!("/v2/sessions/{}", safe.id),
                ))
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(still_safe.id, safe.id);
        assert_eq!(store.hosting_history_json_for_test().await.unwrap(), before);
    }
    store.close().await;
    let previous = std::env::var_os("NEOISM_DAEMON_TOKEN");
    std::env::set_var("NEOISM_DAEMON_TOKEN", "hosting-revoke-test-key");
    let reopened_state = AppState::open_database(db).await.unwrap();
    match previous {
        Some(value) => std::env::set_var("NEOISM_DAEMON_TOKEN", value),
        None => std::env::remove_var("NEOISM_DAEMON_TOKEN"),
    }
    let reopened = &reopened_state.inner.store;
    let reopened_app = crate::app(reopened_state.clone());
    let adopted: Value = response_json(
        reopened_app
            .clone()
            .oneshot(signed(
                crate::hosting::HOST_ASSOCIATION_SUBJECT,
                "after-reopen",
                Method::POST,
                "/v2/hosting/associate",
            ))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(adopted["workspaceId"], "revocation-host");
    for session in [&root, &child, &outside] {
        assert!(reopened
            .get_session_for_tenant("workspace:revocation-host", session.id.as_str())
            .await
            .unwrap()
            .is_none());
        let local = reopened
            .get_session(session.id.as_str())
            .await
            .unwrap()
            .unwrap();
        assert!(local.workspace_id.is_none());
        assert_eq!(crate::caller::session_tenant(&local), "local");
        for suffix in ["", "/messages", "/children"] {
            let uri = format!("/v2/sessions/{}{suffix}", session.id);
            let denied = reopened_app
                .clone()
                .oneshot(signed("device:guest", "revocation-host", Method::GET, &uri))
                .await
                .unwrap();
            assert!(
                matches!(
                    denied.status(),
                    StatusCode::NOT_FOUND | StatusCode::FORBIDDEN
                ),
                "revoked reopened guest route {uri}"
            );
        }
        let local: SessionInfo = response_json(
            reopened_app
                .clone()
                .oneshot(request(
                    Method::GET,
                    &format!("/v2/sessions/{}", session.id),
                    None,
                ))
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(local.id, session.id);
    }
    for id in ["revoked-local-artifact", "revoked-persisted-artifact"] {
        let uri = format!("/v2/artifacts/{id}");
        let denied = reopened_app
            .clone()
            .oneshot(signed("device:guest", "revocation-host", Method::GET, &uri))
            .await
            .unwrap();
        assert!(matches!(
            denied.status(),
            StatusCode::NOT_FOUND | StatusCode::FORBIDDEN
        ));
        let local: neoism_agent_core::ArtifactInfo = response_json(
            reopened_app
                .clone()
                .oneshot(request(Method::GET, &uri, None))
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(local.id, id);
    }
    let history: neoism_agent_core::Page<MessageWithParts> = response_json(
        reopened_app
            .clone()
            .oneshot(request(
                Method::GET,
                &format!("/v2/sessions/{}/messages", root.id),
                None,
            ))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(
        serde_json::to_value(history.items).unwrap(),
        json!([message])
    );
    let artifacts: Vec<neoism_agent_core::ArtifactInfo> = response_json(
        reopened_app
            .clone()
            .oneshot(signed(
                "device:guest",
                "revocation-host",
                Method::GET,
                "/v2/artifacts",
            ))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(artifacts.len(), 1);
    assert_eq!(artifacts[0].id, "still-safe-artifact");
    assert_eq!(
        reopened.hosting_history_json_for_test().await.unwrap(),
        before
    );
    reopened.close().await;
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn hosting_rejects_conflicting_family_atomically_and_guest_cannot_associate() {
    let dir = std::env::temp_dir().join(format!(
        "agent-host-auth-{}",
        neoism_agent_core::new_session_id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let state = AppState::open_database(dir.join("agent.db")).await.unwrap();
    let mut root = store_test_session(&neoism_agent_core::new_session_id(), 123);
    root.directory = dir.to_string_lossy().into_owned();
    let mut child = root.clone();
    child.id = neoism_agent_core::new_session_id();
    child.parent_id = Some(root.id.clone());
    child.workspace_id = Some("other-owner".into());
    child.extra.insert(
        crate::caller::TENANT_EXTRA_KEY.into(),
        json!("workspace:other-owner"),
    );
    state.inner.store.insert_session(&root).await.unwrap();
    state.inner.store.insert_session(&child).await.unwrap();
    assert!(state
        .inner
        .store
        .associate_host_directory(dir.to_str().unwrap(), "first")
        .await
        .is_err());
    // Directory ineligibility must not mask a foreign ownership conflict.
    child.directory = std::env::temp_dir().to_string_lossy().into_owned();
    state.inner.store.update_session(&child).await.unwrap();
    assert!(state
        .inner
        .store
        .associate_host_directory(dir.to_str().unwrap(), "first")
        .await
        .is_err());
    assert!(state
        .inner
        .store
        .get_session(root.id.as_str())
        .await
        .unwrap()
        .unwrap()
        .workspace_id
        .is_none());
    for subject in ["device:guest", "trust-local", "local-operator"] {
        let result = crate::hosting::associate(
            axum::extract::State(state.clone()),
            Some(axum::Extension(claims(&dir, "first", subject))),
        )
        .await;
        assert!(result.is_err());
    }
    assert!(
        crate::hosting::associate(axum::extract::State(state.clone()), None)
            .await
            .is_err()
    );
    state
        .inner
        .store
        .delete_session(child.id.as_str())
        .await
        .unwrap();
    // Failed adoption rolled back even the directory reservation.
    assert_eq!(
        state
            .inner
            .store
            .associate_host_directory(dir.to_str().unwrap(), "second")
            .await
            .unwrap(),
        "second"
    );
    state.inner.store.close().await;
    let _ = std::fs::remove_dir_all(dir);
}


#[tokio::test]
async fn hosting_indexed_catalog_includes_older_shared_local_history() {
    let dir = std::env::temp_dir().join(format!("hosting-index-{}", neoism_agent_core::new_session_id()));
    let root = dir.join("project");
    let other = dir.join("other");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir_all(&other).unwrap();
    let store = SessionStore::open(dir.join("agent.db")).await.unwrap();
    let mut old = store_test_session(&neoism_agent_core::new_session_id(), 100);
    old.directory = root.to_string_lossy().into_owned();
    old.extra.insert("pinned".into(), json!(true));
    let mut unrelated = old.clone();
    unrelated.id = neoism_agent_core::new_session_id();
    unrelated.directory = other.to_string_lossy().into_owned();
    unrelated.time.updated = 500;
    for session in [&old, &unrelated] { store.insert_session(session).await.unwrap(); }
    store.associate_host_directory(root.to_str().unwrap(), "catalog-host").await.unwrap();
    // Older shared rows retain their local owner in both history and the index.
    // A later hosted row already carries the hosting tenant in the index.
    let mut current = old.clone();
    current.id = neoism_agent_core::new_session_id();
    current.time.updated = 200;
    current.workspace_id = Some("catalog-host".into());
    current.extra.insert(crate::caller::TENANT_EXTRA_KEY.into(), json!("workspace:catalog-host"));
    current.extra.remove("pinned");
    store.insert_session(&current).await.unwrap();
    let mut private = old.clone();
    private.id = neoism_agent_core::new_session_id();
    private.time.updated = 300;
    store.insert_session(&private).await.unwrap();
    let mut foreign = private.clone();
    foreign.id = neoism_agent_core::new_session_id();
    foreign.time.updated = 400;
    foreign.workspace_id = Some("different-host".into());
    foreign.extra.insert(crate::caller::TENANT_EXTRA_KEY.into(), json!("workspace:different-host"));
    store.insert_session(&foreign).await.unwrap();
    let guest = claims(&root, "catalog-host", "device:guest");
    let scope = crate::state::TenantQueryScope::Tenant("workspace:catalog-host");
    let before = store.hosting_history_json_for_test().await.unwrap();
    // Project discovery and pins include the old row without persisting its overlay.
    let pinned = store.pinned_root_sessions(scope, Some(&guest)).await.unwrap();
    assert_eq!(pinned.iter().map(|s| &s.id).collect::<Vec<_>>(), vec![&old.id]);
    assert_eq!(store.session_projects(scope, Some(&guest)).await.unwrap(), vec![(old.directory.clone(), 200)]);
    let first = store.list_root_sessions_page(scope, true, false, root.to_str(), None, None, None, None, Some(1)).await.unwrap();
    assert_eq!(first.items.iter().map(|s| &s.id).collect::<Vec<_>>(), vec![&current.id]);
    let cursor = crate::state::SessionListCursor::decode(first.next_cursor.as_deref().expect("older shared history has another page")).unwrap();
    let second = store.list_root_sessions_page(scope, true, false, root.to_str(), None, None, None, Some(&cursor), Some(1)).await.unwrap();
    assert_eq!(second.items.iter().map(|s| &s.id).collect::<Vec<_>>(), vec![&old.id]);
    assert!(second.next_cursor.is_none());
    assert!(crate::caller::allows_session(&guest, &second.items[0]));
    assert_eq!(store.hosting_history_json_for_test().await.unwrap(), before);
    store.close().await;
    std::fs::remove_dir_all(dir).ok();
}
