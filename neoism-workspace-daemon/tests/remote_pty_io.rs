//! Wave 2D — Remote PTY input/output verify (closes G2 of
//! WORK_FROM_ANYWHERE.md: "Deep-verify remote PTY input/output after
//! ControlWorkspace").
//!
//! Proves end-to-end that two *independent* websocket clients attached
//! to the same daemon `/session` endpoint share ONE live PTY — i.e. the
//! daemon's multi-subscriber broadcast really fans a single PTY's
//! input/output across every connected socket. This is the property the
//! whole "thin client / one daemon brain" architecture rests on: a
//! phone and a laptop dialed into the same home host must see the same
//! shell, not two private ones.
//!
//! What this asserts beyond a single-socket roundtrip
//! (`pty_smoke.rs`) and the broadcast smoke
//! (`workspace_ws_integration::pty_registry_is_shared_across_websocket_clients_with_backlog`):
//!
//!   1. **Shared session id, not per-socket.** Client B never sends a
//!      `CreatePty`. It only ever learns of, and addresses, the session
//!      id that client A created. The daemon's registry is process-wide
//!      (`SessionRegistry::shared()`), so the id is meaningful across
//!      sockets. We additionally assert B never receives a *different*
//!      session id (no socket-private session is silently minted).
//!   2. **Backlog replay on late join.** B connects *after* A has
//!      already produced output; the daemon replays the retained
//!      backlog for the existing session (`registry.backlog_messages()`
//!      is sent to every fresh socket before the live stream), so a
//!      roaming/reconnecting client catches up.
//!   3. **Bidirectional live fan-out.** Input written by B is echoed to
//!      A, AND input written by A is echoed to B — both directions of
//!      the broadcast, on the *same* session id, after both sockets are
//!      already open.
//!
//! Protocol gotchas worth recording (learned from `src/server.rs`):
//!
//!   * Live PTY output remains **bare** top-level `ServerMessage` JSON so
//!     every attached client can observe it. Control requests may use the
//!     correlated `{ "Pty": { request_id, message } }` envelope; their
//!     direct response is `{ "PtyReply": { request_id, message } }` and is
//!     sent only to the requester. Bare PTY requests remain supported for
//!     older clients.
//!   * Output is correlated to a session id only via the `session_id`
//!     field carried *inside* each `PtyOutput` / `PtyCreated` /
//!     `PtyClosed` frame. There is no per-socket multiplexing: every
//!     socket's `output_rx` is a clone of the one registry-wide
//!     `broadcast::Receiver<ServerMessage>`, so every socket sees every
//!     session's frames and must filter by `session_id` itself.
//!   * On connect the daemon eagerly pushes an unsolicited
//!     `GitReply { request_id: 0 }` branch snapshot (and, with no agent
//!     key, an `AgentReply { Disabled }`). Those are not PTY frames, so
//!     our `recv_pty_*` skip-loops drop them.
//!
//! Harness modelled on `daemon_token_smoke.rs` / `workspace_ws_integration.rs`:
//! ephemeral `127.0.0.1:0` listener, `tokio-tungstenite` client, per-test
//! temp dirs, and an `EnvGuard` that restores process-global env vars on
//! Drop. Unix-gated because it spawns a real PTY.

use std::net::SocketAddr;
use std::sync::Mutex;
use std::time::Duration;

use futures::{SinkExt, StreamExt};
use neoism_protocol::pty::{
    ClientMessage as PtyClientMessage, ServerMessage as PtyServerMessage,
};
use neoism_workspace_daemon::auth::AuthService;
use neoism_workspace_daemon::handshake::PairingTokenStore;
use neoism_workspace_daemon::server::{self, AppState};
use neoism_workspace_daemon::workspace::WorkspaceManager;
use tempfile::TempDir;
use tokio::net::TcpListener;
use tokio::task::JoinHandle;
use tokio_tungstenite::{
    connect_async, tungstenite::Message, MaybeTlsStream, WebSocketStream,
};

// ---------------------------------------------------------------------
// Env hygiene — every var these tests touch is a process-global. We
// serialise through one lock and restore on Drop (same pattern as the
// sibling integration tests so they can't race each other).
// ---------------------------------------------------------------------

static ENV_LOCK: Mutex<()> = Mutex::new(());

struct EnvGuard<'a> {
    _g: std::sync::MutexGuard<'a, ()>,
    prev: Vec<(&'static str, Option<String>)>,
}

impl<'a> EnvGuard<'a> {
    fn new(vars: &[(&'static str, Option<&str>)]) -> Self {
        let g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut prev = Vec::with_capacity(vars.len());
        for (key, value) in vars {
            prev.push((*key, std::env::var(key).ok()));
            match value {
                Some(v) => std::env::set_var(key, v),
                None => std::env::remove_var(key),
            }
        }
        Self { _g: g, prev }
    }
}

impl Drop for EnvGuard<'_> {
    fn drop(&mut self) {
        for (key, value) in &self.prev {
            match value {
                Some(v) => std::env::set_var(key, v),
                None => std::env::remove_var(key),
            }
        }
    }
}

// ---------------------------------------------------------------------
// Websocket client helpers (PTY-only — these tests never touch the
// service envelope, so we keep the parse surface tiny).
// ---------------------------------------------------------------------

type WsClient = WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>;

/// Connect a fresh, unauthenticated websocket to `/session`. The daemon
/// is run trust-local in these tests (`NEOISM_REQUIRE_AUTH` unset), so
/// no token is presented.
async fn connect_client(addr: SocketAddr) -> WsClient {
    let url = format!("ws://{addr}/session");
    let (stream, _resp) = connect_async(&url).await.expect("websocket upgrade");
    stream
}

/// Send a bare PTY `ClientMessage` (no service envelope).
async fn send_pty(ws: &mut WsClient, message: &PtyClientMessage) {
    let payload = serde_json::to_string(message).expect("serialize pty message");
    ws.send(Message::Text(payload))
        .await
        .expect("send pty websocket frame");
}

/// Send a requester-correlated PTY control message. Desktop clients use this
/// for session creation so two sockets cannot race over an unowned global
/// `PtyCreated` broadcast.
async fn send_correlated_pty(
    ws: &mut WsClient,
    request_id: u64,
    message: &PtyClientMessage,
) {
    let payload = serde_json::json!({
        "Pty": {
            "request_id": request_id,
            "message": message,
        }
    });
    ws.send(Message::Text(payload.to_string()))
        .await
        .expect("send correlated pty websocket frame");
}

/// Skip unsolicited pushes and live output until the matching correlated PTY
/// reply arrives.
async fn recv_correlated_pty_reply(
    ws: &mut WsClient,
    expected_request_id: u64,
    timeout: Duration,
) -> Option<PtyServerMessage> {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        let remaining = deadline
            .checked_duration_since(tokio::time::Instant::now())
            .unwrap_or(Duration::ZERO);
        if remaining.is_zero() {
            return None;
        }
        let frame = tokio::time::timeout(remaining, ws.next()).await.ok()??;
        let text = match frame {
            Ok(Message::Text(text)) => text,
            Ok(Message::Binary(bytes)) => String::from_utf8_lossy(&bytes).into_owned(),
            Ok(Message::Ping(_)) | Ok(Message::Pong(_)) => continue,
            Ok(Message::Close(_)) | Ok(Message::Frame(_)) | Err(_) => return None,
        };
        let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) else {
            continue;
        };
        let Some(reply) = value.get("PtyReply") else {
            continue;
        };
        if reply.get("request_id").and_then(serde_json::Value::as_u64)
            != Some(expected_request_id)
        {
            continue;
        }
        return serde_json::from_value(reply.get("message")?.clone()).ok();
    }
}

/// Read the next frame that parses as a bare PTY `ServerMessage`,
/// skipping ping/pong and any non-PTY daemon push (the on-connect
/// `GitReply` branch snapshot, `AgentReply { Disabled }`, etc.).
async fn recv_pty_timeout(
    ws: &mut WsClient,
    timeout: Duration,
) -> Option<PtyServerMessage> {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        let remaining = deadline
            .checked_duration_since(tokio::time::Instant::now())
            .unwrap_or(Duration::from_millis(0));
        if remaining.is_zero() {
            return None;
        }
        let frame = tokio::time::timeout(remaining, ws.next()).await.ok()??;
        let text = match frame {
            Ok(Message::Text(t)) => t,
            Ok(Message::Binary(b)) => String::from_utf8_lossy(&b).into_owned(),
            Ok(Message::Ping(_)) | Ok(Message::Pong(_)) => continue,
            Ok(Message::Close(_)) | Ok(Message::Frame(_)) => return None,
            Err(_) => return None,
        };
        match serde_json::from_str::<PtyServerMessage>(&text) {
            Ok(message) => return Some(message),
            // Not a PTY frame (a service-enveloped push) — skip it.
            Err(_) => continue,
        }
    }
}

/// Wait for a `PtyCreated`, returning its session id. Returns `None`
/// if no `PtyCreated` arrives in `timeout`.
async fn recv_pty_created(ws: &mut WsClient, timeout: Duration) -> Option<String> {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        let remaining = deadline
            .checked_duration_since(tokio::time::Instant::now())
            .unwrap_or(Duration::from_millis(0));
        if remaining.is_zero() {
            return None;
        }
        if let PtyServerMessage::PtyCreated { session_id, .. } =
            recv_pty_timeout(ws, remaining).await?
        {
            return Some(session_id);
        }
    }
}

/// Accumulate `PtyOutput` bytes for `session_id` until `needle` appears
/// in the running buffer (or `timeout` elapses). Returns the
/// accumulated bytes on success.
///
/// Critically, this ALSO asserts the broadcast's session correlation:
/// if any `PtyOutput` arrives carrying a *different* session id, the
/// test fails — there must be exactly one shared session, never a
/// socket-private one.
async fn recv_marker_for_session(
    ws: &mut WsClient,
    session_id: &str,
    needle: &[u8],
    timeout: Duration,
) -> Option<Vec<u8>> {
    let deadline = tokio::time::Instant::now() + timeout;
    let mut accumulated = Vec::new();
    loop {
        let remaining = deadline
            .checked_duration_since(tokio::time::Instant::now())
            .unwrap_or(Duration::from_millis(0));
        if remaining.is_zero() {
            return None;
        }
        match recv_pty_timeout(ws, remaining).await? {
            PtyServerMessage::PtyOutput {
                session_id: got_id,
                bytes,
                ..
            } => {
                assert_eq!(
                    got_id, session_id,
                    "PtyOutput must carry the one shared session id; a different \
                     id means a socket-private session was minted, breaking the \
                     'one live PTY across clients' guarantee"
                );
                accumulated.extend_from_slice(&bytes);
                if !needle.is_empty()
                    && accumulated.windows(needle.len()).any(|w| w == needle)
                {
                    return Some(accumulated);
                }
            }
            // `PtyCreated` for the same session can be replayed in
            // backlog to a late joiner — assert it is still the shared
            // id. Closed/Error frames are not what we accumulate here.
            PtyServerMessage::PtyCreated {
                session_id: got_id, ..
            } => {
                assert_eq!(
                    got_id, session_id,
                    "a fresh socket must only ever see the shared session id in \
                    replayed backlog, never a new socket-private one"
                );
            }
            PtyServerMessage::SessionCwd {
                session_id: got_id, ..
            }
            | PtyServerMessage::TerminalCompletions {
                session_id: got_id, ..
            }
            | PtyServerMessage::SessionProgram {
                session_id: got_id, ..
            }
            | PtyServerMessage::TerminalDirectoryChanged {
                session_id: got_id, ..
            }
            | PtyServerMessage::TerminalDirectoryChangeFailed {
                session_id: got_id, ..
            } => {
                assert_eq!(
                    got_id, session_id,
                    "terminal metadata events must carry the same shared session id as PTY output"
                );
            }
            PtyServerMessage::Ack
            | PtyServerMessage::HarnessStatuses { .. }
            | PtyServerMessage::PtyClosed { .. }
            | PtyServerMessage::Error { .. } => {}
        }
    }
}

/// Best-effort close.
async fn close(mut ws: WsClient) {
    let _ = ws.close(None).await;
    let _ = ws.next().await;
}

// ---------------------------------------------------------------------
// Daemon harness — fresh temp dirs per test, ephemeral port, shared
// `SessionRegistry` (the production wiring: every socket subscribes to
// the same registry-wide broadcast).
// ---------------------------------------------------------------------

struct Daemon {
    addr: SocketAddr,
    task: Option<JoinHandle<()>>,
    _config_dir: TempDir,
    _data_dir: TempDir,
    _registry_dir: TempDir,
}

impl Daemon {
    async fn spawn() -> Self {
        let config_dir = TempDir::new().expect("pairing config tempdir");
        let data_dir = TempDir::new().expect("auth data tempdir");
        let registry_dir = TempDir::new().expect("registry tempdir");
        let registry_file = registry_dir.path().join("workspaces.json");

        std::env::set_var("NEOISM_CONFIG_DIR", config_dir.path());
        std::env::set_var("NEOISM_DAEMON_DATA_DIR", data_dir.path());
        std::env::set_var("NEOISM_WORKSPACE_REGISTRY", &registry_file);

        let auth = AuthService::bootstrap(data_dir.path()).expect("auth bootstrap");
        let workspaces = WorkspaceManager::bootstrap();
        let pairing_tokens = PairingTokenStore::in_memory();

        let app = server::router(AppState {
            lsp_runtime: neoism_agent_server::language_server::LspRuntime::new(
                neoism_agent_neoism_adapter::neoism_services(),
            ),
            auth,
            // The production-shared registry: one broadcast channel +
            // backlog for the whole daemon. This is the wiring under
            // test — a per-socket registry would make B blind to A.
            sessions: neoism_workspace_daemon::sessions::SessionRegistry::shared(),
            workspaces,
            pairing_tokens,
            crdt: neoism_workspace_daemon::crdt::sync::CrdtSyncHub::default(),
            paired_hosts: neoism_workspace_daemon::hosts::PairedHostStore::in_memory(),
        });

        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind ephemeral port");
        let addr = listener.local_addr().expect("local addr");
        let task = tokio::spawn(async move {
            let _ = axum::serve(
                listener,
                app.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await;
        });

        Daemon {
            addr,
            task: Some(task),
            _config_dir: config_dir,
            _data_dir: data_dir,
            _registry_dir: registry_dir,
        }
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}

// ---------------------------------------------------------------------
// The tests
// ---------------------------------------------------------------------

#[cfg(unix)]
#[test]
fn slow_terminal_completion_never_blocks_socket_input_close_or_disconnect() {
    // The full router starts long-lived spawn_blocking notes/file watchers.
    // Bound only runtime shutdown, not the test assertions or worker cleanup.
    let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(4).enable_all().build().unwrap();
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| runtime.block_on(async {
    let _g = EnvGuard::new(&[
        ("NEOISM_REQUIRE_AUTH", None), ("NEOISM_DAEMON_TOKEN", None),
        ("NEOISM_CONFIG_DIR", None), ("NEOISM_DAEMON_DATA_DIR", None),
        ("NEOISM_WORKSPACE_REGISTRY", None),
    ]);
    let daemon = Daemon::spawn().await;
    let root = tempfile::tempdir().unwrap();
    let pid_file = root.path().join("socket-worker-pid");
    struct Cleanup(Vec<String>);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            for session_id in &self.0 {
                neoism_workspace_daemon::sessions::SessionRegistry::shared().handle(PtyClientMessage::ClosePty { session_id: session_id.clone() });
            }
        }
    }
    async fn prompt(ws: &mut WsClient, id: &str) -> String {
        let mut output = String::new();
        tokio::time::timeout(Duration::from_secs(8), async {
            loop {
                if let Some(PtyServerMessage::PtyOutput { session_id, bytes, .. }) = recv_pty_timeout(ws, Duration::from_secs(8)).await {
                    assert_eq!(session_id,id); output.push_str(&String::from_utf8_lossy(&bytes));
                    if output.contains("neoism-control;") && output.contains(";B\x07") { break; }
                }
            }
        }).await.unwrap_or_else(|_|panic!("missing host prompt: {output:?}"));
        while let Some(PtyServerMessage::PtyOutput { bytes, .. }) = recv_pty_timeout(ws, Duration::from_millis(30)).await {
            output.push_str(&String::from_utf8_lossy(&bytes));
        }
        output
    }
    async fn worker_pid(path: &std::path::Path) -> i32 {
        tokio::time::timeout(Duration::from_millis(1000), async {
            loop {
                if let Ok(text) = tokio::fs::read_to_string(path).await {
                    if let Ok(pid) = text.trim().parse() { break pid; }
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        }).await.expect("real slow native completer must have started")
    }
    async fn reaped(pid: i32) {
        tokio::time::timeout(Duration::from_millis(1000), async {
            loop {
                if unsafe { libc::kill(pid, 0) } == -1 && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH) { break; }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        }).await.expect("cancelled/disconnected native worker must be killed and reaped");
    }
    let mut cleanup = Cleanup(vec![]);
    let mut client = connect_client(daemon.addr).await;
    let create = PtyClientMessage::CreatePty { cwd: Some(root.path().to_string_lossy().into_owned()), cols: 100, rows: 24, shell: Some("/bin/bash".into()), shell_args: None, presentation: None };
    let setup = "stty -echo; _neo_socket_slow() { printf '%s\\n' \"$$\" > socket-worker-pid; sleep 30; }; complete -F _neo_socket_slow neosocketslow\n";
    let slow = |id: &str| PtyClientMessage::CompleteTerminal { session_id: id.into(), line: "neosocketslow ".into(), cursor: 14 };
    send_correlated_pty(&mut client, 9900, &create).await;
    let id = match recv_correlated_pty_reply(&mut client, 9900, Duration::from_secs(5)).await.unwrap() {
        PtyServerMessage::PtyCreated { session_id, .. } => session_id, other => panic!("{other:?}"),
    };
    cleanup.0.push(id.clone()); prompt(&mut client,&id).await;
    send_pty(&mut client,&PtyClientMessage::PtyInput { session_id:id.clone(), bytes:setup.as_bytes().to_vec() }).await;
    prompt(&mut client,&id).await;
    send_correlated_pty(&mut client, 9901, &slow(&id)).await;
    let pid = worker_pid(&pid_file).await;
    // Multiple edits must supersede, not queue seconds of work on stream.next.
    for request in 9910..9922 { send_correlated_pty(&mut client, request, &slow(&id)).await; }
    let start = tokio::time::Instant::now();
    send_correlated_pty(&mut client, 9930, &PtyClientMessage::PtyInput { session_id:id.clone(), bytes:b"printf 'SOCKET_FAST_INPUT\\n'\n".to_vec() }).await;
    assert!(matches!(recv_correlated_pty_reply(&mut client, 9930, Duration::from_millis(500)).await, Some(PtyServerMessage::Ack)), "PtyInput blocked behind native completion");
    assert!(start.elapsed() < Duration::from_millis(500));
    eprintln!("completion flood: input acknowledged in {:?}", start.elapsed());
    assert!(prompt(&mut client,&id).await.contains("SOCKET_FAST_INPUT"));
    reaped(pid).await;
    let _ = std::fs::remove_file(&pid_file);
    // Exercise the legacy bare receive branch as well as correlated requests.
    send_pty(&mut client,&slow(&id)).await;
    let pid = worker_pid(&pid_file).await;
    send_correlated_pty(&mut client, 9940, &PtyClientMessage::ClosePty { session_id:id.clone() }).await;
    assert!(matches!(recv_correlated_pty_reply(&mut client, 9940, Duration::from_millis(500)).await, Some(PtyServerMessage::PtyClosed { .. })), "ClosePty blocked behind bare native completion");
    eprintln!("bare completion: close acknowledged without waiting for worker");
    reaped(pid).await;
    let _ = std::fs::remove_file(&pid_file);
    send_correlated_pty(&mut client, 9950, &create).await;
    let id = match recv_correlated_pty_reply(&mut client, 9950, Duration::from_secs(5)).await.unwrap() {
        PtyServerMessage::PtyCreated { session_id, .. } => session_id, other => panic!("{other:?}"),
    };
    cleanup.0.push(id.clone()); prompt(&mut client,&id).await;
    send_pty(&mut client,&PtyClientMessage::PtyInput { session_id:id.clone(), bytes:setup.as_bytes().to_vec() }).await;
    prompt(&mut client,&id).await;
    send_correlated_pty(&mut client, 9960, &slow(&id)).await;
    let pid = worker_pid(&pid_file).await;
    drop(client); // EOF must abort the JoinSet without waiting for 1.2s timeout.
    reaped(pid).await;
    eprintln!("disconnected completion worker killed and reaped");
    })));
    runtime.shutdown_timeout(Duration::from_secs(1));
    if let Err(panic) = outcome { std::panic::resume_unwind(panic); }
}

/// Creating a PTY is a requester-owned transaction. Before request ids were
/// carried across the wire, `PtyCreated` was broadcast globally and desktop
/// clients assigned it to whichever pending route happened to be first. Two
/// simultaneous users could consequently type into each other's shells.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn correlated_create_is_acknowledged_only_to_requester() {
    let _g = EnvGuard::new(&[
        ("NEOISM_REQUIRE_AUTH", None),
        ("NEOISM_DAEMON_TOKEN", None),
        ("SHELL", Some("/bin/sh")),
    ]);
    let daemon = Daemon::spawn().await;
    let mut client_a = connect_client(daemon.addr).await;
    let mut client_b = connect_client(daemon.addr).await;

    const REQUEST_ID: u64 = 7_031;
    send_correlated_pty(
        &mut client_a,
        REQUEST_ID,
        &PtyClientMessage::CreatePty {
            shell_args: None,
            presentation: None,
            cwd: None,
            cols: 80,
            rows: 24,
            shell: Some("/bin/sh".into()),
        },
    )
    .await;

    let reply =
        recv_correlated_pty_reply(&mut client_a, REQUEST_ID, Duration::from_secs(5))
            .await
            .expect("requester receives its correlated PTY creation reply");
    let session_id = match reply {
        PtyServerMessage::PtyCreated { session_id, .. } => session_id,
        other => panic!("expected PtyCreated reply, got {other:?}"),
    };

    const RESIZE_REQUEST_ID: u64 = REQUEST_ID + 1;
    send_correlated_pty(
        &mut client_a,
        RESIZE_REQUEST_ID,
        &PtyClientMessage::Resize {
            session_id: session_id.clone(),
            cols: 96,
            rows: 30,
        },
    )
    .await;
    assert!(matches!(
        recv_correlated_pty_reply(
            &mut client_a,
            RESIZE_REQUEST_ID,
            Duration::from_secs(5)
        )
        .await,
        Some(PtyServerMessage::Ack)
    ));

    // The other already-connected socket may see live shell output, but it
    // must never receive a creation event it could mistake for its own.
    let deadline = tokio::time::Instant::now() + Duration::from_millis(350);
    while let Some(remaining) =
        deadline.checked_duration_since(tokio::time::Instant::now())
    {
        if remaining.is_zero() {
            break;
        }
        let Some(message) = recv_pty_timeout(&mut client_b, remaining).await else {
            break;
        };
        assert!(
            !matches!(message, PtyServerMessage::PtyCreated { .. }),
            "a PTY creation acknowledgment leaked to a non-requesting client"
        );
    }

    send_pty(&mut client_a, &PtyClientMessage::ClosePty { session_id }).await;
    close(client_a).await;
    close(client_b).await;
}

/// Verify execution, not PTY echo, and replay the disconnected suffix only.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn multiplayer_ls_reconnect_replays_only_missing_output() {
    let _g = EnvGuard::new(&[
        ("NEOISM_REQUIRE_AUTH", None),
        ("NEOISM_DAEMON_TOKEN", None),
        ("SHELL", Some("/bin/sh")),
    ]);
    let directory = tempfile::tempdir().unwrap();
    let filename = "multiplayer_actual_ls_file_73ac";
    std::fs::write(directory.path().join(filename), b"fixture").unwrap();
    let daemon = Daemon::spawn().await;
    let mut host = connect_client(daemon.addr).await;
    send_pty(
        &mut host,
        &PtyClientMessage::CreatePty {
            shell_args: None,
            presentation: None,
            cwd: Some(directory.path().to_string_lossy().into_owned()),
            cols: 100,
            rows: 24,
            shell: Some("/bin/sh".into()),
        },
    )
    .await;
    let session_id = recv_pty_created(&mut host, Duration::from_secs(5))
        .await
        .unwrap();
    let mut guest = connect_client(daemon.addr).await;
    send_pty(
        &mut guest,
        &PtyClientMessage::AttachPty {
            session_id: session_id.clone(),
            cursor: None,
        },
    )
    .await;
    // Neither the filename nor the literal OSC completion appears in input.
    send_pty(
        &mut host,
        &PtyClientMessage::PtyInput {
            session_id: session_id.clone(),
            bytes: b"stty -echo; ls; printf '\\033]133;D;0\\007'\n".to_vec(),
        },
    )
    .await;
    let host_output = recv_marker_for_session(
        &mut host,
        &session_id,
        b"\x1b]133;D;0\x07",
        Duration::from_secs(8),
    )
    .await
    .expect("host receives command completion");
    assert!(host_output
        .windows(filename.len())
        .any(|w| w == filename.as_bytes()));
    let mut cursor = 0;
    let mut guest_output = Vec::new();
    tokio::time::timeout(Duration::from_secs(8), async {
        loop {
            if let Some(PtyServerMessage::PtyOutput {
                session_id: received,
                bytes,
                offset,
            }) = recv_pty_timeout(&mut guest, Duration::from_secs(5)).await
            {
                assert_eq!(received, session_id);
                let offset = offset.expect("new daemon supplies output cursor");
                cursor = offset + bytes.len() as u64;
                guest_output.extend(bytes);
                if guest_output.windows(10).any(|w| w == b"\x1b]133;D;0\x07") {
                    break;
                }
            }
        }
    })
    .await
    .expect("guest receives same execution completion");
    assert!(guest_output
        .windows(filename.len())
        .any(|w| w == filename.as_bytes()));
    close(guest).await;
    send_pty(
        &mut host,
        &PtyClientMessage::PtyInput {
            session_id: session_id.clone(),
            bytes: b"printf x >> execution-count; ls; printf '\\033]133;D;0\\007'\n"
                .to_vec(),
        },
    )
    .await;
    recv_marker_for_session(
        &mut host,
        &session_id,
        b"\x1b]133;D;0\x07",
        Duration::from_secs(8),
    )
    .await
    .expect("host continues while guest disconnected");
    let mut guest = connect_client(daemon.addr).await;
    send_pty(
        &mut guest,
        &PtyClientMessage::AttachPty {
            session_id: session_id.clone(),
            cursor: Some(cursor),
        },
    )
    .await;
    let replay = tokio::time::timeout(Duration::from_secs(8), async {
        loop {
            if let Some(PtyServerMessage::PtyOutput { bytes, offset, .. }) =
                recv_pty_timeout(&mut guest, Duration::from_secs(5)).await
            {
                assert_eq!(offset, Some(cursor), "reconnect must not replay old bytes");
                break bytes;
            }
        }
    })
    .await
    .expect("guest receives missing suffix");
    assert!(replay
        .windows(filename.len())
        .any(|w| w == filename.as_bytes()));
    assert_eq!(
        std::fs::read(directory.path().join("execution-count")).unwrap(),
        b"x"
    );
    send_pty(&mut host, &PtyClientMessage::ClosePty { session_id }).await;
    close(host).await;
    close(guest).await;
}

/// Two independent websocket clients, one daemon, one live PTY.
///
/// Flow (each step is a separate assertion the architecture must
/// satisfy):
///
///   A1. Client A connects and creates a PTY (`CreatePty`), capturing
///       the daemon-minted `session_id`.
///   A2. Client A writes input that deterministically echoes a marker;
///       A sees `PtyOutput` for `session_id` containing it.
///   B1. Client B connects afterwards and explicitly attaches to A's PTY,
///       receiving only that session's retained backlog
///       (`session_id`), proving the session is daemon-owned and shared.
///   B2. Client B writes input addressed to A's `session_id`; client A
///       sees the resulting output (B -> A live fan-out).
///   A3. Client A writes a fresh input; client B sees the output
///       (A -> B live fan-out) — full bidirectional broadcast on the
///       single shared session.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_clients_share_one_live_pty_bidirectional() {
    // Trust-local websocket: no auth gate, no daemon token. We only
    // need to exercise the PTY broadcast spine here.
    let _g = EnvGuard::new(&[
        ("NEOISM_REQUIRE_AUTH", None),
        ("NEOISM_DAEMON_TOKEN", None),
        // Pin the shell so `CreatePty { shell: None }` fallbacks don't
        // pick an exotic login shell that mangles our marker echo.
        ("SHELL", Some("/bin/sh")),
    ]);
    let daemon = Daemon::spawn().await;

    // --- A1: client A creates the PTY ---------------------------------
    let mut client_a = connect_client(daemon.addr).await;
    send_pty(
        &mut client_a,
        &PtyClientMessage::CreatePty {
            shell_args: None,
            presentation: None,
            cwd: None,
            cols: 80,
            rows: 24,
            shell: Some("/bin/sh".into()),
        },
    )
    .await;
    let session_id = recv_pty_created(&mut client_a, Duration::from_secs(5))
        .await
        .expect("client A receives PtyCreated with a session id");
    assert!(
        !session_id.is_empty(),
        "daemon must mint a non-empty session id"
    );

    // --- A2: A drives deterministic output ----------------------------
    const BACKLOG_MARKER: &[u8] = b"REMOTE_PTY_BACKLOG_4f1c";
    send_pty(
        &mut client_a,
        &PtyClientMessage::PtyInput {
            session_id: session_id.clone(),
            bytes: b"printf REMOTE_PTY_BACKLOG_4f1c\\n\n".to_vec(),
        },
    )
    .await;
    recv_marker_for_session(
        &mut client_a,
        &session_id,
        BACKLOG_MARKER,
        Duration::from_secs(8),
    )
    .await
    .expect("client A sees its own PTY output for the shared session");

    // --- B1: late-joining client B inherits the shared session --------
    // B connects only NOW, after output already exists. A per-socket
    // registry would hand B an empty world; explicit attach to the
    // daemon-owned session replays its retained output without subscribing B
    // to unrelated terminal traffic.
    let mut client_b = connect_client(daemon.addr).await;
    send_pty(
        &mut client_b,
        &PtyClientMessage::AttachPty {
            session_id: session_id.clone(),
            cursor: None,
        },
    )
    .await;
    recv_marker_for_session(
        &mut client_b,
        &session_id,
        BACKLOG_MARKER,
        Duration::from_secs(8),
    )
    .await
    .expect("client B receives the existing session's backlog (shared, not per-socket)");

    // --- B2: B -> A live fan-out --------------------------------------
    // Input written by B, addressed to A's session id, must echo to A.
    const B_TO_A_MARKER: &[u8] = b"REMOTE_PTY_B_TO_A_9ad2";
    send_pty(
        &mut client_b,
        &PtyClientMessage::PtyInput {
            session_id: session_id.clone(),
            bytes: b"printf REMOTE_PTY_B_TO_A_9ad2\\n\n".to_vec(),
        },
    )
    .await;
    recv_marker_for_session(
        &mut client_a,
        &session_id,
        B_TO_A_MARKER,
        Duration::from_secs(8),
    )
    .await
    .expect("client A sees output produced by input client B wrote (B -> A broadcast)");

    // --- A3: A -> B live fan-out --------------------------------------
    // Symmetric direction, both sockets already open: A writes, B sees.
    const A_TO_B_MARKER: &[u8] = b"REMOTE_PTY_A_TO_B_c073";
    send_pty(
        &mut client_a,
        &PtyClientMessage::PtyInput {
            session_id: session_id.clone(),
            bytes: b"printf REMOTE_PTY_A_TO_B_c073\\n\n".to_vec(),
        },
    )
    .await;
    recv_marker_for_session(
        &mut client_b,
        &session_id,
        A_TO_B_MARKER,
        Duration::from_secs(8),
    )
    .await
    .expect("client B sees output produced by input client A wrote (A -> B broadcast)");

    // Tidy up: close the shared PTY, then both sockets.
    send_pty(
        &mut client_a,
        &PtyClientMessage::ClosePty {
            session_id: session_id.clone(),
        },
    )
    .await;
    close(client_a).await;
    close(client_b).await;
}
