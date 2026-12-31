use super::*;

pub(crate) use neoism_agent_service_api::service_envelope::ServiceClientMessage;

struct CompletedTerminal {
    generation: u64,
    request_id: Option<u64>,
    session_id: String,
    revision: u64,
    message: ServerMessage,
}
struct PendingTerminalCompletion {
    generation: u64,
    request_id: Option<u64>,
    revision: u64,
    abort: tokio::task::AbortHandle,
}
#[derive(Default)]
struct TerminalCompletionJobs {
    // JoinSet aborts every owned future on Drop, on ALL socket exit paths.
    tasks: tokio::task::JoinSet<CompletedTerminal>,
    pending: std::collections::HashMap<String, PendingTerminalCompletion>,
    generation: u64,
}
impl TerminalCompletionJobs {
    fn cancel(&mut self, session_id: &str) -> Vec<(Option<u64>, ServerMessage)> {
        if let Some(old) = self.pending.remove(session_id) {
            old.abort.abort();
            vec![(old.request_id, ServerMessage::Error { message: "Terminal completion superseded or cancelled by terminal input/close".into() })]
        } else { vec![] }
    }
    fn cancel_for_message(&mut self, message: &ClientMessage) -> Vec<(Option<u64>, ServerMessage)> {
        match message {
            ClientMessage::PtyInput { session_id, .. } | ClientMessage::ClosePty { session_id } => self.cancel(session_id),
            _ => vec![],
        }
    }
    fn queue(&mut self, job: crate::sessions::TerminalCompletionJob, request_id: Option<u64>) -> Vec<(Option<u64>, ServerMessage)> {
        let session_id = job.session_id.clone();
        let mut immediate = self.cancel(&session_id);
        // Include cancelled tasks awaiting reap in the bound: a keystroke flood
        // can never create an unbounded queue of not-yet-polled Tokio futures.
        if self.pending.len() >= 4 || self.tasks.len() >= 8 {
            immediate.push((request_id, ServerMessage::Error { message: "Terminal completion connection is busy".into() }));
            return immediate;
        }
        self.generation = self.generation.wrapping_add(1);
        let generation = self.generation;
        let revision = job.revision;
        let completed_session = session_id.clone();
        let abort = self.tasks.spawn(async move {
            CompletedTerminal { generation, request_id, session_id: completed_session, revision, message: job.run().await }
        });
        self.pending.insert(session_id, PendingTerminalCompletion { generation, request_id, revision, abort });
        immediate
    }
    fn finish(&mut self, result: Result<CompletedTerminal, tokio::task::JoinError>) -> Option<CompletedTerminal> {
        match result {
            Ok(reply) => {
                if self.pending.get(&reply.session_id).is_some_and(|p| p.generation == reply.generation) {
                    self.pending.remove(&reply.session_id);
                    Some(reply)
                } else { None } // Superseded result, even if it raced abort().
            }
            Err(error) => {
                let session = self.pending.iter().find(|(_,p)| p.abort.id() == error.id()).map(|(s,_)|s.clone())?;
                let pending = self.pending.remove(&session)?;
                Some(CompletedTerminal { generation: pending.generation, request_id: pending.request_id, session_id: session,
                    revision: pending.revision, message: ServerMessage::Error { message: "Terminal completion task ended".into() } })
            }
        }
    }
}
fn completion_reply_json(request_id: Option<u64>, message: ServerMessage) -> serde_json::Value {
    if let Some(request_id) = request_id {
        serde_json::json!({"PtyReply": {"request_id": request_id, "message": message}})
    } else { serde_json::json!(message) }
}

#[derive(Debug, Serialize)]
pub(crate) enum ServiceServerMessage {
    DatabaseReply {
        request_id: u64,
        message: neoism_protocol::database::DatabaseReply,
    },
    FilesReply {
        request_id: u64,
        message: FilesServerMessage,
    },
    GitReply {
        request_id: u64,
        message: GitServerMessage,
    },
    EditorReply {
        request_id: u64,
        message: EditorServerMessage,
    },
    PtyReply {
        request_id: u64,
        message: ServerMessage,
    },
    /// Outbound agent stream event. `request_id` matches whichever
    /// envelope the chrome most recently submitted — unsolicited
    /// pushes (`Disabled` on connect, deltas after a `SendMessage`)
    /// reuse the same `request_id` so the JS routing stays
    /// reply-shaped.
    AgentReply {
        request_id: u64,
        message: AgentServerMessage,
    },
    // ---------------- wave-7 web parity additions ----------------
    SearchReply {
        request_id: u64,
        message: SearchServerMessage,
    },
    WorkspaceReply {
        request_id: u64,
        message: WorkspaceServerMessage,
    },
    /// Wire-protocol variant kept for clients that still parse it; the
    /// nvim-fed diagnostics poller that produced these pushes is gone,
    /// so nothing constructs it until the native editor's daemon path
    /// lands.
    #[allow(dead_code)]
    DiagnosticsReply {
        request_id: u64,
        message: DiagnosticsServerMessage,
    },
    /// Unsolicited cursor-overlay push. `request_id` mirrors the
    /// editor session's latest request id so the JS routing stays
    /// reply-shaped — the chrome treats these as fire-and-forget
    /// state mutations rather than per-call responses.
    CursorOverlayReply {
        request_id: u64,
        message: CursorOverlayServerMessage,
    },
    CrdtReply {
        request_id: u64,
        message: CrdtServerMessage,
    },
    ConfigReply {
        request_id: u64,
        message: ConfigServerMessage,
    },
}

// ---------------------------------------------------------------------
// Wave 7A — ephemeral presence plane (per-socket bookkeeping)
// ---------------------------------------------------------------------

/// Default time-to-live for a presence entry that stops heartbeating.
/// Clients re-publish unchanged cursors at roughly TTL/2, so a healthy
/// connection never expires; a wedged or vanished one does.
pub(crate) const PRESENCE_TTL_MS_DEFAULT: u64 = 10_000;

/// Wall-clock milliseconds since the unix epoch. Presence timestamps
/// are daemon-stamped on receipt (client clocks are advisory only) so
/// the TTL sweep compares values from a single clock.
pub(crate) fn presence_now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::SystemTime::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as u64)
        .unwrap_or(0)
}

/// Presence TTL, overridable via `NEOISM_PRESENCE_TTL_MS` (integration
/// tests shrink it so expiry is observable without a 10s wait).
pub(crate) fn presence_ttl_ms() -> u64 {
    std::env::var("NEOISM_PRESENCE_TTL_MS")
        .ok()
        .and_then(|raw| raw.parse::<u64>().ok())
        .filter(|ttl| *ttl > 0)
        .unwrap_or(PRESENCE_TTL_MS_DEFAULT)
}

/// Sweep cadence derived from the TTL: half the TTL, clamped to
/// [50ms, 2s] so a tiny test TTL still expires promptly and the
/// default TTL doesn't wake the socket task more than every 2s.
pub(crate) fn presence_sweep_interval(ttl_ms: u64) -> std::time::Duration {
    std::time::Duration::from_millis((ttl_ms / 2).clamp(50, 2_000))
}

/// Per-connection presence bookkeeping.
///
/// Tracks which presence peer ids this socket published so that
/// (a) the broadcast pump can drop the sender's own presence frames —
/// never echo presence back at its publisher (this codebase previously
/// shipped a publish→echo oscillation bug in the workspace plane) —
/// and (b) `Drop` removes those peers from the hub, broadcasting the
/// removal to the other clients. `Drop` runs on every exit path of
/// `handle_socket`, including the early `return`s on send errors.
pub(crate) struct SocketPresenceGuard {
    crdt: CrdtSyncHub,
    peer_ids: std::collections::HashSet<String>,
}

impl SocketPresenceGuard {
    fn new(crdt: CrdtSyncHub) -> Self {
        Self {
            crdt,
            peer_ids: std::collections::HashSet::new(),
        }
    }

    fn register(&mut self, peer_id: &str) {
        if !self.peer_ids.contains(peer_id) {
            self.peer_ids.insert(peer_id.to_string());
        }
    }

    /// True when a hub broadcast is about a peer id THIS socket
    /// publishes — those frames must not be written back to it.
    fn is_own_presence_broadcast(&self, message: &CrdtServerMessage) -> bool {
        match message {
            CrdtServerMessage::Presence {
                update: CrdtPresenceUpdate::Upsert(presence),
            } => self.peer_ids.contains(&presence.peer_id),
            CrdtServerMessage::Presence {
                update: CrdtPresenceUpdate::Remove { peer_id, .. },
            } => self.peer_ids.contains(peer_id),
            _ => false,
        }
    }
}

impl Drop for SocketPresenceGuard {
    fn drop(&mut self) {
        for peer_id in &self.peer_ids {
            let _ = self.crdt.remove_peer_presence_everywhere(peer_id);
        }
    }
}

pub(crate) async fn handle_socket(
    socket: WebSocket,
    registry: SessionRegistry,
    mut output_rx: crate::sessions::SessionOutputSubscription,
    device: Option<crate::auth::DeviceRecord>,
    upgrade_auth_reason: Option<&'static str>,
    peer_ip: Option<String>,
    workspace_manager: WorkspaceManager,
    pairing_tokens: PairingTokenStore,
    crdt: CrdtSyncHub,
    lsp_runtime: neoism_agent_server::language_server::LspRuntime,
) {
    let (mut sink, mut stream) = socket.split();
    // The registry's PTY bus is process-wide, but a websocket only renders
    // sessions it explicitly creates/attaches (or otherwise addresses). Do
    // not serialize every other terminal's output into this socket: a noisy
    // orphan/background PTY can otherwise fill the bounded broadcast receiver
    // and make this client lose its own small `ls` output plus OSC 133;D. The
    // shell has returned, but the client never sees either output or command
    // completion, leaving a permanently spinning block timer.
    let mut pty_subscriptions = std::collections::HashSet::<String>::new();
    tracing::debug!("websocket connection established");

    // Poll the workspace every 2 seconds and re-push any field whose
    // value has changed since the last tick. We send through a local
    // mpsc so the polling task doesn't have to share the sink with the
    // main client-frame loop below.
    let (push_tx, mut push_rx) =
        tokio::sync::mpsc::unbounded_channel::<ServiceServerMessage>();
    // Native-editor LSP queries run on blocking tasks (language servers
    // can stall for seconds on cold start); their replies ride the same
    // push lane so the socket pump never blocks behind them.
    let editor_query_tx = push_tx.clone();
    let git_blame_tx = push_tx.clone();
    let mut harness_jobs = tokio::task::JoinSet::new();
    let mut subagent_picker_jobs = tokio::task::JoinSet::new();
    // Bounded FIFO; SQLite reads/writes cannot stall PTY forwarding or spawn
    // unbounded workers. Replies use a separate bounded lane for backpressure.
    let (database_tx, mut database_requests) = tokio::sync::mpsc::channel::<(u64, Option<String>, neoism_protocol::database::DatabaseRequest)>(8);
    let (database_replies, mut database_rx) = tokio::sync::mpsc::channel(2);
    let database_scope = device.as_ref().and_then(|device| device.workspace_id.clone());
    let database_workspaces = workspace_manager.clone();
    tokio::spawn(async move {
        while let Some((request_id, root, request)) = database_requests.recv().await {
            if database_replies.is_closed() { break; }
            let scope = database_scope.clone();
            let workspaces = database_workspaces.clone();
            let resolved = tokio::task::spawn_blocking(move || {
                let authorized_root = match scope.as_deref() {
                    Some(id) => Some(agent_workspace_root(&workspaces, id)
                        .ok_or_else(|| "Authorized database workspace is unavailable".to_string())?),
                    None => None,
                };
                database_request_root(root.as_deref(), authorized_root.as_deref())
            }).await;
            let message = match resolved {
                Ok(Ok(root)) => crate::database::handle(&root, request).await,
                error => crate::database::error_reply(format!("Invalid database workspace: {error:?}")),
            };
            if database_replies.send(ServiceServerMessage::DatabaseReply { request_id, message }).await.is_err() { break; }
        }
    });
    // One FIFO for ordinary Git reads AND mutations. Never await queue capacity
    // in the socket pump: a slow Git operation must not stall PTY forwarding.
    let (git_tx, git_requests) = tokio::sync::mpsc::channel(GIT_QUEUE_CAPACITY);
    let (git_replies, mut git_rx) = tokio::sync::mpsc::channel(GIT_QUEUE_CAPACITY);
    // Hosted reads have a small independent FIFO: slow GitHub never blocks status/index work.
    let (pr_read_tx, pr_read_requests) = tokio::sync::mpsc::channel(4);
    tokio::spawn(serial_git_worker(pr_read_requests, git_replies.clone(), |root, message| {
        git_handler::handle_with_root(root, message)
    }));
    let mut pr_mutation_ids = std::collections::HashSet::new();
    let git_crdt = crdt.clone();
    tokio::spawn(serial_git_worker(git_requests, git_replies, move |root, message| {
        git_handler::handle_with_root_and_crdt(root, message, git_crdt.clone())
    }));
    let (git_watch_tx, git_watch_rx) = tokio::sync::watch::channel(None);
    // Git request IDs are monotonic for one client. A cancelled old scope's
    // task may finish enqueuing while a newer task starts on another thread.
    // Never let that late WatchStatus replace the selected workspace's watch.
    let mut git_watch_request_id = 0;
    // Repository discovery can stall on slow Windows/network filesystems.
    // Never put it ahead of reading Hello and returning the handshake.
    let poll_task = tokio::spawn(async move {
        let initial_branch = git_handler::current_branch_snapshot().await;
        let branch_name = initial_branch_name(&initial_branch);
        if push_tx
            .send(ServiceServerMessage::GitReply {
                request_id: 0,
                message: initial_branch,
            })
            .is_err()
        {
            return;
        }
        status_poll_loop(push_tx, branch_name, git_watch_rx).await;
    });

    // Real-time `publishDiagnostics` bus (event-driven — no polling). The
    // engine pushes here the instant a language server publishes; we forward
    // to exact workspace/file/surface subscribers from the select loop below.
    let mut lsp_diagnostics_rx =
        crate::language_server::subscribe_diagnostics(&lsp_runtime);
    let mut editor_documents: std::collections::HashMap<
        (std::path::PathBuf, std::path::PathBuf, Option<String>),
        crate::language_server::LiveDocumentLease,
    > = Default::default();
    // Opaque LSP action and mutation capabilities die with this websocket.
    let structured_edit_vault = std::sync::Arc::new(std::sync::Mutex::new(
        crate::language_server::StructuredEditVault::default(),
    ));

    // Per-socket Claude API proxy. Spawned eagerly so the chrome
    // sees an immediate `Disabled` event when `NEOISM_AGENT_API_KEY`
    // is unset; the proxy task self-parks until the first
    // `SendMessage` arrives. We tag every emitted event with the
    // latest `request_id` the chrome submitted (or `0` for the
    // unsolicited pre-prompt `Disabled` push).
    let (agent_tx, mut agent_rx) = crate::agent::reply_queue::channel();
    let agent_api_key = std::env::var("NEOISM_AGENT_API_KEY").ok();
    let agent_model = std::env::var("NEOISM_AGENT_MODEL").unwrap_or_default();
    let agent_session = AgentSession::spawn(agent_api_key, agent_model, agent_tx);
    // Never lend process operator authority to paired or unauthenticated peers.
    if device.is_some() || upgrade_auth_reason != Some("valid daemon token") {
        let scope = device.as_ref().and_then(|device| device.workspace_id.as_ref())
            .and_then(|id| agent_workspace_root(&workspace_manager, id).map(|root| (id.clone(), root)));
        // A missing scope can also mean a failed lookup or an unauthenticated Hello.
        let full_device = match (&device, upgrade_auth_reason) {
            (Some(record), Some("valid bearer token")) => record.workspace_id.is_none()
                && record.granted_permissions.contains(&Permission::ReadFiles),
            (None, Some("valid workspace device token")) => true,
            _ => false,
        };
        agent_session.authorize_as_peer(full_device, scope);
    }
    let mut agent_request_id: u64 = 0;

    // ---------------- wave-7 web parity per-socket state ----------------
    //
    // Search dispatch: each `SearchClientMessage` spawns a tokio task
    // whose reply lands on `search_rx`. The registry tracks the
    // `AbortHandle` per request so `CancelSearch` can abort an
    // in-flight `rg` / `git` subprocess.
    let (search_tx, mut search_rx) =
        tokio::sync::mpsc::unbounded_channel::<SearchServerMessage>();
    let search_registry = SearchRegistry::new();
    let mut search_request_ids: std::collections::HashMap<u64, u64> = Default::default();
    // Read-only files requests run outside the socket pump. In particular, a
    // large ListDir must not pause PTY forwarding or prevent the next folder
    // request from reaching the daemon.
    let (files_tx, mut files_rx) =
        tokio::sync::mpsc::unbounded_channel::<(u64, FilesServerMessage)>();
    let mut completion_jobs = TerminalCompletionJobs::default();

    // Workspace dispatch: per-connection cwd / session pointer. The
    // cross-connection registry lives on `workspace_manager`.
    let mut connection_workspace = ConnectionWorkspace::default();
    // Connection-local by construction: opaque resource capabilities cannot
    // be replayed on another websocket and Drop tears down every process.
    let mut plugin_resources = crate::plugin_resources::PluginResourceBroker::default();

    // F3: subscribe this websocket to per-workplace preferences updates
    // so a `SetWorkplacePreferences` from any client (this socket
    // included, for echo-back convergence) shows up here as a
    // `WorkplacePreferencesChanged` broadcast. The subscription is
    // process-wide; `recv()` returns `RecvError::Lagged` if the
    // channel overflows, which we degrade to "skip and keep listening"
    // — chrome can always re-request via `GetWorkplacePreferences`.
    let mut preferences_rx = workspace_manager.subscribe_preferences();
    // D2: subscribe to pane-layout broadcasts so an accepted
    // `PaneLayoutOp` submitted on any connected websocket reaches
    // every paired surface as a `PaneLayoutChanged` push. Same
    // `Lagged` handling as the preferences pump above.
    let mut pane_layout_rx = workspace_manager.subscribe_pane_layout();
    // 8D-live: subscribe to tree-changed notifications so a tab opened
    // in a shared workspace by ANY client (web publishing its strip,
    // another desktop's snapshot) reaches this one as a fresh
    // `HostWorkspaceTree` push, no polling. The origin connection is
    // skipped — it published the change.
    let mut tree_rx = workspace_manager.subscribe_tree_changes();
    // Farewell frame: the daemon broadcasts on shutdown / stop-sharing so
    // guests detach cleanly instead of reconnecting forever against a dead
    // host.
    let mut host_ended_rx = workspace_manager.subscribe_host_ended();
    let mut crdt_rx = crdt.subscribe();
    // Files-plane liveness: debounced fs-change bursts for every root
    // some client has listed. Forwarded as `FilesReply { request_id:
    // 0, Changed { root, paths } }`; clients not browsing that root
    // ignore it.
    let mut fs_watch_rx = crate::fs_watch::hub().subscribe();

    // Wave 7A presence plane: per-socket peer-id registry + TTL sweep.
    // The guard's Drop clears this connection's presence (broadcasting
    // the removals) on EVERY exit path below. The sweep tick prunes
    // peers whose connection is technically alive but stopped
    // heartbeating (~TTL); pruning is idempotent across sockets.
    let mut presence_guard = SocketPresenceGuard::new(crdt.clone());
    // Deliberately no Drop release: a disconnected replica may reconnect with
    // old Yrs clocks and offline edits. Only explicit CloseBuffer releases it.
    static NEXT_CRDT_CONNECTION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let crdt_connection = NEXT_CRDT_CONNECTION.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let presence_ttl = presence_ttl_ms();
    let mut presence_ttl_tick =
        tokio::time::interval(presence_sweep_interval(presence_ttl));
    presence_ttl_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    loop {
        // Keep selection fair. With `biased`, a continuously-ready PTY output
        // receiver could starve `stream.next()` indefinitely, leaving a
        // joined workspace's ListDir request waiting unread on the socket.
        let frame = tokio::select! {
            Some(result) = subagent_picker_jobs.join_next(), if !subagent_picker_jobs.is_empty() => {
                if let Ok((request_id, message)) = result {
                    if send_json(&mut sink, &ServiceServerMessage::AgentReply { request_id, message }).await.is_err() {
                        return;
                    }
                }
                continue;
            }
            Some(result) = harness_jobs.join_next(), if !harness_jobs.is_empty() => {
                if let Ok(reply) = result {
                    if send_json(&mut sink, &reply).await.is_err() { return; }
                }
                continue;
            }
            Some(result) = completion_jobs.tasks.join_next(), if !completion_jobs.tasks.is_empty() => {
                if let Some(mut reply) = completion_jobs.finish(result) {
                    // Recheck ownership and shell revision at delivery, not just
                    // at worker exit: input/close/rehome may have raced this join.
                    let addressed = ClientMessage::CompleteTerminal { session_id: reply.session_id.clone(), line: String::new(), cursor: 0 };
                    if let Some(denial) = directory_permission_denial(&addressed, &device, &workspace_manager) {
                        reply.message = denial;
                    } else if matches!(reply.message, ServerMessage::TerminalCompletions { .. })
                        && (!pty_subscriptions.contains(&reply.session_id) || !registry.completion_is_current(&reply.session_id, reply.revision)) {
                        reply.message = ServerMessage::Error { message: "Host terminal changed before completion delivery".into() };
                    }
                    if send_json(&mut sink, &completion_reply_json(reply.request_id, reply.message)).await.is_err() { return; }
                }
                continue;
            }
            out = output_rx.recv() => {
                match out {
                    Ok(out) => {
                        // PTY cwd is per-session metadata. Never broadcast a
                        // workspace tree/root change for an ordinary shell cd.
                        if let ServerMessage::SessionCwd { session_id, cwd } = &out {
                            workspace_manager.track_pty_cwd(session_id, cwd.clone());
                        }
                        if pty_message_session_id(&out)
                            .is_some_and(|session_id| !pty_subscriptions.contains(session_id))
                        {
                            continue;
                        }
                        if let Err(err) = send_json(&mut sink, &out).await {
                            tracing::warn!(error = %err, "websocket send error draining output");
                            return;
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(skipped)) => {
                        tracing::warn!(skipped, "PTY subscriber overflow; disconnecting for cursor replay");
                        return;
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                        return;
                    }
                }
                continue;
            }
            Some((request_id, message)) = git_rx.recv() => {
                let resp = ServiceServerMessage::GitReply { request_id, message };
                if let Err(err) = send_json(&mut sink, &resp).await {
                    tracing::warn!(error = %err, "websocket send error draining git reply");
                    return;
                }
                continue;
            }
            Some(push) = push_rx.recv() => {
                if let Err(err) = send_json(&mut sink, &push).await {
                    tracing::warn!(error = %err, "websocket send error draining status push");
                    poll_task.abort();
                    return;
                }
                continue;
            }
            Some(reply) = database_rx.recv() => {
                if send_json(&mut sink, &reply).await.is_err() { return; }
                continue;
            }
            diag = lsp_diagnostics_rx.recv() => {
                // Event-driven inline diagnostics: forward the instant the
                // engine gets a `publishDiagnostics` push. Only the active
                // subscribers receive only their workspace/file diagnostics.
                match diag {
                    Ok(event) => {
                        // Subscribe by exact workspace + canonical HOST file + surface.
                        // Never leak another workspace's diagnostics via suffix matches.
                        let file = std::path::PathBuf::from(&event.file);
                        for ((root, subscribed_file, surface), _) in &editor_documents {
                            if root != &event.root || subscribed_file != &file { continue; }
                            let mut message = crate::language_server::diagnostics_event_message(event.clone());
                            if let EditorServerMessage::Diagnostics { surface_id, .. } = &mut message {
                                *surface_id = surface.clone();
                            }
                            let resp = ServiceServerMessage::EditorReply { request_id: 0, message };
                            if let Err(err) = send_json(&mut sink, &resp).await {
                                tracing::warn!(error = %err, "websocket send error draining lsp diagnostics push");
                                poll_task.abort();
                                return;
                            }
                        }
                    }
                    // Lagged: the frontend just missed some pushes; the next
                    // one (or the poll's pill refresh) recovers. Closed: engine
                    // gone — stop listening.
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => {}
                }
                continue;
            }
            agent_event = agent_rx.recv() => {
                let Some(agent_event) = agent_event else {
                    // Overflow invalidates the stream: reconnect for a baseline.
                    break;
                };
                let resp = ServiceServerMessage::AgentReply {
                    request_id: agent_request_id,
                    message: agent_event,
                };
                let sent = tokio::select! {
                    biased;
                    _ = agent_rx.closed() => break,
                    sent = send_json(&mut sink, &resp) => sent,
                };
                if let Err(err) = sent {
                    tracing::warn!(error = %err, "websocket send error draining agent event");
                    poll_task.abort();
                    return;
                }
                continue;
            }
            Some(search_event) = search_rx.recv() => {
                let inner_id = search_handler::response_id(&search_event);
                let request_id = if matches!(&search_event, SearchServerMessage::SearchProgress { .. }) {
                    search_request_ids.get(&inner_id).copied()
                } else {
                    search_request_ids.remove(&inner_id)
                };
                let Some(request_id) = request_id else { continue; };
                let resp = ServiceServerMessage::SearchReply {
                    request_id,
                    message: search_event,
                };
                if let Err(err) = send_json(&mut sink, &resp).await {
                    tracing::warn!(error = %err, "websocket send error draining search reply");
                    poll_task.abort();
                    return;
                }
                continue;
            }
            Some((request_id, message)) = files_rx.recv() => {
                let resp = ServiceServerMessage::FilesReply {
                    request_id,
                    message,
                };
                if let Err(err) = send_json(&mut sink, &resp).await {
                    tracing::warn!(error = %err, "websocket send error draining files reply");
                    poll_task.abort();
                    return;
                }
                continue;
            }
            prefs = preferences_rx.recv() => {
                // F3 broadcast pump: translate the in-process
                // `PreferencesBroadcast` payload into the matching
                // `WorkplacePreferencesChanged` wire variant and write
                // it to the client. A `Lagged` error means the
                // channel overflowed; the chrome can converge by
                // resending `GetWorkplacePreferences`, so we just
                // keep listening. A `Closed` error means the daemon
                // is shutting down — bail.
                match prefs {
                    Ok(payload) => {
                        let inner =
                            WorkspaceServerMessage::WorkplacePreferencesChanged {
                                workspace_id: payload.workspace_id,
                                prefs: payload.prefs,
                            };
                        let resp = ServiceServerMessage::WorkspaceReply {
                            // No specific request_id correlates with a
                            // broadcast; reuse `0` (matching the
                            // unsolicited git push convention above).
                            request_id: 0,
                            message: inner,
                        };
                        if let Err(err) = send_json(&mut sink, &resp).await {
                            tracing::warn!(error = %err, "websocket send error draining workplace prefs broadcast");
                            poll_task.abort();
                            return;
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(n)) => {
                        tracing::warn!(skipped = n, "workplace prefs broadcast lagged; client may need to re-fetch");
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                        // Sender dropped — daemon shutting down.
                        return;
                    }
                }
                continue;
            }
            tree = tree_rx.recv() => {
                // 8D-live broadcast pump: the tree changed (a publish
                // landed). Push a fresh `HostWorkspaceTree` to this
                // client unless IT was the publisher.
                match tree {
                    Ok(payload) => {
                        if payload.origin == Some(connection_workspace.client_id) {
                            continue;
                        }
                        let (hosts, workspaces, tabs) =
                            workspace_manager.host_workspace_tree();
                        let resp = ServiceServerMessage::WorkspaceReply {
                            request_id: 0,
                            message: WorkspaceServerMessage::HostWorkspaceTree {
                                hosts,
                                workspaces,
                                tabs,
                            },
                        };
                        if let Err(err) = send_json(&mut sink, &resp).await {
                            tracing::warn!(error = %err, "websocket send error draining tree broadcast");
                            poll_task.abort();
                            return;
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(n)) => {
                        tracing::warn!(skipped = n, "tree broadcast lagged; client refreshes on next push");
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                        return;
                    }
                }
                continue;
            }
            reason = host_ended_rx.recv() => {
                // Host is ending the session (daemon shutdown / stop
                // sharing): forward the farewell so the guest kicks itself
                // out and re-dials home.
                match reason {
                    Ok(reason) => {
                        let resp = ServiceServerMessage::WorkspaceReply {
                            request_id: 0,
                            message: WorkspaceServerMessage::HostEnded { reason },
                        };
                        if let Err(err) = send_json(&mut sink, &resp).await {
                            tracing::warn!(error = %err, "websocket send error draining host-ended broadcast");
                            poll_task.abort();
                            return;
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                        return;
                    }
                }
                continue;
            }
            fs_event = fs_watch_rx.recv() => {
                // Files-plane liveness pump: first fold externally-written
                // open files (agent tools, shell scripts, formatters) into
                // the SAME CRDT stream human edits use, then forward the
                // burst so remote file trees update too.
                match fs_event {
                    Ok(payload) => {
                        let hub = crdt.clone();
                        let paths = payload.paths.clone();
                        let _ = tokio::task::spawn_blocking(move || {
                            for path in paths {
                                hub.reconcile_disk_path(std::path::Path::new(&path));
                            }
                        }).await;
                        let resp = ServiceServerMessage::FilesReply {
                            request_id: 0,
                            message: FilesServerMessage::Changed {
                                root: payload.root,
                                paths: payload.paths,
                            },
                        };
                        if let Err(err) = send_json(&mut sink, &resp).await {
                            tracing::warn!(error = %err, "websocket send error draining fs-watch broadcast");
                            poll_task.abort();
                            return;
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(n)) => {
                        tracing::warn!(skipped = n, "fs-watch broadcast lagged; client re-lists on next push");
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                        return;
                    }
                }
                continue;
            }
            pane = pane_layout_rx.recv() => {
                // D2 broadcast pump: translate the in-process
                // `PaneLayoutBroadcast` payload into the matching
                // `PaneLayoutChanged` wire variant and write it to the
                // client. Same `Lagged`/`Closed` handling as the
                // preferences pump above.
                match pane {
                    Ok(payload) => {
                        let inner = WorkspaceServerMessage::PaneLayoutChanged {
                            pane_external_id: payload.pane_external_id,
                            op: payload.op,
                            new_layout_snapshot: payload.new_layout_snapshot,
                        };
                        let resp = ServiceServerMessage::WorkspaceReply {
                            request_id: 0,
                            message: inner,
                        };
                        if let Err(err) = send_json(&mut sink, &resp).await {
                            tracing::warn!(error = %err, "websocket send error draining pane-layout broadcast");
                            poll_task.abort();
                            return;
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(n)) => {
                        tracing::warn!(skipped = n, "pane-layout broadcast lagged; client may need to re-fetch");
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                        return;
                    }
                }
                continue;
            }
            crdt_event = crdt_rx.recv() => {
                match crdt_event {
                    Ok(message) => {
                        // Echo guard: never write a presence frame back
                        // to the socket that published that peer.
                        if presence_guard.is_own_presence_broadcast(&message) {
                            continue;
                        }
                        let resp = ServiceServerMessage::CrdtReply {
                            request_id: 0,
                            message,
                        };
                        if let Err(err) = send_json(&mut sink, &resp).await {
                            tracing::warn!(error = %err, "websocket send error draining crdt broadcast");
                            poll_task.abort();
                            return;
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(n)) => {
                        tracing::warn!(skipped = n, "crdt broadcast lagged; client should request snapshot");
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                        return;
                    }
                }
                continue;
            }
            _ = presence_ttl_tick.tick() => {
                // Expire presence entries that stopped heartbeating.
                // The hub broadcasts a Presence Remove for each pruned
                // peer; removal is idempotent so concurrent sweeps from
                // other sockets are harmless.
                let _ = crdt.prune_stale_presence(presence_now_ms(), presence_ttl);
                continue;
            }
            frame = stream.next() => frame,
        };
        let Some(frame) = frame else { break };
        let frame = match frame {
            Ok(f) => f,
            Err(err) => {
                tracing::warn!(error = %err, "websocket recv error");
                break;
            }
        };

        let text = match frame {
            Message::Text(t) => t,
            Message::Binary(b) => match String::from_utf8(b) {
                Ok(t) => t,
                Err(_) => {
                    let err = ServerMessage::Error {
                        message: "binary frame is not valid utf-8 json".into(),
                    };
                    let _ = send_json(&mut sink, &err).await;
                    continue;
                }
            },
            Message::Ping(_) | Message::Pong(_) => continue,
            Message::Close(_) => {
                tracing::debug!("client requested close");
                break;
            }
        };

        // Try each known client message shape. Variant names across pty /
        // files / git are disjoint, so the first successful parse wins.
        if let Ok(msg) = serde_json::from_str::<ClientMessage>(&text) {
            if let Some(denial) =
                directory_permission_denial(&msg, &device, &workspace_manager)
            {
                let _ = send_json(&mut sink, &denial).await;
                continue;
            }
            // PtyCreate is the privileged op; PtyInput/Resize/Close
            // operate on an already-created session implicitly authorized
            // at create time.
            if matches!(msg, ClientMessage::CreatePty { .. }) {
                if let Err(denial) = check_permission(&device, Permission::PtyCreate) {
                    let _ = send_json(&mut sink, &denial).await;
                    continue;
                }
            }
            if matches!(msg, ClientMessage::CompleteTerminal { .. }) {
                let replies = match registry.prepare_terminal_completion(msg, Some(&output_rx)) {
                    Ok(job) => completion_jobs.queue(job, None),
                    Err(message) => vec![(None, ServerMessage::Error { message })],
                };
                for (route, reply) in replies {
                    if send_json(&mut sink, &completion_reply_json(route, reply)).await.is_err() { return; }
                }
                continue;
            }
            for (route, reply) in completion_jobs.cancel_for_message(&msg) {
                if send_json(&mut sink, &completion_reply_json(route, reply)).await.is_err() { return; }
            }
            let addressed_session = pty_client_session_id(&msg).map(str::to_owned);
            // Subscribe before writing input: a fast shell can emit its echo,
            // output and prompt marks from `registry.handle` before we send
            // the Ack. Installing interest afterward loses that first burst.
            if let Some(session_id) = addressed_session.as_ref() {
                pty_subscriptions.insert(session_id.clone());
                output_rx.subscribe(session_id.clone());
            }
            let responses = registry.handle_subscribed(msg, Some(&output_rx));
            for resp in responses {
                remember_pty_subscription(
                    &mut pty_subscriptions,
                    addressed_session.as_deref(),
                    &resp,
                );
                if let Err(err) = send_json(&mut sink, &resp).await {
                    tracing::warn!(error = %err, "websocket send error");
                    return;
                }
            }
            continue;
        }
        if let Ok(msg) = serde_json::from_str::<ServiceClientMessage>(&text) {
            match msg {
                ServiceClientMessage::Database { request_id, workspace_root, message } => {
                    let required = if message.is_mutation() { Permission::WriteFiles } else { Permission::ReadFiles };
                    let error = if let Err(denial) = check_permission(&device, required) {
                        Some(match denial { ServerMessage::Error { message } => message, _ => "Permission denied".into() })
                    } else if database_tx.try_send((request_id, workspace_root, message)).is_err() {
                        Some("Database request queue is full".into())
                    } else { None };
                    if let Some(message) = error {
                        let reply = ServiceServerMessage::DatabaseReply { request_id, message: neoism_protocol::database::DatabaseReply::Error { message } };
                        if send_json(&mut sink, &reply).await.is_err() { return; }
                    }
                }
                ServiceClientMessage::Pty {
                    request_id,
                    message,
                } => {
                    if matches!(message, ClientMessage::GetHarnessStatus {}) {
                        let error = check_permission(&device, Permission::PtyCreate).err().or_else(|| {
                            (!harness_jobs.is_empty()).then(|| ServerMessage::Error { message: "A harness check is already running".into() })
                        });
                        if let Some(message) = error {
                            if send_json(&mut sink, &ServiceServerMessage::PtyReply { request_id, message }).await.is_err() { return; }
                        } else {
                            harness_jobs.spawn(async move {
                                let statuses = crate::harness_status::probe().await;
                                ServiceServerMessage::PtyReply { request_id, message: ServerMessage::HarnessStatuses { statuses, host_os: Some(std::env::consts::OS.into()) } }
                            });
                        }
                        continue;
                    }
                    if let Some(denial) =
                        directory_permission_denial(&message, &device, &workspace_manager)
                    {
                        let _ = send_json(
                            &mut sink,
                            &ServiceServerMessage::PtyReply {
                                request_id,
                                message: denial,
                            },
                        )
                        .await;
                        continue;
                    }
                    if matches!(&message, ClientMessage::CreatePty { .. }) {
                        if let Err(denial) =
                            check_permission(&device, Permission::PtyCreate)
                        {
                            // Keep service-envelope correlation intact. A bare
                            // PTY error has request id 0 on desktop, so the
                            // pending remote pane never resolves and merely
                            // looks connected while swallowing commands.
                            let _ = send_json(
                                &mut sink,
                                &ServiceServerMessage::PtyReply {
                                    request_id,
                                    message: denial,
                                },
                            )
                            .await;
                            continue;
                        }
                    }
                    if matches!(message, ClientMessage::CompleteTerminal { .. }) {
                        let replies = match registry.prepare_terminal_completion(message, Some(&output_rx)) {
                            Ok(job) => completion_jobs.queue(job, Some(request_id)),
                            Err(message) => vec![(Some(request_id), ServerMessage::Error { message })],
                        };
                        for (route, reply) in replies {
                            if send_json(&mut sink, &completion_reply_json(route, reply)).await.is_err() { return; }
                        }
                        continue;
                    }
                    for (route, reply) in completion_jobs.cancel_for_message(&message) {
                        if send_json(&mut sink, &completion_reply_json(route, reply)).await.is_err() { return; }
                    }
                    let addressed_session =
                        pty_client_session_id(&message).map(str::to_owned);
                    if let Some(session_id) = addressed_session.as_ref() {
                        pty_subscriptions.insert(session_id.clone());
                        output_rx.subscribe(session_id.clone());
                    }
                    let mut replies =
                        registry.handle_subscribed(message, Some(&output_rx));
                    if replies.is_empty() {
                        replies.push(ServerMessage::Ack);
                    }
                    for message in replies {
                        remember_pty_subscription(
                            &mut pty_subscriptions,
                            addressed_session.as_deref(),
                            &message,
                        );
                        let resp = ServiceServerMessage::PtyReply {
                            request_id,
                            message,
                        };
                        if let Err(err) = send_json(&mut sink, &resp).await {
                            tracing::warn!(error = %err, "websocket send error");
                            return;
                        }
                    }
                }
                ServiceClientMessage::Files {
                    request_id,
                    workspace_root,
                    message,
                } => {
                    let required = match &message {
                        FilesClientMessage::WriteFile { .. }
                        | FilesClientMessage::CreateFile { .. }
                        | FilesClientMessage::CreateDir { .. }
                        | FilesClientMessage::Rename { .. }
                        | FilesClientMessage::DeleteSkill { .. }
                        | FilesClientMessage::Delete { .. } => Permission::WriteFiles,
                        FilesClientMessage::ListDir { .. }
                        | FilesClientMessage::ListBrowserLocations
                        | FilesClientMessage::BrowserListDir { .. }
                        | FilesClientMessage::BrowserStat { .. }
                        | FilesClientMessage::BrowserReadFile { .. }
                        | FilesClientMessage::Stat { .. }
                        | FilesClientMessage::ReadFile { .. }
                        | FilesClientMessage::WalkTree { .. }
                        | FilesClientMessage::ReadShellHistory { .. } => {
                            Permission::ReadFiles
                        }
                    };
                    if let Err(denial) = check_permission(&device, required) {
                        let message = match denial {
                            ServerMessage::Error { message } => message,
                            _ => "permission denied".to_string(),
                        };
                        // The tree tracks this request id. Returning the
                        // legacy bare PTY-shaped Error made it wait forever
                        // instead of surfacing a files-plane failure.
                        let _ = send_json(
                            &mut sink,
                            &ServiceServerMessage::FilesReply {
                                request_id,
                                message: FilesServerMessage::Error { message },
                            },
                        )
                        .await;
                        continue;
                    }
                    let root =
                        match resolve_request_workspace_root(workspace_root.as_deref()) {
                            Ok(root) => root,
                            Err(_) => {
                                // ResolveNotesVault advertises the default even
                                // without an open host workspace. Consult vault
                                // metadata only on the missing/invalid-root path.
                                let notes_roots = workspace_manager.list_host_workspaces(None).into_iter()
                                    .filter_map(|workspace| workspace.notes_vault_dir)
                                    .chain(std::iter::once(
                                        neoism_workspace_index::default_notes_workspace().notes_workspace_dir(),
                                    )).collect::<Vec<_>>();
                                match resolve_files_workspace_root(workspace_root.as_deref(), &message, notes_roots.clone()).await {
                                    Ok(root) => root,
                                    Err(error) => {
                                        let message = files_handler::uncreated_notes_listing(
                                            workspace_root.as_deref(), &message, notes_roots,
                                        ).unwrap_or(FilesServerMessage::Error { message: error });
                                        let resp = ServiceServerMessage::FilesReply { request_id, message };
                                        let _ = send_json(&mut sink, &resp).await;
                                        continue;
                                    }
                                }
                            }
                        };
                    // Watch only directories the tree actually lists, and
                    // register the OS watcher off the socket task. A recursive
                    // synchronous watch on Quick SSH's `$HOME` used to block
                    // this entire client connection: the tree stayed empty
                    // and PTY commands queued behind the inotify crawl. The
                    // listed directory is validated against `root` before it
                    // reaches the watcher.
                    if let FilesClientMessage::ListDir { path } = &message {
                        if let Ok(directory) = files_handler::resolve_path(&root, path) {
                            let watch_root = root.clone();
                            tokio::task::spawn_blocking(move || {
                                crate::fs_watch::hub()
                                    .ensure_watched_dir(&watch_root, &directory);
                            });
                        }
                    }
                    if matches!(
                        &message,
                        FilesClientMessage::ListDir { .. }
                            | FilesClientMessage::Stat { .. }
                            | FilesClientMessage::ReadFile { .. }
                            | FilesClientMessage::WalkTree { .. }
                            | FilesClientMessage::ReadShellHistory { .. }
                    ) {
                        let files_tx = files_tx.clone();
                        tokio::spawn(async move {
                            for message in
                                files_handler::handle_with_root(&root, message).await
                            {
                                if files_tx.send((request_id, message)).is_err() {
                                    break;
                                }
                            }
                        });
                        continue;
                    }
                    for message in files_handler::handle_with_hub(&root, message, &crdt).await {
                        let resp = ServiceServerMessage::FilesReply {
                            request_id,
                            message,
                        };
                        if let Err(err) = send_json(&mut sink, &resp).await {
                            tracing::warn!(error = %err, "websocket send error");
                            return;
                        }
                    }
                }
                ServiceClientMessage::Git {
                    request_id,
                    workspace_root,
                    message,
                } => {
                    // Mutating verbs (stage/commit/checkout…) require the
                    // write gate; reads stay on ReadFiles.
                    if let Err(denial) = check_permission(
                        &device,
                        git_handler::required_permission(&message),
                    ) {
                        let _ = send_json(&mut sink, &denial).await;
                        continue;
                    }
                    let root =
                        match resolve_request_workspace_root(workspace_root.as_deref()) {
                            Ok(root) => root,
                            Err(message) => {
                                let resp = ServiceServerMessage::GitReply {
                                    request_id,
                                    message: GitServerMessage::Error { message },
                                };
                                let _ = send_json(&mut sink, &resp).await;
                                continue;
                            }
                        };
                    // One selected workspace per socket; replacement is atomic.
                    // Echo the client's token, not just the path: two endpoints
                    // can serve identical root strings and replies may be queued.
                    if let GitClientMessage::WatchStatus { token } = &message {
                        if !git_handler::accept_watch_request(
                            &mut git_watch_request_id,
                            request_id,
                        ) {
                            continue;
                        }
                        git_watch_tx.send_replace(Some((
                            root,
                            request_id,
                            token.clone(),
                        )));
                        continue;
                    }
                    if let GitClientMessage::UnwatchStatus { token } = &message {
                        // A delayed cancellation must not cancel a newer scope.
                        let owns_watch = git_watch_tx
                            .borrow()
                            .as_ref()
                            .is_some_and(|(_, _, active)| active == token);
                        if owns_watch {
                            git_watch_tx.send_replace(None);
                        }
                        continue;
                    }
                    if let GitClientMessage::CreateRepository { path } | GitClientMessage::CloneRepository { path, .. } = &message {
                        // Off the ordered git lane: a clone can run for minutes. The
                        // acknowledgement tells the client this daemon knows the request.
                        let tx = git_blame_tx.clone();
                        let started = GitServerMessage::RepositoryStarted { path: path.clone() };
                        tokio::spawn(async move {
                            if tx.send(ServiceServerMessage::GitReply { request_id, message: started }).is_err() { return; }
                            let message = git_handler::handle_repository(message).await;
                            let _ = tx.send(ServiceServerMessage::GitReply { request_id, message });
                        });
                        continue;
                    }
                    if matches!(message, GitClientMessage::Blame { .. }) {
                        let tx = git_blame_tx.clone();
                        tokio::spawn(async move {
                            // Blame/HTTP must never hold up PTYs, edits or input.
                            // Cancelling the socket also cancels its HTTP work.
                            tokio::select! {
                                _ = tx.closed() => {}
                                replies = git_handler::handle_with_root(root, message) => {
                                    for message in replies {
                                        if tx.send(ServiceServerMessage::GitReply { request_id, message }).is_err() { break; }
                                    }
                                }
                            }
                        });
                        continue;
                    }
                    // Root resolution and permission checks happen at admission,
                    // not execution: changing the selected workspace cannot retarget
                    // an already queued mutation.
                    let pr_read = matches!(&message, GitClientMessage::PullRequest { request } if !request.is_mutation());
                    if matches!(&message, GitClientMessage::PullRequest { request } if request.is_mutation())
                        && (pr_mutation_ids.len() >= 1024 || !pr_mutation_ids.insert(request_id))
                    {
                        let resp = ServiceServerMessage::GitReply { request_id, message: GitServerMessage::PullRequest {
                            reply: neoism_protocol::pull_request::PullRequestReply::Error {
                                kind: neoism_protocol::pull_request::PullRequestErrorKind::Invalid,
                                message: "Duplicate PR mutation or socket mutation limit reached; request was not executed".into(),
                            },
                        }};
                        let _ = send_json(&mut sink, &resp).await;
                        continue;
                    }
                    let lane = if pr_read { &pr_read_tx } else { &git_tx };
                    if let Err(error) = lane.try_send((request_id, root, message)) {
                        let (diagnostic, rejected) = match error {
                            tokio::sync::mpsc::error::TrySendError::Full((_, _, rejected)) =>
                                ("Git request queue is full; request was not executed", rejected),
                            tokio::sync::mpsc::error::TrySendError::Closed((_, _, rejected)) =>
                                ("Git request worker is unavailable; request was not executed", rejected),
                        };
                        tracing::warn!(
                            request_id,
                            lane = if pr_read { "hosted_pr_read" } else { "ordered_git" },
                            operation = git_queue_operation(&rejected),
                            write = rejected.is_mutation(),
                            reason = diagnostic,
                            "Git request rejected before execution",
                        );
                        let message = if matches!(rejected, GitClientMessage::PullRequest { .. }) {
                            GitServerMessage::PullRequest { reply: neoism_protocol::pull_request::PullRequestReply::Error {
                                kind: neoism_protocol::pull_request::PullRequestErrorKind::Unavailable,
                                message: diagnostic.into(),
                            }}
                        } else { GitServerMessage::Error { message: diagnostic.into() } };
                        let resp = ServiceServerMessage::GitReply { request_id, message };
                        if let Err(err) = send_json(&mut sink, &resp).await {
                            tracing::warn!(error = %err, "websocket send error");
                            return;
                        }
                    }
                }
                ServiceClientMessage::Editor {
                    request_id,
                    workspace_root,
                    message,
                } => {
                    let surface_id = message.surface_id().map(str::to_owned);
                    let plugin_resource_writes = matches!(
                        &message,
                        EditorClientMessage::PluginResource { request: neoism_protocol::plugin_resource::PluginResourceRequest::Invoke { operation, .. } }
                            if operation == "write"
                    );
                    let required: &[Permission] = if plugin_resource_writes
                        || matches!(
                            &message,
                            EditorClientMessage::ApplyLspCodeActionAt { .. }
                                | EditorClientMessage::LspEditCommit { .. }
                                | EditorClientMessage::LspEditFinalize { .. }
                                | EditorClientMessage::LspQueryAt {
                                    action:
                                        neoism_protocol::editor::EditorLspAction::Rename,
                                    ..
                                }
                        ) {
                        &[Permission::ReadFiles, Permission::WriteFiles]
                    } else {
                        &[Permission::ReadFiles]
                    };
                    if let Some(denial) = required.iter().find_map(|permission| {
                        check_permission(&device, *permission).err()
                    }) {
                        let _ = send_json(&mut sink, &ServiceServerMessage::EditorReply {
                            request_id, message: EditorServerMessage::Error {
                                surface_id, message: format!("LSP requires {required:?} permission: {denial:?}"),
                            },
                        }).await;
                        continue;
                    }

                    if let EditorClientMessage::CloseLspBuffer { surface_id } = &message {
                        editor_documents
                            .retain(|(_, _, surface), _| surface != surface_id);
                        continue;
                    }
                    // Fire-and-forget teardown/cancel: nothing to tear down
                    // without a backing editor session, and no reply is
                    // expected.
                    if matches!(message, EditorClientMessage::Close) {
                        editor_documents.clear();
                    }
                    if matches!(
                        message,
                        EditorClientMessage::Close
                            | EditorClientMessage::CancelLspCompletion { .. }
                    ) {
                        continue;
                    }

                    let root =
                        match resolve_request_workspace_root(workspace_root.as_deref()) {
                            Ok(root) => root,
                            Err(message) => {
                                let resp = ServiceServerMessage::EditorReply {
                                    request_id,
                                    message: EditorServerMessage::Error {
                                        surface_id: surface_id.clone(),
                                        message,
                                    },
                                };
                                let _ = send_json(&mut sink, &resp).await;
                                continue;
                            }
                        };

                    // The embedded-nvim backend behind this envelope is gone.
                    // LSP requests are still answered by the Neoism engine
                    // where that is possible without a live buffer; grid and
                    // input messages get the standard error reply until the
                    // native editor's daemon path lands and rewires them.
                    let reply = match message {
                        EditorClientMessage::PluginResource { request } => {
                            EditorServerMessage::PluginResource {
                                reply: plugin_resources.handle(
                                    &root,
                                    connection_workspace.active_workspace.as_deref(),
                                    request,
                                ),
                            }
                        }
                        EditorClientMessage::OpenBuffer {
                            path,
                            text,
                            surface_id,
                            ..
                        } => {
                            let file = if path.is_absolute() {
                                path
                            } else {
                                root.join(path)
                            };
                            let file = match crate::path::canonicalize(&file) {
                                Ok(file) if file.starts_with(&root) => file,
                                Ok(file) => {
                                    let resp = EditorServerMessage::Error {
                                        surface_id,
                                        message: format!(
                                            "editor path is outside workspace root: {}",
                                            file.display()
                                        ),
                                    };
                                    let _ = send_json(
                                        &mut sink,
                                        &ServiceServerMessage::EditorReply {
                                            request_id,
                                            message: resp,
                                        },
                                    )
                                    .await;
                                    continue;
                                }
                                Err(error) => {
                                    let resp = EditorServerMessage::Error {
                                        surface_id,
                                        message: format!(
                                            "editor path cannot be resolved: {}: {error}",
                                            file.display()
                                        ),
                                    };
                                    let _ = send_json(
                                        &mut sink,
                                        &ServiceServerMessage::EditorReply {
                                            request_id,
                                            message: resp,
                                        },
                                    )
                                    .await;
                                    continue;
                                }
                            };
                            let text = match text {
                                Some(text) => text,
                                None => {
                                    std::fs::read_to_string(&file).unwrap_or_default()
                                }
                            };
                            // One live subscription per surface. Reopening a pane
                            // replaces its old document; socket close drops all.
                            // Acquire first: replacing the same surface/document
                            // must not momentarily release its last consumer.
                            let lease = crate::language_server::lease_document(&lsp_runtime, &root, &file);
                            editor_documents
                                .retain(|(_, _, surface), _| surface != &surface_id);
                            editor_documents.insert(
                                (root.clone(), file.clone(), surface_id.clone()),
                                lease,
                            );
                            // Non-blocking half inline (cache + FIFO queue,
                            // socket order = sync order); the flush barrier
                            // + status walk build the LspSnapshot on a
                            // blocking task so a cold server spawn can't
                            // stall PTY forwarding behind a keystroke sync.
                            crate::language_server::queue_buffer_sync(
                                &lsp_runtime,
                                &root,
                                &file,
                                text,
                            );
                            {
                                let root = root.clone();
                                let tx = editor_query_tx.clone();
                                let lsp_runtime = lsp_runtime.clone();
                                tokio::task::spawn_blocking(move || {
                                    if let Some(message) =
                                        crate::language_server::buffer_snapshot_message(
                                            &lsp_runtime,
                                            &root,
                                            &file,
                                            surface_id.clone(),
                                        )
                                    {
                                        let _ =
                                            tx.send(ServiceServerMessage::EditorReply {
                                                request_id,
                                                message,
                                            });
                                    }
                                    let message =
                                        crate::language_server::initial_diagnostics(
                                            &lsp_runtime,
                                            &root,
                                            &file,
                                            surface_id,
                                        );
                                    let _ = tx.send(ServiceServerMessage::EditorReply {
                                        request_id: 0,
                                        message,
                                    });
                                });
                            }
                            continue;
                        }
                        EditorClientMessage::LspAction {
                            action,
                            text,
                            surface_id,
                        } => match crate::language_server::run_action(
                            &lsp_runtime,
                            &root,
                            action,
                            text.as_deref(),
                        ) {
                            Ok(mut message) => {
                                if let EditorServerMessage::LspActionResult {
                                    surface_id: target,
                                    ..
                                } = &mut message
                                {
                                    *target = surface_id;
                                }
                                message
                            }
                            Err(message) => EditorServerMessage::Error {
                                surface_id,
                                message,
                            },
                        },
                        EditorClientMessage::ApplyLspCodeAction {
                            action,
                            surface_id,
                        } => match crate::language_server::run_code_action(&root, action)
                        {
                            Ok(mut message) => {
                                if let EditorServerMessage::LspActionResult {
                                    surface_id: target,
                                    ..
                                } = &mut message
                                {
                                    *target = surface_id;
                                }
                                message
                            }
                            Err(message) => EditorServerMessage::Error {
                                surface_id,
                                message,
                            },
                        },
                        EditorClientMessage::ApplyLspCompletion {
                            item,
                            replace_prefix,
                            surface_id,
                        } => match crate::language_server::run_completion(
                            &root,
                            item,
                            &replace_prefix,
                        ) {
                            // Success needs no reply (the edit stream is the
                            // acknowledgement); only failures are reported.
                            Ok(()) => continue,
                            Err(message) => EditorServerMessage::Error {
                                surface_id,
                                message,
                            },
                        },
                        EditorClientMessage::LspComplete {
                            seq,
                            trigger_character,
                            surface_id,
                        } => {
                            let mut reply = crate::language_server::completion(
                                &root,
                                seq,
                                trigger_character.as_deref(),
                            );
                            if let EditorServerMessage::LspCompletions {
                                surface_id: target,
                                ..
                            } = &mut reply
                            {
                                *target = surface_id;
                            }
                            reply
                        }
                        EditorClientMessage::LspHoverAt {
                            seq,
                            grid,
                            row,
                            col,
                            surface_id,
                        } => {
                            let mut reply = crate::language_server::hover_at(
                                &root, seq, grid, row, col,
                            );
                            if let EditorServerMessage::LspHoverResult {
                                surface_id: target,
                                ..
                            } = &mut reply
                            {
                                *target = surface_id;
                            }
                            reply
                        }
                        EditorClientMessage::LspRead {
                            operation,
                            path,
                            line,
                            character,
                            query,
                            buffer_text,
                            surface_id,
                        } => {
                            let path = match crate::language_server::native_lsp_file(
                                &root,
                                std::path::Path::new(&path),
                            ) {
                                Ok(file) => file,
                                Err(message) => {
                                    let _ = send_json(
                                        &mut sink,
                                        &ServiceServerMessage::EditorReply {
                                            request_id,
                                            message: EditorServerMessage::Error {
                                                surface_id,
                                                message,
                                            },
                                        },
                                    )
                                    .await;
                                    continue;
                                }
                            };
                            if let Some(text) = buffer_text {
                                crate::language_server::queue_buffer_sync(
                                    &lsp_runtime,
                                    &root,
                                    &path,
                                    text,
                                );
                            }
                            let root = root.clone();
                            let tx = editor_query_tx.clone();
                            let lsp_runtime = lsp_runtime.clone();
                            tokio::task::spawn_blocking(move || {
                                let message = crate::language_server::read_query(
                                    &lsp_runtime,
                                    &root,
                                    operation,
                                    &path,
                                    line,
                                    character,
                                    &query,
                                    surface_id,
                                );
                                let _ = tx.send(ServiceServerMessage::EditorReply {
                                    request_id,
                                    message,
                                });
                            });
                            continue;
                        }
                        EditorClientMessage::LspEditPrepare {
                            operation,
                            path,
                            line,
                            character,
                            argument,
                            action,
                            buffer_text,
                            open_buffers,
                            surface_id,
                        } => {
                            let path = match crate::language_server::native_lsp_file(
                                &root,
                                std::path::Path::new(&path),
                            ) {
                                Ok(file) => file,
                                Err(message) => {
                                    let _ = send_json(
                                        &mut sink,
                                        &ServiceServerMessage::EditorReply {
                                            request_id,
                                            message: EditorServerMessage::Error {
                                                surface_id,
                                                message,
                                            },
                                        },
                                    )
                                    .await;
                                    continue;
                                }
                            };
                            if let Some(text) = buffer_text {
                                crate::language_server::queue_buffer_sync(
                                    &lsp_runtime,
                                    &root,
                                    &path,
                                    text,
                                );
                            }
                            let root = root.clone();
                            let tx = editor_query_tx.clone();
                            let lsp_runtime = lsp_runtime.clone();
                            let vault = structured_edit_vault.clone();
                            tokio::task::spawn_blocking(move || {
                                let message =
                                    crate::language_server::prepare_structured_edit(
                                        &lsp_runtime,
                                        &vault,
                                        &root,
                                        request_id,
                                        operation,
                                        &path,
                                        line,
                                        character,
                                        argument.as_deref(),
                                        action,
                                        &open_buffers,
                                        surface_id,
                                    );
                                let _ = tx.send(ServiceServerMessage::EditorReply {
                                    request_id,
                                    message,
                                });
                            });
                            continue;
                        }
                        EditorClientMessage::LspEditCommit {
                            plan_id,
                            open_buffers,
                            surface_id,
                        } => {
                            let daemon_open_files = editor_documents
                                .keys()
                                .filter(|(document_root, _, _)| document_root == &root)
                                .map(|(_, file, _)| file.clone())
                                .collect();
                            let root = root.clone();
                            let tx = editor_query_tx.clone();
                            let lsp_runtime = lsp_runtime.clone();
                            let vault = structured_edit_vault.clone();
                            tokio::task::spawn_blocking(move || {
                                let message =
                                    crate::language_server::commit_structured_edit(
                                        &lsp_runtime,
                                        &vault,
                                        &root,
                                        &plan_id,
                                        &open_buffers,
                                        &daemon_open_files,
                                        surface_id,
                                    );
                                let _ = tx.send(ServiceServerMessage::EditorReply {
                                    request_id,
                                    message,
                                });
                            });
                            continue;
                        }
                        EditorClientMessage::LspEditFinalize {
                            command_id,
                            buffers,
                            surface_id,
                        } => {
                            let root = root.clone();
                            let tx = editor_query_tx.clone();
                            let lsp_runtime = lsp_runtime.clone();
                            let vault = structured_edit_vault.clone();
                            tokio::task::spawn_blocking(move || {
                                let message =
                                    crate::language_server::finalize_structured_edit(
                                        &lsp_runtime,
                                        &vault,
                                        &root,
                                        &command_id,
                                        &buffers,
                                        surface_id,
                                    );
                                let _ = tx.send(ServiceServerMessage::EditorReply {
                                    request_id,
                                    message,
                                });
                            });
                            continue;
                        }
                        // Native-editor position-explicit queries: served
                        // from the workspace-owned language servers on a
                        // blocking task (cold servers can stall seconds);
                        // the reply rides the push lane, tagged with this
                        // envelope's request id.
                        EditorClientMessage::LspQueryAt {
                            seq,
                            action,
                            path,
                            line,
                            character,
                            text,
                            buffer_text,
                            open_paths,
                            surface_id,
                        } => {
                            // Queue the request snapshot IN SOCKET ORDER, not
                            // when a blocking worker happens to start. Otherwise
                            // an older query can overwrite a newer OpenBuffer.
                            let path = match crate::language_server::native_lsp_file(
                                &root, &path,
                            ) {
                                Ok(file) => file,
                                Err(message) => {
                                    let _ = send_json(
                                        &mut sink,
                                        &ServiceServerMessage::EditorReply {
                                            request_id,
                                            message: EditorServerMessage::Error {
                                                surface_id,
                                                message,
                                            },
                                        },
                                    )
                                    .await;
                                    continue;
                                }
                            };
                            if let Some(text) = buffer_text {
                                crate::language_server::queue_buffer_sync(
                                    &lsp_runtime,
                                    &root,
                                    &path,
                                    text,
                                );
                            }
                            let root = root.clone();
                            let tx = editor_query_tx.clone();
                            let lsp_runtime = lsp_runtime.clone();
                            tokio::task::spawn_blocking(move || {
                                let message = crate::language_server::query_at(
                                    &lsp_runtime,
                                    &root,
                                    seq,
                                    action,
                                    &path,
                                    line,
                                    character,
                                    text.as_deref(),
                                    None,
                                    &open_paths,
                                    surface_id,
                                );
                                let _ = tx.send(ServiceServerMessage::EditorReply {
                                    request_id,
                                    message,
                                });
                            });
                            continue;
                        }
                        EditorClientMessage::ApplyLspCodeActionAt {
                            seq,
                            action,
                            open_paths,
                            buffer_text,
                            surface_id,
                        } => {
                            if let Some(text) = buffer_text {
                                let file = match crate::language_server::native_lsp_file(
                                    &root,
                                    &action.file_path,
                                ) {
                                    Ok(file) => file,
                                    Err(message) => {
                                        let _ = send_json(
                                            &mut sink,
                                            &ServiceServerMessage::EditorReply {
                                                request_id,
                                                message: EditorServerMessage::Error {
                                                    surface_id,
                                                    message,
                                                },
                                            },
                                        )
                                        .await;
                                        continue;
                                    }
                                };
                                crate::language_server::queue_buffer_sync(
                                    &lsp_runtime,
                                    &root,
                                    &file,
                                    text,
                                );
                            }
                            let root = root.clone();
                            let tx = editor_query_tx.clone();
                            let lsp_runtime = lsp_runtime.clone();
                            tokio::task::spawn_blocking(move || {
                                let message =
                                    crate::language_server::apply_code_action_at(
                                        &lsp_runtime,
                                        &root,
                                        seq,
                                        action,
                                        &open_paths,
                                        surface_id,
                                    );
                                let _ = tx.send(ServiceServerMessage::EditorReply {
                                    request_id,
                                    message,
                                });
                            });
                            continue;
                        }
                        // Native-editor save notification: queue `didSave`
                        // behind every pending `didChange` for this document
                        // (the live-sync FIFO owns ordering) so save-
                        // triggered slow-lane diagnostics (rust-analyzer's
                        // check lane) fire for web/native saves exactly like
                        // daemon-side saves. Fire-and-forget: no reply, and
                        // out-of-workspace paths are silently dropped. Runs
                        // on a blocking task — a cold language-server spawn
                        // must never stall the socket loop.
                        EditorClientMessage::DidSave { path, .. } => {
                            let file = if path.is_absolute() {
                                path
                            } else {
                                root.join(path)
                            };
                            if let Ok(file) = crate::path::canonicalize(&file) {
                                if file.starts_with(&root) {
                                    let root = root.clone();
                                    let lsp_runtime = lsp_runtime.clone();
                                    tokio::task::spawn_blocking(move || {
                                        crate::language_server::save_document(
                                            &lsp_runtime,
                                            &root,
                                            &file,
                                        );
                                    });
                                }
                            }
                            continue;
                        }
                        // Tree-sitter highlighting on behalf of a client
                        // that has no parser. Every `tree-sitter*` crate is
                        // `cfg(not(target_arch = "wasm32"))`, so a browser
                        // build cannot parse at all and degrades to a
                        // per-line lexer; the daemon is native and already
                        // links `neoism-workspace-domain`, so it runs the real parse here.
                        // Off the socket loop: a large file is CPU work.
                        EditorClientMessage::HighlightBuffer {
                            path,
                            text,
                            revision,
                        } => {
                            let spans = tokio::task::spawn_blocking(move || {
                                highlight_spans_for(&path, &text)
                                    .map(|spans| (path, spans))
                            })
                            .await
                            .ok()
                            .flatten();
                            match spans {
                                Some((path, spans)) => {
                                    EditorServerMessage::HighlightSpans {
                                        path,
                                        revision,
                                        spans,
                                    }
                                }
                                None => continue,
                            }
                        }
                        // SendKeys / Command / MouseInput / Resize drove the
                        // embedded nvim grid. The native editor only reuses
                        // OpenBuffer for host-owned LSP synchronization.
                        other => {
                            tracing::debug!(
                                surface_id = other.surface_id(),
                                "ignoring obsolete embedded-editor request"
                            );
                            continue;
                        }
                    };
                    let resp = ServiceServerMessage::EditorReply {
                        request_id,
                        message: reply,
                    };
                    if let Err(err) = send_json(&mut sink, &resp).await {
                        tracing::warn!(error = %err, "websocket send error");
                        return;
                    }
                }
                ServiceClientMessage::Agent {
                    request_id,
                    workspace_root,
                    message,
                } => {
                    use neoism_protocol::agent::AgentClientMessage;
                    use crate::agent::subagent_picker;
                    if matches!(&message, AgentClientMessage::GetSubagentDefault { .. }
                        | AgentClientMessage::GetSubagentModels { .. }
                        | AgentClientMessage::SetSubagentDefault { .. })
                    {
                        let write = matches!(&message, AgentClientMessage::SetSubagentDefault { .. });
                        let denied = check_permission(&device, Permission::AgentUse).is_err()
                            || (write && check_permission(&device, Permission::WriteFiles).is_err());
                        let error = if denied {
                            Some(if write { "Changing the subagent default requires AgentUse and WriteFiles" }
                                else { "Using the subagent picker requires AgentUse" })
                        } else if subagent_picker_jobs.len() >= 4 {
                            Some("The subagent picker is busy; retry shortly")
                        } else { None };
                        if let Some(error) = error {
                            let reply = ServiceServerMessage::AgentReply {
                                request_id, message: subagent_picker::failure(message, error.into()),
                            };
                            if send_json(&mut sink, &reply).await.is_err() { return; }
                            continue;
                        }
                        let workspace_id = device.as_ref().and_then(|device| device.workspace_id.clone());
                        let active_workspace = connection_workspace.active_workspace.clone();
                        let workspaces = workspace_manager.clone();
                        let session = agent_session.clone();
                        subagent_picker_jobs.spawn(async move {
                            let resolved = tokio::task::spawn_blocking(move || {
                                subagent_picker_root(&workspaces, workspace_id.as_deref(), active_workspace.as_deref(), workspace_root.as_deref())
                            }).await;
                            let reply = match resolved {
                                Ok(Ok(root)) => subagent_picker::run(session, message, &root).await,
                                Ok(Err(error)) => subagent_picker::failure(message, error),
                                Err(_) => subagent_picker::failure(message, "Could not resolve the picker workspace".into()),
                            };
                            (request_id, reply)
                        });
                        continue;
                    }
                    // Agent envelopes piggy-back on the `ReadFiles`
                    // permission today — every paired device that can
                    // read files can also drive the agent. Once we
                    // gate on tool-use, this branches on the inner
                    // variant.
                    if let Err(denial) = check_permission(&device, Permission::ReadFiles)
                    {
                        let _ = send_json(&mut sink, &denial).await;
                        continue;
                    }
                    // Remember the most recent agent request_id so
                    // outbound stream events (which arrive via
                    // `agent_rx`) can be tagged for the chrome's
                    // pending-correlation table.
                    agent_request_id = request_id;
                    agent_handler::dispatch(&agent_session, message);
                }
                // ---------- wave-7 web parity dispatch arms ----------
                // Each new family follows the same pattern: gate on
                // `ReadFiles`, stamp the request_id for the select!
                // arm above, then hand off to the per-module handler.
                ServiceClientMessage::Search {
                    request_id,
                    workspace_root,
                    message,
                } => {
                    if let Err(denial) = check_permission(&device, Permission::ReadFiles)
                    {
                        let _ = send_json(&mut sink, &denial).await;
                        continue;
                    }
                    let search_inner_id = search_handler::request_id(&message);
                    let root =
                        match resolve_request_workspace_root(workspace_root.as_deref()) {
                            Ok(root) => root,
                            Err(message) => {
                                let resp = ServiceServerMessage::SearchReply {
                                    request_id,
                                    message: SearchServerMessage::SearchError {
                                        req_id: search_inner_id,
                                        message,
                                    },
                                };
                                let _ = send_json(&mut sink, &resp).await;
                                continue;
                            }
                        };
                    if matches!(&message, SearchClientMessage::CancelSearch { .. }) {
                        search_request_ids.remove(&search_inner_id);
                    } else {
                        search_request_ids.insert(search_inner_id, request_id);
                    }
                    search_handler::dispatch(
                        &search_registry,
                        root,
                        message,
                        search_tx.clone(),
                    );
                }
                ServiceClientMessage::Workspace {
                    request_id,
                    message,
                } => {
                    if device.is_none() {
                        if let WorkspaceClientMessage::Hello { token, .. } = &message {
                            if token.as_deref().is_some_and(cloud_auth::legacy_daemon_token_matches) {
                                agent_session.authorize_as_root();
                            }
                        }
                    }
                    if !matches!(message, WorkspaceClientMessage::Hello { .. }) {
                        if let Err(denial) =
                            check_permission(&device, Permission::ReadFiles)
                        {
                            let _ = send_json(&mut sink, &denial).await;
                            continue;
                        }
                    }
                    if let WorkspaceClientMessage::CloseWindowWorkspace { workspace_id }
                        | WorkspaceClientMessage::CloseHostWorkspace { workspace_id } = &message
                    {
                        if let Err(denial) = check_permission(&device, Permission::PtyCreate) {
                            let _ = send_json(&mut sink, &denial).await;
                            continue;
                        }
                        if device.as_ref().and_then(|device| device.workspace_id.as_deref())
                            .is_some_and(|scope| scope != workspace_id)
                        {
                            let _ = send_json(&mut sink, &ServerMessage::Error {
                                message: "Workspace is outside this device's authorized scope".into(),
                            }).await;
                            continue;
                        }
                    }
                    // Dispatch captures exact resource IDs atomically with
                    // membership retirement. Never release by shared root.
                    let outcome = workspace_handler::handle_preauthenticated(
                        &workspace_manager,
                        &mut connection_workspace,
                        Some(&pairing_tokens),
                        upgrade_auth_reason,
                        peer_ip.as_deref(),
                        message,
                    );
                    outcome.retirement.close_ptys(&registry);
                    let closing_surfaces = &outcome.retirement.surface_ids;
                    if !closing_surfaces.is_empty() {
                        editor_documents.retain(|(_, _, surface), _| {
                            !surface.as_ref().is_some_and(|id| closing_surfaces.contains(id))
                        });
                    }
                    for reply in outcome.replies {
                        let resp = ServiceServerMessage::WorkspaceReply {
                            request_id,
                            message: reply,
                        };
                        if let Err(err) = send_json(&mut sink, &resp).await {
                            tracing::warn!(error = %err, "websocket send error draining workspace reply");
                            return;
                        }
                    }
                    if outcome.disconnect {
                        // A rejected `Hello` ack just hit the wire;
                        // drop the socket so the rejected client can
                        // observe the close (and so any subsequent
                        // frames it might have queued never run any
                        // service code).
                        tracing::info!("closing websocket after handshake rejection");
                        return;
                    }
                }
                ServiceClientMessage::Diagnostics {
                    request_id,
                    message,
                } => {
                    // The diagnostics-route poller was fed by the embedded
                    // nvim session, which is gone. Subscribe/unsubscribe are
                    // accepted and ignored (no reply is expected); real-time
                    // engine diagnostics still flow through the Editor
                    // envelope's publishDiagnostics forwarding above.
                    tracing::trace!(
                        request_id,
                        ?message,
                        "diagnostics subscription ignored (native editor path pending)"
                    );
                }
                ServiceClientMessage::CursorOverlay {
                    request_id,
                    message,
                } => {
                    let message = match message {
                        CursorOverlayClientMessage::CustomCursor { x, y, visible } => {
                            CursorOverlayServerMessage::CustomCursor {
                                x: Some(x),
                                y: Some(y),
                                visible,
                            }
                        }
                    };
                    let resp = ServiceServerMessage::CursorOverlayReply {
                        request_id,
                        message,
                    };
                    if let Err(err) = send_json(&mut sink, &resp).await {
                        tracing::warn!(error = %err, "websocket send error draining cursor overlay reply");
                        return;
                    }
                }
                ServiceClientMessage::Crdt {
                    request_id,
                    message,
                } => {
                    if let Err(denial) = check_permission(&device, Permission::ReadFiles)
                    {
                        let _ = send_json(&mut sink, &denial).await;
                        continue;
                    }
                    // Presence intercept: stamp the entry with the
                    // daemon's clock (client timestamps are advisory —
                    // the TTL sweep must compare a single clock) and
                    // remember the peer id so the broadcast pump can
                    // suppress echoes and Drop can clean up on
                    // disconnect.
                    let message = match message {
                        CrdtClientMessage::AcquireBuffer { ref buffer_id, .. } => {
                            if let Some(path) = crate::crdt::crdt_path_for_buffer_id(buffer_id) {
                                if let Some(parent) = std::path::Path::new(path).parent() {
                                    let parent = parent.to_path_buf();
                                    tokio::task::spawn_blocking(move || {
                                        crate::fs_watch::hub().ensure_watched(&parent);
                                    });
                                }
                            }
                            message
                        }
                        CrdtClientMessage::OpenBuffer {
                            buffer_id,
                            initial_text,
                        } => {
                            // A CRDT-open file must stay live even when the
                            // local desktop tree never uses the daemon files
                            // plane. Watching its parent arms external agent
                            // writes for local and hosted workspaces alike.
                            if let Some(path) =
                                crate::crdt::crdt_path_for_buffer_id(&buffer_id)
                            {
                                if let Some(parent) = std::path::Path::new(path).parent()
                                {
                                    let parent = parent.to_path_buf();
                                    tokio::task::spawn_blocking(move || {
                                        crate::fs_watch::hub().ensure_watched(&parent);
                                    });
                                }
                            }
                            CrdtClientMessage::OpenBuffer {
                                buffer_id,
                                initial_text,
                            }
                        }
                        CrdtClientMessage::PublishPresence { mut presence } => {
                            presence.updated_at_ms = presence_now_ms();
                            presence_guard.register(&presence.peer_id);
                            CrdtClientMessage::PublishPresence { presence }
                        }
                        CrdtClientMessage::ClearPresence { buffer_id, peer_id } => {
                            presence_guard.register(&peer_id);
                            CrdtClientMessage::ClearPresence { buffer_id, peer_id }
                        }
                        other => other,
                    };
                    let hub = crdt.clone();
                    let mut receiver = std::mem::replace(&mut crdt_rx, crdt.subscribe());
                    let replies = match tokio::task::spawn_blocking(move || {
                        let (replies, pending) = hub.handle_socket_message_draining(crdt_connection, message, &mut receiver);
                        (replies, pending, receiver)
                    })
                    .await
                    {
                        Ok((replies, pending, receiver)) => {
                            crdt_rx = receiver;
                            for message in pending {
                                if presence_guard.is_own_presence_broadcast(&message) { continue; }
                                let response = ServiceServerMessage::CrdtReply { request_id: 0, message };
                                if send_json(&mut sink, &response).await.is_err() { return; }
                            }
                            replies
                        },
                        Err(error) => {
                            vec![neoism_protocol::crdt::CrdtServerMessage::Error {
                                buffer_id: None,
                                message: format!("CRDT worker failed: {error}"),
                            }]
                        }
                    };
                    for message in replies {
                        let resp = ServiceServerMessage::CrdtReply {
                            request_id,
                            message,
                        };
                        if let Err(err) = send_json(&mut sink, &resp).await {
                            tracing::warn!(error = %err, "websocket send error draining crdt reply");
                            return;
                        }
                    }
                }
                ServiceClientMessage::Config {
                    request_id,
                    message,
                } => {
                    // Settings writes need the file-write grant; reads
                    // (config snapshot, extensions inventory) ride the
                    // read grant — same split as the files plane.
                    if let Err(denial) = check_permission(
                        &device,
                        config_handler::required_permission(&message),
                    ) {
                        let _ = send_json(&mut sink, &denial).await;
                        continue;
                    }
                    for message in config_handler::handle(&lsp_runtime, message).await {
                        let resp = ServiceServerMessage::ConfigReply {
                            request_id,
                            message,
                        };
                        if let Err(err) = send_json(&mut sink, &resp).await {
                            tracing::warn!(error = %err, "websocket send error draining config reply");
                            return;
                        }
                    }
                }
            }
            continue;
        }
        if let Ok(msg) = serde_json::from_str::<CursorOverlayClientMessage>(&text) {
            let message = match msg {
                CursorOverlayClientMessage::CustomCursor { x, y, visible } => {
                    CursorOverlayServerMessage::CustomCursor {
                        x: Some(x),
                        y: Some(y),
                        visible,
                    }
                }
            };
            let resp = ServiceServerMessage::CursorOverlayReply {
                request_id: 0,
                message,
            };
            if let Err(err) = send_json(&mut sink, &resp).await {
                tracing::warn!(error = %err, "websocket send error draining bare cursor overlay reply");
                return;
            }
            continue;
        }
        if let Ok(msg) = serde_json::from_str::<FilesClientMessage>(&text) {
            let required = match &msg {
                FilesClientMessage::WriteFile { .. }
                | FilesClientMessage::CreateFile { .. }
                | FilesClientMessage::CreateDir { .. }
                | FilesClientMessage::Rename { .. }
                | FilesClientMessage::DeleteSkill { .. }
                | FilesClientMessage::Delete { .. } => Permission::WriteFiles,
                FilesClientMessage::ListDir { .. }
                | FilesClientMessage::ListBrowserLocations
                | FilesClientMessage::BrowserListDir { .. }
                | FilesClientMessage::BrowserStat { .. }
                | FilesClientMessage::BrowserReadFile { .. }
                | FilesClientMessage::Stat { .. }
                | FilesClientMessage::ReadFile { .. }
                | FilesClientMessage::WalkTree { .. }
                | FilesClientMessage::ReadShellHistory { .. } => Permission::ReadFiles,
            };
            if let Err(denial) = check_permission(&device, required) {
                let _ = send_json(&mut sink, &denial).await;
                continue;
            }
            let responses =
                files_handler::handle_with_hub(&files_handler::workspace_root(), msg, &crdt).await;
            for resp in responses {
                if let Err(err) = send_json(&mut sink, &resp).await {
                    tracing::warn!(error = %err, "websocket send error");
                    return;
                }
            }
            continue;
        }
        if let Ok(msg) = serde_json::from_str::<GitClientMessage>(&text) {
            // Reads gate on ReadFiles; the write verbs (commit, stage,
            // checkout…) require the file-write permission.
            if let Err(denial) =
                check_permission(&device, git_handler::required_permission(&msg))
            {
                let _ = send_json(&mut sink, &denial).await;
                continue;
            }
            // Hosted operations require scoped request IDs for ordered admission,
            // bounded read routing, and duplicate-mutation rejection.
            if matches!(&msg, GitClientMessage::PullRequest { .. }) {
                let reply = GitServerMessage::PullRequest {
                    reply: neoism_protocol::pull_request::PullRequestReply::Error {
                        kind: neoism_protocol::pull_request::PullRequestErrorKind::Unsupported,
                        message: "PR requests require a scoped Git service envelope".into(),
                    },
                };
                let _ = send_json(&mut sink, &reply).await;
                continue;
            }
            let responses = git_handler::handle_with_root_and_crdt(
                crate::files::workspace_root(),
                msg,
                crdt.clone(),
            )
            .await;
            for resp in responses {
                if let Err(err) = send_json(&mut sink, &resp).await {
                    tracing::warn!(error = %err, "websocket send error");
                    return;
                }
            }
            continue;
        }

        let resp = ServerMessage::Error {
            message: "invalid client message: did not match any known shape".into(),
        };
        if let Err(err) = send_json(&mut sink, &resp).await {
            tracing::warn!(error = %err, "websocket send error");
            return;
        }
    }

    poll_task.abort();
    tracing::debug!("websocket connection closed");
}

fn subagent_picker_root(
    workspaces: &WorkspaceManager,
    bound_id: Option<&str>,
    active_id: Option<&str>,
    requested_root: Option<&str>,
) -> Result<std::path::PathBuf, String> {
    let requested = requested_root.filter(|root| !root.trim().is_empty())
        .map(|root| resolve_request_workspace_root(Some(root))).transpose()?;
    if let Some(id) = bound_id {
        let root = agent_workspace_root(workspaces, id)
            .ok_or("The paired workspace is unavailable")?;
        if requested.as_ref().is_some_and(|requested| *requested != root) {
            return Err("The picker workspace is outside this device's scope".into());
        }
        Ok(root)
    } else {
        requested.or_else(|| active_id.and_then(|id| agent_workspace_root(workspaces, id)))
            .ok_or_else(|| "Open a workspace or send an explicit workspace_root for the subagent picker".into())
    }
}

/// Paired workspace-bound devices must not use a root override (or the
/// daemon-wide default) to access another workspace. Called off the socket loop.
fn database_request_root(
    supplied: Option<&str>,
    authorized_root: Option<&std::path::Path>,
) -> Result<std::path::PathBuf, String> {
    let supplied = supplied.filter(|root| !root.trim().is_empty());
    let root = match (supplied, authorized_root) {
        (None, Some(root)) => root.to_path_buf(),
        _ => resolve_request_workspace_root(supplied)?,
    };
    if let Some(authorized) = authorized_root {
        if !root.starts_with(authorized) {
            return Err("Database is outside this device's authorized workspace scope".into());
        }
    }
    Ok(root)
}

fn directory_permission_denial(
    message: &ClientMessage,
    device: &Option<crate::auth::DeviceRecord>,
    manager: &WorkspaceManager,
) -> Option<ServerMessage> {
    if let ClientMessage::CompleteTerminal { session_id, .. } = message {
        if let Err(denial) = check_permission(device, Permission::PtyCreate) {
            return Some(denial);
        }
        if let Some(scope) = device.as_ref().and_then(|d| d.workspace_id.as_deref()) {
            if !manager.workspace_sessions(scope).iter()
                .any(|tab| manager.pty_session_for(&tab.id).as_ref() == Some(session_id)) {
                return Some(ServerMessage::Error { message: "Terminal is outside this device's authorized workspace scope".into() });
            }
        }
        return None;
    }
    let ClientMessage::ChangeTerminalDirectory {
        session_id,
        request_id,
        ..
    } = message
    else {
        return None;
    };
    // Same trusted local/token transport as Input, plus an explicit execution
    // capability check for paired devices. An output subscription is not a grant.
    if let Err(ServerMessage::Error { message }) =
        check_permission(device, Permission::PtyCreate)
    {
        return Some(ServerMessage::TerminalDirectoryChangeFailed {
            session_id: session_id.clone(),
            request_id: request_id.clone(),
            message,
        });
    }
    if let Some(scope) = device.as_ref().and_then(|d| d.workspace_id.as_deref()) {
        if !manager
            .workspace_sessions(scope)
            .iter()
            .any(|tab| manager.pty_session_for(&tab.id).as_ref() == Some(session_id))
        {
            return Some(ServerMessage::TerminalDirectoryChangeFailed {
                session_id: session_id.clone(),
                request_id: request_id.clone(),
                message: "Terminal is outside this device's authorized workspace scope"
                    .into(),
            });
        }
    }
    None
}

#[cfg(test)]
mod directory_authorization_tests {
    use super::*;
    #[test]
    fn completion_requires_execution_not_files_and_honors_workspace_scope() {
        let manager = WorkspaceManager::bootstrap();
        let msg = ClientMessage::CompleteTerminal { session_id: "host".into(), line: "git ".into(), cursor: 4 };
        let mut device = crate::auth::DeviceRecord {
            device_id: "reader".into(), device_label: "reader".into(), token_hash: String::new(),
            created_at: 0, last_seen: 0, granted_permissions: [Permission::ReadFiles].into(), workspace_id: None,
        };
        assert!(matches!(directory_permission_denial(&msg, &Some(device.clone()), &manager), Some(ServerMessage::Error { .. })));
        device.granted_permissions.insert(Permission::PtyCreate);
        assert!(directory_permission_denial(&msg, &Some(device.clone()), &manager).is_none());
        device.workspace_id = Some("another-workspace".into());
        assert!(matches!(directory_permission_denial(&msg, &Some(device), &manager), Some(ServerMessage::Error { message }) if message.contains("scope")));
        assert_eq!(pty_client_session_id(&msg), None, "completion cannot attach itself");
    }
    #[test]
    fn database_root_scope_defaults_to_authorized_workspace_and_rejects_escape() {
        let project = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let root = crate::path::canonicalize(project.path()).unwrap();
        let other = outside.path().to_str().unwrap();
        assert_eq!(database_request_root(None, Some(&root)).unwrap(), root);
        assert_eq!(database_request_root(Some(""), Some(&root)).unwrap(), root);
        assert!(database_request_root(Some(other), Some(&root)).is_err());
        assert!(database_request_root(Some("relative"), Some(&root)).is_err());
        #[cfg(unix)] {
            std::os::unix::fs::symlink(outside.path(), project.path().join("escape")).unwrap();
            assert!(database_request_root(project.path().join("escape").to_str(), Some(&root)).is_err());
        }
    }
    #[test]
    fn directory_write_capability_and_workspace_scope_are_correlated() {
        let manager = WorkspaceManager::bootstrap();
        let msg = ClientMessage::ChangeTerminalDirectory {
            session_id: "unlinked-host-session".into(),
            request_id: "generation-b".into(),
            directory: "/tmp".into(),
        };
        assert!(directory_permission_denial(&msg, &None, &manager).is_none());
        let mut device = crate::auth::DeviceRecord {
            device_id: "reader".into(),
            device_label: "reader".into(),
            token_hash: String::new(),
            created_at: 0,
            last_seen: 0,
            granted_permissions: [Permission::ReadFiles].into(),
            workspace_id: None,
        };
        assert!(
            matches!(directory_permission_denial(&msg, &Some(device.clone()), &manager),
            Some(ServerMessage::TerminalDirectoryChangeFailed { session_id, request_id, .. })
                if session_id == "unlinked-host-session" && request_id == "generation-b")
        );
        device.granted_permissions.insert(Permission::PtyCreate);
        assert!(
            directory_permission_denial(&msg, &Some(device.clone()), &manager).is_none()
        );
        device.workspace_id = Some("another-workspace".into());
        assert!(
            matches!(directory_permission_denial(&msg, &Some(device), &manager),
            Some(ServerMessage::TerminalDirectoryChangeFailed { message, .. }) if message.contains("scope"))
        );
    }
}

fn pty_client_session_id(message: &ClientMessage) -> Option<&str> {
    match message {
        ClientMessage::PtyInput { session_id, .. }
        | ClientMessage::Resize { session_id, .. }
        | ClientMessage::ClosePty { session_id }
        | ClientMessage::AttachPty { session_id, .. } => Some(session_id),
        // Directory requests must not establish their own authorization/subscription.
        ClientMessage::ChangeTerminalDirectory { .. } | ClientMessage::CompleteTerminal { .. } => None,
        ClientMessage::CreatePty { .. } | ClientMessage::GetHarnessStatus {} => None,
    }
}

fn pty_message_session_id(message: &ServerMessage) -> Option<&str> {
    match message {
        ServerMessage::PtyCreated { session_id, .. }
        | ServerMessage::TerminalCompletions { session_id, .. }
        | ServerMessage::PtyOutput { session_id, .. }
        | ServerMessage::PtyClosed { session_id, .. }
        | ServerMessage::TerminalDirectoryChanged { session_id, .. }
        | ServerMessage::TerminalDirectoryChangeFailed { session_id, .. }
        | ServerMessage::SessionCwd { session_id, .. } => Some(session_id),
        ServerMessage::SessionProgram { session_id, .. } => Some(session_id),
        ServerMessage::Ack | ServerMessage::Error { .. } | ServerMessage::HarnessStatuses { .. } => None,
    }
}

fn remember_pty_subscription(
    subscriptions: &mut std::collections::HashSet<String>,
    addressed_session: Option<&str>,
    response: &ServerMessage,
) {
    // A successful create/attach returns PtyCreated. Other operations return
    // Ack, so addressing an already-known session also establishes interest
    // for legacy clients that learned its id from the initial backlog.
    if let Some(session_id) = pty_message_session_id(response)
        .filter(|_| matches!(response, ServerMessage::PtyCreated { .. }))
        .or(addressed_session.filter(|_| matches!(response, ServerMessage::Ack)))
    {
        subscriptions.insert(session_id.to_owned());
    }
}

#[cfg(test)]
mod pty_subscription_tests {
    use super::*;

    #[test]
    fn socket_forwards_only_explicitly_addressed_pty_sessions() {
        let mut subscriptions = std::collections::HashSet::new();
        let created = ServerMessage::PtyCreated {
            presentation: None,
            session_id: "owned".into(),
            workspace_root: None,
            shell: None,
        };
        remember_pty_subscription(&mut subscriptions, None, &created);

        let owned = ServerMessage::PtyOutput {
            session_id: "owned".into(),
            bytes: b"ok".to_vec(),
            offset: Some(0),
        };
        let noisy_other = ServerMessage::PtyOutput {
            session_id: "other".into(),
            bytes: vec![b'x'; 4096],
            offset: Some(0),
        };
        assert!(subscriptions.contains(pty_message_session_id(&owned).unwrap()));
        assert!(!subscriptions.contains(pty_message_session_id(&noisy_other).unwrap()));

        remember_pty_subscription(&mut subscriptions, Some("other"), &ServerMessage::Ack);
        assert!(subscriptions.contains("other"));
    }
}

// Bound both queued requests and replies independently of the shared push lane.
const GIT_QUEUE_CAPACITY: usize = 32;
type QueuedGitRequest = (u64, std::path::PathBuf, GitClientMessage);

// Log operation names only; requests can carry paths, commit messages and review text.
fn git_queue_operation(message: &GitClientMessage) -> &'static str {
    use neoism_protocol::pull_request::PullRequestRequest as Pr;
    match message {
        GitClientMessage::PullRequest { request } => match request {
            Pr::List { .. } => "pr_list",
            Pr::Read { .. } => "pr_read",
            Pr::ReadInbox { .. } => "pr_read_inbox",
            Pr::Discover { .. } => "pr_discover",
            Pr::Create { .. } => "pr_create",
            Pr::SubmitReview { .. } => "pr_submit_review",
            Pr::ReplyThread { .. } => "pr_reply_thread",
            Pr::ResolveThread { .. } => "pr_resolve_thread",
            Pr::Checkout { .. } => "pr_checkout",
            Pr::Merge { .. } => "pr_merge",
        },
        GitClientMessage::Issue { .. } => "issue",
        GitClientMessage::ReadBase { .. } => "read_base",
        _ => "other_git",
    }
}

/// Per-socket ordering matches the former inline dispatcher. In particular,
/// reads cannot overtake accepted mutations and index writers never fan out.
/// Dropping the socket's reply receiver wakes an idle/backpressured worker on
/// every exit path. An active operation finishes (spawn_blocking Git cannot be
/// safely cancelled midway through restore), but queued work is then discarded.
async fn serial_git_worker<F, Fut>(
    mut requests: tokio::sync::mpsc::Receiver<QueuedGitRequest>,
    replies: tokio::sync::mpsc::Sender<(u64, GitServerMessage)>,
    mut handle: F,
) where
    F: FnMut(std::path::PathBuf, GitClientMessage) -> Fut,
    Fut: std::future::Future<Output = Vec<GitServerMessage>>,
{
    loop {
        let request = tokio::select! {
            biased;
            _ = replies.closed() => return,
            request = requests.recv() => request,
        };
        let Some((request_id, root, message)) = request else { return };
        if replies.is_closed() {
            return;
        }
        for message in handle(root, message).await {
            if replies.send((request_id, message)).await.is_err() {
                return;
            }
        }
    }
}

/// Pull the branch string out of an initial `Branch` snapshot. Used to
/// seed the poll loop so the first tick doesn't re-push an unchanged
/// branch.
pub(crate) fn initial_branch_name(msg: &GitServerMessage) -> Option<String> {
    match msg {
        GitServerMessage::Branch { name } => name.clone(),
        _ => None,
    }
}

/// Poll the workspace every 2 seconds and push `GitReply { request_id = 0 }`
/// frames whenever a status field has changed since the last tick.
///
/// Only fields whose values changed are emitted, so an idle workspace
/// produces zero traffic after the first tick. The reserved request id
/// `0` is the same channel the initial branch snapshot uses, so the JS
/// side can route everything through the existing unsolicited-push
/// branch in `TerminalPanel::serviceReply`.
pub(crate) async fn status_poll_loop(
    tx: tokio::sync::mpsc::UnboundedSender<ServiceServerMessage>,
    seed_branch: Option<String>,
    mut subscription: tokio::sync::watch::Receiver<
        Option<(std::path::PathBuf, u64, String)>,
    >,
) {
    let mut last_snapshot = None;
    let mut last_branch = seed_branch;
    let mut last_changes: Option<(u64, u64)> = None;
    let mut tick = tokio::time::interval(std::time::Duration::from_secs(2));
    // Skip the first immediate tick — the caller just queued the initial snapshot.
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    tick.tick().await;
    loop {
        tokio::select! {
            _ = tick.tick() => {},
            changed = subscription.changed() => {
                if changed.is_err() { return; }
                last_snapshot = None;
            }
        }
        let watched = subscription.borrow_and_update().clone();
        if let Some((root, request_id, token)) = watched {
            let snapshot = crate::git_snapshot::snapshot(root).await;
            if last_snapshot.as_ref() != Some(&snapshot) {
                last_snapshot = Some(snapshot.clone());
                if tx
                    .send(ServiceServerMessage::GitReply {
                        request_id,
                        message: GitServerMessage::RepoStatus { token, snapshot },
                    })
                    .is_err()
                {
                    return;
                }
            }
            continue;
        }

        // Legacy web clients still receive their two historical messages, but
        // share the same root-scoped collector as subscribed desktop clients.
        let snapshot =
            crate::git_snapshot::snapshot(files_handler::workspace_root()).await;
        let new_branch = snapshot.branch.clone();
        if new_branch != last_branch {
            last_branch = new_branch.clone();
            if tx
                .send(ServiceServerMessage::GitReply {
                    request_id: 0,
                    message: GitServerMessage::Branch { name: new_branch },
                })
                .is_err()
            {
                return;
            }
        }
        let counts = snapshot.files.iter().fold((0u64, 0u64), |(a, d), f| {
            (a + u64::from(f.additions), d + u64::from(f.deletions))
        });
        if Some(counts) != last_changes {
            last_changes = Some(counts);
            let (added, deleted) = counts;
            if tx
                .send(ServiceServerMessage::GitReply {
                    request_id: 0,
                    message: GitServerMessage::Changes { added, deleted },
                })
                .is_err()
            {
                return;
            }
        }
    }
}

pub(crate) async fn send_json<S, M>(sink: &mut S, msg: &M) -> Result<(), axum::Error>
where
    S: SinkExt<Message, Error = axum::Error> + Unpin,
    M: Serialize,
{
    let payload = serde_json::to_string(msg).map_err(|e| {
        axum::Error::new(std::io::Error::new(std::io::ErrorKind::Other, e))
    })?;
    tokio::time::timeout(
        std::time::Duration::from_secs(5),
        sink.send(Message::Text(payload)),
    )
    .await
    .map_err(|_| {
        axum::Error::new(std::io::Error::new(
            std::io::ErrorKind::TimedOut,
            "websocket send timed out",
        ))
    })?
}

/// Run the compiled-in tree-sitter grammars over `text` and map the
/// result onto the wire token vocabulary.
///
/// `None` when the file type has no grammar — the caller then sends
/// nothing and the client keeps its per-line fallback, which is better
/// than painting an empty span set over real code.
fn highlight_spans_for(
    path: &std::path::Path,
    text: &str,
) -> Option<Vec<neoism_protocol::editor::SyntaxSpan>> {
    use neoism_protocol::editor::{SyntaxSpan, SyntaxToken};
    use neoism_workspace_domain::syntax::{highlight_source, Lang, SynTok};

    let lang = Lang::from_path(&path.to_string_lossy());
    let spans = highlight_source(text, lang)?;
    Some(
        spans
            .into_iter()
            .filter(|(token, _, _)| *token != SynTok::Plain)
            .map(|(token, start, end)| SyntaxSpan {
                token: match token {
                    SynTok::Plain => SyntaxToken::Plain,
                    SynTok::Keyword => SyntaxToken::Keyword,
                    SynTok::Type => SyntaxToken::Type,
                    SynTok::String => SyntaxToken::String,
                    SynTok::Number => SyntaxToken::Number,
                    SynTok::Comment => SyntaxToken::Comment,
                    SynTok::Function => SyntaxToken::Function,
                    SynTok::Property => SyntaxToken::Property,
                    SynTok::Constructor => SyntaxToken::Constructor,
                    SynTok::Special => SyntaxToken::Special,
                    SynTok::Punct => SyntaxToken::Punct,
                },
                start: start as u32,
                end: end as u32,
            })
            .collect(),
    )
}

#[cfg(test)]
mod highlight_tests {
    use super::*;

    #[test]
    fn rust_source_yields_spans_including_a_block_comment() {
        let spans = highlight_spans_for(
            std::path::Path::new("a.rs"),
            "/* multi\n   line */\nfn main() { let s = \"x\"; }\n",
        )
        .expect("rust has a grammar");
        assert!(!spans.is_empty());
        // The whole-buffer parse is exactly what the per-line web
        // fallback cannot do: a comment that spans a newline.
        assert!(spans.iter().any(|s| s.token
            == neoism_protocol::editor::SyntaxToken::Comment
            && s.end > 9));
        assert!(spans
            .iter()
            .all(|s| s.token != neoism_protocol::editor::SyntaxToken::Plain));
    }

    #[test]
    fn unknown_file_type_has_no_grammar() {
        assert!(
            highlight_spans_for(std::path::Path::new("notes.unknownext"), "hello",)
                .is_none()
        );
    }
}

#[cfg(test)]
mod git_worker_tests {
    use super::*;
    use std::{sync::Arc, time::Duration};

    fn request(id: u64, root: &str) -> QueuedGitRequest {
        (id, root.into(), GitClientMessage::Stage { path: id.to_string() })
    }

    #[tokio::test]
    async fn slow_hosted_read_lane_does_not_block_ordinary_git() {
        let (pr_tx, pr_requests) = tokio::sync::mpsc::channel(1);
        let (git_tx, git_requests) = tokio::sync::mpsc::channel(1);
        let (replies, mut rx) = tokio::sync::mpsc::channel(4);
        let (started, mut starts) = tokio::sync::mpsc::unbounded_channel();
        let gate = Arc::new(tokio::sync::Semaphore::new(0));
        let worker_gate = gate.clone();
        let pr_worker = tokio::spawn(serial_git_worker(pr_requests, replies.clone(), move |_, _| {
            let gate = worker_gate.clone(); let started = started.clone();
            async move {
                started.send(()).unwrap();
                gate.acquire().await.unwrap().forget();
                vec![GitServerMessage::Error { message: "PR completed".into() }]
            }
        }));
        let git_worker = tokio::spawn(serial_git_worker(git_requests, replies, |_, _| async {
            vec![GitServerMessage::Branches { branches: vec!["main".into()] }]
        }));
        pr_tx.try_send((1, "/repo".into(), GitClientMessage::PullRequest {
            request: neoism_protocol::pull_request::PullRequestRequest::Read { number: 7 },
        })).unwrap();
        starts.recv().await.unwrap();
        git_tx.try_send((2, "/repo".into(), GitClientMessage::Branches)).unwrap();
        let (id, reply) = tokio::time::timeout(Duration::from_secs(1), rx.recv()).await.unwrap().unwrap();
        assert_eq!(id, 2);
        assert!(matches!(reply, GitServerMessage::Branches { .. }));
        gate.add_permits(1);
        assert_eq!(rx.recv().await.unwrap().0, 1);
        drop(pr_tx); drop(git_tx);
        pr_worker.await.unwrap(); git_worker.await.unwrap();
    }

    #[tokio::test]
    async fn fifo_is_bounded_and_preserves_captured_roots_and_reply_ids() {
        let (tx, requests) = tokio::sync::mpsc::channel(1);
        let (replies, mut rx) = tokio::sync::mpsc::channel(1);
        let (entered, mut starts) = tokio::sync::mpsc::unbounded_channel();
        let gate = Arc::new(tokio::sync::Semaphore::new(0));
        let worker_gate = gate.clone();
        let worker = tokio::spawn(serial_git_worker(requests, replies, move |root, message| {
            let entered = entered.clone();
            let gate = worker_gate.clone();
            async move {
                entered.send((root, message)).unwrap();
                gate.acquire().await.unwrap().forget();
                vec![GitServerMessage::Error { message: "test reply".into() }]
            }
        }));
        tx.try_send(request(1, "/first")).unwrap();
        let (root, message) = starts.recv().await.unwrap();
        assert_eq!(root, std::path::PathBuf::from("/first"));
        assert!(matches!(message, GitClientMessage::Stage { path } if path == "1"));
        // The worker is still blocked, but admission never waits for Git.
        tx.try_send(request(2, "/second")).unwrap();
        assert!(matches!(tx.try_send(request(3, "/third")),
            Err(tokio::sync::mpsc::error::TrySendError::Full(_))));
        assert!(starts.try_recv().is_err());
        gate.add_permits(1);
        assert_eq!(rx.recv().await.unwrap().0, 1);
        let (root, message) = starts.recv().await.unwrap();
        assert_eq!(root, std::path::PathBuf::from("/second"));
        assert!(matches!(message, GitClientMessage::Stage { path } if path == "2"));
        gate.add_permits(1);
        assert_eq!(rx.recv().await.unwrap().0, 2);
        drop(tx);
        tokio::time::timeout(Duration::from_secs(1), worker).await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn disconnect_finishes_active_operation_but_discards_queued_mutations() {
        let (tx, requests) = tokio::sync::mpsc::channel(2);
        let (replies, rx) = tokio::sync::mpsc::channel(1);
        let (entered, mut starts) = tokio::sync::mpsc::unbounded_channel();
        let gate = Arc::new(tokio::sync::Semaphore::new(0));
        let worker_gate = gate.clone();
        let worker = tokio::spawn(serial_git_worker(requests, replies, move |_, _| {
            let entered = entered.clone();
            let gate = worker_gate.clone();
            async move {
                entered.send(()).unwrap();
                gate.acquire().await.unwrap().forget();
                // Even no-reply handlers must check disconnect before next work.
                Vec::new()
            }
        }));
        tx.try_send(request(1, "/first")).unwrap();
        starts.recv().await.unwrap();
        tx.try_send(request(2, "/first")).unwrap();
        drop(rx);
        assert!(!worker.is_finished());
        gate.add_permits(1);
        tokio::time::timeout(Duration::from_secs(1), worker).await.unwrap().unwrap();
        assert!(starts.recv().await.is_none());
        assert!(tx.is_closed());
    }

    #[tokio::test]
    async fn disconnect_wakes_idle_and_reply_backpressured_workers() {
        for backpressured in [false, true] {
            let (tx, requests) = tokio::sync::mpsc::channel(1);
            let (replies, rx) = tokio::sync::mpsc::channel(1);
            let worker = tokio::spawn(serial_git_worker(requests, replies, |_, _| async {
                vec![
                    GitServerMessage::Error { message: "first".into() },
                    GitServerMessage::Error { message: "second".into() },
                ]
            }));
            if backpressured {
                tx.try_send(request(1, "/first")).unwrap();
                // Wait until the first reply fills the bounded lane; the second
                // send must wait for the receiver, not grow an unbounded queue.
                tokio::time::timeout(Duration::from_secs(1), async {
                    while rx.len() == 0 {
                        tokio::task::yield_now().await;
                    }
                }).await.unwrap();
            }
            drop(rx);
            tokio::time::timeout(Duration::from_secs(1), worker).await.unwrap().unwrap();
            assert!(tx.is_closed());
        }
    }
}

#[cfg(test)]
mod git_subscription_tests {
    use super::*;
    #[tokio::test]
    async fn subscription_replaces_root_and_token_and_only_pushes_changes() {
        use std::time::Duration;
        let first_dir = tempfile::tempdir().unwrap();
        let second_dir = tempfile::tempdir().unwrap();
        let first = std::fs::canonicalize(first_dir.path()).unwrap();
        let second = std::fs::canonicalize(second_dir.path()).unwrap();
        let _repo = git2::Repository::init(&first).unwrap();
        let _other_repo = git2::Repository::init(&second).unwrap();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let (watch, cursor) = tokio::sync::watch::channel(None);
        let task = tokio::spawn(status_poll_loop(tx, None, cursor));
        watch.send_replace(Some((first.clone(), 11, "host-a:workspace:1".into())));
        async fn next(
            rx: &mut tokio::sync::mpsc::UnboundedReceiver<ServiceServerMessage>,
        ) -> (u64, String, neoism_protocol::git::GitRepoStatus) {
            let message = tokio::time::timeout(Duration::from_secs(8), rx.recv())
                .await
                .unwrap()
                .unwrap();
            let ServiceServerMessage::GitReply {
                request_id,
                message: GitServerMessage::RepoStatus { token, snapshot },
            } = message
            else {
                panic!("wrong status plane")
            };
            (request_id, token, snapshot)
        }
        let (id, token, clean) = next(&mut rx).await;
        assert_eq!((id, token.as_str()), (11, "host-a:workspace:1"));
        assert_eq!(clean.workspace_root, first.to_string_lossy());
        assert!(
            tokio::time::timeout(Duration::from_millis(2200), rx.recv())
                .await
                .is_err(),
            "unchanged repo emitted traffic"
        );
        std::fs::write(first.join("host-edit"), "changed\n").unwrap();
        let (_, _, dirty) = next(&mut rx).await;
        assert!(dirty.files.iter().any(|f| f.path == "host-edit"));
        watch.send_replace(Some((
            second.clone(),
            12,
            "host-a:other-workspace:2".into(),
        )));
        let (id, token, other) = next(&mut rx).await;
        assert_eq!((id, token.as_str()), (12, "host-a:other-workspace:2"));
        assert_eq!(other.workspace_root, second.to_string_lossy());
        assert!(other.files.is_empty());
        // Re-subscribing to the same root with a fresh generation must still
        // send an initial reply; content equality cannot hide scope changes.
        watch.send_replace(Some((second.clone(), 13, "host-b:same-root:3".into())));
        let (id, token, _) = next(&mut rx).await;
        assert_eq!((id, token.as_str()), (13, "host-b:same-root:3"));
        task.abort();
    }
}
