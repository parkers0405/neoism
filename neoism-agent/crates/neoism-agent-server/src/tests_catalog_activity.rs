use super::*;

#[tokio::test]
async fn all_project_catalog_authorizes_baseline_new_directories_and_pagination() {
    use axum::{
        extract::{Query, State},
        response::IntoResponse,
        Extension,
    };
    let base = std::env::temp_dir()
        .join(format!("catalog-projects-{}", Id::ascending(IdKind::Event)));
    let allowed = base.join("allowed");
    let a = allowed.join("a");
    let b = allowed.join("b");
    let unseen = allowed.join("new-project");
    let denied = base.join("denied");
    for directory in [&a, &b, &unseen, &denied] {
        std::fs::create_dir_all(directory).unwrap();
    }
    let path = base.join("catalog.sqlite3");
    let state = AppState::open_database(path.clone()).await.unwrap();
    let mut first = store_test_session(&neoism_agent_core::new_session_id(), 100);
    first.directory = a.to_string_lossy().into_owned();
    let mut second = store_test_session(&neoism_agent_core::new_session_id(), 200);
    second.directory = b.to_string_lossy().into_owned();
    let mut hidden = store_test_session(&neoism_agent_core::new_session_id(), 300);
    hidden.directory = denied.to_string_lossy().into_owned();
    let mut foreign = store_test_session(&neoism_agent_core::new_session_id(), 400);
    foreign.directory = first.directory.clone();
    foreign.extra.insert(
        crate::caller::TENANT_EXTRA_KEY.into(),
        json!("other-tenant"),
    );
    for session in [&first, &second, &hidden, &foreign] {
        state.inner.store.insert_session(session).await.unwrap();
    }
    let claims = crate::caller::CallerClaims {
        subject: "test".into(),
        workspace_id: None,
        tenant_id: "local".into(),
        directory_prefixes: vec![allowed.to_string_lossy().into_owned()],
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
    // Explicit all scope ignores directory narrowing, not authorization.
    let response = crate::v2_routes::v2_session_catalog_events(
        State(state.clone()),
        Some(Extension(claims.clone())),
        axum::http::HeaderMap::new(),
        Query(crate::v2_routes::SessionCatalogQuery {
            directory: Some(first.directory.clone()),
            scope: Some(crate::v2_routes::SessionCatalogScope::All),
        }),
    )
    .await
    .into_response();
    let mut body = response.into_body().into_data_stream();
    let mut baseline = std::collections::HashSet::new();
    for _ in 0..2 {
        baseline.insert(
            next_activity(&mut body).await["sessionID"]
                .as_str()
                .unwrap()
                .to_owned(),
        );
    }
    assert_eq!(
        baseline,
        std::collections::HashSet::from([first.id.to_string(), second.id.to_string()])
    );
    let mut created = store_test_session(&neoism_agent_core::new_session_id(), 500);
    created.directory = unseen.to_string_lossy().into_owned();
    state.inner.store.insert_session(&created).await.unwrap();
    // Denied roots must not emit metadata or activity even after subscription.
    state.publish(EventPayload::new(
        event_type::SESSION_UPDATED,
        json!({"info": hidden}),
    ));
    state.publish(EventPayload::new(
        event_type::SESSION_CREATED,
        json!({"info": created}),
    ));
    assert_eq!(
        next_activity(&mut body).await,
        json!({"sessionID": created.id, "activity": "idle", "neoCompleted": false})
    );

    wait_index(&state).await;
    let list =
        |directory: Option<String>, cursor: Option<String>| crate::SessionListQuery {
            directory,
            exact_directory: false,
            exclude_pinned: false,
            roots: Some("true".into()),
            path: None,
            start: None,
            search: None,
            limit: Some(1),
            cursor,
        };
    let mut cursor = None;
    let mut ids = Vec::new();
    loop {
        let page = crate::v2_routes::v2_session_list(
            State(state.clone()),
            Query(list(None, cursor)),
            Some(Extension(claims.clone())),
        )
        .await
        .unwrap()
        .0;
        ids.extend(page.items.iter().map(|item| item.info.id.to_string()));
        if page.cursor.next.is_none() {
            break;
        }
        assert!(
            !page.items.is_empty(),
            "hidden pages must not look exhausted"
        );
        cursor = page.cursor.next;
    }
    assert_eq!(
        ids,
        vec![
            created.id.to_string(),
            second.id.to_string(),
            first.id.to_string()
        ]
    );
    let page = crate::v2_routes::v2_session_list(
        State(state.clone()),
        Query(list(Some(first.directory.clone()), None)),
        Some(Extension(claims.clone())),
    )
    .await
    .unwrap()
    .0;
    assert_eq!(page.items.len(), 1);
    assert_eq!(page.items[0].info.id, first.id);
    let projection = crate::catalog_activity::CatalogProjection::load(&state)
        .await
        .unwrap();
    let scoped = projection
        .baseline(&state, Some(&first.directory), Some(&claims))
        .await
        .unwrap();
    assert_eq!(scoped.len(), 2);
    assert_eq!(scoped[0].kind, event_type::SESSION_CATALOG_FAMILY);
    assert_eq!(scoped[1].kind, event_type::SESSION_CATALOG_ACTIVITY);
    for event in &scoped {
        assert_eq!(event.properties["sessionID"], first.id.as_str());
    }
    assert_eq!(scoped[0].properties["snapshot"]["directory"], first.directory);
    for session in [&first, &second, &hidden, &foreign] {
        state
            .inner
            .store
            .append_message(
                session.id.as_str(),
                &store_test_message(
                    &session.id,
                    now_millis(),
                    "catalogneedle transcript",
                ),
            )
            .await
            .unwrap();
    }
    state.inner.store.flush_search_index().await.unwrap();
    std::env::set_var("NEOISM_AGENT_DISABLE_EMBEDDINGS", "1");
    let search = crate::semantic::semantic_search_route(
        State(state.clone()),
        Query(
            serde_json::from_value(json!({"q": "catalogneedle", "limit": 20})).unwrap(),
        ),
        Some(Extension(claims.clone())),
    )
    .await
    .unwrap()
    .0;
    std::env::remove_var("NEOISM_AGENT_DISABLE_EMBEDDINGS");
    let search = serde_json::to_value(search).unwrap();
    let hit_ids: std::collections::HashSet<_> = search["hits"]
        .as_array()
        .unwrap()
        .iter()
        .map(|hit| hit["sessionId"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(
        hit_ids,
        std::collections::HashSet::from([first.id.to_string(), second.id.to_string()])
    );
    drop(body);
    state.shutdown().await.unwrap();
    cleanup_sqlite_files(&path);
    std::fs::remove_dir_all(base).unwrap();
}

#[tokio::test]
async fn conversation_search_authorizes_before_relevance_limit() {
    use axum::{extract::{Query, State}, Extension};
    let base = std::env::temp_dir().join(format!(
        "catalog-search-claims-{}", Id::ascending(IdKind::Event)
    ));
    let allowed = base.join("allowed");
    let denied = base.join("denied");
    for directory in [&allowed, &denied] {
        std::fs::create_dir_all(directory).unwrap();
    }
    let path = base.join("search.turso.db");
    let state = AppState::open_database(path.clone()).await.unwrap();
    let now = now_millis();
    let mut authorized = store_test_session(&neoism_agent_core::new_session_id(), now);
    authorized.directory = allowed.to_string_lossy().into_owned();
    let mut hidden = store_test_session(&neoism_agent_core::new_session_id(), now + 1);
    hidden.directory = denied.to_string_lossy().into_owned();
    hidden.title = "claimneedle claimneedle claimneedle private discussion".into();
    let mut foreign = store_test_session(&neoism_agent_core::new_session_id(), now + 2);
    foreign.directory = authorized.directory.clone();
    foreign.title = "claimneedle claimneedle claimneedle other tenant".into();
    foreign.extra.insert(crate::caller::TENANT_EXTRA_KEY.into(), json!("other-tenant"));
    for session in [&authorized, &hidden, &foreign] {
        state.inner.store.insert_session(session).await.unwrap();
        let text = if session.id == authorized.id {
            format!("{} claimneedle incidental reference", "ordinary discussion ".repeat(100))
        } else {
            "claimneedle claimneedle claimneedle detailed claimneedle investigation".into()
        };
        state.inner.store.append_message(session.id.as_str(),
            &store_test_message(&session.id, session.time.created, &text),
        ).await.unwrap();
    }
    state.inner.store.flush_search_index().await.unwrap();
    // Prove the denied fixtures actually outrank the authorized result, rather
    // than accidentally testing a limit that would have selected it anyway.
    let unscoped = search_route_json(&state, "q=claimneedle&conversation=true&limit=1").await;
    assert_ne!(unscoped["hits"][0]["sessionId"], authorized.id.as_str(), "{unscoped}");
    let claims = crate::caller::CallerClaims {
        subject: "test".into(),
        workspace_id: None,
        tenant_id: "local".into(),
        directory_prefixes: vec![allowed.to_string_lossy().into_owned()],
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
    for conversations in [false, true] {
        let response = crate::semantic::semantic_search_route(
            State(state.clone()),
            Query(serde_json::from_value(json!({
                "q": "claimneedle", "conversation": conversations, "limit": 1,
            })).unwrap()),
            Some(Extension(claims.clone())),
        ).await.unwrap().0;
        let response = serde_json::to_value(response).unwrap();
        let hits = response["hits"].as_array().unwrap();
        assert_eq!(hits.len(), 1, "unauthorized high scores must not exhaust the limit: {response}");
        assert_eq!(hits[0]["sessionId"], authorized.id.as_str());
        assert!(hits[0]["score"].as_f64().unwrap() > 0.0);
        if conversations {
            let session: SessionInfo = serde_json::from_value(hits[0]["session"].clone()).unwrap();
            assert_eq!(session.id, authorized.id);
            assert_eq!(session.directory, authorized.directory);
        }
    }
    state.shutdown().await.unwrap();
    cleanup_sqlite_files(&path);
    std::fs::remove_dir_all(base).unwrap();
}

#[tokio::test]
async fn catalog_family_preorder_places_parent_before_lower_id_grandchild() {
    let path = std::env::temp_dir().join(format!(
        "catalog-family-preorder-{}.sqlite3", Id::ascending(IdKind::Event)
    ));
    let state = AppState::open_database(path.clone()).await.unwrap();
    let root = store_test_session(&neoism_agent_core::new_session_id(), now_millis());
    let mut parent = store_test_session(&neoism_agent_core::new_session_id(), now_millis());
    let mut grandchild = store_test_session(&neoism_agent_core::new_session_id(), now_millis());
    if parent.id.as_str() < grandchild.id.as_str() {
        std::mem::swap(&mut parent, &mut grandchild);
    }
    assert!(grandchild.id.as_str() < parent.id.as_str());
    parent.parent_id = Some(root.id.clone());
    grandchild.parent_id = Some(parent.id.clone());
    for session in [&root, &parent, &grandchild] {
        state.inner.store.insert_session(session).await.unwrap();
    }
    state.inner.store.admit_execution_activity(root.id.as_str(), "preorder-execution", "message", "")
        .await.unwrap().unwrap();
    for (owner, child) in [(&root, &parent), (&parent, &grandchild)] {
        state.inner.store.register_execution_subtask(
            "preorder-execution", root.id.as_str(), owner.id.as_str(), child.id.as_str(),
            &state.inner.execution_owner_id, now_millis(),
        ).await.unwrap();
    }
    let runtime = state.inner.store.get_session_runtime_snapshot(root.id.as_str()).await.unwrap();
    assert_eq!(runtime.branches[0].session_id, grandchild.id.as_str(),
        "fixture must exercise ID-sorted authority ordering");
    let projection = crate::catalog_activity::CatalogProjection::load(&state).await.unwrap();
    let events = projection.baseline(&state, Some(&root.directory), None).await.unwrap();
    let family = events.iter().find(|event| event.kind == event_type::SESSION_CATALOG_FAMILY).unwrap();
    let branches = family.properties["snapshot"]["branches"].as_array().unwrap();
    assert_eq!(branches.len(), 2);
    assert_eq!(branches[0]["sessionId"], parent.id.as_str());
    assert_eq!(branches[0]["depth"], 1);
    assert_eq!(branches[1]["sessionId"], grandchild.id.as_str());
    assert_eq!(branches[1]["parentSessionId"], parent.id.as_str());
    assert_eq!(branches[1]["depth"], 2);
    state.shutdown().await.unwrap();
    cleanup_sqlite_files(&path);
}

async fn next_family<S, T, E>(body: &mut S) -> Value
where
    S: futures::Stream<Item = Result<T, E>> + Unpin,
    T: AsRef<[u8]>,
    E: std::fmt::Debug,
{
    tokio::time::timeout(Duration::from_secs(8), async {
        loop {
            let chunk = body.next().await.expect("SSE open").expect("SSE data");
            let text = std::str::from_utf8(chunk.as_ref()).unwrap();
            if text.contains("event: session.catalog.family") {
                let data = text.lines().find_map(|line| line.strip_prefix("data: ")).unwrap();
                let envelope: Value = serde_json::from_str(data).unwrap();
                return envelope["data"].clone();
            }
        }
    }).await.expect("catalog family arrives")
}

#[tokio::test]
async fn catalog_family_sse_two_roots_scoping_lifecycle_permissions_and_clear() {
    use axum::{extract::{Query, State}, response::IntoResponse, Extension};
    let path = std::env::temp_dir().join(format!(
        "catalog-family-{}.sqlite3", Id::ascending(IdKind::Event)
    ));
    let state = AppState::open_database(path.clone()).await.unwrap();
    let root = store_test_session(&neoism_agent_core::new_session_id(), now_millis());
    let other = store_test_session(&neoism_agent_core::new_session_id(), now_millis());
    let mut hidden = store_test_session(&neoism_agent_core::new_session_id(), now_millis());
    hidden.extra.insert(crate::caller::TENANT_EXTRA_KEY.into(), json!("other-tenant"));
    let mut child = store_test_session(&neoism_agent_core::new_session_id(), now_millis());
    child.parent_id = Some(root.id.clone());
    child.directory = "/foreign-worktree".into();
    child.title = "Inspect sidebar".into();
    child.agent = Some("explore".into());
    for session in [&root, &other, &hidden, &child] {
        state.inner.store.insert_session(session).await.unwrap();
    }
    let claims = crate::caller::CallerClaims {
        subject: "test".into(), workspace_id: None, tenant_id: "local".into(),
        directory_prefixes: vec!["/tmp".into()], hosted: true,
        max_sessions: None, max_artifacts: None, max_artifact_bytes: None,
        artifact_retention_days: None, requests_per_minute: None, max_in_flight: None,
        resolved: None, worker: None,
    };
    let open = || crate::v2_routes::v2_session_catalog_events(
        State(state.clone()), Some(Extension(claims.clone())),
        axum::http::HeaderMap::new(),
        Query(crate::v2_routes::SessionCatalogQuery { directory: Some("/tmp".into()), scope: None }),
    );
    let mut body = open().await.into_response().into_body().into_data_stream();
    let mut baseline = std::collections::HashMap::new();
    for _ in 0..2 {
        let event = next_family(&mut body).await;
        baseline.insert(event["sessionID"].as_str().unwrap().to_string(), event["snapshot"].clone());
    }
    assert_eq!(baseline.len(), 2);
    for session in [&root, &other] {
        assert_eq!(baseline[session.id.as_str()]["branches"], json!([]));
        assert_eq!(baseline[session.id.as_str()]["directory"], "/tmp");
        assert!(baseline[session.id.as_str()]["executionId"].is_null());
    }
    state.inner.store.admit_execution_activity(root.id.as_str(), "family-execution", "message", "")
        .await.unwrap().unwrap();
    state.inner.store.register_execution_subtask(
        "family-execution", root.id.as_str(), root.id.as_str(), child.id.as_str(),
        &state.inner.execution_owner_id, now_millis(),
    ).await.unwrap();
    // Hidden root cannot leak; the cross-directory child is authorized by root.
    for session in [&hidden, &child] {
        state.publish(EventPayload::new(event_type::SESSION_CREATED, json!({"info": session})));
    }
    let started = next_family(&mut body).await;
    assert_eq!(started["sessionID"], root.id.as_str());
    let branch = &started["snapshot"]["branches"][0];
    assert_eq!(branch["sessionId"], child.id.as_str());
    assert_eq!(branch["parentSessionId"], root.id.as_str());
    assert_eq!(branch["title"], child.title);
    assert_eq!(branch["agent"], "explore");
    assert_eq!(branch["depth"], 1);
    assert_eq!(branch["permissionPending"], false);
    assert_eq!(started["snapshot"]["executionId"], "family-execution");
    let typed: neoism_agent_core::CatalogFamilySnapshot =
        serde_json::from_value(started["snapshot"].clone()).unwrap();
    assert_eq!(serde_json::to_value(&typed).unwrap(), started["snapshot"]);
    assert!(typed.branches[0].started_at.is_some());
    let request = pending(&child);
    state.inner.permissions.write().await.insert(request.id.clone(), request.clone());
    state.publish(EventPayload::new(event_type::PERMISSION_ASKED, json!(request)));
    assert_eq!(next_family(&mut body).await["snapshot"]["branches"][0]["permissionPending"], true);
    state.inner.permissions.write().await.clear();
    state.publish(EventPayload::new(event_type::PERMISSION_REPLIED, json!({"requestID": request.id})));
    assert_eq!(next_family(&mut body).await["snapshot"]["branches"][0]["permissionPending"], false);
    child.title = "Updated sidebar task".into();
    state.inner.store.update_session(&child).await.unwrap();
    state.publish(EventPayload::new(event_type::SESSION_UPDATED, json!({"info": child})));
    assert_eq!(next_family(&mut body).await["snapshot"]["branches"][0]["title"], child.title);
    state.inner.store.finish_execution_subtask("family-execution", child.id.as_str(), "completed")
        .await.unwrap();
    // A stale queued runtime is just a trigger; completion must remain authoritative.
    state.publish(EventPayload::new(event_type::SESSION_EXECUTION_UPDATED,
        json!({"sessionID": root.id, "runtime": started["snapshot"]})));
    let completed = next_family(&mut body).await;
    assert_eq!(completed["snapshot"]["branches"][0]["status"], "completed");
    assert!(completed["snapshot"]["familyRevision"].as_u64().unwrap()
        > started["snapshot"]["familyRevision"].as_u64().unwrap());
    assert_list(&state, root.id.as_str(), "idle").await;
    drop(body);
    let mut body = open().await.into_response().into_body().into_data_stream();
    let mut reconnected = Vec::new();
    for _ in 0..2 { reconnected.push(next_family(&mut body).await); }
    assert!(reconnected.iter().any(|event| event == &completed));
    state.inner.store.delete_session(root.id.as_str()).await.unwrap();
    // Cached metadata authorizes a deletion even without an info payload.
    state.publish(EventPayload::new(event_type::SESSION_DELETED, json!({"sessionID": root.id})));
    let cleared = next_family(&mut body).await;
    assert_eq!(cleared["sessionID"], root.id.as_str());
    assert_eq!(cleared["snapshot"]["branches"], json!([]));
    drop(body);
    state.shutdown().await.unwrap();
    cleanup_sqlite_files(&path);
}

async fn next_activity<S, T, E>(body: &mut S) -> Value
where
    S: futures::Stream<Item = Result<T, E>> + Unpin,
    T: AsRef<[u8]>,
    E: std::fmt::Debug,
{
    tokio::time::timeout(Duration::from_secs(8), async {
        loop {
            let chunk = body.next().await.expect("SSE open").expect("SSE data");
            let text = std::str::from_utf8(chunk.as_ref()).unwrap();
            assert!(
                !text.contains("event: session.status"),
                "raw status must not override family: {text}"
            );
            if text.contains("event: session.catalog.activity") {
                let data = text.lines().find_map(|l| l.strip_prefix("data: ")).unwrap();
                let envelope: Value = serde_json::from_str(data).unwrap();
                return envelope["data"].clone();
            }
        }
    })
    .await
    .expect("catalog projection arrives")
}

async fn stream(state: &AppState) -> axum::response::Response {
    app(state.clone())
        .oneshot(
            Request::builder()
                .uri("/v2/session-catalog/events?directory=%2Ftmp")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap()
}

async fn wait_index(state: &AppState) {
    // The production serve entrypoint starts backfill; bare test routers do not.
    if !state.inner.store.session_list_index_ready().await.unwrap() {
        state.start_session_list_backfill();
    }
    tokio::time::timeout(Duration::from_secs(3), async {
        while !state.inner.store.session_list_index_ready().await.unwrap() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("catalog index ready");
}

async fn assert_list(state: &AppState, root: &str, expected: &str) {
    wait_index(state).await;
    let response = app(state.clone())
        .oneshot(
            Request::builder()
                .uri("/v2/sessions?roots=true&directory=%2Ftmp&limit=10")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let page: Value = response_json(response).await;
    let item = page["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["id"] == root)
        .unwrap();
    assert_eq!(item["catalogActivity"], expected, "{page}");
    let info: Value = response_json(
        app(state.clone())
            .oneshot(
                Request::builder()
                    .uri(format!("/v2/sessions/{root}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(info["catalogActivity"], expected);
    assert!(!state
        .inner
        .store
        .get_session(root)
        .await
        .unwrap()
        .unwrap()
        .extra
        .contains_key("catalogActivity"));
}

async fn reply_permission(state: &AppState, id: &str) {
    let response = app(state.clone())
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri(format!("/v2/interactions/permissions/{id}/reply"))
                .header("content-type", "application/json")
                .body(Body::from(r#"{"reply":"once"}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
}

fn pending(child: &SessionInfo) -> PermissionRequestInfo {
    PermissionRequestInfo {
        id: "permission-catalog".into(),
        session_id: child.id.to_string(),
        message_id: "message".into(),
        title: "Allow".into(),
        permission: "read".into(),
        patterns: vec!["*".into()],
        always: vec![],
        tool: None,
        metadata: None,
    }
}

#[tokio::test]
async fn catalog_activity_outstanding_child_baseline_reconnect_and_stale_edges() {
    let path = std::env::temp_dir().join(format!(
        "catalog-activity-{}.sqlite3",
        Id::ascending(IdKind::Event)
    ));
    let state = AppState::open_database(path.clone()).await.unwrap();
    let mut root = store_test_session(&neoism_agent_core::new_session_id(), now_millis());
    let mut child =
        store_test_session(&neoism_agent_core::new_session_id(), now_millis());
    child.parent_id = Some(root.id.clone());
    child.directory = "/tmp/catalog-child-worktree".into();
    let mut foreign =
        store_test_session(&neoism_agent_core::new_session_id(), now_millis());
    foreign.directory = "/foreign".into();
    for s in [&root, &child, &foreign] {
        state.inner.store.insert_session(s).await.unwrap();
    }
    let execution = state
        .inner
        .store
        .admit_execution_activity(root.id.as_str(), "catalog-execution", "message", "")
        .await
        .unwrap()
        .unwrap();
    root.extra.insert(
        crate::execution_activity::EXECUTION_ID_KEY.into(),
        json!(execution.execution_id),
    );
    root.extra.insert(
        crate::execution_activity::EXECUTION_ROOT_KEY.into(),
        json!(root.id),
    );
    state.inner.store.update_session(&root).await.unwrap();
    crate::execution_activity::register_subtask(&state, &root, child.id.as_str())
        .await
        .unwrap();
    // Outstanding children are not the root's own live work.
    assert_list(&state, root.id.as_str(), "idle").await;
    let mut body = stream(&state).await.into_body().into_data_stream();
    assert_eq!(
        next_activity(&mut body).await,
        json!({"sessionID": root.id, "activity": "idle", "neoCompleted": false})
    );
    // Foreign trigger is excluded; cross-directory child's trigger belongs to root.
    for id in [&foreign.id, &child.id, &root.id] {
        state.publish(EventPayload::new(
            event_type::SESSION_STATUS,
            json!({"sessionID": id, "status": {"type": "idle"}}),
        ));
    }
    for _ in 0..2 {
        assert_eq!(next_activity(&mut body).await["activity"], "idle");
    }
    drop(body);
    let mut body = stream(&state).await.into_body().into_data_stream();
    assert_eq!(next_activity(&mut body).await["activity"], "idle");
    // Pending permission wins even over an outstanding branch.
    let request = pending(&child);
    state
        .inner
        .permissions
        .write()
        .await
        .insert(request.id.clone(), request.clone());
    state.publish(EventPayload::new(
        event_type::PERMISSION_ASKED,
        json!(request),
    ));
    assert_eq!(next_activity(&mut body).await["activity"], "permission");
    assert_list(&state, root.id.as_str(), "permission").await;
    reply_permission(&state, &request.id).await;
    assert_eq!(next_activity(&mut body).await["activity"], "idle");
    let stale_runtime = state
        .inner
        .store
        .get_session_runtime_snapshot(root.id.as_str())
        .await
        .unwrap();
    crate::execution_activity::finish_subtask_for_child(
        &state,
        child.id.as_str(),
        "completed",
    )
    .await
    .unwrap();
    // Branch-terminal and execution-terminal edges both project Idle.
    for _ in 0..2 {
        assert_eq!(next_activity(&mut body).await["activity"], "idle");
    }
    // Late busy payload cannot revive a completed branch.
    state.publish(EventPayload::new(
        event_type::SESSION_STATUS,
        json!({"sessionID": child.id, "status": {"type": "busy"}}),
    ));
    assert_eq!(next_activity(&mut body).await["activity"], "idle");
    state.publish(EventPayload::new(
        event_type::SESSION_EXECUTION_UPDATED,
        json!({"sessionID": root.id, "runtime": stale_runtime}),
    ));
    assert_eq!(next_activity(&mut body).await["activity"], "idle");
    assert_list(&state, root.id.as_str(), "idle").await;
    drop(body);
    state.shutdown().await.unwrap();
    cleanup_sqlite_files(&path);
}

#[tokio::test]
async fn catalog_activity_provider_segments_are_root_owned_across_http_and_sse() {
    use crate::execution_activity::{begin_provider_segment, end_provider_segment};

    let path = std::env::temp_dir().join(format!(
        "catalog-provider-segments-{}.sqlite3",
        Id::ascending(IdKind::Event)
    ));
    let state = AppState::open_database(path.clone()).await.unwrap();
    let mut root = store_test_session(&neoism_agent_core::new_session_id(), now_millis());
    let mut child =
        store_test_session(&neoism_agent_core::new_session_id(), now_millis());
    child.parent_id = Some(root.id.clone());
    child.directory = "/tmp/catalog-provider-child-worktree".into();
    for session in [&root, &child] {
        state.inner.store.insert_session(session).await.unwrap();
    }
    let execution = state
        .inner
        .store
        .admit_execution_activity(root.id.as_str(), "provider-overlap", "message", "")
        .await
        .unwrap()
        .unwrap();
    root.extra.insert(
        crate::execution_activity::EXECUTION_ID_KEY.into(),
        json!(execution.execution_id),
    );
    root.extra.insert(
        crate::execution_activity::EXECUTION_ROOT_KEY.into(),
        json!(root.id),
    );
    state.inner.store.update_session(&root).await.unwrap();
    assert!(crate::execution_activity::register_subtask(&state, &root, child.id.as_str())
        .await
        .unwrap());

    // The aggregate contains provider work, but the root's own segments are empty.
    let child_segment = begin_provider_segment(&state, child.id.as_str())
        .await
        .expect("child provider segment");
    assert_list(&state, root.id.as_str(), "idle").await;
    let mut body = stream(&state).await.into_body().into_data_stream();
    assert_eq!(
        next_activity(&mut body).await,
        json!({"sessionID": root.id, "activity": "idle", "neoCompleted": false})
    );
    drop(body);
    let mut body = stream(&state).await.into_body().into_data_stream();
    assert_eq!(next_activity(&mut body).await["activity"], "idle");

    // Both active: a child must never hide simultaneous root provider work.
    let root_segment = begin_provider_segment(&state, root.id.as_str())
        .await
        .expect("root provider segment");
    assert_eq!(next_activity(&mut body).await["activity"], "running");
    assert_list(&state, root.id.as_str(), "running").await;
    drop(body);
    let mut body = stream(&state).await.into_body().into_data_stream();
    assert_eq!(next_activity(&mut body).await["activity"], "running");

    // Root finishes while the same child is still in its provider request.
    end_provider_segment(Some(root_segment)).await;
    assert_eq!(next_activity(&mut body).await["activity"], "idle");
    assert_list(&state, root.id.as_str(), "idle").await;
    drop(body);
    let mut body = stream(&state).await.into_body().into_data_stream();
    assert_eq!(next_activity(&mut body).await["activity"], "idle");

    // Root resumes before the child finishes: Running must return immediately.
    let root_segment = begin_provider_segment(&state, root.id.as_str())
        .await
        .expect("resumed root provider segment");
    assert_eq!(next_activity(&mut body).await["activity"], "running");
    assert_list(&state, root.id.as_str(), "running").await;
    end_provider_segment(Some(child_segment)).await;
    assert_eq!(next_activity(&mut body).await["activity"], "running");
    assert_list(&state, root.id.as_str(), "running").await;
    let child_segment = begin_provider_segment(&state, child.id.as_str())
        .await
        .expect("resumed child provider segment");
    assert_eq!(next_activity(&mut body).await["activity"], "running");
    assert_list(&state, root.id.as_str(), "running").await;
    end_provider_segment(Some(root_segment)).await;
    assert_eq!(next_activity(&mut body).await["activity"], "idle");
    assert_list(&state, root.id.as_str(), "idle").await;
    end_provider_segment(Some(child_segment)).await;
    assert_eq!(next_activity(&mut body).await["activity"], "idle");
    assert_list(&state, root.id.as_str(), "idle").await;
    drop(body);
    state.shutdown().await.unwrap();
    cleanup_sqlite_files(&path);
}

#[tokio::test]
async fn catalog_activity_background_permission_and_model_overlap_priority() {
    use crate::background_job::{BackgroundJob, BackgroundJobStatus};
    let path = std::env::temp_dir().join(format!(
        "catalog-background-{}.sqlite3",
        Id::ascending(IdKind::Event)
    ));
    let state = AppState::open_database(path.clone()).await.unwrap();
    let root = store_test_session(&neoism_agent_core::new_session_id(), now_millis());
    let mut child =
        store_test_session(&neoism_agent_core::new_session_id(), now_millis());
    child.parent_id = Some(root.id.clone());
    for s in [&root, &child] {
        state.inner.store.insert_session(s).await.unwrap();
    }
    // An unfinished execution without live work must NOT turn background red white.
    state
        .inner
        .store
        .admit_execution_activity(root.id.as_str(), "background-execution", "message", "")
        .await
        .unwrap();
    let runtime = state.workspace_runtime(&root.directory).await.unwrap();
    let generation = runtime.snapshot();
    let background = generation.background().unwrap();
    background.jobs.write().await.insert(
        "catalog-job".into(),
        BackgroundJob {
            snapshot_metadata: None,
            id: "catalog-job".into(),
            session_id: child.id.to_string(),
            description: "job".into(),
            command: "true".into(),
            cwd: "/tmp".into(),
            shell: "sh".into(),
            status: BackgroundJobStatus::Running,
            started_at: now_millis(),
            finished_at: None,
            exit_code: None,
            signal: None,
            pid: None,
            timeout_ms: 1000,
            output_limit_bytes: 1000,
            output_truncated: false,
            output: String::new(),
            error: None,
            command_patterns: vec![],
            always_patterns: vec![],
            external_dirs: vec![],
        },
    );
    let mut body = stream(&state).await.into_body().into_data_stream();
    assert_eq!(next_activity(&mut body).await["activity"], "background");
    assert_list(&state, root.id.as_str(), "background").await;
    state
        .inner
        .statuses
        .write()
        .await
        .insert(child.id.to_string(), SessionStatus::Busy { queue: None });
    state.publish(EventPayload::new(
        event_type::SESSION_STATUS,
        json!({"sessionID": child.id, "status": {"type": "idle"}}),
    ));
    assert_eq!(next_activity(&mut body).await["activity"], "background");
    assert_list(&state, root.id.as_str(), "background").await;
    // Root Busy still outranks background even with a Busy child present.
    state
        .inner
        .statuses
        .write()
        .await
        .insert(root.id.to_string(), SessionStatus::Busy { queue: None });
    state.publish(EventPayload::new(
        event_type::SESSION_STATUS,
        json!({"sessionID": root.id, "status": {"type": "busy"}}),
    ));
    assert_eq!(next_activity(&mut body).await["activity"], "running");
    assert_list(&state, root.id.as_str(), "running").await;
    let request = pending(&child);
    state
        .inner
        .permissions
        .write()
        .await
        .insert(request.id.clone(), request.clone());
    state.publish(EventPayload::new(
        event_type::PERMISSION_ASKED,
        json!(request),
    ));
    assert_eq!(next_activity(&mut body).await["activity"], "permission");
    state.inner.permissions.write().await.clear();
    state.inner.statuses.write().await.clear();
    // Unknown requestID also clears yellow via an authoritative scoped baseline.
    state.publish(EventPayload::new(
        event_type::PERMISSION_REPLIED,
        json!({"requestID": "unknown"}),
    ));
    assert_eq!(next_activity(&mut body).await["activity"], "background");
    // A terminal child with an actual residual Busy ledger must not mask red.
    state
        .inner
        .store
        .register_execution_subtask(
            "background-execution",
            root.id.as_str(),
            root.id.as_str(),
            child.id.as_str(),
            &state.inner.execution_owner_id,
            now_millis(),
        )
        .await
        .unwrap();
    assert!(state
        .inner
        .store
        .finish_execution_subtask("background-execution", child.id.as_str(), "completed")
        .await
        .unwrap());
    state
        .inner
        .statuses
        .write()
        .await
        .insert(child.id.to_string(), SessionStatus::Busy { queue: None });
    state.publish(EventPayload::new(
        event_type::SESSION_STATUS,
        json!({"sessionID": child.id, "status": {"type": "busy"}}),
    ));
    assert_eq!(next_activity(&mut body).await["activity"], "background");
    assert_list(&state, root.id.as_str(), "background").await;
    background.jobs.write().await.clear();
    state.publish(EventPayload::new(
        event_type::SESSION_BACKGROUND_TASKS_UPDATED,
        json!({"sessionID": child.id, "tasks": ["stale"]}),
    ));
    assert_eq!(next_activity(&mut body).await["activity"], "idle");
    drop(body);
    drop(background);
    drop(generation);
    drop(runtime);
    state.shutdown().await.unwrap();
    cleanup_sqlite_files(&path);
}

#[tokio::test]
async fn catalog_activity_terminal_child_busy_ledger_is_not_resurrection_authority() {
    let path = std::env::temp_dir().join(format!(
        "catalog-terminal-ledger-{}.sqlite3",
        Id::ascending(IdKind::Event)
    ));
    let state = AppState::open_database(path.clone()).await.unwrap();
    let root = store_test_session(&neoism_agent_core::new_session_id(), now_millis());
    let mut child =
        store_test_session(&neoism_agent_core::new_session_id(), now_millis());
    child.parent_id = Some(root.id.clone());
    for s in [&root, &child] {
        state.inner.store.insert_session(s).await.unwrap();
    }
    state
        .inner
        .store
        .admit_execution_activity(root.id.as_str(), "terminal-ledger", "message", "")
        .await
        .unwrap();
    state
        .inner
        .store
        .register_execution_subtask(
            "terminal-ledger",
            root.id.as_str(),
            root.id.as_str(),
            child.id.as_str(),
            &state.inner.execution_owner_id,
            now_millis(),
        )
        .await
        .unwrap();
    assert!(state
        .inner
        .store
        .finish_execution_subtask("terminal-ledger", child.id.as_str(), "failed")
        .await
        .unwrap());
    state
        .inner
        .statuses
        .write()
        .await
        .insert(child.id.to_string(), SessionStatus::Busy { queue: None });
    let snapshot = state
        .inner
        .store
        .get_session_runtime_snapshot(root.id.as_str())
        .await
        .unwrap();
    assert_eq!(snapshot.branches[0].status, "failed");
    assert!(snapshot.execution.unwrap().active_segments.is_empty());
    assert!(state
        .inner
        .session_coordinator
        .active_runs()
        .await
        .is_empty());
    assert!(
        !state
            .inner
            .session_coordinator
            .worker_active(child.id.as_str())
            .await
    );
    assert_eq!(
        crate::session_queue::queued_prompt_count(&state, child.id.as_str()).await,
        0
    );
    assert_list(&state, root.id.as_str(), "idle").await;
    let mut body = stream(&state).await.into_body().into_data_stream();
    assert_eq!(next_activity(&mut body).await["activity"], "idle");
    state.publish(EventPayload::new(
        event_type::SESSION_STATUS,
        json!({"sessionID": child.id, "status": {"type": "busy"}}),
    ));
    assert_eq!(next_activity(&mut body).await["activity"], "idle");
    drop(body);
    // A resumed child owns a live run, but cannot make the root Running.
    let run = crate::session_run::start_session_run(&state, &child.id)
        .await
        .unwrap();
    assert_list(&state, root.id.as_str(), "idle").await;
    // Nor may child work suppress the root's own active-run fallback.
    let root_run = crate::session_run::start_session_run(&state, &root.id)
        .await
        .unwrap();
    assert_list(&state, root.id.as_str(), "running").await;
    crate::session_run::finish_session_run(&state, root.id.as_str(), &root_run.id).await;
    assert_list(&state, root.id.as_str(), "idle").await;
    crate::session_run::finish_session_run(&state, child.id.as_str(), &run.id).await;
    state
        .inner
        .statuses
        .write()
        .await
        .insert(child.id.to_string(), SessionStatus::Busy { queue: None });
    assert_list(&state, root.id.as_str(), "idle").await;
    // Root status fallback is deliberately preserved.
    state
        .inner
        .statuses
        .write()
        .await
        .insert(root.id.to_string(), SessionStatus::Busy { queue: None });
    assert_list(&state, root.id.as_str(), "running").await;
    state.shutdown().await.unwrap();
    cleanup_sqlite_files(&path);
}

#[tokio::test]
async fn catalog_activity_clears_permission_when_waiting_handler_is_dropped() {
    let path = std::env::temp_dir().join(format!(
        "catalog-drop-permission-{}.sqlite3",
        Id::ascending(IdKind::Event)
    ));
    let state = AppState::open_database(path.clone()).await.unwrap();
    let root = store_test_session(&neoism_agent_core::new_session_id(), now_millis());
    state.inner.store.insert_session(&root).await.unwrap();
    let mut body = stream(&state).await.into_body().into_data_stream();
    assert_eq!(next_activity(&mut body).await["activity"], "idle");

    let handler = tokio::spawn({
        let state = state.clone();
        let session_id = root.id.clone();
        async move {
            let error = crate::permission_runtime::permission_required_many(
                "read", vec!["file.txt".into()],
            );
            crate::permission_runtime::ask_permission_for_tool_cancellable(
                &state,
                &session_id,
                &Id::ascending(IdKind::Message),
                "call",
                "read",
                &json!({}),
                &error.to_string(),
                Some(Default::default()),
            )
            .await
        }
    });
    assert_eq!(next_activity(&mut body).await["activity"], "permission");
    // A harness can drop the handler without letting it poll its cancellation branch.
    handler.abort();
    assert!(handler.await.unwrap_err().is_cancelled());
    assert_eq!(
        next_activity(&mut body).await,
        json!({"sessionID": root.id, "activity": "idle", "neoCompleted": false})
    );
    assert!(state.inner.store.list_pending_permissions().await.unwrap().is_empty());

    drop(body);
    state.shutdown().await.unwrap();
    cleanup_sqlite_files(&path);
}

#[tokio::test]
async fn catalog_activity_real_permission_reply_sessionless_fallback_reprojects() {
    let path = std::env::temp_dir().join(format!(
        "catalog-real-reply-{}.sqlite3",
        Id::ascending(IdKind::Event)
    ));
    let state = AppState::open_database(path.clone()).await.unwrap();
    let root = store_test_session(&neoism_agent_core::new_session_id(), now_millis());
    let mut child =
        store_test_session(&neoism_agent_core::new_session_id(), now_millis());
    child.parent_id = Some(root.id.clone());
    for s in [&root, &child] {
        state.inner.store.insert_session(s).await.unwrap();
    }
    let request = pending(&child);
    state
        .inner
        .store
        .save_permission_request(&request)
        .await
        .unwrap();
    state
        .inner
        .permissions
        .write()
        .await
        .insert(request.id.clone(), request.clone());
    let mut body = stream(&state).await.into_body().into_data_stream();
    assert_eq!(next_activity(&mut body).await["activity"], "permission");
    // Leave only durable authority so interaction.rs takes its real sessionless
    // fallback branch (not a hand-published mock PERMISSION_REPLIED payload).
    state.inner.permissions.write().await.remove(&request.id);
    let mut events = state.subscribe();
    reply_permission(&state, &request.id).await;
    let reply = events.recv().await.unwrap();
    assert_eq!(reply.kind, event_type::PERMISSION_REPLIED);
    assert_eq!(reply.properties["requestID"], request.id);
    assert!(reply.properties.get("sessionID").is_none());
    assert_eq!(
        next_activity(&mut body).await,
        json!({"sessionID": root.id, "activity": "idle", "neoCompleted": false})
    );
    drop(body);
    state.shutdown().await.unwrap();
    cleanup_sqlite_files(&path);
}

#[tokio::test]
async fn catalog_activity_authorizes_owning_root_not_cross_directory_child() {
    use axum::{
        extract::{Query, State},
        response::IntoResponse,
        Extension,
    };
    let path = std::env::temp_dir().join(format!(
        "catalog-auth-{}.sqlite3",
        Id::ascending(IdKind::Event)
    ));
    let state = AppState::open_database(path.clone()).await.unwrap();
    let root = store_test_session(&neoism_agent_core::new_session_id(), now_millis());
    let mut child =
        store_test_session(&neoism_agent_core::new_session_id(), now_millis());
    child.parent_id = Some(root.id.clone());
    child.directory = "/foreign-worktree".into();
    let mut foreign =
        store_test_session(&neoism_agent_core::new_session_id(), now_millis());
    foreign.extra.insert(
        crate::caller::TENANT_EXTRA_KEY.into(),
        json!("other-tenant"),
    );
    for s in [&root, &child, &foreign] {
        state.inner.store.insert_session(s).await.unwrap();
    }
    let claims = crate::caller::CallerClaims {
        subject: "test".into(),
        workspace_id: None,
        tenant_id: "local".into(),
        directory_prefixes: vec!["/tmp".into()],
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
    let response = crate::v2_routes::v2_session_catalog_events(
        State(state.clone()),
        Some(Extension(claims.clone())),
        axum::http::HeaderMap::new(),
        Query(crate::v2_routes::SessionCatalogQuery {
            directory: Some("/tmp".into()),
            scope: None,
        }),
    )
    .await
    .into_response();
    let mut body = response.into_body().into_data_stream();
    assert_eq!(
        next_activity(&mut body).await,
        json!({"sessionID": root.id, "activity": "idle", "neoCompleted": false})
    );
    state
        .inner
        .statuses
        .write()
        .await
        .insert(child.id.to_string(), SessionStatus::Busy { queue: None });
    for s in [&foreign, &child] {
        state.publish(EventPayload::new(
            event_type::SESSION_STATUS,
            json!({"sessionID": s.id}),
        ));
    }
    assert_eq!(
        next_activity(&mut body).await,
        json!({"sessionID": root.id, "activity": "idle", "neoCompleted": false})
    );
    wait_index(&state).await;
    let page = crate::v2_routes::v2_session_list(
        State(state.clone()),
        Query(crate::SessionListQuery {
            directory: Some("/tmp".into()),
            exact_directory: false,
            exclude_pinned: false,
            roots: Some("true".into()),
            path: None,
            start: None,
            search: None,
            limit: Some(10),
            cursor: None,
        }),
        Some(Extension(claims)),
    )
    .await
    .unwrap()
    .0;
    assert_eq!(page.items.len(), 1);
    assert_eq!(page.items[0].info.id, root.id);
    assert_eq!(
        serde_json::to_value(&page.items[0]).unwrap()["catalogActivity"],
        "idle"
    );
    drop(body);
    state.shutdown().await.unwrap();
    cleanup_sqlite_files(&path);
}

#[tokio::test]
async fn catalog_activity_retains_root_metadata_and_does_not_revive_deleted_roots() {
    let path = std::env::temp_dir().join(format!(
        "catalog-metadata-{}.sqlite3",
        Id::ascending(IdKind::Event)
    ));
    let state = AppState::open_database(path.clone()).await.unwrap();
    let mut root = store_test_session(&neoism_agent_core::new_session_id(), now_millis());
    state.inner.store.insert_session(&root).await.unwrap();
    let mut body = stream(&state).await.into_body().into_data_stream();
    assert_eq!(next_activity(&mut body).await["activity"], "idle");
    let stale_info = root.clone();
    root.title = "Fresh authoritative title".into();
    state.inner.store.update_session(&root).await.unwrap();
    state.publish(EventPayload::new(
        event_type::SESSION_UPDATED,
        json!({"sessionID": root.id, "info": stale_info}),
    ));
    let update = tokio::time::timeout(Duration::from_secs(2), body.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let update = String::from_utf8_lossy(&update);
    assert!(
        update.contains("event: session.updated")
            && update.contains("Fresh authoritative title")
            && update.contains("catalogActivity"),
        "{update}"
    );
    assert_eq!(next_activity(&mut body).await["activity"], "idle");
    state
        .inner
        .store
        .delete_session(root.id.as_str())
        .await
        .unwrap();
    state.publish(EventPayload::new(
        event_type::SESSION_DELETED,
        json!({"sessionID": root.id, "info": root}),
    ));
    let deleted = tokio::time::timeout(Duration::from_secs(2), body.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(String::from_utf8_lossy(&deleted).contains("event: session.deleted"));
    assert_eq!(next_activity(&mut body).await["activity"], "idle");
    state.publish(EventPayload::new(
        event_type::SESSION_UPDATED,
        json!({"sessionID": root.id, "info": stale_info}),
    ));
    let next = store_test_session(&neoism_agent_core::new_session_id(), now_millis());
    state.inner.store.insert_session(&next).await.unwrap();
    state.publish(EventPayload::new(
        event_type::SESSION_CREATED,
        json!({"sessionID": next.id, "info": next}),
    ));
    let created = tokio::time::timeout(Duration::from_secs(2), body.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let created = String::from_utf8_lossy(&created);
    assert!(
        created.contains("event: session.created")
            && created.contains(next.id.as_str())
            && !created.contains(root.id.as_str()),
        "{created}"
    );
    drop(body);
    state.shutdown().await.unwrap();
    cleanup_sqlite_files(&path);
}

#[tokio::test]
async fn catalog_activity_existing_lease_loop_notifies_expired_provider_repair() {
    let path = std::env::temp_dir().join(format!(
        "catalog-repair-{}.sqlite3",
        Id::ascending(IdKind::Event)
    ));
    let state = AppState::open_database(path.clone()).await.unwrap();
    let root = store_test_session(&neoism_agent_core::new_session_id(), now_millis());
    state.inner.store.insert_session(&root).await.unwrap();
    state
        .inner
        .store
        .admit_execution_activity(root.id.as_str(), "repair-execution", "message", "")
        .await
        .unwrap();
    state
        .inner
        .store
        .heartbeat_execution_owner("expired-owner", now_millis())
        .await
        .unwrap();
    state
        .inner
        .store
        .insert_execution_segment(
            root.id.as_str(),
            "repair-execution",
            "orphan-segment",
            "expired-owner",
            root.id.as_str(),
            1,
        )
        .await
        .unwrap();
    let mut body = stream(&state).await.into_body().into_data_stream();
    assert_eq!(next_activity(&mut body).await["activity"], "running");
    state
        .inner
        .store
        .heartbeat_execution_owner("expired-owner", 1)
        .await
        .unwrap();
    assert_eq!(next_activity(&mut body).await["activity"], "idle");
    drop(body);
    state.shutdown().await.unwrap();
    cleanup_sqlite_files(&path);
}
