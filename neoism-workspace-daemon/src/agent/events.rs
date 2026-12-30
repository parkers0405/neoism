use super::*;

// -- SSE event-stream proxy -------------------------------------------------

#[derive(Default)]
pub(crate) struct CatalogActivityEvidence {
    state: Mutex<CatalogActivityState>,
}

#[derive(Default)]
struct CatalogActivityState {
    generation: u64,
    activities: HashMap<String, (u64, Option<String>, bool, bool)>,
}

impl CatalogActivityEvidence {
    pub(crate) fn publish_link(&self, tx: &AgentReplySender, generation: u64, thread: ThreadSummary) {
        let Some(activity) = thread.catalog_activity else { return };
        let mut state = self.state.lock();
        let session_id = thread.session_id;
        if state.activities.get(&session_id).is_some_and(|(at, ..)| *at > generation) { return; }
        state.activities.insert(session_id.clone(), (generation, Some(activity.clone()), activity == "running", thread.neo_completed));
        let _ = tx.send(AgentServerMessage::CatalogActivity { session_id, activity, neo_completed: thread.neo_completed });
    }

    /// Capture before HTTP; events already seen must not prevent REST recovery
    /// of a transition missed while the catalog stream was disconnected.
    /// Published newer requests also supersede older responses, per row.
    pub(crate) fn begin_list(&self) -> u64 {
        let mut state = self.state.lock();
        state.generation += 1;
        state.generation
    }

    pub(crate) fn publish_list(
        &self,
        tx: &AgentReplySender,
        generation: u64,
        threads: Vec<ThreadSummary>,
        requested_cursor: Option<String>,
        next_cursor: Option<String>,
    ) {
        self.publish_page(tx, generation, AgentServerMessage::ThreadList { threads, requested_cursor, next_cursor });
    }

    pub(crate) fn publish_page(&self, tx: &AgentReplySender, generation: u64, mut message: AgentServerMessage) {
        let threads = match &mut message {
            AgentServerMessage::ThreadList { threads, .. } | AgentServerMessage::ProjectSessionPage { threads, .. } => threads,
            _ => { let _ = tx.send(message); return; }
        };
        let mut state = self.state.lock();
        for thread in threads {
            if let Some((observed, activity, busy, neo_completed)) =
                state.activities.get(&thread.session_id)
            {
                if *observed > generation {
                    thread.catalog_activity = activity.clone();
                    thread.busy = *busy;
                    thread.neo_completed = *neo_completed;
                    continue;
                }
            }
            state.activities.insert(
                thread.session_id.clone(),
                (generation, thread.catalog_activity.clone(), thread.busy, thread.neo_completed),
            );
        }
        // Validation/overlay and publication must be atomic with live forwarding.
        let _ = tx.send(message);
    }

    pub(crate) fn forward(&self, tx: &AgentReplySender, event: Value) {
        let mut state = self.state.lock();
        if event.get("type").and_then(Value::as_str) == Some("session.catalog.activity") {
            let properties = &event["properties"];
            if let (Some(session_id), Some(activity)) = (
                properties["sessionID"].as_str(),
                properties["activity"].as_str(),
            ) {
                if matches!(activity, "idle" | "running" | "background" | "permission") {
                    state.generation += 1;
                    let generation = state.generation;
                    state.activities.insert(
                        session_id.to_owned(),
                        (generation, Some(activity.to_owned()), activity == "running", properties["neoCompleted"] == true),
                    );
                }
            }
        }
        forward_catalog_event(tx, event);
    }
}

#[derive(Default)]
pub(crate) struct SessionStatusEvidence {
    generations: Mutex<HashMap<String, u64>>,
}

impl SessionStatusEvidence {
    /// Capture before issuing HTTP. A newer poll supersedes older polls even
    /// when their responses arrive in reverse order.
    pub(crate) fn begin_hydration(&self, session_id: &str) -> u64 {
        let mut generations = self.generations.lock();
        let generation = generations.entry(session_id.to_owned()).or_default();
        *generation += 1;
        *generation
    }

    pub(crate) fn publish_hydration(
        &self,
        tx: &AgentReplySender,
        session_id: &str,
        generation: u64,
        messages: Vec<AgentServerMessage>,
    ) {
        let generations = self.generations.lock();
        if generations.get(session_id) != Some(&generation) {
            return;
        }
        // Keep validation AND publication atomic with live forwarding.
        for message in messages {
            let _ = tx.send(message);
        }
    }

    pub(crate) fn forward(
        &self,
        tx: &AgentReplySender,
        bound_session_id: &str,
        event: Value,
    ) {
        let source_session = event_source_session(&event, bound_session_id);
        let mut generations = self.generations.lock();
        // Family streams carry children too: invalidate the source session's
        // poll, not the bound root's. Include parts/queue edges as well as
        // statuses; any newer live evidence conservatively wins over REST.
        *generations.entry(source_session.to_owned()).or_default() += 1;
        forward_agent_server_event(tx, bound_session_id, event);
    }
}

fn event_source_session<'a>(event: &'a Value, bound_session_id: &'a str) -> &'a str {
    let properties = event.get("properties").unwrap_or(&Value::Null);
    properties
        .get("sessionID")
        .or_else(|| properties.get("sessionId"))
        .and_then(Value::as_str)
        .unwrap_or(bound_session_id)
}

/// `SessionEvent.kind` sent when a session's stream from the agent opens after a failed
/// attach or a disconnect, so clients can reconcile what the live tail missed.
pub(crate) const STREAM_RESUMED: &str = "stream.resumed";

pub(crate) fn start_event_stream(inner: &Arc<AgentInner>, session_id: &str) -> bool {
    // Idempotent: re-binding while a stream is already running is a
    // no-op (the existing handle keeps draining).
    let mut handles = inner.stream_handles.lock();
    if handles.contains_key(session_id) {
        return false;
    }
    let inner_clone = inner.clone();
    let key = session_id.to_string();
    let handle = tokio::spawn(async move {
        run_event_stream(inner_clone.clone(), key.clone()).await;
        inner_clone.stream_handles.lock().remove(&key);
    });
    handles.insert(session_id.to_string(), handle);
    true
}

pub(crate) fn start_catalog_event_stream(
    inner: &Arc<AgentInner>,
    directory: Option<&str>,
) {
    let key = match directory {
        Some(directory) => format!("catalog:directory:{directory}"),
        None => "catalog:all".to_owned(),
    };
    let mut handles = inner.stream_handles.lock();
    if handles.contains_key(&key) {
        return;
    }
    let inner = inner.clone();
    let task_key = key.clone();
    let directory = directory.map(str::to_owned);
    let handle = tokio::spawn(async move {
        run_event_stream_inner(inner.clone(), String::new(), directory).await;
        inner.stream_handles.lock().remove(&task_key);
    });
    handles.insert(key, handle);
}

pub(crate) fn catalog_events_path(directory: Option<&str>) -> String {
    match directory {
        Some(directory) => format!(
            "/v2/session-catalog/events?directory={}",
            percent_encode(directory)
        ),
        None => "/v2/session-catalog/events?scope=all".to_owned(),
    }
}

pub(crate) fn stop_event_stream(inner: &Arc<AgentInner>, session_id: &str) {
    if let Some(handle) = inner.stream_handles.lock().remove(session_id) {
        handle.abort();
    }
}

pub(crate) async fn run_event_stream(inner: Arc<AgentInner>, session_id: String) {
    run_event_stream_inner(inner, session_id, None).await;
}

async fn run_event_stream_inner(
    inner: Arc<AgentInner>,
    session_id: String,
    directory: Option<String>,
) {
    use futures::StreamExt;
    // Catalog identity is independent of its optional directory filter.
    let catalog = session_id.is_empty();
    let url = if catalog {
        format!(
            "{}{}",
            inner.agent_server,
            catalog_events_path(directory.as_deref())
        )
    } else {
        format!(
            "{}/v2/events?sessionId={}&tail=true",
            inner.agent_server,
            percent_encode(&session_id)
        )
    };
    let mut retry_delay = std::time::Duration::from_millis(250);
    let mut connected_once = false;
    let mut attempted = false;
    loop {
        if inner.tx.is_closed() {
            return;
        }
        let retrying = std::mem::replace(&mut attempted, true);
        let resp = match inner
            .authorize_agent_request(inner.agent_http.get(&url))
            .send()
            .await
        {
            Ok(resp) if resp.status().is_success() => resp,
            Ok(resp) => {
                report_stream_error(
                    &inner.tx,
                    catalog,
                    format!("agent-server SSE {url}: HTTP {}", resp.status()),
                );
                tokio::time::sleep(retry_delay).await;
                retry_delay = (retry_delay * 2).min(std::time::Duration::from_secs(5));
                continue;
            }
            Err(err) => {
                report_stream_error(
                    &inner.tx,
                    catalog,
                    format!("agent-server SSE {url}: {err}"),
                );
                tokio::time::sleep(retry_delay).await;
                retry_delay = (retry_delay * 2).min(std::time::Duration::from_secs(5));
                continue;
            }
        };

        retry_delay = std::time::Duration::from_millis(250);
        if catalog {
            tokio::spawn(super::handlers::handle_cabinet(inner.clone(), None));
            let _ = inner.tx.send(AgentServerMessage::CatalogReset {
                directory: directory.clone(),
            });
        }
        if connected_once && catalog {
            // The SSE baseline restores activity and family rows. Refresh root
            // metadata too, including roots deleted while disconnected.
            if directory.is_none() {
                // No unbounded/global head list in grouped mode. The client captures
                // its current endpoint/root identity when requesting summaries.
                let _ = inner.tx.send(AgentServerMessage::SessionProjectsChanged);
            } else {
                super::handlers::fetch_thread_page(
                    inner.clone(),
                    directory.clone(),
                    None,
                    None,
                )
                .await;
            }
        } else if !catalog && retrying {
            // The client's initial history read can finish while the first attach
            // is still retrying. A live tail doesn't replay that gap (or a later
            // disconnect), so ask the client to reconcile from history.
            let _ = inner.tx.send(AgentServerMessage::SessionEvent {
                session_id: session_id.clone(),
                kind: STREAM_RESUMED.to_owned(),
                properties: Value::Object(Default::default()),
            });
        }
        // Every successful subscription needs a baseline, including the first
        // connection after failed attempts (and SwitchThread without ResumeStream).
        // Poll it alongside live output, independently of interaction hydration:
        // slow status/runtime/todo reads must not delay buffered questions.
        let runtime_hydration = async {
            if !catalog {
                tokio::join!(
                    push_session_running_state(inner.clone(), session_id.clone()),
                    push_runtime_snapshot(inner.clone(), session_id.clone()),
                    push_todo_snapshot(inner.clone(), session_id.clone()),
                );
            }
        };
        tokio::pin!(runtime_hydration);
        let mut runtime_hydrated = catalog;
        // Subscribe before hydrating, but do not hold live output behind REST.
        // Only interaction edges wait for their baseline so a delayed empty
        // snapshot cannot erase a question/permission received during attach.
        let hydration = async {
            if !catalog {
                push_pending_questions(inner.clone(), session_id.clone()).await;
                push_pending_permissions(inner.clone(), session_id.clone()).await;
            }
        };
        tokio::pin!(hydration);
        let mut hydrated = catalog;
        let mut pending_interactions = Vec::new();
        connected_once = true;

        let mut stream = resp.bytes_stream();
        let mut buf = String::new();
        loop {
            if inner.tx.is_closed() {
                return;
            }
            let chunk = match tokio::time::timeout(
                std::time::Duration::from_secs(45),
                async {
                    loop {
                        tokio::select! {
                            biased;
                            _ = &mut hydration, if !hydrated => {
                                hydrated = true;
                                for event in pending_interactions.drain(..) {
                                    inner.status_evidence.forward(&inner.tx, &session_id, event);
                                }
                            }
                            _ = &mut runtime_hydration, if !runtime_hydrated => {
                                runtime_hydrated = true;
                            }
                            chunk = stream.next() => return chunk,
                        }
                    }
                },
            )
            .await
            {
                Ok(Some(Ok(chunk))) => chunk,
                Ok(Some(Err(err))) => {
                    report_stream_error(
                        &inner.tx,
                        catalog,
                        format!("agent-server SSE stream: {err}"),
                    );
                    break;
                }
                Ok(None) => break,
                Err(_) => {
                    report_stream_error(
                        &inner.tx,
                        catalog,
                        format!("agent-server SSE {url}: no bytes for 45s"),
                    );
                    break;
                }
            };
            buf.push_str(&String::from_utf8_lossy(&chunk));
            while let Some(idx) = buf.find("\n\n") {
                let record = buf[..idx].to_string();
                buf.drain(..idx + 2);
                for line in record.lines() {
                    if let Some(payload) = line.strip_prefix("data: ") {
                        if payload.is_empty() {
                            continue;
                        }
                        if let Ok(value) = serde_json::from_str::<Value>(payload) {
                            let event = normalize_v2_event(value);
                            if catalog {
                                if event["type"] == "cabinet.changed" {
                                    if inner.permits_cabinet(false) {
                                        tokio::spawn(super::handlers::handle_cabinet(inner.clone(), None));
                                    }
                                    continue;
                                }
                                if !inner.tx.catalog_ready().await { return; }
                                inner.activity_evidence.forward(&inner.tx, event);
                            } else if !hydrated && event.get("type").and_then(Value::as_str)
                                .is_some_and(|kind| kind.starts_with("question.") || kind.starts_with("permission."))
                            {
                                pending_interactions.push(event);
                            } else {
                                inner.status_evidence.forward(&inner.tx, &session_id, event);
                            }
                        }
                    }
                }
            }
        }
        if !hydrated {
            hydration.await;
            for event in pending_interactions {
                inner.status_evidence.forward(&inner.tx, &session_id, event);
            }
        }
        tokio::time::sleep(retry_delay).await;
    }
}

fn report_stream_error(
    tx: &AgentReplySender,
    catalog: bool,
    error: String,
) {
    if catalog {
        tracing::debug!(%error, "session catalog stream reconnecting");
    } else {
        emit_error(tx, error);
    }
}

fn forward_catalog_event(tx: &AgentReplySender, event: Value) {
    let kind = event
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if kind == "session.catalog.family" {
        let properties = event.get("properties").unwrap_or(&Value::Null);
        if let (Some(session_id), Some(snapshot)) = (
            properties.get("sessionID").and_then(Value::as_str),
            properties
                .get("snapshot")
                .filter(|snapshot| snapshot.is_object()),
        ) {
            let _ = tx.send(AgentServerMessage::CatalogFamily {
                session_id: session_id.to_owned(),
                snapshot: snapshot.clone(),
            });
        }
    } else if kind == "session.catalog.activity" {
        let properties = event.get("properties").unwrap_or(&Value::Null);
        if let (Some(session_id), Some(activity)) = (
            properties.get("sessionID").and_then(Value::as_str),
            properties.get("activity").and_then(Value::as_str),
        ) {
            if matches!(activity, "idle" | "running" | "background" | "permission") {
                let _ = tx.send(AgentServerMessage::CatalogActivity {
                    session_id: session_id.to_owned(),
                    activity: activity.to_owned(),
                    neo_completed: properties["neoCompleted"] == true,
                });
            }
        }
    } else if matches!(
        kind,
        "session.created" | "session.updated" | "session.deleted"
    ) {
        let properties = event.get("properties").unwrap_or(&Value::Null);
        let info = properties.get("info").unwrap_or(&Value::Null);
        if info.get("sessionRole").and_then(Value::as_str) == Some("neo")
            || info.get("agent").and_then(Value::as_str) == Some("neo")
            || info.get("mode").and_then(Value::as_str) == Some("neo") { return; }
        if let Some(session_id) = properties
            .get("sessionID")
            .or_else(|| info.get("id"))
            .and_then(Value::as_str)
        {
            let message = if kind == "session.deleted" {
                AgentServerMessage::ThreadDeleted {
                    session_id: session_id.to_owned(),
                }
            } else {
                AgentServerMessage::ThreadUpdated {
                    session_id: session_id.to_owned(),
                    title: info.get("title").and_then(Value::as_str).map(str::to_owned),
                    // Catalog snapshots omit the key when unpinned. An ID-only
                    // notification, unlike a snapshot, has no pin information.
                    pinned: info.get("pinned").and_then(Value::as_bool)
                        .or_else(|| info.get("id").map(|_| false)),
                }
            };
            let _ = tx.send(message);
        }
    }
}

fn normalize_v2_event(event: Value) -> Value {
    json!({
        "type": event.get("type").cloned().unwrap_or(Value::Null),
        "properties": event.get("data").cloned().unwrap_or(Value::Null),
    })
}

pub(crate) fn forward_agent_server_event(
    tx: &AgentReplySender,
    bound_session_id: &str,
    event: Value,
) {
    let event_type = event
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let properties = event.get("properties").cloned().unwrap_or(Value::Null);
    let source_session = event_source_session(&event, bound_session_id).to_string();

    match event_type.as_str() {
        "session.updated" => {
            // The agent-server event bus is the shared source for native HTTP
            // clients and every daemon WebSocket. Promote its full SessionInfo
            // into a typed snapshot so each web client subscribed to this chat
            // converges after a mutation made by desktop, itself, or a peer.
            // Keep forwarding the raw event below: it carries unrelated session
            // metadata (goal/title) used by other surfaces.
            if let Some(info) = properties.get("info") {
                let model = info.get("model");
                let _ = tx.send(AgentServerMessage::ProviderState {
                    session_id: source_session.clone(),
                    authoritative: true,
                    provider_id: model
                        .and_then(|model| {
                            model.get("providerId").or_else(|| model.get("provider_id"))
                        })
                        .and_then(Value::as_str)
                        .map(str::to_string),
                    model: model.and_then(model_label_from_value),
                    connection_id: model
                        .and_then(|model| {
                            model
                                .get("connectionId")
                                .or_else(|| model.get("connection_id"))
                        })
                        .and_then(Value::as_str)
                        .map(str::to_string),
                    agent: info
                        .get("agent")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                    thinking: model
                        .and_then(|model| model.get("variant"))
                        .and_then(Value::as_str)
                        .filter(|thinking| !thinking.is_empty())
                        .map(str::to_string),
                    context_limit: model
                        .and_then(|model| model.get("limit"))
                        .and_then(|limit| limit.get("context"))
                        .and_then(Value::as_u64),
                });

                // A session update persists metadata and is not evidence that
                // a child is running. Keep it separate from lifecycle updates
                // so a late rename/save cannot resurrect a completed branch.
                let parent_session_id = info
                    .get("parentId")
                    .or_else(|| info.get("parentID"))
                    .and_then(Value::as_str)
                    .filter(|id| !id.is_empty())
                    .map(str::to_string);
                if parent_session_id.is_some() {
                    let _ = tx.send(AgentServerMessage::SubagentMetadata {
                        session_id: info
                            .get("id")
                            .and_then(Value::as_str)
                            .unwrap_or(&source_session)
                            .to_string(),
                        title: info
                            .get("title")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|title| !title.is_empty())
                            .map(str::to_string),
                        agent: info
                            .get("agent")
                            .and_then(Value::as_str)
                            .filter(|agent| !agent.is_empty())
                            .map(str::to_string),
                        parent_session_id,
                    });
                }
            }
        }
        "session.created" => {
            // The agent server has no `subagent.*` event family — this is its
            // only live announcement of a newly spawned child session.
            let info = properties.get("info").unwrap_or(&Value::Null);
            if info.get("sessionRole").and_then(Value::as_str) == Some("neo")
                || info.get("agent").and_then(Value::as_str) == Some("neo")
                || info.get("mode").and_then(Value::as_str) == Some("neo") { return; }
            let parent_session_id = info
                .get("parentId")
                .or_else(|| info.get("parentID"))
                .and_then(Value::as_str)
                .filter(|id| !id.is_empty())
                .map(str::to_string);
            if let Some(parent_session_id) = parent_session_id {
                let child_id = info
                    .get("id")
                    .and_then(Value::as_str)
                    .filter(|id| !id.is_empty())
                    .map_or(source_session, str::to_string);
                let _ = tx.send(AgentServerMessage::SubagentUpdate {
                    session_id: child_id,
                    status: SubagentStatus::Running,
                    title: info
                        .get("title")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|title| !title.is_empty())
                        .map(str::to_string),
                    agent: info
                        .get("agent")
                        .and_then(Value::as_str)
                        .filter(|agent| !agent.is_empty())
                        .map(str::to_string),
                    current_tool: None,
                    started_at: info
                        .get("time")
                        .and_then(|time| time.get("created"))
                        .and_then(Value::as_u64),
                    parent_session_id: Some(parent_session_id),
                    root_session_id: None,
                    execution_id: None,
                    family_revision: None,
                });
                return;
            }
        }
        "mcp.tools.changed" => {
            let name = properties
                .get("server")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let _ = tx.send(AgentServerMessage::McpChanged { name });
            return;
        }
        "message.part.delta" => {
            if properties.get("field").and_then(Value::as_str) == Some("text") {
                if let Some(delta) = properties.get("delta").and_then(Value::as_str) {
                    let part_kind =
                        neoism_workspace_domain::agent::stream_events::event_part_kind(
                            &properties,
                        );
                    let message_id = if part_kind == Some("compaction") {
                        properties
                            .get("messageID")
                            .or_else(|| properties.get("messageId"))
                            .and_then(Value::as_str)
                    } else {
                        neoism_workspace_domain::agent::stream_events::event_part_id(
                            &properties,
                        )
                        .or_else(|| {
                            properties
                                .get("messageID")
                                .or_else(|| properties.get("messageId"))
                                .and_then(Value::as_str)
                        })
                    }
                    .unwrap_or_default()
                    .to_string();
                    let kind = match part_kind {
                        Some("reasoning" | "thinking") => ContentKind::Reasoning,
                        Some("compaction") => ContentKind::Compaction,
                        Some("tool") => ContentKind::Tool {
                            name: properties
                                .get("tool")
                                .and_then(Value::as_str)
                                .unwrap_or("tool")
                                .to_string(),
                        },
                        _ => ContentKind::Text,
                    };
                    let _ = tx.send(AgentServerMessage::ContentDelta {
                        session_id: source_session.clone(),
                        message_id,
                        parent_message_id: neoism_workspace_domain::agent::stream_events::event_message_id(&properties)
                            .map(str::to_owned),
                        kind,
                        text: delta.to_string(),
                    });
                    return;
                }
            }
            // Other deltas (reasoning, tool input) fall through to the
            // generic SessionEvent envelope so the chrome can fall
            // back to the desktop-shaped JSON.
        }
        "message.part.updated" => {
            if let Some(part) = properties.get("part") {
                if let Some(task) =
                    neoism_workspace_domain::agent::stream_events::task_status_from_parent_part(part)
                {
                    let terminal = |status: &str| {
                        matches!(status, "completed" | "error" | "failed" | "cancelled" | "canceled")
                    };
                    if terminal(&task.status)
                        || part["state"]["status"].as_str().is_some_and(terminal)
                    {
                        // A terminal parent Task can acknowledge queued work or
                        // replay an old result. Neither finishes nor revives a child.
                        let _ = tx.send(AgentServerMessage::SubagentMetadata {
                            session_id: task.session_id,
                            title: task.title,
                            agent: task.agent,
                            parent_session_id: Some(source_session.clone()),
                        });
                    } else {
                        let _ = tx.send(AgentServerMessage::SubagentUpdate {
                            session_id: task.session_id,
                            status: protocol_part_activity_status(&task.status),
                            title: task.title,
                            agent: task.agent,
                            current_tool: None,
                            started_at: task.started_at,
                            parent_session_id: Some(source_session.clone()),
                            root_session_id: None,
                            execution_id: None,
                            family_revision: None,
                        });
                    }
                }
                // Family streams carry child-only tool/reasoning/text parts
                // with the child's session id. Classify all part kinds through
                // the shared utility so a tool-only child still appears live.
                if source_session != bound_session_id {
                    if let Some(activity) = neoism_workspace_domain::agent::stream_events::subagent_activity_from_part(part) {
                        let _ = tx.send(AgentServerMessage::SubagentUpdate {
                            session_id: source_session.clone(),
                            // A completed tool is not a completed child. Part
                            // updates are activity evidence only; terminal
                            // child lifecycle comes from a versioned runtime
                            // snapshot or subtask.completed event.
                            status: protocol_part_activity_status(&activity.status),
                            title: None,
                            agent: None,
                            current_tool: activity.current_tool,
                            started_at: activity.started_at,
                            parent_session_id: Some(bound_session_id.to_string()),
                            root_session_id: None,
                            execution_id: None,
                            family_revision: None,
                        });
                    }
                }
                if let Some(message) = history_from_part(part) {
                    // A completed provider step also clears ephemeral retry UI, even if no text streamed.
                    if part.get("type").and_then(Value::as_str) == Some("step-finish") {
                        let _ = tx.send(AgentServerMessage::SessionEvent {
                            session_id: source_session.clone(),
                            kind: event_type.clone(),
                            properties: properties.clone(),
                        });
                    }
                    let _ = tx.send(AgentServerMessage::MessageUpdated {
                        session_id: source_session.clone(),
                        message,
                        parent_message_id: neoism_workspace_domain::agent::stream_events::event_message_id(part)
                            .or_else(|| neoism_workspace_domain::agent::stream_events::event_message_id(&properties))
                            .map(str::to_owned),
                    });
                    return;
                }
            }
        }
        "message.part.removed" => {
            let part_id = properties
                .get("partID")
                .or_else(|| properties.get("partId"))
                .or_else(|| properties.get("id"))
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let _ = tx.send(AgentServerMessage::PartRemoved {
                session_id: source_session,
                part_id,
            });
            return;
        }
        "session.status" => {
            let status = properties.get("status");
            let status_type = status.and_then(|s| s.get("type")).and_then(Value::as_str);
            let label = status
                .and_then(|s| s.get("label"))
                .and_then(Value::as_str)
                .map(str::to_string);
            if source_session != bound_session_id {
                let child_status = match status_type {
                    Some("retry") => Some(SubagentStatus::Blocked),
                    Some("busy") | Some("thinking") => Some(SubagentStatus::Running),
                    _ => None,
                };
                if let Some(status) = child_status {
                    let _ = tx.send(AgentServerMessage::SubagentUpdate {
                        session_id: source_session.clone(),
                        status,
                        title: properties
                            .get("sourceTitle")
                            .or_else(|| properties.get("title"))
                            .and_then(Value::as_str)
                            .map(str::to_string),
                        agent: properties
                            .get("sourceAgent")
                            .or_else(|| properties.get("agent"))
                            .and_then(Value::as_str)
                            .map(str::to_string),
                        current_tool: label.clone(),
                        started_at: properties
                            .get("status")
                            .and_then(|status| status.get("startedAt"))
                            .or_else(|| properties.get("startedAt"))
                            .and_then(Value::as_u64),
                        parent_session_id: Some(bound_session_id.to_string()),
                        root_session_id: None,
                        execution_id: None,
                        family_revision: None,
                    });
                }
            }
            if status_type == Some("busy") {
                let (count, preview) =
                    neoism_workspace_domain::agent::stream_events::queue_snapshot_fields(
                        status
                            .and_then(|status| status.get("queue"))
                            .unwrap_or(&Value::Null),
                    );
                let _ = tx.send(AgentServerMessage::QueueUpdate {
                    session_id: source_session,
                    count: count as u32,
                    preview,
                    started_at: status
                        .and_then(|status| status.get("startedAt"))
                        .or_else(|| properties.get("startedAt"))
                        .and_then(Value::as_u64),
                });
                return;
            }
            let state = match status_type {
                Some("idle") => {
                    let _ = tx.send(AgentServerMessage::SessionIdle {
                        session_id: source_session,
                    });
                    return;
                }
                Some("thinking") => StreamingState::Thinking,
                Some("retry") => StreamingState::Working,
                Some("compacting") => StreamingState::Compacting,
                // Aggregate subagent activity comes from the versioned family
                // runtime snapshot. Forwarding this transient session tag as
                // an ordinary streaming verb gives it an independent lifetime
                // and can strand the web footer after the final child exits.
                // Desktop intentionally ignores this status shape too.
                Some("waiting_subagents") | Some("waiting-subagents") => return,
                // Unknown status labels carry no tool evidence. Keep the
                // neutral run state rather than manufacturing Tinkering.
                _ => StreamingState::Generating,
            };
            let _ = tx.send(AgentServerMessage::StreamingState {
                session_id: source_session.clone(),
                state,
                label,
            });
            if status_type == Some("retry") {
                let _ = tx.send(AgentServerMessage::SessionEvent {
                    session_id: source_session,
                    kind: event_type,
                    properties,
                });
            }
            return;
        }
        "session.execution.updated" => {
            if let Some(runtime) = properties.get("runtime") {
                if let Ok(snapshot) = serde_json::from_value::<
                    neoism_protocol::agent::AgentRuntimeSnapshot,
                >(runtime.clone())
                {
                    let _ = tx.send(AgentServerMessage::RuntimeSnapshot {
                        session_id: source_session,
                        snapshot: neoism_protocol::agent::AgentRuntimeSnapshot {
                            branches_authoritative: true,
                            ..snapshot
                        },
                    });
                    return;
                }
            }
            if let Some(snapshot) = properties.get("snapshot") {
                if let Ok(snapshot) = serde_json::from_value::<
                    neoism_protocol::agent::ExecutionActivity,
                >(snapshot.clone())
                {
                    let _ = tx.send(AgentServerMessage::RuntimeSnapshot {
                        session_id: source_session,
                        snapshot: neoism_protocol::agent::AgentRuntimeSnapshot {
                            root_session_id: snapshot.root_session_id.clone(),
                            family_revision: 0,
                            branches_authoritative: false,
                            branches: Vec::new(),
                            execution: Some(snapshot),
                            running_background_tasks: None,
                            background_jobs_epoch: None,
                            background_jobs_revision: None,
                        },
                    });
                    return;
                }
            }
        }
        "session.background_tasks.updated" => {
            let epoch = properties
                .get("backgroundJobsEpoch")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let revision = properties
                .get("backgroundJobsRevision")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let tasks = properties
                .get("runningBackgroundTasks")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|task| {
                    Some(neoism_protocol::agent::BackgroundJobRuntime {
                        job_id: task
                            .get("jobID")
                            .or_else(|| task.get("jobId"))?
                            .as_str()?
                            .to_string(),
                        session_id: task
                            .get("sessionID")
                            .or_else(|| task.get("sessionId"))?
                            .as_str()?
                            .to_string(),
                        started_at: task.get("startedAt")?.as_u64()?,
                    })
                })
                .collect();
            if !epoch.is_empty() {
                let _ = tx.send(AgentServerMessage::BackgroundTasksUpdated {
                    session_id: source_session,
                    epoch,
                    revision,
                    tasks,
                });
                return;
            }
        }
        "session.subtask.completed" => {
            let task_id = properties
                .get("taskID")
                .or_else(|| properties.get("taskId"))
                .or_else(|| properties.get("childSessionID"))
                .or_else(|| properties.get("childSessionId"))
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            if !task_id.is_empty() {
                let status = if properties.get("status").and_then(Value::as_str)
                    == Some("completed")
                {
                    SubagentStatus::Completed
                } else {
                    SubagentStatus::Failed
                };
                let _ = tx.send(AgentServerMessage::SubagentUpdate {
                    session_id: task_id,
                    status,
                    title: properties
                        .get("sourceTitle")
                        .or_else(|| properties.get("title"))
                        .and_then(Value::as_str)
                        .map(str::to_string),
                    agent: properties
                        .get("sourceAgent")
                        .or_else(|| properties.get("agent"))
                        .and_then(Value::as_str)
                        .map(str::to_string),
                    current_tool: None,
                    started_at: None,
                    parent_session_id: properties
                        .get("parentSessionID")
                        .or_else(|| properties.get("parentSessionId"))
                        .and_then(Value::as_str)
                        .map(str::to_string),
                    root_session_id: properties
                        .get("rootSessionID")
                        .or_else(|| properties.get("rootSessionId"))
                        .and_then(Value::as_str)
                        .map(str::to_string),
                    execution_id: properties
                        .get("executionID")
                        .or_else(|| properties.get("executionId"))
                        .and_then(Value::as_str)
                        .map(str::to_string),
                    family_revision: properties
                        .get("familyRevision")
                        .and_then(Value::as_u64),
                });
                return;
            }
        }
        "session.idle" => {
            let _ = tx.send(AgentServerMessage::SessionIdle {
                session_id: source_session,
            });
            return;
        }
        "session.next.compaction.started" => {
            let _ = tx.send(AgentServerMessage::Compaction {
                session_id: source_session,
                phase: CompactionPhase::Started,
                run_continues: None,
                text: None,
                reason: properties
                    .get("reason")
                    .and_then(Value::as_str)
                    .map(str::to_string),
            });
            return;
        }
        "session.next.compaction.delta" => {
            let _ = tx.send(AgentServerMessage::Compaction {
                session_id: source_session,
                phase: CompactionPhase::Delta,
                run_continues: None,
                text: properties
                    .get("text")
                    .and_then(Value::as_str)
                    .map(str::to_string),
                reason: None,
            });
            return;
        }
        "session.next.compaction.ended" | "session.compacted" => {
            let _ = tx.send(AgentServerMessage::Compaction {
                session_id: source_session,
                phase: CompactionPhase::Ended,
                run_continues: properties.get("runContinues").and_then(Value::as_bool),
                text: properties
                    .get("text")
                    .or_else(|| properties.get("summary").and_then(|s| s.get("text")))
                    .and_then(Value::as_str)
                    .map(str::to_string),
                reason: None,
            });
            return;
        }
        "question.asked" => {
            // The model's `question` tool parked the run. Forward the
            // raw request payload — the client parses it through the
            // same `question_policy::question_request_from_event` the
            // desktop SSE path uses.
            let _ = tx.send(AgentServerMessage::QuestionAsked {
                session_id: source_session,
                request: properties,
            });
            return;
        }
        "question.replied" | "question.rejected" => {
            let request_id = properties
                .get("requestID")
                .or_else(|| properties.get("requestId"))
                .or_else(|| properties.get("id"))
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            if !request_id.is_empty() {
                let _ = tx.send(AgentServerMessage::QuestionRemoved {
                    session_id: source_session,
                    request_id,
                });
                return;
            }
            // Malformed payload — fall through to the raw envelope.
        }
        "permission.asked" | "permission.updated" | "permission.created" => {
            let request_id = properties
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let tool = properties
                .get("metadata")
                .and_then(|metadata| metadata.get("tool"))
                .and_then(Value::as_str)
                .or_else(|| properties.get("permission").and_then(Value::as_str))
                .unwrap_or("tool")
                .to_string();
            let title = properties
                .get("title")
                .and_then(Value::as_str)
                .unwrap_or("Allow tool?")
                .to_string();
            let patterns = properties
                .get("patterns")
                .and_then(Value::as_array)
                .map(|patterns| {
                    patterns
                        .iter()
                        .filter_map(Value::as_str)
                        .map(str::to_string)
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            let args = properties
                .get("metadata")
                .and_then(|metadata| metadata.get("input"))
                .or_else(|| properties.get("args"))
                .cloned()
                .unwrap_or(Value::Null);
            let source_agent = properties
                .get("sourceAgent")
                .or_else(|| properties.get("agent"))
                .and_then(Value::as_str)
                .map(str::to_string);
            let _ = tx.send(AgentServerMessage::ToolUseRequest {
                session_id: source_session,
                request_id,
                tool,
                title,
                patterns,
                args,
                source_agent,
            });
            return;
        }
        "permission.replied" => {
            let request_id = properties
                .get("requestID")
                .or_else(|| properties.get("requestId"))
                .or_else(|| properties.get("id"))
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            if !request_id.is_empty() {
                let _ = tx.send(AgentServerMessage::PermissionRemoved {
                    session_id: source_session,
                    request_id,
                });
                return;
            }
        }
        "tool.completed" | "tool.updated" => {
            let tool_use_id = properties
                .get("toolUseID")
                .or_else(|| properties.get("toolUseId"))
                .or_else(|| properties.get("id"))
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let tool = properties
                .get("tool")
                .and_then(Value::as_str)
                .unwrap_or("tool")
                .to_string();
            let status = match properties.get("status").and_then(Value::as_str) {
                Some("completed") => ToolStatus::Completed,
                Some("failed") => ToolStatus::Failed,
                Some("cancelled") | Some("canceled") => ToolStatus::Cancelled,
                Some("running") => ToolStatus::Running,
                Some("pending") => ToolStatus::Pending,
                _ => ToolStatus::Completed,
            };
            let output = properties
                .get("output")
                .and_then(Value::as_str)
                .map(str::to_string);
            let error = properties
                .get("error")
                .and_then(Value::as_str)
                .map(str::to_string);
            let _ = tx.send(AgentServerMessage::ToolUseResult {
                session_id: source_session,
                tool_use_id,
                tool: tool.clone(),
                status,
                output: output.clone(),
                error,
            });
            // A parent Task result can acknowledge a queued follow-up; only
            // subtask lifecycle events/runtime snapshots may finish the child.
            return;
        }
        "edit.proposed" => {
            let edit_id = properties
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let path = properties
                .get("path")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let patch = properties
                .get("patch")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let tool = properties
                .get("tool")
                .and_then(Value::as_str)
                .map(str::to_string);
            let _ = tx.send(AgentServerMessage::EditProposed {
                session_id: source_session,
                edit_id,
                path,
                patch,
                tool,
            });
            return;
        }
        "edit.applied" => {
            let edit_id = properties
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let path = properties
                .get("path")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let bytes_written = properties
                .get("bytesWritten")
                .or_else(|| properties.get("bytes_written"))
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let _ = tx.send(AgentServerMessage::EditApplied {
                session_id: source_session,
                edit_id,
                path,
                bytes_written,
            });
            return;
        }
        "edit.rejected" => {
            let edit_id = properties
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let path = properties
                .get("path")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let reason = properties
                .get("reason")
                .and_then(Value::as_str)
                .map(str::to_string);
            let _ = tx.send(AgentServerMessage::EditRejected {
                session_id: source_session,
                edit_id,
                path,
                reason,
            });
            return;
        }
        "session.todo.updated" => {
            let todos = properties
                .get("todos")
                .and_then(Value::as_array)
                .map(|items| {
                    items
                        .iter()
                        .filter_map(|todo| {
                            let status =
                                todo.get("status").and_then(Value::as_str)?.to_string();
                            let content =
                                todo.get("content").and_then(Value::as_str)?.to_string();
                            Some(TodoItem { status, content })
                        })
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            let _ = tx.send(AgentServerMessage::TodoUpdate {
                session_id: source_session,
                todos,
            });
            return;
        }
        "session.queue.updated" => {
            // Queue admission needs action/message identity and running, not
            // just the lossy count projection. Reuse the existing envelope.
            let _ = tx.send(AgentServerMessage::SessionEvent {
                session_id: source_session,
                kind: event_type.to_string(),
                properties: properties.clone(),
            });
            return;
        }
        "step-finish" | "step.finish" => {
            if let Some(usage) = usage_from_value(properties.get("usage")) {
                let _ = tx.send(AgentServerMessage::UsageUpdate {
                    session_id: source_session,
                    usage,
                });
                return;
            }
        }
        _ => {}
    }

    // Catch-all: forward the raw event so the chrome can fall back
    // to the desktop's JSON-shaped parser for variants we haven't
    // promoted to a typed envelope yet.
    let _ = tx.send(AgentServerMessage::SessionEvent {
        session_id: source_session,
        kind: event_type,
        properties,
    });
}

fn protocol_part_activity_status(status: &str) -> SubagentStatus {
    match status {
        "blocked" | "waiting_permission" | "waiting-permission" | "retry" => {
            SubagentStatus::Blocked
        }
        _ => SubagentStatus::Running,
    }
}

pub(crate) use neoism_workspace_domain::agent::history::history_from_part;

pub(crate) fn usage_from_value(value: Option<&Value>) -> Option<Usage> {
    let value = value?;
    let input = value.get("input").and_then(Value::as_u64).unwrap_or(0);
    let output = value.get("output").and_then(Value::as_u64).unwrap_or(0);
    let reasoning = value.get("reasoning").and_then(Value::as_u64).unwrap_or(0);
    let cache = value.get("cache").unwrap_or(&Value::Null);
    let cache_read = value
        .get("cacheRead")
        .or_else(|| value.get("cache_read"))
        .or_else(|| cache.get("read"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let cache_write = value
        .get("cacheWrite")
        .or_else(|| value.get("cache_write"))
        .or_else(|| cache.get("write"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    // Deliberately ignore the provider's `total` here and
    // reconstructs context from its normalized buckets. Do the same for the
    // live workspace bridge so live UsageUpdate and hydrated history cannot
    // disagree about the same step.
    let total = input
        .saturating_add(output)
        .saturating_add(reasoning)
        .saturating_add(cache_read)
        .saturating_add(cache_write);
    let cost_micros = value
        .get("costMicros")
        .or_else(|| value.get("cost_micros"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let context_limit = value
        .get("contextLimit")
        .or_else(|| value.get("context_limit"))
        .and_then(Value::as_u64)
        .filter(|limit| *limit > 0);
    Some(Usage {
        input,
        output,
        reasoning,
        cache_read,
        cache_write,
        total,
        cost_micros,
        context_limit,
    })
}

#[cfg(test)]
mod tests {
    use neoism_protocol::agent::HistoryMessageKind;
    use super::*;

    #[test]
    fn catalog_family_forwards_and_decodes_without_a_session_stream_or_pane() {
        let (tx, mut rx) = reply_queue::channel();
        let snapshot = json!({
            "executionId": "execution-1",
            "familyRevision": 7,
            "directory": "/work/other",
            "branches": [{
                "sessionId": "child",
                "parentSessionId": "another-root",
                "status": "outstanding",
                "startedAt": 123,
                "title": "Background task",
                "agent": "explore",
                "depth": 1,
                "permissionPending": false
            }]
        });
        forward_catalog_event(
            &tx,
            normalize_v2_event(json!({
                "type": "session.catalog.family",
                "data": {"sessionID": "another-root", "snapshot": snapshot.clone()}
            })),
        );
        let wire = serde_json::to_value(rx.try_recv().unwrap()).unwrap();
        let decoded: AgentServerMessage = serde_json::from_value(wire).unwrap();
        assert!(matches!(decoded, AgentServerMessage::CatalogFamily {
            session_id, snapshot: received
        } if session_id == "another-root" && received == snapshot));
        assert!(rx.try_recv().is_err());

        for properties in [
            json!({"sessionID": "another-root"}),
            json!({"sessionID": "another-root", "snapshot": null}),
            json!({"snapshot": snapshot}),
        ] {
            forward_catalog_event(
                &tx,
                json!({"type": "session.catalog.family", "properties": properties}),
            );
        }
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn catalog_activity_is_global_and_does_not_forward_parent_idle_as_family_idle() {
        let (tx, mut rx) = reply_queue::channel();
        for activity in ["running", "background", "permission", "idle"] {
            forward_catalog_event(
                &tx,
                normalize_v2_event(json!({
                    "type": "session.catalog.activity",
                    "data": {"sessionID": "another-root", "activity": activity, "neoCompleted": activity == "idle"}
                })),
            );
            assert!(
                matches!(rx.try_recv().unwrap(), AgentServerMessage::CatalogActivity {
                session_id, activity: received, neo_completed
            } if session_id == "another-root" && received == activity && neo_completed == (activity == "idle"))
            );
        }
        forward_catalog_event(
            &tx,
            json!({"type": "session.status", "properties": {
                "sessionID": "another-root", "status": {"type": "idle"}
            }}),
        );
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn catalog_activity_proxy_retains_metadata_but_rejects_unknown_activity() {
        let (tx, mut rx) = reply_queue::channel();
        forward_catalog_event(
            &tx,
            json!({"type": "session.updated", "properties": {
                "sessionID": "root", "info": {"id": "root", "title": "Renamed"}
            }}),
        );
        assert!(
            matches!(rx.try_recv().unwrap(), AgentServerMessage::ThreadUpdated {
                session_id, title: Some(title), pinned: Some(false)
            } if session_id == "root" && title == "Renamed")
        );
        forward_catalog_event(
            &tx,
            json!({"type": "session.catalog.activity", "properties": {
                "sessionID": "root", "activity": "unknown"
            }}),
        );
        assert!(rx.try_recv().is_err());
    }

    fn provider_state(
        rx: &mut reply_queue::AgentReplyReceiver,
    ) -> AgentServerMessage {
        rx.try_recv().expect("provider snapshot")
    }

    #[test]
    fn provider_retry_and_step_finish_reach_the_session_client() {
        let (tx, mut rx) = reply_queue::channel();
        let status = json!({"type": "retry", "attempt": 3, "message": "Provider is overloaded", "next": 1234});
        forward_agent_server_event(&tx, "root", json!({"type": "session.status", "properties": {
            "sessionID": "root", "status": status
        }}));
        assert!(matches!(rx.try_recv().unwrap(), AgentServerMessage::StreamingState { .. }));
        assert!(matches!(rx.try_recv().unwrap(), AgentServerMessage::SessionEvent { session_id, kind, properties }
            if session_id == "root" && kind == "session.status" && properties["status"] == status));

        forward_agent_server_event(&tx, "root", json!({"type": "message.part.updated", "properties": {
            "sessionID": "root", "part": { "id": "finish", "type": "step-finish", "tokens": {"input": 5}, "cost": 0 }
        }}));
        assert!(matches!(rx.try_recv().unwrap(), AgentServerMessage::SessionEvent { session_id, kind, properties }
            if session_id == "root" && kind == "message.part.updated" && properties["part"]["type"] == "step-finish"));
    }

    #[test]
    fn root_activity_sequence_carries_busy_metadata_and_part_semantics() {
        let (tx, mut rx) = reply_queue::channel();
        forward_agent_server_event(
            &tx,
            "root",
            json!({
                "type": "session.status",
                "properties": {
                    "sessionID": "root",
                    "status": {
                        "type": "busy",
                        "startedAt": 1234,
                        "queue": { "count": 1, "preview": "queued" }
                    }
                }
            }),
        );
        assert!(matches!(
            rx.try_recv().unwrap(),
            AgentServerMessage::QueueUpdate {
                count: 1,
                preview: Some(preview),
                started_at: Some(1234),
                ..
            } if preview == "queued"
        ));

        for (part_type, expected_kind) in [
            ("text", HistoryMessageKind::Assistant),
            ("reasoning", HistoryMessageKind::Reasoning),
            ("tool", HistoryMessageKind::Tool),
            ("text", HistoryMessageKind::Assistant),
        ] {
            forward_agent_server_event(
                &tx,
                "root",
                json!({
                    "type": "message.part.updated",
                    "properties": {
                        "sessionID": "root",
                        "part": {
                            "id": format!("part-{part_type}"),
                            "messageID": "message",
                            "type": part_type,
                            "text": "chunk",
                            "tool": "grep",
                            "state": { "status": "running", "title": "Search" }
                        }
                    }
                }),
            );
            let AgentServerMessage::MessageUpdated { message, .. } =
                rx.try_recv().unwrap()
            else {
                panic!("part must be forwarded as a classified message");
            };
            assert_eq!(message.kind, expected_kind);
        }
        assert!(rx.try_recv().is_err(), "generic busy emitted extra state");
    }

    #[test]
    fn queued_compaction_transport_preserves_scope_and_continuation() {
        let (tx, mut rx) = reply_queue::channel();
        forward_agent_server_event(
            &tx,
            "root",
            json!({
                "type": "session.compaction.queued", "properties": {"sessionID": "root"}
            }),
        );
        assert!(matches!(
            rx.try_recv().unwrap(),
            AgentServerMessage::SessionEvent { session_id, kind, .. }
                if session_id == "root" && kind == "session.compaction.queued"
        ));
        forward_agent_server_event(
            &tx,
            "root",
            json!({
                "type": "session.queue.updated", "properties": {"sessionID": "root",
                    "queue": {"count": 1, "preview": "Compaction queued", "compactionQueued": true}}
            }),
        );
        assert!(matches!(
            rx.try_recv().unwrap(),
            AgentServerMessage::SessionEvent { kind, properties, .. }
                if kind == "session.queue.updated"
                    && properties["queue"]["count"] == 1
                    && properties["queue"]["preview"] == "Compaction queued"
        ));
        for kind in ["session.next.compaction.ended", "session.compacted"] {
            forward_agent_server_event(
                &tx,
                "root",
                json!({"type": kind,
                    "properties": {"sessionID": "root", "runContinues": true}}),
            );
            assert!(matches!(
                rx.try_recv().unwrap(),
                AgentServerMessage::Compaction {
                    run_continues: Some(true),
                    phase: CompactionPhase::Ended,
                    ..
                }
            ));
        }
    }

    #[test]
    fn queue_envelope_preserves_dequeue_identity_and_running_evidence() {
        let (tx, mut rx) = reply_queue::channel();
        let properties = json!({
            "sessionID": "root", "action": "dequeue", "messageID": "primary",
            "request": {"messageID": "primary", "parts": [{"type": "text", "text": "hello"}]},
            "queue": {"count": 1, "preview": "next", "running": true, "startedAt": 123}
        });
        forward_agent_server_event(
            &tx,
            "root",
            json!({
                "type": "session.queue.updated", "properties": properties.clone()
            }),
        );
        assert!(
            matches!(rx.try_recv().unwrap(), AgentServerMessage::SessionEvent {
            session_id, kind, properties: forwarded,
        } if session_id == "root" && kind == "session.queue.updated" && forwarded == properties)
        );
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn compaction_delta_uses_assistant_message_identity() {
        let (tx, mut rx) = reply_queue::channel();
        forward_agent_server_event(
            &tx,
            "root",
            json!({
                "type": "message.part.delta",
                "properties": {
                    "sessionID": "root",
                    "messageID": "assistant-compaction",
                    "partID": "synthetic-text-part",
                    "partType": "compaction",
                    "field": "text",
                    "delta": "summary"
                }
            }),
        );

        assert!(matches!(
            rx.try_recv().unwrap(),
            AgentServerMessage::ContentDelta {
                message_id,
                kind: ContentKind::Compaction,
                text,
                ..
            } if message_id == "assistant-compaction" && text == "summary"
        ));
    }

    #[test]
    fn session_provider_snapshot_reaches_two_clients_and_keeps_session_identity() {
        let event = json!({
            "type": "session.updated",
            "properties": {
                "sessionID": "chat-a",
                "info": {
                    "id": "chat-a",
                    "agent": "plan",
                    "model": {
                        "providerId": "openai",
                        "id": "gpt-5.6",
                        "connectionId": "conn-work",
                        "variant": "high",
                        "limit": { "context": 400000 }
                    }
                }
            }
        });
        let (first_tx, mut first_rx) = reply_queue::channel();
        let (second_tx, mut second_rx) = reply_queue::channel();

        // Each WebSocket attached to the chat owns an SSE subscriber; the
        // agent-server publishes the same event to both subscribers.
        forward_agent_server_event(&first_tx, "chat-a", event.clone());
        forward_agent_server_event(&second_tx, "chat-a", event);

        for message in [
            provider_state(&mut first_rx),
            provider_state(&mut second_rx),
        ] {
            match message {
                AgentServerMessage::ProviderState {
                    session_id,
                    authoritative,
                    provider_id,
                    model,
                    connection_id,
                    agent,
                    thinking,
                    context_limit,
                } => {
                    assert_eq!(session_id, "chat-a");
                    assert!(authoritative);
                    assert_eq!(provider_id.as_deref(), Some("openai"));
                    assert_eq!(model.as_deref(), Some("openai/gpt-5.6"));
                    assert_eq!(connection_id.as_deref(), Some("conn-work"));
                    assert_eq!(agent.as_deref(), Some("plan"));
                    assert_eq!(thinking.as_deref(), Some("high"));
                    assert_eq!(context_limit, Some(400000));
                }
                other => panic!("unexpected message: {other:?}"),
            }
        }
    }

    #[test]
    fn provider_snapshot_uses_source_session_not_bound_session() {
        let (tx, mut rx) = reply_queue::channel();
        forward_agent_server_event(
            &tx,
            "chat-a",
            json!({
                "type": "session.updated",
                "properties": {
                    "sessionID": "chat-b",
                    "info": {
                        "id": "chat-b",
                        "model": { "providerId": "anthropic", "id": "sonnet" }
                    }
                }
            }),
        );

        assert!(matches!(
            provider_state(&mut rx),
            AgentServerMessage::ProviderState { session_id, .. } if session_id == "chat-b"
        ));
    }

    #[test]
    fn parent_task_terminal_parts_are_metadata_not_child_lifecycle() {
        for (status, background, runtime_status) in [
            ("completed", false, "completed"),
            ("error", false, "error"),
            ("completed", true, "running"),
        ] {
            let (tx, mut rx) = reply_queue::channel();
            forward_agent_server_event(&tx, "root", json!({
                "type":"message.part.updated",
                "properties":{"sessionID":"root", "part":{
                    "id":"task-part", "messageID":"parent-message", "type":"tool", "tool":"task",
                    "state":{
                        "status":status, "title":"Follow-up", "time":{"start":100},
                        "metadata":{"sessionId":"child", "agent":"explore", "background":background},
                        "output":format!("task_id: child\nstatus: {runtime_status}\nFollow-up queued")
                    }
                }}
            }));
            assert!(matches!(rx.try_recv().unwrap(), AgentServerMessage::SubagentMetadata {
                session_id, title: Some(title),
                agent: Some(agent), parent_session_id: Some(parent), ..
            } if session_id == "child" && title == "Follow-up" && agent == "explore" && parent == "root"));
            assert!(matches!(rx.try_recv().unwrap(), AgentServerMessage::MessageUpdated {
                session_id, ..
            } if session_id == "root"));
            while let Ok(message) = rx.try_recv() {
                assert!(!matches!(message, AgentServerMessage::SubagentUpdate { .. }));
            }
        }
    }

    #[test]
    fn parent_task_part_discovers_child_and_tracks_running_lifecycle() {
        let (tx, mut rx) = reply_queue::channel();
        forward_agent_server_event(
            &tx,
            "root",
            json!({
                "type": "message.part.updated",
                "properties": {
                    "sessionID": "root",
                    "part": {
                        "id": "part-task",
                        "messageID": "message-parent",
                        "type": "tool",
                        "tool": "task",
                        "state": {
                            "status": "running",
                            "title": "Inspect tests",
                            "time": { "start": 100 },
                            "metadata": { "sessionId": "child", "agent": "explore" }
                        }
                    }
                }
            }),
        );

        assert!(matches!(
            rx.try_recv().unwrap(),
            AgentServerMessage::SubagentUpdate {
                session_id,
                status: SubagentStatus::Running,
                parent_session_id: Some(parent),
                title: Some(title),
                ..
            } if session_id == "child" && parent == "root" && title == "Inspect tests"
        ));
        assert!(matches!(
            rx.try_recv().unwrap(),
            AgentServerMessage::MessageUpdated { session_id, .. } if session_id == "root"
        ));
    }

    #[test]
    fn child_retry_and_tool_only_activity_map_to_roster_updates() {
        let (tx, mut rx) = reply_queue::channel();
        forward_agent_server_event(
            &tx,
            "root",
            json!({
                "type": "session.status",
                "properties": {
                    "sessionID": "child",
                    "status": { "type": "retry", "message": "rate limited", "startedAt": 12 }
                }
            }),
        );
        assert!(matches!(
            rx.try_recv().unwrap(),
            AgentServerMessage::SubagentUpdate {
                session_id,
                status: SubagentStatus::Blocked,
                ..
            } if session_id == "child"
        ));
        assert!(matches!(
            rx.try_recv().unwrap(),
            AgentServerMessage::StreamingState { .. }
        ));
        assert!(matches!(
            rx.try_recv().unwrap(),
            AgentServerMessage::SessionEvent { session_id, kind, properties }
                if session_id == "child" && kind == "session.status"
                    && properties["status"]["type"] == "retry"
        ));

        forward_agent_server_event(
            &tx,
            "root",
            json!({
                "type": "message.part.updated",
                "properties": {
                    "sessionID": "child",
                    "part": {
                        "id": "part-tool",
                        "messageID": "message-child",
                        "type": "tool",
                        "tool": "grep",
                        "state": { "status": "running", "title": "Search source" }
                    }
                }
            }),
        );
        assert!(matches!(
            rx.try_recv().unwrap(),
            AgentServerMessage::SubagentUpdate {
                session_id,
                status: SubagentStatus::Running,
                current_tool: Some(tool),
                ..
            } if session_id == "child" && tool == "Search source"
        ));
        assert!(matches!(
            rx.try_recv().unwrap(),
            AgentServerMessage::MessageUpdated { .. }
        ));
    }

    #[test]
    fn child_session_metadata_update_is_forwarded_without_terminal_authority() {
        let (tx, mut rx) = reply_queue::channel();
        forward_agent_server_event(
            &tx,
            "root",
            json!({
                "type": "session.updated",
                "properties": {
                    "sessionID": "child",
                    "info": {
                        "id": "child",
                        "parentId": "root",
                        "title": "Renamed child",
                        "agent": "build"
                    }
                }
            }),
        );
        assert!(matches!(
            rx.try_recv().unwrap(),
            AgentServerMessage::ProviderState { .. }
        ));
        assert!(matches!(
            rx.try_recv().unwrap(),
            AgentServerMessage::SubagentMetadata {
                session_id,
                title: Some(title),
                parent_session_id: Some(parent),
                ..
            } if session_id == "child" && title == "Renamed child" && parent == "root"
        ));
        assert!(matches!(
            rx.try_recv().unwrap(),
            AgentServerMessage::SessionEvent { .. }
        ));
    }

    #[test]
    fn live_usage_sums_normalized_token_buckets() {
        let usage = usage_from_value(Some(&json!({
            "total": 99_999,
            "input": 2_789,
            "output": 154,
            "reasoning": 80,
            "cache": { "read": 70_064, "write": 0 }
        })))
        .unwrap();

        assert_eq!(usage.total, 73_087);
        assert_eq!(usage.cache_read, 70_064);
    }

    #[test]
    fn mcp_generation_change_maps_to_typed_refresh() {
        let (tx, mut rx) = reply_queue::channel();
        forward_agent_server_event(
            &tx,
            "root",
            json!({
                "type": "mcp.tools.changed",
                "properties": {
                    "directory": "/workspace",
                    "generation": 4,
                    "reason": "plugin_generation_reloaded"
                }
            }),
        );
        assert!(matches!(
            rx.try_recv().unwrap(),
            AgentServerMessage::McpChanged { .. }
        ));
    }

    #[test]
    fn execution_activity_event_maps_to_protocol_snapshot() {
        let (tx, mut rx) = reply_queue::channel();
        forward_agent_server_event(
            &tx,
            "root",
            json!({
                "type": "session.execution.updated",
                "properties": {
                    "sessionID": "root",
                    "snapshot": {
                        "executionId": "execution-a",
                        "rootSessionId": "root",
                        "rootMessageId": "message-a",
                        "completedMs": 2500,
                        "activeSegments": { "provider-a": 1000 },
                        "revision": 4,
                        "finished": false
                    }
                }
            }),
        );
        let AgentServerMessage::RuntimeSnapshot { snapshot, .. } = rx.try_recv().unwrap()
        else {
            panic!("expected runtime snapshot");
        };
        assert!(!snapshot.branches_authoritative);
        assert_eq!(snapshot.execution.unwrap().completed_ms, 2_500);
    }

    #[test]
    fn background_runtime_empty_family_event_survives_proxy() {
        let (tx, mut rx) = reply_queue::channel();
        forward_agent_server_event(
            &tx,
            "root",
            json!({
                "type": "session.background_tasks.updated", "properties": {
                    "sessionID": "root", "backgroundJobsEpoch": "server", "backgroundJobsRevision": 8,
                    "runningBackgroundTasks": []
                }
            }),
        );
        let AgentServerMessage::BackgroundTasksUpdated {
            session_id,
            epoch,
            revision,
            tasks,
        } = rx.try_recv().unwrap()
        else {
            panic!("empty list must be forwarded");
        };
        assert_eq!(session_id, "root");
        assert_eq!(epoch, "server");
        assert_eq!(revision, 8);
        assert!(tasks.is_empty());
    }

    #[test]
    fn background_runtime_event_maps_to_versioned_protocol_update() {
        let (tx, mut rx) = reply_queue::channel();
        forward_agent_server_event(
            &tx,
            "root",
            json!({
                "type": "session.background_tasks.updated",
                "properties": {
                    "sessionID": "root",
                    "backgroundJobsEpoch": "server-a",
                    "backgroundJobsRevision": 7,
                    "runningBackgroundTasks": [{
                        "jobID": "job-1",
                        "sessionID": "root",
                        "startedAt": 123
                    }]
                }
            }),
        );
        let AgentServerMessage::BackgroundTasksUpdated {
            epoch,
            revision,
            tasks,
            ..
        } = rx.try_recv().unwrap()
        else {
            panic!("expected background runtime update");
        };
        assert_eq!(epoch, "server-a");
        assert_eq!(revision, 7);
        assert_eq!(tasks[0].job_id, "job-1");
    }

    #[test]
    fn execution_runtime_event_maps_authoritative_branches_and_session_activity() {
        let (tx, mut rx) = reply_queue::channel();
        forward_agent_server_event(
            &tx,
            "root",
            json!({
                "type": "session.execution.updated",
                "properties": {
                    "sessionID": "root",
                    "runtime": {
                        "rootSessionId": "root",
                        "familyRevision": 7,
                        "branches": [{
                            "sessionId": "child",
                            "parentSessionId": "root",
                            "status": "outstanding",
                            "startedAt": 1000
                        }],
                        "execution": {
                            "executionId": "execution-a",
                            "rootSessionId": "root",
                            "rootMessageId": "message-a",
                            "completedMs": 2500,
                            "activeSegments": {},
                            "sessionActivities": {
                                "child": { "completedMs": 900, "activeSegments": {} }
                            },
                            "revision": 4,
                            "finished": false
                        }
                    }
                }
            }),
        );
        let AgentServerMessage::RuntimeSnapshot { snapshot, .. } = rx.try_recv().unwrap()
        else {
            panic!("expected runtime snapshot");
        };
        assert!(snapshot.branches_authoritative);
        assert_eq!(snapshot.family_revision, 7);
        assert_eq!(snapshot.branches[0].session_id, "child");
        assert_eq!(
            snapshot.execution.unwrap().session_activities["child"].completed_ms,
            900
        );
    }

    #[test]
    fn terminal_subtask_event_maps_once_by_child_id() {
        let (tx, mut rx) = reply_queue::channel();
        forward_agent_server_event(
            &tx,
            "root",
            json!({
                "type": "session.subtask.completed",
                "properties": {
                    "sessionID": "root",
                    "parentSessionID": "root",
                    "taskID": "child",
                    "status": "completed",
                    "rootSessionID": "root",
                    "executionID": "execution-a",
                    "familyRevision": 10
                }
            }),
        );
        assert!(matches!(
            rx.try_recv().unwrap(),
            AgentServerMessage::SubagentUpdate {
                session_id,
                status: SubagentStatus::Completed,
                root_session_id: Some(root_session_id),
                execution_id: Some(execution_id),
                family_revision: Some(10),
                ..
            } if session_id == "child"
                && root_session_id == "root"
                && execution_id == "execution-a"
        ));
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn waiting_subagents_status_does_not_create_independent_streaming_state() {
        let (tx, mut rx) = reply_queue::channel();
        forward_agent_server_event(
            &tx,
            "root",
            json!({
                "type": "session.status",
                "properties": {
                    "sessionID": "root",
                    "status": { "type": "waiting_subagents" }
                }
            }),
        );
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn terminal_task_tool_result_does_not_synthesize_child_completion() {
        let (tx, mut rx) = reply_queue::channel();
        forward_agent_server_event(
            &tx,
            "root",
            json!({
                "type": "tool.completed",
                "properties": {
                    "sessionID": "root",
                    "toolUseID": "tool-1",
                    "tool": "task",
                    "status": "completed",
                    "output": "task_id: child\nstatus: completed\ndone"
                }
            }),
        );
        assert!(matches!(
            rx.try_recv().unwrap(),
            AgentServerMessage::ToolUseResult { tool, .. } if tool == "task"
        ));
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn background_task_launch_result_does_not_synthesize_completion() {
        let (tx, mut rx) = reply_queue::channel();
        forward_agent_server_event(
            &tx,
            "root",
            json!({
                "type": "tool.completed",
                "properties": {
                    "sessionID": "root",
                    "toolUseID": "tool-1",
                    "tool": "task",
                    "status": "completed",
                    "output": "task_id: child\nstatus: running"
                }
            }),
        );
        assert!(matches!(
            rx.try_recv().unwrap(),
            AgentServerMessage::ToolUseResult { .. }
        ));
        assert!(rx.try_recv().is_err());
    }
}
