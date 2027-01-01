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

pub(super) struct Subscription {
    task: JoinHandle<()>,
    refresh: tokio::sync::watch::Sender<()>,
    catalog: bool,
}

impl Subscription {
    pub(super) fn abort(&self) { self.task.abort(); }
}

fn subscribe(inner: &Arc<AgentInner>, key: String, directory: Option<String>, catalog: bool, resume: bool) {
    let mut handles = inner.stream_handles.lock();
    if inner.tx.is_closed() { return; }
    if let Some(active) = handles.get(&key).filter(|entry| !entry.task.is_finished()) {
        if resume && !active.catalog { active.refresh.send_replace(()); }
        return;
    }
    if catalog {
        // One sidebar scope per workspace socket. A different workspace has
        // its own AgentInner, even when it talks to the same local server.
        handles.retain(|_, entry| {
            if entry.catalog { entry.abort(); }
            !entry.catalog
        });
    }
    let (refresh, rx) = tokio::sync::watch::channel(());
    let owner = inner.clone();
    let session_id = if catalog { String::new() } else { key.clone() };
    let stream_key = key.clone();
    let task = tokio::spawn(async move {
        // Do not wait for an SSE heartbeat, a reconnect timer or a slow
        // hydration request to notice that the workspace has closed.
        tokio::select! {
            biased;
            _ = owner.tx.closed() => (),
            _ = run_event_stream_inner(owner.clone(), session_id, directory, rx) => (),
        }
        let mut active = owner.stream_handles.lock();
        if active.get(&stream_key).is_some_and(|s| s.task.id() == tokio::task::id()) {
            active.remove(&stream_key);
        }
    });
    handles.insert(key, Subscription { task, refresh, catalog });
}

pub(crate) fn start_event_stream(inner: &Arc<AgentInner>, session_id: &str) {
    subscribe(inner, session_id.into(), None, false, false);
}

pub(super) fn resume_event_stream(inner: &Arc<AgentInner>, session_id: String) {
    subscribe(inner, session_id, None, false, true);
}

pub(crate) fn start_catalog_event_stream(
    inner: &Arc<AgentInner>,
    directory: Option<&str>,
) {
    let key = match directory {
        Some(directory) => format!("catalog:directory:{directory}"),
        None => "catalog:all".to_owned(),
    };
    subscribe(inner, key, directory.map(str::to_owned), true, false);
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
    inner.pending_switches.lock().remove(session_id);
    if let Some(handle) = inner.stream_handles.lock().remove(session_id) {
        handle.abort();
    }
}

async fn run_event_stream_inner(
    inner: Arc<AgentInner>,
    session_id: String,
    directory: Option<String>,
    mut refresh: tokio::sync::watch::Receiver<()>,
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
        let resp = match inner.event_response(&url).await {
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
        // slow status/todo reads must not delay buffered questions.
        // One refresh request per active subscription, even if multiple
        // foreground, restore and reconnect events arrive together.
        refresh.borrow_and_update();
        let runtime_snapshot = || async {
            if !catalog {
                tokio::join!(
                    push_session_running_state(inner.clone(), session_id.clone()),
                    push_todo_snapshot(inner.clone(), session_id.clone()),
                );
            }
        };
        let runtime_hydration = runtime_snapshot();
        tokio::pin!(runtime_hydration);
        let mut runtime_hydrated = catalog;
        // Subscribe before hydrating, but do not hold live output behind REST.
        // Only interaction edges wait for their baseline so a delayed empty
        // snapshot cannot erase a question/permission received during attach.
        let interactions = || async {
            if !catalog {
                push_runtime_and_interactions(inner.clone(), session_id.clone()).await;
            }
        };
        let hydration = interactions();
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
                            signal = refresh.changed(), if !catalog => {
                                if signal.is_err() { return None; }
                                if runtime_hydrated && hydrated {
                                    runtime_hydrated = false;
                                    hydrated = false;
                                    runtime_hydration.as_mut().set(runtime_snapshot());
                                    hydration.as_mut().set(interactions());
                                }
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
