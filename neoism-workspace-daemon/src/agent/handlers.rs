use super::*;
use neoism_protocol::agent::HistoryAttachment;

// -- Session lifecycle ------------------------------------------------------

pub(crate) async fn handle_fork_thread(inner: Arc<AgentInner>, session_id: String, message_id: Option<String>) {
    // A fork made from the chat is a conversation of its own, listed beside its source.
    let mut body = serde_json::Map::new();
    body.insert("detached".into(), Value::Bool(true));
    if let Some(message_id) = message_id { body.insert("messageId".into(), Value::String(message_id)); }
    let path = format!("/v2/sessions/{}/fork", percent_encode(&session_id));
    let message = match http_post_json(&inner, &path, &Value::Object(body)).await {
        Ok(value) => match value.get("id").and_then(Value::as_str) {
            Some(id) => AgentServerMessage::ThreadForked { session_id: id.to_owned(), source_session_id: session_id },
            None => AgentServerMessage::Error { message: "The agent server did not return the forked conversation.".into() },
        },
        Err(error) => AgentServerMessage::Error { message: format!("Could not fork the conversation: {error}") },
    };
    let _ = inner.tx.send(message);
}

pub(crate) async fn handle_create_thread(
    inner: Arc<AgentInner>,
    title: Option<String>,
    directory: Option<String>,
    agent: Option<String>,
    model: Option<String>,
    connection_id: Option<String>,
    thinking: Option<String>,
    external_provider: Option<String>,
    bind_stream: bool,
) {
    let mut body = serde_json::Map::new();
    if let Some(provider) = external_provider {
        body.insert("externalProvider".into(), Value::String(provider));
    }
    if let Some(title) = title.clone() {
        body.insert("title".to_string(), Value::String(title));
    }
    if let Some(agent) = agent.clone() {
        body.insert("agent".to_string(), Value::String(agent));
    }
    if let Some(model_ref) = model.as_deref().filter(|m| !m.is_empty()) {
        if let Some((provider_id, model_id)) = split_model_ref(model_ref) {
            body.insert(
                "model".to_string(),
                json!({
                    "providerId": provider_id,
                    "id": model_id,
                    "connectionId": connection_id.clone(),
                    "variant": thinking.clone(),
                }),
            );
        }
    }
    let path = match directory.as_deref() {
        Some(dir) if !dir.is_empty() => {
            format!("/v2/sessions?directory={}", percent_encode(dir))
        }
        _ => "/v2/sessions".to_string(),
    };
    match http_post_json(&inner, &path, &Value::Object(body)).await {
        Ok(value) => {
            let session_id = value
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let resolved_title = value
                .get("title")
                .and_then(Value::as_str)
                .map(str::to_string)
                .or(title);
            let resolved_dir = value
                .get("directory")
                .and_then(Value::as_str)
                .map(str::to_string)
                .or(directory);
            let resolved_agent = value
                .get("agent")
                .and_then(Value::as_str)
                .map(str::to_string)
                .or(agent);
            let resolved_model = value
                .get("model")
                .and_then(model_label_from_value)
                .or(model);
            let _ = inner.tx.send(AgentServerMessage::ThreadCreated {
                session_id: session_id.clone(),
                title: resolved_title,
                directory: resolved_dir,
                agent: resolved_agent.clone(),
                model: resolved_model,
            });
            let _ = inner.tx.send(AgentServerMessage::ProviderState {
                session_id: session_id.clone(),
                authoritative: true,
                provider_id: value
                    .get("model")
                    .and_then(|model| model.get("providerId"))
                    .and_then(Value::as_str)
                    .map(str::to_string),
                model: value.get("model").and_then(model_label_from_value),
                connection_id: value
                    .get("model")
                    .and_then(|model| model.get("connectionId"))
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .or(connection_id),
                agent: resolved_agent,
                thinking: value
                    .get("model")
                    .and_then(|model| model.get("variant"))
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .or(thinking),
                context_limit: None,
            });
            // Auto-bind the SSE stream so deltas start flowing.
            if bind_stream && !session_id.is_empty() {
                start_event_stream(&inner, &session_id);
            }
        }
        Err(err) => emit_error(&inner.tx, err),
    }
}

pub(crate) async fn handle_switch_thread(inner: Arc<AgentInner>, session_id: String, bind_stream: bool) {
    // Verify the session exists; if it does, bind the SSE stream and
    // ack with `ThreadSwitched`.
    match http_get_json(&inner, &format!("/v2/sessions/{session_id}")).await {
        Ok(value) => {
            if bind_stream { start_event_stream(&inner, &session_id); }
            let _ = inner.tx.send(AgentServerMessage::ThreadSwitched {
                session_id: session_id.clone(),
            });
            let _ = inner.tx.send(AgentServerMessage::ProviderState {
                session_id,
                authoritative: true,
                provider_id: value
                    .get("model")
                    .and_then(|model| model.get("providerId"))
                    .and_then(Value::as_str)
                    .map(str::to_string),
                model: value.get("model").and_then(model_label_from_value),
                connection_id: value
                    .get("model")
                    .and_then(|model| model.get("connectionId"))
                    .and_then(Value::as_str)
                    .map(str::to_string),
                agent: value
                    .get("agent")
                    .and_then(Value::as_str)
                    .map(str::to_string),
                thinking: value
                    .get("model")
                    .and_then(|model| model.get("variant"))
                    .and_then(Value::as_str)
                    .map(str::to_string),
                context_limit: None,
            });
        }
        Err(err) => emit_error(&inner.tx, err),
    }
}

pub(crate) async fn handle_delete_thread(inner: Arc<AgentInner>, session_id: String) {
    stop_event_stream(&inner, &session_id);
    cancel_inflight(&inner, &session_id);
    match http_delete(&inner, &format!("/v2/sessions/{session_id}")).await {
        Ok(()) => {
            let _ = inner
                .tx
                .send(AgentServerMessage::ThreadDeleted { session_id });
        }
        Err(err) => emit_error(&inner.tx, err),
    }
}

fn conversation_search_path(query: &str, directory: Option<&str>) -> String {
    let mut path = format!(
        "/v2/plugins/dev.neoism.semantic/search?q={}&limit=20&conversation=true",
        percent_encode(query)
    );
    if let Some(directory) = directory {
        path.push_str("&directory=");
        path.push_str(&percent_encode(directory));
    }
    path
}

#[cfg(test)]
mod search_scope_tests {
    use super::*;

    #[test]
    fn search_forwards_only_explicit_sidebar_directory() {
        let global = conversation_search_path("needle & thread", None);
        assert!(!global.contains("directory="));
        assert!(global.contains("q=needle%20%26%20thread"));
        let scoped = conversation_search_path("needle", Some("/work/a & b"));
        assert!(scoped.ends_with("&directory=%2Fwork%2Fa%20%26%20b"));
        assert!(scoped.contains("conversation=true"));
    }
}

/// Search uses the same authenticated bridge as listing; never derives cwd or
/// opens a second endpoint with broader credentials.
pub(crate) async fn handle_search_threads(
    inner: Arc<AgentInner>,
    query: String,
    generation: u64,
    directory: Option<String>,
) {
    let needle = query.trim();
    let (sessions, semantic, error) = if needle.is_empty() {
        (json!([]), json!({"hits": []}), None)
    } else {
        let content = conversation_search_path(needle, directory.as_deref());
        let result = http_get_json(&inner, &content).await;
        let error = result.as_ref().err().map(|error| format!("Search unavailable: {error}"));
        let mut semantic = result.unwrap_or(Value::Null);
        if let Some(hits) = semantic.get_mut("hits").and_then(Value::as_array_mut) {
            let mut metadata = std::collections::HashMap::new();
            for hit in hits.iter_mut() {
                let Some(id) = hit
                    .get("sessionId")
                    .or_else(|| hit.get("session_id"))
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                else {
                    continue;
                };
                if !metadata.contains_key(&id) {
                    let detail = if let Some(session) = hit.get("session").filter(|value| value.is_object()) {
                        Some(session.clone())
                    } else {
                        http_get_json(&inner, &format!("/v2/sessions/{}", percent_encode(&id))).await.ok()
                    };
                    metadata.insert(id.clone(), detail);
                }
                if let (Some(Some(detail)), Some(hit)) =
                    (metadata.get(&id), hit.as_object_mut())
                {
                    for key in [
                        "title",
                        "directory",
                        "projectID",
                        "source",
                        "externalProvider",
                    ] {
                        if let Some(value) = detail.get(key) {
                            hit.insert(key.to_owned(), value.clone());
                        }
                    }
                }
            }
        }
        (json!([]), semantic, error)
    };
    let _ = inner.tx.send(AgentServerMessage::ThreadSearchResult {
        generation,
        query,
        sessions,
        semantic,
        error,
    });
}

pub(crate) async fn handle_session_projects(
    inner: Arc<AgentInner>,
    catalog_identity: String,
    generation: u64,
) {
    let result = match http_get_json(&inner, "/v2/session-projects").await {
        Ok(value) => decode_session_projects(value),
        Err(error) => Err(error.to_string()),
    };
    let message = match result {
        Ok((items, pinned_sessions)) => AgentServerMessage::SessionProjects {
            catalog_identity,
            generation,
            items,
            pinned_sessions,
        },
        Err(message) => AgentServerMessage::SessionProjectsFailed {
            catalog_identity,
            generation,
            message,
        },
    };
    let _ = inner.tx.send(message);
}

fn decode_session_projects(value: Value) -> Result<(
    Vec<neoism_protocol::agent::SessionProjectSummary>,
    Vec<neoism_protocol::agent::SessionListInfo>,
), String> {
    let items = serde_json::from_value(value.get("items").cloned().unwrap_or(Value::Null))
        .map_err(|error| error.to_string())?;
    // Forward every authorized pin, without the five-row project-page cap or
    // lossy ThreadSummary conversion (external source keys must survive).
    let pinned_sessions = serde_json::from_value(value.get("pinnedSessions").cloned().unwrap_or_else(|| json!([])))
        .map_err(|error| error.to_string())?;
    Ok((items, pinned_sessions))
}

#[cfg(test)]
mod discovery_pin_tests {
    use super::*;

    #[test]
    fn discovery_forwards_all_pins_without_project_page_cap_or_metadata_loss() {
        let pins = (0..12).map(|i| json!({"id":format!("old-{i}"), "pinned":true,
            "directory":"/old", "time":{"updated":1}, "catalogActivity":"background",
            "externalAgent":{"provider":"codex", "sourceKey":format!("key-{i}"), "historyState":"neoism_only"}
        })).collect::<Vec<_>>();
        let (items, forwarded) = decode_session_projects(json!({"items":[], "pinnedSessions":pins})).unwrap();
        assert!(items.is_empty());
        assert_eq!(forwarded, pins);
        assert!(decode_session_projects(json!({"items":[]})).unwrap().1.is_empty());
    }
}

pub(crate) async fn handle_project_sessions(
    inner: Arc<AgentInner>,
    catalog_identity: String,
    directory: String,
    cursor: Option<String>,
    generation: u64,
) {
    // Exact requested directory, never the daemon cwd, and exactly five chats.
    let path = project_session_list_path(&directory, cursor.as_deref());
    let activity_generation = inner.activity_evidence.begin_list();
    let message = match http_get_json(&inner, &path).await {
        Ok(value) => {
            let mut threads = thread_summaries_from_sessions(&value, 5);
            if threads
                .iter()
                .any(|thread| thread.catalog_activity.is_none())
            {
                if let Some(statuses) = fetch_session_statuses(&inner).await {
                    apply_thread_busy_statuses(&mut threads, &statuses);
                }
            }
            let next_cursor = value
                .get("cursor")
                .and_then(|v| v.get("next"))
                .and_then(Value::as_str)
                .map(str::to_owned);
            AgentServerMessage::ProjectSessionPage {
                catalog_identity,
                directory,
                requested_cursor: cursor,
                generation,
                threads,
                next_cursor,
            }
        }
        Err(error) => AgentServerMessage::ProjectSessionPageFailed {
            catalog_identity,
            directory,
            requested_cursor: cursor,
            generation,
            message: error.to_string(),
        },
    };
    inner.activity_evidence.publish_page(&inner.tx, activity_generation, message);
}

pub(crate) async fn handle_list_threads(
    inner: Arc<AgentInner>,
    directory: Option<String>,
    limit: Option<u32>,
    cursor: Option<String>,
) {
    let filtered_dir = directory.as_deref().filter(|d| !d.is_empty());
    // Subscribe before listing: an unfiltered catalog must discover roots in
    // projects that have never appeared on any fetched page.
    super::events::start_catalog_event_stream(&inner, filtered_dir);
    fetch_thread_page(inner, directory, limit, cursor).await;
}

/// Catalog read without starting a stream (also used to recover after SSE reconnect).
pub(crate) async fn fetch_thread_page(
    inner: Arc<AgentInner>,
    directory: Option<String>,
    limit: Option<u32>,
    cursor: Option<String>,
) {
    let filtered_dir = directory.as_deref().filter(|d| !d.is_empty());
    let take = limit.unwrap_or(24).max(1) as usize;
    let path = session_list_path(filtered_dir, take, cursor.as_deref());
    let activity_generation = inner.activity_evidence.begin_list();
    match http_get_json(&inner, &path).await {
        Ok(value) => {
            let mut threads = thread_summaries_from_sessions(&value, take);
            if threads
                .iter()
                .any(|thread| thread.catalog_activity.is_none())
            {
                if let Some(statuses) = fetch_session_statuses(&inner).await {
                    apply_thread_busy_statuses(&mut threads, &statuses);
                }
            }
            let next_cursor = value
                .get("cursor")
                .and_then(|cursor| cursor.get("next"))
                .and_then(Value::as_str)
                .map(ToOwned::to_owned);
            inner.activity_evidence.publish_list(
                &inner.tx,
                activity_generation,
                threads,
                cursor,
                next_cursor,
            );
        }
        Err(err) => {
            let _ = inner.tx.send(AgentServerMessage::ThreadListFailed {
                message: err.to_string(),
            });
        }
    }
}

/// A Neo handoff is an independent root, possibly outside all loaded project pages.
/// Single-session GET projects the same family activity as the catalog, including
/// permissions and queued work. Never use the saved tool output as a status.
pub(crate) async fn handle_neo_task_activity(inner: Arc<AgentInner>, session_id: String) {
    if session_id.is_empty() || session_id.len() > 128 || !session_id.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_')) { return; }
    let generation = inner.activity_evidence.begin_list();
    let path = format!("/v2/sessions/{session_id}");
    let Ok(Ok(value)) = tokio::time::timeout(std::time::Duration::from_secs(4), http_get_json(&inner, &path)).await else { return; };
    if value["id"] != session_id || !value["parentId"].is_null() || value["agent"] != "build" { return; }
    let Some(thread) = thread_summary_from_session(&value) else { return; };
    inner.activity_evidence.publish_link(&inner.tx, generation, thread);
}

/// One bounded status snapshot per catalog request (not one per row).
async fn fetch_session_statuses(inner: &AgentInner) -> Option<Value> {
    tokio::time::timeout(
        std::time::Duration::from_secs(2),
        http_get_json(inner, "/v2/sessions/status"),
    )
    .await
    .ok()?
    .ok()
}

fn status_is_running(status: &Value) -> bool {
    matches!(
        status.get("type").and_then(Value::as_str),
        Some("created" | "active" | "busy" | "running")
    )
}

fn apply_thread_busy_statuses(threads: &mut [ThreadSummary], statuses: &Value) {
    for thread in threads {
        if thread.catalog_activity.is_some() {
            continue;
        }
        thread.busy = statuses
            .get(&thread.session_id)
            .is_some_and(status_is_running);
    }
}

fn project_session_list_path(directory: &str, cursor: Option<&str>) -> String {
    format!(
        "{}&exact_directory=true&exclude_pinned=true",
        session_list_path(Some(directory), 5, cursor)
    )
}

pub(crate) fn session_list_path(
    directory: Option<&str>,
    limit: usize,
    cursor: Option<&str>,
) -> String {
    let mut path = format!("/v2/sessions?roots=true&limit={}", limit.clamp(1, 200));
    if let Some(dir) = directory {
        path.push_str("&directory=");
        path.push_str(&percent_encode(dir));
    }
    if let Some(cursor) = cursor.filter(|cursor| !cursor.is_empty()) {
        path.push_str("&cursor=");
        path.push_str(&percent_encode(cursor));
    }
    path
}

pub(crate) fn thread_summaries_from_sessions(
    value: &Value,
    take: usize,
) -> Vec<ThreadSummary> {
    value
        .get("items")
        .and_then(Value::as_array)
        .map(|sessions| {
            let mut sessions = sessions.iter().collect::<Vec<_>>();
            sessions.sort_by(|a, b| {
                session_updated_at_value(b).cmp(&session_updated_at_value(a))
            });
            sessions
                .into_iter()
                .take(take)
                .filter_map(thread_summary_from_session)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default()
}

pub(crate) fn thread_summary_from_session(session: &Value) -> Option<ThreadSummary> {
    if session.get("sessionRole").and_then(Value::as_str) == Some("neo")
        || session.get("agent").and_then(Value::as_str) == Some("neo")
        || session.get("mode").and_then(Value::as_str) == Some("neo") {
        return None;
    }
    let session_id = session.get("id").and_then(Value::as_str)?.to_string();
    let title = session
        .get("title")
        .and_then(Value::as_str)
        .unwrap_or("Untitled")
        .to_string();
    let directory = session
        .get("directory")
        .and_then(Value::as_str)
        .map(str::to_string);
    let model = session.get("model").and_then(model_label_from_value);
    let agent = session
        .get("agent")
        .and_then(Value::as_str)
        .map(str::to_string);
    let updated_at = session
        .get("time")
        .and_then(|time| time.get("updated"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    // `pinned` rides in the flattened `extra` map on `SessionInfo`, so it
    // surfaces as a top-level boolean on the session JSON.
    let pinned = session
        .get("pinned")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let external_provider = if session
        .get("parentId")
        .is_some_and(|value| !value.is_null())
    {
        None
    } else {
        session
            .get("externalAgent")
            .filter(|external| {
                let driver = match external.get("provider").and_then(Value::as_str) {
                    Some("codex") => "codex-app-server",
                    Some("claude") => "claude-agent-sdk",
                    Some("opencode") => "opencode-server",
                    Some("grok" | "kiro" | "antigravity" | "fx" | "cursor") => "acp",
                    _ => return false,
                };
                external["nested"] != true && external["nativeProjection"] != true
                    && external.get("runtime").and_then(Value::as_str)
                        .is_some_and(|value| value == "acp" || value == driver)
            })
            .and_then(|external| external.get("provider").and_then(Value::as_str))
            .map(str::to_string)
    };
    let catalog_activity = session
        .get("catalogActivity")
        .and_then(Value::as_str)
        .filter(|activity| {
            matches!(*activity, "idle" | "running" | "background" | "permission")
        })
        .map(str::to_owned);
    Some(ThreadSummary {
        session_id,
        title,
        directory,
        model,
        agent,
        external_provider,
        updated_at,
        message_count: 0,
        busy: catalog_activity.as_deref() == Some("running"),
        neo_completed: session["neoCompleted"] == true,
        catalog_activity,
        pinned,
    })
}

pub(crate) fn session_updated_at_value(session: &Value) -> u64 {
    session
        .get("time")
        .and_then(|time| time.get("updated"))
        .and_then(Value::as_u64)
        .unwrap_or(0)
}

pub(crate) fn model_label_from_value(model: &Value) -> Option<String> {
    let provider = model
        .get("providerId")
        .or_else(|| model.get("provider_id"))
        .and_then(Value::as_str)?;
    let id = model
        .get("id")
        .or_else(|| model.get("modelId"))
        .or_else(|| model.get("model_id"))
        .and_then(Value::as_str)?;
    Some(format!("{provider}/{id}"))
}

pub(crate) async fn handle_get_goal(
    inner: Arc<AgentInner>,
    session_id: String,
    request_id: String,
) {
    let (goal, error) = match http_get_json(
        &inner,
        &format!("/v2/plugins/dev.neoism.goals/{}", percent_encode(&session_id)),
    )
    .await
    {
        Ok(value) => match value.get("goal") {
            Some(Value::Null) => (None, None),
            Some(goal) if goal.is_object() => (Some(goal.clone()), None),
            Some(_) => (
                None,
                Some("Invalid goal response: expected an object or null in `goal`".to_string()),
            ),
            None => (
                None,
                Some("Invalid goal response: missing `goal` field".to_string()),
            ),
        },
        Err(error) => (None, Some(format!("Failed to load goal: {error}"))),
    };
    let _ = inner.tx.send(AgentServerMessage::GoalSnapshot {
        session_id,
        request_id,
        goal,
        error,
    });
}

pub(crate) async fn handle_get_history(
    inner: Arc<AgentInner>,
    session_id: String,
    cursor: Option<String>,
    limit: Option<u32>,
) {
    match fetch_history(&inner, &session_id, cursor.as_deref(), limit).await {
        Ok((messages, next_cursor)) => {
            let _ = inner.tx.send(AgentServerMessage::HistoryChunk { session_id, messages, next_cursor });
        }
        Err(err) => emit_error(&inner.tx, err),
    }
}

pub(crate) async fn fetch_history(
    inner: &AgentInner,
    session_id: &str,
    cursor: Option<&str>,
    limit: Option<u32>,
) -> Result<(Vec<HistoryMessage>, Option<String>), String> {
    // `order=desc` matches the
    // desktop's `fetch_session_messages` — without it a long session
    // returns its OLDEST messages and the recent conversation never
    // loads. The shared `message_blocks_from_response` (same code the
    // desktop renders through) re-orders newest-first input back into
    // timeline order and expands every part kind (tool cards, todos,
    // reasoning, subtasks) instead of flattening to plain text.
    let take = limit.unwrap_or(80).clamp(1, 200);
    let mut path =
        format!("/v2/sessions/{session_id}/messages?order=desc&limit={take}&slim=true");
    if let Some(cursor) = cursor.filter(|cursor| !cursor.is_empty()) {
        path.push_str("&cursor=");
        path.push_str(&percent_encode(cursor));
    }
    match http_get_json(inner, &path).await {
        Ok(value) => {
            let items = value
                .as_array()
                .or_else(|| value.get("items").and_then(Value::as_array))
                .cloned()
                .unwrap_or_default();
            let next_cursor = history_next_cursor(&items, take as usize);
            let messages = history_messages_from_response(&items);
            Ok((messages, next_cursor))
        }
        Err(err) => Err(err.to_string()),
    }
}

/// Creation is the original start, never a completion or last-update time.
pub(crate) fn part_created_at(part: &Value) -> Option<u64> {
    part.pointer("/time/start")
        .and_then(Value::as_u64)
        .or_else(|| part.pointer("/state/time/start").and_then(Value::as_u64))
}

pub(crate) fn history_messages_from_response(items: &[Value]) -> Vec<HistoryMessage> {
    // Pane blocks do not retain timestamps. Recover them by identity without
    // changing the shared, whole-response ordering/turn normalization below.
    let mut created_by_id = HashMap::new();
    for item in items {
        let created = item
            .pointer("/info/time/created")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        if let Some(id) = item.pointer("/info/id").and_then(Value::as_str) {
            created_by_id.insert(id, created);
        }
        if let Some(parts) = item.get("parts").and_then(Value::as_array) {
            for part in parts {
                if let Some(id) = part.get("id").and_then(Value::as_str) {
                    created_by_id.insert(id, part_created_at(part).unwrap_or(created));
                }
            }
        }
    }
    neoism_ui::panels::agent_pane::api_mapping::message_blocks_from_response(items, true)
        .into_iter()
        .map(|block| {
            let mut message = history_from_agent_message(block);
            message.created_at = created_by_id
                .get(message.id.as_str())
                .copied()
                .unwrap_or(0);
            message
        })
        .collect()
}

fn history_next_cursor(items: &[Value], take: usize) -> Option<String> {
    if items.len() != take {
        return None;
    }
    // The API returns message envelopes, not bare MessageInfo objects. Use
    // the oldest parent message, before expanding its parts into timeline rows.
    items
        .last()?
        .get("info")?
        .get("id")?
        .as_str()
        .filter(|id| !id.is_empty())
        .map(str::to_owned)
}

#[cfg(test)]
mod history_pagination_tests {
    use super::history_next_cursor;
    use serde_json::json;

    #[test]
    fn full_page_continues_from_oldest_parent_not_part() {
        let items = vec![
            json!({"info":{"id":"msg_new"},"parts":[{"id":"part_new"}]}),
            json!({"info":{"id":"msg_old"},"parts":[{"id":"part_a"},{"id":"part_b"}]}),
        ];
        assert_eq!(history_next_cursor(&items, 2).as_deref(), Some("msg_old"));
        assert_eq!(history_next_cursor(&items, 3), None);
        assert_eq!(history_next_cursor(&[], 2), None);
    }

    #[test]
    fn missing_or_empty_parent_id_does_not_repeat_page() {
        assert_eq!(history_next_cursor(&[json!({"parts":[]})], 1), None);
        assert_eq!(history_next_cursor(&[json!({"info":{"id":""}})], 1), None);
    }
}

/// Lower a shared-pane timeline block into the wire `HistoryMessage`.
/// The two structs mirror each other field-for-field (the protocol
/// struct was modelled on `NeoismAgentMessage`), except role and creation
/// time. Derive the role here; callers restore creation time from the raw
/// part/envelope because the pane block does not retain it.
pub(crate) fn history_from_agent_message(
    message: neoism_ui::panels::agent_pane::state::NeoismAgentMessage,
) -> HistoryMessage {
    use neoism_ui::panels::agent_pane::state::NeoismAgentMessageKind as PaneKind;
    use neoism_ui::panels::agent_pane::state::NeoismAgentOutputKind as PaneOutput;
    use neoism_protocol::agent::HistoryOutputKind;
    let (kind, role) = match message.kind {
        PaneKind::User => (HistoryMessageKind::User, Role::User),
        PaneKind::Assistant => (HistoryMessageKind::Assistant, Role::Assistant),
        PaneKind::Reasoning => (HistoryMessageKind::Reasoning, Role::Assistant),
        PaneKind::Tool => (HistoryMessageKind::Tool, Role::Assistant),
        PaneKind::System => (HistoryMessageKind::System, Role::System),
        PaneKind::Subtask => (HistoryMessageKind::Subtask, Role::Assistant),
        PaneKind::Compaction => (HistoryMessageKind::Compaction, Role::System),
    };
    HistoryMessage {
        id: message.id,
        role,
        kind,
        output_kind: Some(match message.output_kind {
            PaneOutput::Text => HistoryOutputKind::Text,
            PaneOutput::Code => HistoryOutputKind::Code,
            PaneOutput::Todos => HistoryOutputKind::Todos,
        }),
        author: message.author,
        sender: message.sender.filter(|profile| profile.valid()),
        title: message.title,
        text: message.text,
        status: message.status,
        tool: message.tool,
        agent_kind: message.agent_kind.map(|kind| kind.id().to_owned()),
        tool_batch_id: message.tool_batch_id,
        mcp: message.mcp.as_ref().map(|mcp| mcp.to_wire()),
        composition_children: message
            .composition_children
            .into_iter()
            .map(history_from_agent_message)
            .collect(),
        lang: message.lang,
        line_offset: message.line_offset.map(|offset| offset as u32),
        detail: message.detail,
        todos: message
            .todos
            .into_iter()
            .map(|todo| TodoItem {
                status: todo.status,
                content: todo.content,
            })
            .collect(),
        usage: message.usage.map(|usage| Usage {
            input: usage.input,
            output: usage.output,
            reasoning: usage.reasoning,
            cache_read: usage.cache_read,
            cache_write: usage.cache_write,
            total: usage.total,
            cost_micros: usage.cost_micros,
            context_limit: usage.context_limit,
        }),
        attachments: message
            .images
            .into_iter()
            .map(|image| HistoryAttachment {
                filename: image.filename,
                url: image.url.to_string(),
                mime: image.mime,
            })
            .collect(),
        created_at: 0,
    }
}

#[cfg(test)]
#[path = "composition_transport_tests.rs"]
mod composition_transport_tests;

#[cfg(test)]
#[path = "todo_transport_tests.rs"]
mod todo_transport_tests;

// -- Prompt / submission ----------------------------------------------------

pub(crate) fn cancel_inflight(inner: &Arc<AgentInner>, session_id: &str) {
    if let Some(handle) = inner.inflight.lock().remove(session_id) {
        handle.abort();
    }
}

pub(super) fn prompt_body(
    message_id: &str,
    text: String,
    author: Option<String>,
    sender: Option<neoism_protocol::agent::SenderProfile>,
    attachments: Vec<neoism_protocol::agent::Attachment>,
    mode: Option<String>,
    model: Option<String>,
    connection_id: Option<String>,
    thinking: Option<String>,
    delivery: neoism_protocol::agent::PromptDelivery,
) -> Value {
    let mut body = serde_json::Map::new();
    let mut parts = vec![json!({ "type": "text", "text": text })];
    for attachment in attachments {
        if attachment.bytes.is_empty() {
            continue;
        }
        use base64::Engine;
        let mime = attachment.kind;
        let encoded = base64::engine::general_purpose::STANDARD.encode(attachment.bytes);
        parts.push(json!({
            "type": "file",
            "mime": mime,
            "filename": attachment.path.unwrap_or_else(|| "image".to_string()),
            "url": format!("data:{mime};base64,{encoded}"),
        }));
    }
    body.insert("parts".to_string(), Value::Array(parts));
    body.insert("messageId".to_string(), Value::String(message_id.to_owned()));
    if let Some(author) = author.filter(|author| !author.trim().is_empty()) {
        body.insert("author".to_string(), Value::String(author));
    }
    // Display only. Never replace the paired device's label with this name.
    if let Some(sender) = sender.filter(|profile| profile.valid()) {
        body.insert("sender".into(), json!(sender));
    }
    body.insert(
        "delivery".to_string(),
        Value::String(
            match delivery {
                neoism_protocol::agent::PromptDelivery::Steer => "steer",
                neoism_protocol::agent::PromptDelivery::Queue => "queue",
            }
            .to_string(),
        ),
    );
    if let Some(mode) = mode {
        body.insert("agent".to_string(), Value::String(mode));
    }
    if let Some(model_ref) = model.as_deref().filter(|m| !m.is_empty()) {
        if let Some((provider_id, model_id)) = split_model_ref(model_ref) {
            body.insert(
                "model".to_string(),
                json!({
                    "providerId": provider_id,
                    "modelId": model_id,
                    "connectionId": connection_id,
                    "variant": thinking.clone().filter(|t| !t.is_empty()),
                }),
            );
        }
    }
    Value::Object(body)
}

pub(crate) async fn handle_submit_prompt(
    inner: Arc<AgentInner>,
    session_id: String,
    message_id: String,
    text: String,
    author: Option<String>,
    sender: Option<neoism_protocol::agent::SenderProfile>,
    attachments: Vec<neoism_protocol::agent::Attachment>,
    mode: Option<String>,
    model: Option<String>,
    connection_id: Option<String>,
    thinking: Option<String>,
    delivery: neoism_protocol::agent::PromptDelivery,
) {
    let goal_arguments = super::goals::command_arguments(&text).map(str::to_string);
    let body = prompt_body(&message_id, text, author, sender, attachments, mode, model, connection_id, thinking, delivery);
    if let Some(arguments) = goal_arguments {
        emit_command_result(
            &inner,
            Some(session_id.clone()),
            "Goal",
            super::goals::execute_with_prompt(
                &inner,
                &session_id,
                &arguments,
                Some(body),
            )
            .await,
        );
        return;
    }
    if let Err(err) = http_post_json(
        &inner,
        &format!("/v2/sessions/{session_id}/prompt"),
        &body,
    )
    .await
    {
        let _ = inner.tx.send(AgentServerMessage::SessionEvent {
            session_id,
            kind: "prompt.rejected".into(),
            properties: json!({ "messageId": message_id, "message": err }),
        });
        emit_error(&inner.tx, err);
    }
}

pub(crate) async fn handle_clear_queue(inner: Arc<AgentInner>, session_id: String) {
    if let Err(err) =
        http_delete(&inner, &format!("/v2/sessions/{session_id}/queue")).await
    {
        emit_error(&inner.tx, err);
    }
}

pub(crate) async fn handle_retry_last(inner: Arc<AgentInner>, session_id: String) {
    // TODO(wave-cutover): the agent-server doesn't yet expose a typed
    // "retry last assistant turn" endpoint. The closest semantic match
    // is `/session/<id>/revert` followed by an empty prompt re-submit,
    // which depends on the chrome already having the last user text.
    // Until the endpoint lands, surface a notice so the chrome can
    // fall back to its own resend path.
    let _ = inner.tx.send(AgentServerMessage::Notice {
        session_id,
        title: "Retry".to_string(),
        body: "Retry is not yet wired through the daemon.".to_string(),
        level: NoticeLevel::Warn,
    });
}

pub(crate) async fn handle_session_history(
    inner: Arc<AgentInner>,
    session_id: String,
    action: &str,
    title: &str,
) {
    match post_no_body(&inner, &format!("/v2/sessions/{session_id}/{action}")).await {
        Ok(_) => {
            handle_get_history(inner.clone(), session_id.clone(), None, Some(80)).await;
            let _ = inner.tx.send(AgentServerMessage::Notice {
                session_id,
                title: title.to_string(),
                body: "Session history updated.".to_string(),
                level: NoticeLevel::Info,
            });
        }
        Err(err) => emit_error(&inner.tx, err),
    }
}

// -- Permissions / edits ----------------------------------------------------

pub(crate) async fn handle_permission_reply(
    inner: Arc<AgentInner>,
    session_id: String,
    request_id: String,
    decision: PermissionDecision,
) {
    let response = match decision {
        PermissionDecision::Yes => "once",
        PermissionDecision::Always => "always",
        PermissionDecision::No => "reject",
    };
    let body = json!({ "reply": response });
    match http_post_json(
        &inner,
        &format!("/v2/interactions/permissions/{request_id}/reply"),
        &body,
    )
    .await
    {
        Ok(_) => {
            let _ = inner.tx.send(AgentServerMessage::PermissionRemoved {
                session_id,
                request_id,
            });
        }
        Err(err) => {
            let error = err.to_string();
            let _ = inner.tx.send(AgentServerMessage::PermissionReplyFailed {
                request_id,
                error: error.clone(),
            });
            emit_error(&inner.tx, error);
        }
    }
}

// -- Provider / model / agent state ----------------------------------------

pub(crate) async fn handle_set_provider(
    inner: Arc<AgentInner>,
    session_id: String,
    provider_id: String,
) {
    let _ = inner.tx.send(AgentServerMessage::ProviderState {
        session_id,
        authoritative: false,
        provider_id: Some(provider_id),
        model: None,
        connection_id: None,
        agent: None,
        thinking: None,
        context_limit: None,
    });
    // TODO(wave-cutover): the agent-server takes the provider as part
    // of `model`, not as a standalone field; the chrome-side picker
    // submits SetModel right after SetProvider, so we just ack state
    // here and let SetModel drive the actual PATCH.
}

pub(crate) async fn handle_set_model(
    inner: Arc<AgentInner>,
    session_id: String,
    model: String,
    connection_id: Option<String>,
    thinking: Option<String>,
) {
    let Some((provider_id, model_id)) = split_model_ref(&model) else {
        emit_error(&inner.tx, format!("invalid model ref: {model}"));
        return;
    };
    let body = json!({
        "model": {
            "providerId": provider_id,
            "id": model_id,
            "connectionId": connection_id.clone(),
            "variant": thinking.clone().filter(|t| !t.is_empty()),
        }
    });
    let resolved_model = format!("{provider_id}/{model_id}");
    match http_patch_json(&inner, &format!("/v2/sessions/{session_id}"), &body).await {
        Ok(value) => {
            let returned_model = value.get("model");
            let context_limit = returned_model
                .and_then(|m| m.get("limit"))
                .and_then(|l| l.get("context"))
                .and_then(Value::as_u64);
            let _ = inner.tx.send(AgentServerMessage::ProviderState {
                session_id,
                authoritative: true,
                provider_id: returned_model
                    .and_then(|model| model.get("providerId"))
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .or(Some(provider_id)),
                model: returned_model
                    .and_then(model_label_from_value)
                    .or(Some(resolved_model)),
                connection_id: returned_model
                    .and_then(|model| model.get("connectionId"))
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .or(connection_id),
                agent: value
                    .get("agent")
                    .and_then(Value::as_str)
                    .map(str::to_string),
                thinking: returned_model
                    .and_then(|model| model.get("variant"))
                    .and_then(Value::as_str)
                    .filter(|thinking| !thinking.is_empty())
                    .map(str::to_string)
                    .or(thinking),
                context_limit,
            });
        }
        Err(err) => emit_error(&inner.tx, err),
    }
}

pub(crate) async fn handle_set_agent(
    inner: Arc<AgentInner>,
    session_id: String,
    agent: String,
) {
    let body = json!({ "agent": agent });
    match http_patch_json(&inner, &format!("/v2/sessions/{session_id}"), &body).await {
        Ok(value) => {
            let _ = inner.tx.send(AgentServerMessage::ProviderState {
                session_id,
                authoritative: true,
                provider_id: value
                    .get("model")
                    .and_then(|model| model.get("providerId"))
                    .and_then(Value::as_str)
                    .map(str::to_string),
                model: value.get("model").and_then(model_label_from_value),
                connection_id: value
                    .get("model")
                    .and_then(|model| model.get("connectionId"))
                    .and_then(Value::as_str)
                    .map(str::to_string),
                agent: Some(agent),
                thinking: value
                    .get("model")
                    .and_then(|model| model.get("variant"))
                    .and_then(Value::as_str)
                    .map(str::to_string),
                context_limit: None,
            });
        }
        Err(err) => emit_error(&inner.tx, err),
    }
}

pub(crate) async fn handle_set_thinking(
    inner: Arc<AgentInner>,
    session_id: String,
    thinking: String,
) {
    // The agent-server stores `variant` on `model`; fetch the active
    // model id and PATCH the variant only.
    let session = match http_get_json(&inner, &format!("/v2/sessions/{session_id}")).await
    {
        Ok(value) => value,
        Err(err) => {
            emit_error(&inner.tx, err);
            return;
        }
    };
    let Some(model_obj) = session.get("model").cloned() else {
        emit_error(&inner.tx, "session has no model selected".to_string());
        return;
    };
    let mut model_obj = model_obj;
    if let Some(map) = model_obj.as_object_mut() {
        if thinking.is_empty() {
            map.remove("variant");
        } else {
            map.insert("variant".to_string(), Value::String(thinking.clone()));
        }
    }
    let body = json!({ "model": model_obj });
    match http_patch_json(&inner, &format!("/v2/sessions/{session_id}"), &body).await {
        Ok(value) => {
            let _ = inner.tx.send(AgentServerMessage::ProviderState {
                session_id,
                authoritative: true,
                provider_id: value
                    .get("model")
                    .and_then(|model| model.get("providerId"))
                    .and_then(Value::as_str)
                    .map(str::to_string),
                model: value.get("model").and_then(model_label_from_value),
                connection_id: value
                    .get("model")
                    .and_then(|model| model.get("connectionId"))
                    .and_then(Value::as_str)
                    .map(str::to_string),
                agent: value
                    .get("agent")
                    .and_then(Value::as_str)
                    .map(str::to_string),
                thinking: Some(thinking),
                context_limit: None,
            });
        }
        Err(err) => emit_error(&inner.tx, err),
    }
}

pub(crate) async fn handle_list_providers(inner: Arc<AgentInner>) {
    handle_model_catalog(inner, None, None).await;
}

pub(crate) async fn handle_model_catalog(inner: Arc<AgentInner>, request_id: Option<String>, directory: Option<String>) {
    let path = directory.map(|dir| format!("/v2/providers/configured?directory={}", percent_encode(&dir))).unwrap_or_else(|| "/v2/providers/configured".into());
    match http_get_json(&inner, &path).await {
        Ok(value) => {
            let providers = value
                .get("providers")
                .and_then(Value::as_array)
                .map(|items| {
                    items
                        .iter()
                        .filter_map(provider_info_from_value)
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            let _ = inner
                .tx
                .send(AgentServerMessage::ProviderCatalog { providers, catalog_status: value.get("catalogStatus").cloned(), request_id });
        }
        Err(_) => {
            let _ = inner.tx.send(AgentServerMessage::ProviderCatalog {
                providers: Vec::new(), request_id,
                catalog_status: Some(serde_json::json!({"source":"bundled", "state":"retryable-error", "revision":0, "retryAfterMs":1000})),
            });
        }
    }
}

// -- Provider connect / auth flow (`/connect` picker) -----------------------

/// Fetch the provider catalog (`GET /provider`) + per-provider auth methods
/// (`GET /provider/auth`) and ship both raw JSON blobs back so the shared
/// pane parses them in one place. Mirrors the desktop pane's
/// `fetch_connect_flow`. `directory` is accepted for parity but the
/// agent-server's provider endpoints are global (not directory-scoped), so
/// it is unused here.
pub(crate) async fn handle_connect_list_providers(
    inner: Arc<AgentInner>,
    _directory: Option<String>,
    request_id: Option<String>,
) {
    let reply = connect_catalog_reply(request_id, |path| http_get_json(&inner, path)).await;
    let _ = inner.tx.send(reply);
}

/// Exactly one terminal response, including either HTTP failure. Correlation is
/// inside the agent payload: the outer websocket request ID tracks the latest
/// command and cannot identify an asynchronous catalog completion.
async fn connect_catalog_reply<F, Fut>(request_id: Option<String>, mut get: F) -> AgentServerMessage
where
    F: FnMut(&'static str) -> Fut,
    Fut: std::future::Future<Output = Result<Value, String>>,
{
    let result = async {
        let providers = get("/v2/providers").await?;
        let auth = get("/v2/providers/auth-methods").await?;
        Ok::<_, String>((providers, auth))
    }.await;
    match result {
        Ok((providers, auth)) => AgentServerMessage::ConnectProviderCatalog { providers, auth, request_id },
        Err(error) => match request_id {
            Some(request_id) => AgentServerMessage::ConnectProviderCatalogFailed { request_id, error },
            None => AgentServerMessage::Error { message: error },
        },
    }
}

pub(crate) async fn handle_connect_list_connections(
    inner: Arc<AgentInner>,
    provider_id: String,
) {
    match http_get_json(&inner, &format!("/v2/providers/{provider_id}/connections")).await
    {
        Ok(value) => {
            let connections = value
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|item| {
                    Some(neoism_protocol::agent::ProviderConnectionInfo {
                        provider_id: item.get("providerId")?.as_str()?.to_string(),
                        connection_id: item.get("connectionId")?.as_str()?.to_string(),
                        label: item.get("label")?.as_str()?.to_string(),
                        auth_type: item.get("authType")?.as_str()?.to_string(),
                        is_default: item
                            .get("isDefault")
                            .and_then(Value::as_bool)
                            .unwrap_or(false),
                    })
                })
                .collect();
            let _ = inner.tx.send(AgentServerMessage::ConnectConnections {
                provider: provider_id,
                connections,
            });
        }
        Err(error) => {
            let _ = inner.tx.send(AgentServerMessage::ConnectFailed {
                provider: provider_id,
                error,
            });
        }
    }
}

/// Store an API key for a provider: `PUT /auth/{id}` with
/// `{ "type": "api", "key": <key> }`. Mirrors the desktop pane's API-key /
/// Meridian one-click store.
pub(crate) async fn handle_connect_store_api_key(
    inner: Arc<AgentInner>,
    provider_id: String,
    key: String,
    label: Option<String>,
    _connection_id: Option<String>,
) {
    let body = json!({ "type": "api", "key": key });
    let result = if let Some(label) = label {
        http_post_json(
            &inner,
            &format!("/v2/providers/{provider_id}/connections"),
            &json!({ "label": label, "credential": body, "setDefault": false }),
        )
        .await
    } else {
        http_put_json(&inner, &format!("/v2/providers/{provider_id}/auth"), &body).await
    };
    match result {
        Ok(value) => {
            let _ = inner.tx.send(AgentServerMessage::ConnectFinished {
                provider: provider_id,
                connection_id: value
                    .get("connectionId")
                    .and_then(Value::as_str)
                    .map(str::to_string),
            });
        }
        Err(err) => {
            let _ = inner.tx.send(AgentServerMessage::ConnectFailed {
                provider: provider_id,
                error: err,
            });
        }
    }
}

/// Remove a provider's stored auth: `DELETE /auth/{id}`.
pub(crate) async fn handle_connect_disconnect(
    inner: Arc<AgentInner>,
    provider_id: String,
    connection_id: Option<String>,
) {
    let path = connection_id
        .as_ref()
        .map(|id| {
            format!(
                "/v2/providers/{provider_id}/connections/{}",
                percent_encode(id)
            )
        })
        .unwrap_or_else(|| format!("/v2/providers/{provider_id}/auth"));
    match http_delete(&inner, &path).await {
        Ok(()) => {
            let _ = inner.tx.send(AgentServerMessage::ConnectFinished {
                provider: provider_id,
                // Deletion acknowledges the target but must not look like a
                // newly selected connection. The pane deliberately retains a
                // deleted explicit selection and surfaces it as missing until
                // the user chooses another account.
                connection_id: None,
            });
        }
        Err(err) => {
            let _ = inner.tx.send(AgentServerMessage::ConnectFailed {
                provider: provider_id,
                error: err,
            });
        }
    }
}

pub(crate) async fn handle_connect_rename(
    inner: Arc<AgentInner>,
    provider_id: String,
    connection_id: String,
    label: String,
) {
    let path = format!(
        "/v2/providers/{provider_id}/connections/{}",
        percent_encode(&connection_id)
    );
    match http_patch_json(&inner, &path, &json!({ "label": label })).await {
        Ok(_) => {
            let _ = inner.tx.send(AgentServerMessage::ConnectFinished {
                provider: provider_id,
                connection_id: Some(connection_id),
            });
        }
        Err(error) => {
            let _ = inner.tx.send(AgentServerMessage::ConnectFailed {
                provider: provider_id,
                error,
            });
        }
    }
}

pub(crate) async fn handle_connect_set_default(
    inner: Arc<AgentInner>,
    provider_id: String,
    connection_id: String,
) {
    let path = format!(
        "/v2/providers/{provider_id}/connections/{}/default",
        percent_encode(&connection_id)
    );
    match post_no_body(&inner, &path).await {
        Ok(_) => {
            let _ = inner.tx.send(AgentServerMessage::ConnectFinished {
                provider: provider_id,
                connection_id: Some(connection_id),
            });
        }
        Err(error) => {
            let _ = inner.tx.send(AgentServerMessage::ConnectFailed {
                provider: provider_id,
                error,
            });
        }
    }
}

/// Begin an OAuth method: `POST /provider/{id}/oauth/authorize` with
/// `{ "method": <index>, "inputs": {} }`. Surfaces the auth URL, whether the
/// flow auto-completes on a local callback, and any provider instructions.
pub(crate) async fn handle_connect_oauth_authorize(
    inner: Arc<AgentInner>,
    provider_id: String,
    method_index: usize,
    label: Option<String>,
    connection_id: Option<String>,
) {
    let body = json!({ "method": method_index, "inputs": {}, "label": label, "connectionId": connection_id });
    match http_post_json(
        &inner,
        &format!("/v2/providers/{provider_id}/oauth/authorize"),
        &body,
    )
    .await
    {
        Ok(value) => {
            let url = value
                .get("url")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let auto = value.get("method").and_then(Value::as_str) == Some("auto");
            let instructions = value
                .get("instructions")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let attempt_id = value
                .get("attemptId")
                .and_then(Value::as_str)
                .map(str::to_string);
            let _ = inner.tx.send(AgentServerMessage::ConnectOauthUrl {
                url,
                auto,
                instructions,
                attempt_id,
            });
        }
        Err(err) => {
            let _ = inner.tx.send(AgentServerMessage::ConnectFailed {
                provider: provider_id,
                error: err,
            });
        }
    }
}

/// Complete an OAuth method: `POST /provider/{id}/oauth/callback`. For an
/// "auto" flow `code` is `None` and the POST blocks daemon-side until the
/// browser redirect is captured; for a pasted token it carries
/// `{ "method", "code" }`. The daemon's HTTP client has no request timeout,
/// so the long-poll finishes without wedging the connection.
pub(crate) async fn handle_connect_oauth_callback(
    inner: Arc<AgentInner>,
    provider_id: String,
    method_index: usize,
    code: Option<String>,
    attempt_id: Option<String>,
) {
    let body = match code {
        Some(code) => {
            json!({ "method": method_index, "code": code, "attemptId": attempt_id })
        }
        None => json!({ "method": method_index, "attemptId": attempt_id }),
    };
    match http_post_json(
        &inner,
        &format!("/v2/providers/{provider_id}/oauth/callback"),
        &body,
    )
    .await
    {
        Ok(value) => {
            let _ = inner.tx.send(AgentServerMessage::ConnectFinished {
                provider: provider_id,
                connection_id: value
                    .get("connectionId")
                    .and_then(Value::as_str)
                    .map(str::to_string),
            });
        }
        Err(err) => {
            let _ = inner.tx.send(AgentServerMessage::ConnectFailed {
                provider: provider_id,
                error: err,
            });
        }
    }
}

pub(crate) async fn handle_get_config_defaults(
    inner: Arc<AgentInner>,
    directory: Option<String>,
) {
    let path = match directory.as_deref() {
        Some(dir) => format!("/v2/config/defaults?directory={}", percent_encode(dir)),
        None => "/v2/config/defaults".to_string(),
    };
    match http_get_json(&inner, &path).await {
        Ok(value) => {
            let configured_model = value
                .get("model")
                .and_then(Value::as_str)
                .map(str::to_string)
                .filter(|s| !s.is_empty());
            let model = if configured_model.is_some() {
                configured_model
            } else {
                let provider_path = match directory.as_deref() {
                    Some(dir) => format!(
                        "/v2/providers/configured?directory={}",
                        percent_encode(dir)
                    ),
                    None => "/v2/providers/configured".to_string(),
                };
                http_get_json(&inner, &provider_path)
                    .await
                    .ok()
                    .and_then(|providers| neoism_ui::panels::agent_pane::api_mapping::default_model_from_providers_json(&providers))
            };
            let _ = inner.tx.send(AgentServerMessage::ConfigDefaults {
                agent: value
                    .get("defaultAgent")
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .filter(|s| !s.is_empty()),
                model,
                thinking: value
                    .get("variant")
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .filter(|s| !s.is_empty()),
                input_help_visible: value.get("input-hints").and_then(Value::as_bool),
                sidebar_visible: value.get("sidebar").and_then(Value::as_bool),
            });
        }
        Err(error) => {
            let _ = inner
                .tx
                .send(AgentServerMessage::ConfigDefaultsFailed { error });
        }
    }
}

pub(crate) async fn handle_set_input_help_visible(inner: Arc<AgentInner>, visible: bool) {
    if let Err(error) =
        neoism_backend::config::write_setting("agent.input-hints", Value::Bool(visible))
    {
        emit_error(
            &inner.tx,
            format!("failed to persist agent input hints: {error}"),
        );
    }
}

pub(crate) async fn handle_set_sidebar_visible(inner: Arc<AgentInner>, visible: bool) {
    if let Err(error) =
        neoism_backend::config::write_setting("agent.sidebar", Value::Bool(visible))
    {
        emit_error(
            &inner.tx,
            format!("failed to persist agent sidebar preference: {error}"),
        );
    }
}

pub(crate) async fn handle_persist_config_choice(
    inner: Arc<AgentInner>,
    directory: Option<String>,
    model: Option<String>,
    thinking: Option<String>,
) {
    let path = match directory {
        Some(dir) => format!("/v2/config?directory={}", percent_encode(&dir)),
        None => "/v2/config".to_string(),
    };
    let Ok(current) = http_get_json(&inner, &path).await else {
        return;
    };
    for (key, value) in [("agent.model", model), ("agent.variant", thinking)] {
        let Some(value) = value.filter(|value| !value.trim().is_empty()) else {
            continue;
        };
        let already_set = match key {
            "agent.model" => current
                .get("model")
                .and_then(Value::as_str)
                .is_some_and(|value| !value.trim().is_empty()),
            _ => current
                .get("variant")
                .and_then(Value::as_str)
                .is_some_and(|value| !value.trim().is_empty()),
        };
        if already_set {
            continue;
        }
        if let Err(error) =
            neoism_backend::config::write_setting_if_absent(key, Value::String(value))
        {
            emit_error(
                &inner.tx,
                format!("failed to persist first-run agent preference {key}: {error}"),
            );
        }
    }
}

pub(crate) fn provider_info_from_value(value: &Value) -> Option<ProviderInfo> {
    let id = value.get("id").and_then(Value::as_str)?.to_string();
    let name = value
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or(id.as_str())
        .to_string();
    let models = value
        .get("models")
        .and_then(Value::as_object)
        .map(|map| {
            map.iter()
                .map(|(key, model)| {
                    let model_id = model
                        .get("id")
                        .and_then(Value::as_str)
                        .unwrap_or(key)
                        .to_string();
                    let model_name = model
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or(&model_id)
                        .to_string();
                    let context_limit = model
                        .get("limit")
                        .and_then(|limit| limit.get("context"))
                        .and_then(Value::as_u64)
                        .filter(|limit| *limit > 0);
                    ModelInfo {
                        id: model_id,
                        name: model_name,
                        context_limit,
                    }
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    Some(ProviderInfo { id, name, models })
}

pub(crate) async fn handle_list_agents(
    inner: Arc<AgentInner>,
    directory: Option<String>,
) {
    let path = match directory.as_deref().filter(|d| !d.is_empty()) {
        Some(dir) => format!("/v2/agents?directory={}", percent_encode(dir)),
        None => "/v2/agents".to_string(),
    };
    match http_get_json(&inner, &path).await {
        Ok(value) => {
            let agents = value
                .as_array()
                .map(|items| {
                    items
                        .iter()
                        .filter(|agent| {
                            !agent
                                .get("hidden")
                                .and_then(Value::as_bool)
                                .unwrap_or(false)
                        })
                        .filter_map(agent_info_from_value)
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            let _ = inner.tx.send(AgentServerMessage::AgentCatalog { agents });
        }
        Err(err) => emit_error(&inner.tx, err),
    }
}

pub(crate) fn agent_info_from_value(value: &Value) -> Option<AgentInfo> {
    let name = value.get("name").and_then(Value::as_str)?.to_string();
    let description = value
        .get("description")
        .and_then(Value::as_str)
        .unwrap_or("agent")
        .to_string();
    let mode = value
        .get("mode")
        .and_then(Value::as_str)
        .map(str::to_string);
    Some(AgentInfo {
        name,
        description,
        mode,
    })
}

pub(crate) async fn handle_list_skills(
    inner: Arc<AgentInner>,
    directory: Option<String>,
) {
    let path = match directory.as_deref().filter(|d| !d.is_empty()) {
        Some(dir) => format!("/v2/skills?directory={}", percent_encode(dir)),
        None => "/v2/skills".to_string(),
    };
    match http_get_json(&inner, &path).await {
        Ok(value) => {
            let skills = value
                .as_array()
                .map(|items| {
                    items
                        .iter()
                        .filter_map(skill_info_from_value)
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            let _ = inner.tx.send(AgentServerMessage::SkillCatalog { skills });
        }
        Err(err) => emit_error(&inner.tx, err),
    }
}

pub(crate) fn skill_info_from_value(value: &Value) -> Option<SkillInfo> {
    let name = value.get("name").and_then(Value::as_str)?.to_string();
    let description = value
        .get("description")
        .and_then(Value::as_str)
        .unwrap_or("SKILL.md")
        .to_string();
    let path = value
        .get("path")
        .and_then(Value::as_str)
        .map(str::to_string);
    Some(SkillInfo {
        name,
        description,
        path,
    })
}

pub(crate) async fn handle_list_mcp(inner: Arc<AgentInner>, directory: Option<String>) {
    let path = match directory.as_deref().filter(|d| !d.is_empty()) {
        Some(dir) => format!(
            "/v2/plugins/dev.neoism.mcp/catalog?directory={}",
            percent_encode(dir)
        ),
        None => "/v2/plugins/dev.neoism.mcp/catalog".to_string(),
    };
    match http_get_json(&inner, &path).await {
        Ok(status) => {
            let _ = inner.tx.send(AgentServerMessage::McpCatalog { status, directory });
        }
        Err(error) => {
            let _ = inner
                .tx
                .send(AgentServerMessage::McpFailed { name: None, error });
        }
    }
}

pub(crate) async fn handle_mcp_oauth_authorize(
    inner: Arc<AgentInner>,
    name: String,
    directory: Option<String>,
    redirect_uri: Option<String>,
) {
    let query = mcp_auth_query(directory.as_deref(), redirect_uri.as_deref());
    let path = format!(
        "/v2/plugins/dev.neoism.mcp/{}/auth{query}",
        percent_encode(&name)
    );
    match http_post_json(&inner, &path, &json!({})).await {
        Ok(value) => match value.get("authorizationUrl").and_then(Value::as_str) {
            Some(url) => {
                let _ = inner.tx.send(AgentServerMessage::McpOauthUrl {
                    name,
                    url: url.to_string(),
                });
            }
            None => {
                let _ = inner.tx.send(AgentServerMessage::McpFailed {
                    name: Some(name),
                    error: "MCP server returned no authorization URL".to_string(),
                });
            }
        },
        Err(error) => {
            let _ = inner.tx.send(AgentServerMessage::McpFailed {
                name: Some(name),
                error,
            });
        }
    }
}

fn mcp_auth_query(directory: Option<&str>, redirect_uri: Option<&str>) -> String {
    let mut query = mcp_directory_query(directory);
    if let Some(uri) = redirect_uri.filter(|uri| !uri.is_empty()) {
        query.push(if query.is_empty() { '?' } else { '&' });
        query.push_str("redirectUri=");
        query.push_str(&percent_encode(uri));
    }
    query
}

fn mcp_directory_query(directory: Option<&str>) -> String {
    directory
        .filter(|directory| !directory.is_empty())
        .map(|directory| format!("?directory={}", percent_encode(directory)))
        .unwrap_or_default()
}

pub(crate) async fn handle_mcp_set_enabled(
    inner: Arc<AgentInner>,
    name: String,
    enabled: bool,
    directory: Option<String>,
) {
    let path = format!(
        "/v2/plugins/dev.neoism.mcp/{}/config{}",
        percent_encode(&name),
        mcp_directory_query(directory.as_deref())
    );
    emit_mcp_changed(
        &inner,
        name,
        http_patch_json(&inner, &path, &json!({ "enabled": enabled })).await,
    );
}

pub(crate) async fn handle_mcp_simple_action(
    inner: Arc<AgentInner>,
    name: String,
    directory: Option<String>,
    action: &str,
    redirect_uri: Option<String>,
) {
    let path = format!(
        "/v2/plugins/dev.neoism.mcp/{}/{action}{}",
        percent_encode(&name),
        mcp_directory_query(directory.as_deref())
    );
    let result = http_post_json(&inner, &path, &json!({})).await;
    if action == "connect" && matches!(result.as_ref(), Ok(Value::Bool(false))) {
        let auth_path = format!(
            "/v2/plugins/dev.neoism.mcp/{}/auth{}",
            percent_encode(&name),
            mcp_auth_query(directory.as_deref(), redirect_uri.as_deref())
        );
        match http_post_json(&inner, &auth_path, &json!({})).await {
            Ok(value) => match value.get("authorizationUrl").and_then(Value::as_str) {
                Some(url) => {
                    let _ = inner.tx.send(AgentServerMessage::McpOauthUrl {
                        name,
                        url: url.to_string(),
                    });
                }
                None => emit_mcp_changed(
                    &inner,
                    name,
                    Err("MCP server returned no authorization URL".to_string()),
                ),
            },
            Err(error) => emit_mcp_changed(&inner, name, Err(error)),
        }
        return;
    }
    emit_mcp_changed(&inner, name, result);
}

pub(crate) async fn handle_mcp_callback(inner: Arc<AgentInner>, name: String, code: String, state: String) {
    // Use the state-checked browser route. The agent resolves the original
    // project from the single-use attempt; never forward an arbitrary URL.
    let ok = if name.is_empty() || matches!(name.as_str(), "." | "..") || name.contains(['/', '\\'])
        || code.is_empty() || state.is_empty() || code.len() + state.len() > 16384 {
        false
    } else {
        let url = format!("{}/v2/plugins/dev.neoism.mcp/{}/auth/callback", inner.agent_server, percent_encode(&name));
        inner.authorize_agent_request(inner.agent_http.get(url).query(&[("code", code), ("state", state)]))
            .timeout(std::time::Duration::from_secs(30)).send().await.is_ok_and(|r| r.status().is_success())
    };
    emit_mcp_changed(&inner, name, if ok { Ok(Value::Null) } else { Err("MCP authorization failed or expired".into()) });
}

pub(crate) async fn handle_mcp_remove_auth(
    inner: Arc<AgentInner>,
    name: String,
    directory: Option<String>,
) {
    let path = format!(
        "/v2/plugins/dev.neoism.mcp/{}/auth{}",
        percent_encode(&name),
        mcp_directory_query(directory.as_deref())
    );
    emit_mcp_changed(
        &inner,
        name,
        http_delete(&inner, &path).await.map(|_| Value::Null),
    );
}

fn emit_mcp_changed(inner: &AgentInner, name: String, result: Result<Value, String>) {
    let message = match result {
        Ok(_) => AgentServerMessage::McpChanged { name },
        Err(error) => AgentServerMessage::McpFailed {
            name: Some(name),
            error,
        },
    };
    let _ = inner.tx.send(message);
}

pub(crate) async fn handle_show_permissions(inner: Arc<AgentInner>, session_id: String) {
    let path = format!(
        "/v2/interactions/permissions?sessionId={}",
        percent_encode(&session_id)
    );
    emit_command_result(
        &inner,
        Some(session_id),
        "Permissions",
        http_get_json(&inner, &path).await,
    );
}

pub(crate) async fn handle_show_questions(inner: Arc<AgentInner>, session_id: String) {
    let path = format!(
        "/v2/interactions/questions?sessionId={}",
        percent_encode(&session_id)
    );
    let result = http_get_json(&inner, &path).await;
    // Typed snapshot first so the pane's pending-question state syncs
    // (the prompt picker uses this); the human-readable listing keeps
    // the `/questions` slash-command output desktop-shaped.
    if let Ok(value) = result.as_ref() {
        let requests = value.as_array().cloned().unwrap_or_default();
        let _ = inner.tx.send(AgentServerMessage::QuestionsUpdated {
            session_id: session_id.clone(),
            requests,
        });
    }
    emit_command_result(&inner, Some(session_id), "Questions", result);
}

/// Fetch the pending question requests for `session_id` and push them
/// as a typed [`AgentServerMessage::QuestionsUpdated`] snapshot. Fired
/// on stream (re-)attach so a reloaded client recovers a `question`
/// tool call that parked the run while no client was listening.
/// Tell a freshly-attached client whether this session is CURRENTLY
/// mid-run, so the composer's activity indicator lights up immediately
/// instead of waiting for the next
/// live `StreamingState` event — which, for a turn already in flight,
/// may not arrive for a long time or at all.
///
/// Desktop gets this from `fetch_session_statuses` (`GET /session/status`)
/// whenever it enters a session; this is the web twin, pushed over the
/// same channel the live events use. Best-effort: a failed poll must
/// never spam the transcript.
pub(crate) async fn push_session_running_state(
    inner: Arc<AgentInner>,
    session_id: String,
) {
    let generation = inner.status_evidence.begin_hydration(&session_id);
    let Some(value) = fetch_session_statuses(&inner).await else {
        return;
    };
    let Some(messages) = session_status_hydration_messages(&session_id, &value) else {
        return;
    };
    inner.status_evidence.publish_hydration(&inner.tx, &session_id, generation, messages);
}

pub(super) fn session_status_hydration_messages(
    session_id: &str,
    statuses: &Value,
) -> Option<Vec<AgentServerMessage>> {
    // Only a successful status MAP can prove that an omitted session is idle.
    // Null/arrays/unknown status shapes must not clear a live run.
    let statuses = statuses.as_object()?;
    if statuses.values().any(|status| {
        status.get("type").and_then(Value::as_str).is_none()
    }) {
        return None;
    }
    let status = statuses.get(session_id);
    let idle = match status {
        None => true,
        Some(status) if status.get("type").and_then(Value::as_str) == Some("idle") => true,
        Some(status) if status_is_running(status) => false,
        _ => return None,
    };
    let mut messages = Vec::new();
    if idle {
        messages.push(AgentServerMessage::SessionIdle { session_id: session_id.to_owned() });
    }
    messages.push(session_queue_hydration_message(session_id.to_owned(), status));
    Some(messages)
}

fn session_queue_hydration_message(session_id: String, status: Option<&Value>) -> AgentServerMessage {
    if let Some(message) = status.and_then(|status| running_state_message(session_id.clone(), status)) {
        return message;
    }
    let (count, preview) = neoism_ui::panels::agent_pane::stream_events::queue_snapshot_fields(
        status.and_then(|status| status.get("queue")).unwrap_or(&Value::Null),
    );
    AgentServerMessage::QueueUpdate {
        session_id,
        count: count as u32,
        preview,
        started_at: None,
    }
}

pub(crate) fn running_state_message(
    session_id: String,
    status: &Value,
) -> Option<AgentServerMessage> {
    if !status_is_running(status) {
        return None;
    }
    // A status snapshot proves only that a run is live. Preserve its queue
    // metadata and clock, and let actual transcript parts promote Crafting to
    // Pondering/Tinkering. Claiming Working here made reconnect invent tool
    // activity that never happened.
    let (count, preview) =
        neoism_ui::panels::agent_pane::stream_events::queue_snapshot_fields(
            status.get("queue").unwrap_or(&Value::Null),
        );
    Some(AgentServerMessage::QueueUpdate {
        session_id,
        count: count as u32,
        preview,
        started_at: status
            .get("startedAt")
            .or_else(|| status.get("started"))
            .and_then(Value::as_u64),
    })
}

pub(super) fn todo_items_from_response(value: &Value) -> Vec<TodoItem> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|todo| {
            Some(TodoItem {
                status: todo.get("status")?.as_str()?.to_owned(),
                content: todo.get("content")?.as_str()?.to_owned(),
            })
        })
        .collect()
}

/// Restore persisted ACP/Neoism tasks on web attach or SSE reconnection.
pub(crate) async fn push_todo_snapshot(inner: Arc<AgentInner>, session_id: String) {
    let path = format!("/v2/sessions/{}/todos", percent_encode(&session_id));
    let Ok(value) = http_get_json(&inner, &path).await else {
        return;
    };
    let _ = inner.tx.send(AgentServerMessage::TodoUpdate {
        session_id,
        todos: todo_items_from_response(&value),
    });
}

pub(crate) async fn push_runtime_snapshot(inner: Arc<AgentInner>, session_id: String) {
    let path = format!("/v2/sessions/{}/runtime", percent_encode(&session_id));
    let Ok(value) = http_get_json(&inner, &path).await else {
        return;
    };
    let Ok(mut snapshot) =
        serde_json::from_value::<neoism_protocol::agent::AgentRuntimeSnapshot>(value)
    else {
        return;
    };
    snapshot.branches_authoritative = true;
    let _ = inner.tx.send(AgentServerMessage::RuntimeSnapshot {
        session_id,
        snapshot,
    });
}

pub(crate) async fn push_pending_questions(inner: Arc<AgentInner>, session_id: String) {
    for session_id in interaction_family(&inner, session_id).await {
        let path = format!(
            "/v2/interactions/questions?sessionId={}",
            percent_encode(&session_id)
        );
        let Ok(value) = http_get_json(&inner, &path).await else { continue; };
        let Some(requests) = value.as_array() else { continue; };
        let _ = inner.tx.send(AgentServerMessage::QuestionsUpdated { session_id, requests: requests.clone() });
    }
}

async fn interaction_family(inner: &AgentInner, session_id: String) -> std::collections::BTreeSet<String> {
    let mut sessions = std::collections::BTreeSet::from([session_id.clone()]);
    // Runtime already exposes the current execution family. Only expand a root attach;
    // attaching a child must not hydrate its siblings into the child's scope.
    let runtime_path = format!("/v2/sessions/{}/runtime", percent_encode(&session_id));
    if let Ok(value) = http_get_json(&inner, &runtime_path).await {
        if let Ok(snapshot) =
            serde_json::from_value::<neoism_protocol::agent::AgentRuntimeSnapshot>(value)
        {
            if snapshot.root_session_id == session_id {
                sessions.extend(snapshot.branches.into_iter().map(|branch| branch.session_id));
            }
        }
    }
    sessions
}

pub(crate) async fn push_pending_permissions(inner: Arc<AgentInner>, session_id: String) {
    for session_id in interaction_family(&inner, session_id).await {
        let path = format!(
            "/v2/interactions/permissions?sessionId={}",
            percent_encode(&session_id)
        );
        let Ok(value) = http_get_json(&inner, &path).await else { continue; };
        let Some(requests) = value.as_array() else { continue; };
        let _ = inner.tx.send(AgentServerMessage::PermissionsUpdated { session_id: session_id.clone(), requests: requests.clone() });
        // Keep the live-shaped events for older clients that do not read snapshots.
        for request in requests {
            forward_agent_server_event(
                &inner.tx,
                &session_id,
                json!({ "type": "permission.asked", "properties": request }),
            );
        }
    }
}

pub(crate) async fn handle_slash_command(
    inner: Arc<AgentInner>,
    session_id: String,
    text: String,
) {
    let trimmed = text.trim();
    if let Some(arguments) = super::goals::command_arguments(trimmed) {
        emit_command_result(
            &inner,
            Some(session_id.clone()),
            "Goal",
            super::goals::execute(&inner, &session_id, arguments).await,
        );
        return;
    }
    if trimmed == "/cd" || trimmed.starts_with("/cd ") {
        let directory = trimmed.strip_prefix("/cd").unwrap_or_default().trim();
        if directory.is_empty() {
            emit_command_output(
                &inner,
                Some(session_id),
                "Directory",
                "usage: /cd <directory>",
            );
            return;
        }
        let body = json!({ "directory": directory });
        match http_patch_json(&inner, &format!("/v2/sessions/{session_id}"), &body).await
        {
            Ok(value) => {
                let resolved = value
                    .get("directory")
                    .and_then(Value::as_str)
                    .unwrap_or(directory);
                emit_command_output(
                    &inner,
                    Some(session_id),
                    "Directory",
                    format!("Switched location to {resolved}"),
                );
            }
            Err(error) => emit_error(&inner.tx, error),
        }
        return;
    }
    let path = format!("/v2/sessions/{session_id}/commands");
    let body = json!({ "command": text });
    emit_command_result(
        &inner,
        Some(session_id),
        "Command",
        http_post_json(&inner, &path, &body).await,
    );
}

pub(crate) async fn handle_queue(
    inner: Arc<AgentInner>,
    session_id: String,
    action: Option<String>,
) {
    let result = match action.as_deref() {
        Some("clear") => http_delete(&inner, &format!("/v2/sessions/{session_id}/queue"))
            .await
            .map(|_| Value::String("queue cleared".to_string())),
        Some("pop") => {
            post_no_body(&inner, &format!("/v2/sessions/{session_id}/queue/pop"))
                .await
                .map(|_| Value::String("queue popped".to_string()))
        }
        _ => http_get_json(&inner, &format!("/v2/sessions/{session_id}/queue")).await,
    };
    emit_command_result(&inner, Some(session_id), "Queue", result);
}

pub(crate) async fn handle_permit(
    inner: Arc<AgentInner>,
    session_id: String,
    reply: String,
    request_id: Option<String>,
) {
    let request_id = match request_id {
        Some(id) => id,
        None => match first_interaction_id(
            &inner,
            "/v2/interactions/permissions",
            &session_id,
        )
        .await
        {
            Ok(Some(id)) => id,
            Ok(None) => {
                emit_command_output(
                    &inner,
                    Some(session_id),
                    "Permission",
                    "no pending permissions",
                );
                return;
            }
            Err(err) => {
                emit_error(&inner.tx, err);
                return;
            }
        },
    };
    let body = json!({ "reply": reply });
    emit_command_result(
        &inner,
        Some(session_id),
        "Permission",
        http_post_json(
            &inner,
            &format!("/v2/interactions/permissions/{request_id}/reply"),
            &body,
        )
        .await,
    );
}

pub(crate) async fn handle_answer(
    inner: Arc<AgentInner>,
    session_id: String,
    answer: String,
) {
    let Some(item) =
        first_interaction_value(&inner, "/v2/interactions/questions", &session_id)
            .await
            .unwrap_or_else(|err| {
                emit_error(&inner.tx, err);
                None
            })
    else {
        emit_command_output(&inner, Some(session_id), "Question", "no pending questions");
        return;
    };
    let Some(id) = item.get("id").and_then(Value::as_str) else {
        emit_command_output(
            &inner,
            Some(session_id),
            "Question",
            "pending question has no id",
        );
        return;
    };
    let answers = question_answers(&answer, question_count(&item));
    let body = json!({ "answers": answers });
    emit_command_result(
        &inner,
        Some(session_id),
        "Question",
        http_post_json(
            &inner,
            &format!("/v2/interactions/questions/{id}/reply"),
            &body,
        )
        .await,
    );
}

pub(crate) async fn handle_reject(
    inner: Arc<AgentInner>,
    session_id: String,
    request_id: Option<String>,
) {
    if let Some(id) = request_id {
        emit_command_result(
            &inner,
            Some(session_id),
            "Reject",
            post_no_body(&inner, &format!("/v2/interactions/questions/{id}/reject"))
                .await
                .map(|_| Value::String(format!("rejected {id}"))),
        );
        return;
    }

    match first_interaction_id(&inner, "/v2/interactions/questions", &session_id).await {
        Ok(Some(id)) => {
            emit_command_result(
                &inner,
                Some(session_id.clone()),
                "Question",
                post_no_body(&inner, &format!("/v2/interactions/questions/{id}/reject"))
                    .await
                    .map(|_| Value::String(format!("rejected {id}"))),
            );
            return;
        }
        Ok(None) => {}
        Err(err) => {
            emit_error(&inner.tx, err);
            return;
        }
    }

    match first_interaction_id(&inner, "/v2/interactions/permissions", &session_id).await
    {
        Ok(Some(id)) => {
            let body = json!({ "reply": "reject" });
            emit_command_result(
                &inner,
                Some(session_id.clone()),
                "Permission",
                http_post_json(
                    &inner,
                    &format!("/v2/interactions/permissions/{id}/reply"),
                    &body,
                )
                .await,
            );
        }
        Ok(None) => emit_command_output(
            &inner,
            Some(session_id),
            "Reject",
            "nothing pending to reject",
        ),
        Err(err) => emit_error(&inner.tx, err),
    }
}

/// Answer a specific pending question: `POST /question/{id}/reply` with
/// `{ "answers": [[..], ..] }` — one answer list per question in the
/// request, exactly the body desktop's
/// `execute_reply_question_command` sends. Success acks with
/// [`AgentServerMessage::QuestionRemoved`] (the SSE `question.replied`
/// broadcast also lands; removal is idempotent client-side), failure
/// with [`AgentServerMessage::QuestionReplyFailed`] so the prompt
/// un-wedges and the user can retry.
pub(crate) async fn handle_answer_question(
    inner: Arc<AgentInner>,
    session_id: String,
    request_id: String,
    answers: Vec<Vec<String>>,
) {
    let body = json!({ "answers": answers });
    let path = format!(
        "/v2/interactions/questions/{}/reply",
        percent_encode(&request_id)
    );
    match http_post_json(&inner, &path, &body).await {
        Ok(_) => {
            let _ = inner.tx.send(AgentServerMessage::QuestionRemoved {
                session_id,
                request_id,
            });
        }
        Err(error) => {
            let _ = inner
                .tx
                .send(AgentServerMessage::QuestionReplyFailed { request_id, error });
        }
    }
}

/// Reject a specific pending question: `POST /question/{id}/reject`
/// (no body), mirroring desktop's `execute_reject_question_command`.
pub(crate) async fn handle_reject_question(
    inner: Arc<AgentInner>,
    session_id: String,
    request_id: String,
) {
    let path = format!(
        "/v2/interactions/questions/{}/reject",
        percent_encode(&request_id)
    );
    match post_no_body(&inner, &path).await {
        Ok(_) => {
            let _ = inner.tx.send(AgentServerMessage::QuestionRemoved {
                session_id,
                request_id,
            });
        }
        Err(error) => {
            let _ = inner
                .tx
                .send(AgentServerMessage::QuestionReplyFailed { request_id, error });
        }
    }
}

pub(crate) async fn first_interaction_id(
    inner: &AgentInner,
    base_path: &str,
    session_id: &str,
) -> Result<Option<String>, String> {
    Ok(first_interaction_value(inner, base_path, session_id)
        .await?
        .and_then(|value| value.get("id").and_then(Value::as_str).map(str::to_string)))
}

pub(crate) async fn first_interaction_value(
    inner: &AgentInner,
    base_path: &str,
    session_id: &str,
) -> Result<Option<Value>, String> {
    let value = http_get_json(
        inner,
        &format!("{base_path}?sessionId={}", percent_encode(session_id)),
    )
    .await?;
    Ok(value.as_array().and_then(|items| items.first()).cloned())
}

pub(crate) fn question_count(item: &Value) -> usize {
    item.get("questions")
        .and_then(Value::as_array)
        .map(|items| items.len().max(1))
        .unwrap_or(1)
}

pub(crate) fn question_answers(answer: &str, count: usize) -> Vec<String> {
    std::iter::repeat(answer.to_string())
        .take(count.max(1))
        .collect()
}

pub(crate) fn emit_command_result(
    inner: &AgentInner,
    session_id: Option<String>,
    title: &str,
    result: Result<Value, String>,
) {
    match result {
        Ok(value) => {
            emit_command_output(inner, session_id, title, format_command_value(&value))
        }
        Err(err) => emit_error(&inner.tx, err),
    }
}

pub(crate) fn emit_command_output(
    inner: &AgentInner,
    session_id: Option<String>,
    title: &str,
    body: impl Into<String>,
) {
    let _ = inner.tx.send(AgentServerMessage::CommandOutput {
        session_id,
        title: title.to_string(),
        body: body.into(),
        level: NoticeLevel::Info,
    });
}

pub(crate) fn format_command_value(value: &Value) -> String {
    if let Some(s) = value.as_str() {
        return s.to_string();
    }
    serde_json::to_string_pretty(value).unwrap_or_else(|_| value.to_string())
}

pub(crate) async fn handle_start_subagent(
    inner: Arc<AgentInner>,
    session_id: String,
    agent: String,
    prompt: Option<String>,
) {
    // Subagent spawn is currently expressed as a POST to the parent
    // session with `agent` set on the prompt body. Without a dedicated
    // endpoint we mirror that pattern here.
    let mut body = serde_json::Map::new();
    body.insert("agent".to_string(), Value::String(agent));
    body.insert(
        "parts".to_string(),
        json!([{ "type": "text", "text": prompt.unwrap_or_default() }]),
    );
    if let Err(err) = http_post_json(
        &inner,
        &format!("/v2/sessions/{session_id}/prompt"),
        &Value::Object(body),
    )
    .await
    {
        emit_error(&inner.tx, err);
    }
}

// -- Maintenance ------------------------------------------------------------

pub(crate) async fn handle_compact(
    inner: Arc<AgentInner>,
    session_id: String,
    request_id: Option<String>,
) {
    if let Err(err) =
        post_no_body(&inner, &format!("/v2/sessions/{session_id}/compact")).await
    {
        if let Some(request_id) = request_id {
            let _ = inner.tx.send(AgentServerMessage::SessionEvent {
                session_id: session_id.clone(),
                kind: "session.compaction.admission.failed".into(),
                properties: json!({ "requestID": request_id }),
            });
        }
        // Admission failure belongs to the origin, not whichever chat the
        // client happens to be viewing when this HTTP request completes.
        let _ = inner.tx.send(AgentServerMessage::Notice {
            session_id,
            title: "Compaction failed".into(),
            body: err,
            level: neoism_protocol::agent::NoticeLevel::Error,
        });
    }
}

pub(crate) async fn handle_set_title(
    inner: Arc<AgentInner>,
    session_id: String,
    title: String,
) {
    let body = json!({ "title": title });
    match http_patch_json(&inner, &format!("/v2/sessions/{session_id}"), &body).await {
        Ok(_) => {
            // Ack AFTER the upstream mutation lands so clients can
            // re-request the thread list without racing the rename.
            let _ = inner.tx.send(AgentServerMessage::ThreadUpdated {
                session_id,
                title: Some(title),
                pinned: None,
            });
        }
        Err(err) => emit_error(&inner.tx, err),
    }
}

/// `POST /session/{id}/pin` — toggle the session's pinned flag. Mirrors
/// desktop's `api::set_session_pinned`; the ack carries the pinned state
/// read back from the updated session info.
pub(crate) async fn handle_set_pinned(
    inner: Arc<AgentInner>,
    session_id: String,
    pinned: bool,
) {
    let body = json!({ "pinned": pinned });
    match http_post_json(&inner, &format!("/v2/sessions/{session_id}/pin"), &body).await {
        Ok(value) => {
            let resolved = value
                .get("pinned")
                .and_then(Value::as_bool)
                .unwrap_or(pinned);
            let _ = inner.tx.send(AgentServerMessage::ThreadUpdated {
                session_id,
                title: None,
                pinned: Some(resolved),
            });
        }
        Err(err) => emit_error(&inner.tx, err),
    }
}

#[cfg(test)]
#[path = "catalog_tests.rs"]
mod connect_catalog_tests;

#[cfg(test)]
mod canonical_route_tests {
    use super::{running_state_message, session_list_path};

    #[test]
    fn neo_is_hidden_from_thread_lists_by_metadata_not_title() {
        let sessions = serde_json::json!({"items": [
            {"id":"role", "sessionRole":"neo"},
            {"id":"agent", "agent":"neo"},
            {"id":"mode", "mode":"neo"},
            {"id":"regular", "title":"Neo"},
            {"id":"delegate", "neoSessionId":"role"}
        ]});
        let threads = super::thread_summaries_from_sessions(&sessions, 24);
        assert_eq!(threads.iter().map(|t| t.session_id.as_str()).collect::<Vec<_>>(), vec!["regular", "delegate"]);
    }

    #[test]
    fn catalog_activity_survives_parent_idle_and_legacy_busy_snapshots() {
        let sessions = serde_json::json!({"items": [
            {"id": "child-active", "catalogActivity": "running"},
            {"id": "background-only", "catalogActivity": "background"},
            {"id": "permission", "catalogActivity": "permission"},
            {"id": "finished", "catalogActivity": "idle"}
        ]});
        let mut threads = super::thread_summaries_from_sessions(&sessions, 24);
        super::apply_thread_busy_statuses(
            &mut threads,
            &serde_json::json!({
                "child-active": {"type": "idle"}, "background-only": {"type": "busy"},
                "permission": {"type": "busy"}, "finished": {"type": "busy"}
            }),
        );
        for (id, activity) in [
            ("child-active", "running"),
            ("background-only", "background"),
            ("permission", "permission"),
            ("finished", "idle"),
        ] {
            let thread = threads
                .iter()
                .find(|thread| thread.session_id == id)
                .unwrap();
            assert_eq!(thread.catalog_activity.as_deref(), Some(activity));
            assert_eq!(thread.busy, activity == "running");
        }
    }

    #[test]
    fn catalog_busy_comes_only_from_current_status_snapshot() {
        let sessions = serde_json::json!({"items": [
            {"id": "active", "busy": true},
            {"id": "waiting", "busy": true},
            {"id": "done", "busy": true},
            {"id": "missing", "busy": true}
        ]});
        let mut threads = super::thread_summaries_from_sessions(&sessions, 24);
        assert!(threads.iter().all(|thread| !thread.busy));
        let statuses = serde_json::json!({
            "active": {"type": "busy"}, "waiting": {"type": "blocked"},
            "done": {"type": "completed"}
        });
        super::apply_thread_busy_statuses(&mut threads, &statuses);
        for thread in &threads {
            assert_eq!(thread.busy, thread.session_id == "active");
        }
        for status in ["created", "active", "busy", "running"] {
            assert!(super::status_is_running(
                &serde_json::json!({"type": status})
            ));
        }
        for status in [
            "idle",
            "blocked",
            "waiting",
            "completed",
            "stopped",
            "retry",
        ] {
            assert!(!super::status_is_running(
                &serde_json::json!({"type": status})
            ));
        }
        super::apply_thread_busy_statuses(&mut threads, &serde_json::json!({}));
        assert!(threads.iter().all(|thread| !thread.busy));
    }
    use neoism_protocol::agent::AgentServerMessage;
    use serde_json::json;

    #[test]
    fn daemon_agent_source_contains_no_deleted_http_routes() {
        let source = include_str!("handlers.rs");
        let event_source = include_str!("events.rs");
        for route in [
            "config",
            "agent",
            "skill",
            "event",
            "provider",
            "permission",
            "question",
            "command",
            "mcp",
            "global/event",
        ] {
            let legacy = format!("format!(\"/{route}");
            assert!(
                !source.contains(&legacy),
                "legacy daemon route remains: {legacy}"
            );
            let direct = format!("\"/{route}");
            assert!(
                !source.contains(&direct),
                "legacy daemon route remains: {direct}"
            );
            assert!(
                !event_source.contains(&direct),
                "legacy daemon event route remains: {direct}"
            );
        }
    }

    #[test]
    fn catalog_subscription_discovers_projects_beyond_the_current_page() {
        assert_eq!(
            super::super::events::catalog_events_path(None),
            "/v2/session-catalog/events?scope=all"
        );
        assert_eq!(
            super::super::events::catalog_events_path(Some("/tmp/my project")),
            "/v2/session-catalog/events?directory=%2Ftmp%2Fmy%20project"
        );
        assert_eq!(
            session_list_path(None, 24, Some("cursor")),
            "/v2/sessions?roots=true&limit=24&cursor=cursor"
        );
    }

    #[test]
    fn project_page_paths_are_five_and_preserve_independent_cursors() {
        assert_eq!(
            super::project_session_list_path("/a project", None),
            "/v2/sessions?roots=true&limit=5&directory=%2Fa%20project&exact_directory=true&exclude_pinned=true"
        );
        assert_eq!(
            super::project_session_list_path("/b", Some("b+/=&")),
            "/v2/sessions?roots=true&limit=5&directory=%2Fb&cursor=b%2B%2F%3D%26&exact_directory=true&exclude_pinned=true"
        );
        assert_eq!(
            super::project_session_list_path("/a project", Some("a:2")),
            "/v2/sessions?roots=true&limit=5&directory=%2Fa%20project&cursor=a%3A2&exact_directory=true&exclude_pinned=true"
        );
    }

    #[test]
    fn session_list_path_carries_directory_limit_and_cursor() {
        assert_eq!(
            session_list_path(Some("/tmp/my project"), 50, Some("v1:42:ses_1")),
            "/v2/sessions?roots=true&limit=50&directory=%2Ftmp%2Fmy%20project&cursor=v1%3A42%3Ases_1"
        );
    }

    #[test]
    fn idle_status_hydration_reconciles_lifecycle_and_queue() {
        for statuses in [json!({}), json!({"origin": {"type": "idle"}})] {
            let messages = super::session_status_hydration_messages("origin", &statuses).unwrap();
            assert!(matches!(&messages[..], [
                AgentServerMessage::SessionIdle { session_id },
                AgentServerMessage::QueueUpdate { count: 0, preview: None, started_at: None, .. },
            ] if session_id == "origin"));
        }
        let messages = super::session_status_hydration_messages("origin", &json!({
            "origin": {"type": "idle", "queue": { "count": 2, "preview": "ordinary" }}
        })).unwrap();
        assert!(matches!(&messages[..], [
            AgentServerMessage::SessionIdle { .. },
            AgentServerMessage::QueueUpdate { count: 2, preview: Some(preview), started_at: None, .. },
        ] if preview == "ordinary"));
    }

    #[test]
    fn running_state_hydration_keeps_queue_clock_without_inventing_work() {
        let message = running_state_message(
            "root".to_string(),
            &json!({
                "type": "busy",
                "startedAt": 41,
                "queue": { "count": 2, "preview": "next prompt" }
            }),
        )
        .expect("busy state");

        assert!(matches!(
            message,
            AgentServerMessage::QueueUpdate {
                session_id,
                count: 2,
                preview: Some(preview),
                started_at: Some(41),
            } if session_id == "root" && preview == "next prompt"
        ));
    }
}
