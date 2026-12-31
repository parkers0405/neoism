//! HTTP/WebSocket router for the workspace daemon.
//!
//! Phase 10 adds a small number of REST routes for the pairing flow:
//!
//! * `POST /pair` — mint a short-lived pairing code (intended to be invoked
//!   by the operator on the host, i.e. bound to localhost).
//! * `POST /pair/claim` — redeem a code for a long-lived device token.
//! * `DELETE /devices/:id` — revoke a paired device. Requires the caller to
//!   present a bearer token whose `DeviceManage` permission is set.
//! * `GET /sessions` — list active devices (audit/UI surface).
//!
//! These are the *only* additions to the existing Phase 7 router; the
//! pre-existing websocket auth path (`?token=` against `NEOISM_DAEMON_TOKEN`)
//! is unchanged. We document each addition with the route comment above.

pub mod fast;
pub(crate) mod mobile_device;

use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::PathBuf as StdPathBuf;

use axum::{
    extract::{
        ws::{Message, WebSocket, WebSocketUpgrade},
        ConnectInfo, Path, Query, State,
    },
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{any, delete, get, post},
    Json, Router,
};
use futures::{SinkExt, StreamExt};
use neoism_protocol::agent::AgentServerMessage;
use neoism_protocol::config::ConfigServerMessage;
use neoism_protocol::crdt::{CrdtClientMessage, CrdtPresenceUpdate, CrdtServerMessage};
use neoism_protocol::cursor::{CursorOverlayClientMessage, CursorOverlayServerMessage};
use neoism_protocol::diagnostics::DiagnosticsServerMessage;
use neoism_protocol::editor::{EditorClientMessage, EditorServerMessage};
use neoism_protocol::files::{FilesClientMessage, FilesServerMessage};
use neoism_protocol::git::{GitClientMessage, GitServerMessage};
use neoism_protocol::pairing::{
    ActiveSession, PairClaimRequest, PairClaimResponse, PairingCodeResponse, Permission,
};
use neoism_protocol::pty::{ClientMessage, ServerMessage};
use neoism_protocol::search::{SearchClientMessage, SearchServerMessage};
use neoism_protocol::workspace::{WorkspaceClientMessage, WorkspaceServerMessage};
use serde::{Deserialize, Serialize};

use crate::agent::{self as agent_handler, AgentSession};
use crate::auth::{self, AuthService};
use crate::cloud_auth;
use crate::config_surface as config_handler;
use crate::crdt::sync::CrdtSyncHub;
use crate::files as files_handler;
use crate::git as git_handler;
use crate::handshake::{self, PairingTokenStore};
use crate::hosts::{self, PairedHost, PairedHostStore};
use crate::search::{self as search_handler, SearchRegistry};
use crate::sessions::SessionRegistry;
use crate::workspace::{
    self as workspace_handler, ConnectionWorkspace, WorkspaceManager,
};
use crate::workspace_promote::{
    self, AgentShipSummary, DemoteWorkspaceRequest, ExportSessionsRequest,
    ExportSessionsResponse, ImportSessionRequest, PortableSession, PromoteError,
    PromoteWorkspaceRequest, PromoteWorkspaceResponse, ReceiveAgentRequest,
    ReceiveAgentResponse, ReceivePayload,
};
use crate::workspace_provision::{
    self, GitWorkspaceRequest, GitWorkspaceResponse, ProvisionError,
};
use crate::workspace_snapshot::{self, ApplyReport, WorkspaceSnapshot};

fn resolve_request_workspace_root(
    workspace_root: Option<&str>,
) -> Result<StdPathBuf, String> {
    let Some(root) = workspace_root.and_then(|root| {
        let trimmed = root.trim();
        (!trimmed.is_empty()).then_some(trimmed)
    }) else {
        return Ok(files_handler::workspace_root());
    };
    let path = StdPathBuf::from(root);
    if !path.is_absolute() {
        return Err(format!("workspace_root must be absolute: {root}"));
    }
    if !path.is_dir() {
        return Err(format!("workspace_root is not a directory: {root}"));
    }
    crate::path::canonicalize(&path)
        .map_err(|err| format!("workspace_root cannot be resolved: {root}: {err}"))
}

/// Files-only exception to the existing-root policy. All other service planes
/// retain resolve_request_workspace_root's strict existing-directory contract.
async fn resolve_files_workspace_root(
    root: Option<&str>,
    message: &FilesClientMessage,
    advertised_roots: impl IntoIterator<Item = StdPathBuf>,
) -> Result<StdPathBuf, String> {
    match resolve_request_workspace_root(root) {
        Ok(root) => Ok(root),
        Err(error) => {
            files_handler::create_uncreated_notes_root(root, message, advertised_roots)
                .await?
                .ok_or(error)
        }
    }
}

#[cfg(test)]
mod notes_root_tests {
    use super::*;

    #[tokio::test]
    async fn uncreated_notes_root_first_file_and_folder() {
        for is_dir in [false, true] {
            let temporary = tempfile::tempdir().unwrap();
            let notes = temporary.path().join("Vaults").join("Default");
            let advertised = vec![notes.clone()];
            let list = FilesClientMessage::ListDir { path: String::new() };
            assert!(resolve_files_workspace_root(notes.to_str(), &list, advertised.clone()).await.is_err());
            assert!(matches!(files_handler::uncreated_notes_listing(notes.to_str(), &list, advertised.clone()),
                Some(FilesServerMessage::DirListing { entries, .. }) if entries.is_empty()));
            assert!(!notes.exists(), "browse must not create the vault");
            let name = if is_dir { "New folder" } else { "Untitled.md" };
            let create = if is_dir {
                FilesClientMessage::CreateDir { dir: String::new(), name: name.into() }
            } else {
                FilesClientMessage::CreateFile { dir: String::new(), name: name.into() }
            };
            let root = resolve_files_workspace_root(notes.to_str(), &create, advertised).await.unwrap();
            assert_eq!(root, crate::path::canonicalize(&notes).unwrap());
            let replies = files_handler::handle_with_root(&root, create).await;
            assert!(matches!(replies.as_slice(), [FilesServerMessage::FileCreated { path, is_dir: actual }] if path == name && *actual == is_dir));
            assert!(notes.join(name).exists());
            // Once materialized, the ordinary resolver/handlers own all I/O;
            // no advertised-root exception is required any more.
            let root = resolve_files_workspace_root(notes.to_str(), &list, []).await.unwrap();
            let replies = files_handler::handle_with_root(&root, list).await;
            assert!(matches!(replies.as_slice(), [FilesServerMessage::DirListing { entries, .. }] if entries.len() == 1));
            if !is_dir {
                let replies = files_handler::handle_with_root(&root, FilesClientMessage::WriteFile {
                    path: name.into(), bytes: b"hello".to_vec(),
                }).await;
                assert!(matches!(replies.as_slice(), [FilesServerMessage::FileWritten { bytes_written: 5, .. }]));
                assert_eq!(std::fs::read(notes.join(name)).unwrap(), b"hello");
            } else {
                let create = FilesClientMessage::CreateFile { dir: name.into(), name: "nested.md".into() };
                let root = resolve_files_workspace_root(notes.to_str(), &create, []).await.unwrap();
                let replies = files_handler::handle_with_root(&root, create).await;
                assert!(matches!(replies.as_slice(), [FilesServerMessage::FileCreated { is_dir: false, .. }]));
                assert!(notes.join(name).join("nested.md").is_file());
            }
        }
    }

    #[tokio::test]
    async fn uncreated_notes_root_rejects_other_io_and_escapes() {
        let temporary = tempfile::tempdir().unwrap();
        let notes = temporary.path().join("Default");
        let advertised = vec![notes.clone()];
        let create = FilesClientMessage::CreateFile { dir: String::new(), name: "Untitled.md".into() };
        let unknown = temporary.path().join("unknown");
        assert!(resolve_files_workspace_root(unknown.to_str(), &create, advertised.clone()).await.is_err());
        assert!(!unknown.exists());
        assert!(resolve_files_workspace_root(notes.join("child").to_str(), &create, advertised.clone()).await.is_err());
        assert!(resolve_files_workspace_root(notes.to_str(), &create, []).await.is_err());
        let mut denied = vec![
            FilesClientMessage::ListDir { path: "child".into() },
            FilesClientMessage::ReadFile { path: "Untitled.md".into() },
            FilesClientMessage::Stat { path: String::new() },
            FilesClientMessage::WriteFile { path: "Untitled.md".into(), bytes: vec![] },
            FilesClientMessage::Delete { path: String::new() },
            FilesClientMessage::Rename { from: "a".into(), to: "b".into() },
            FilesClientMessage::CreateFile { dir: "child".into(), name: "Untitled.md".into() },
            FilesClientMessage::CreateDir { dir: "../outside".into(), name: "folder".into() },
        ];
        for name in ["", ".", "..", "../escape", "child/note.md", "child\\note.md"] {
            denied.push(FilesClientMessage::CreateFile { dir: String::new(), name: name.into() });
            denied.push(FilesClientMessage::CreateDir { dir: String::new(), name: name.into() });
        }
        denied.push(FilesClientMessage::CreateFile {
            dir: String::new(), name: temporary.path().join("escape").to_string_lossy().into_owned(),
        });
        for message in denied {
            assert!(resolve_files_workspace_root(notes.to_str(), &message, advertised.clone()).await.is_err(), "{message:?}");
            assert!(!notes.exists(), "invalid I/O must not materialize the vault");
        }
        std::fs::write(&notes, "not a directory").unwrap();
        assert!(resolve_files_workspace_root(notes.to_str(), &create, advertised).await.is_err());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn uncreated_notes_root_rejects_dangling_symlinks() {
        let temporary = tempfile::tempdir().unwrap();
        let outside = temporary.path().join("outside");
        let link = temporary.path().join("link");
        std::os::unix::fs::symlink(&outside, &link).unwrap();
        for notes in [link.clone(), link.join("Default")] {
            let create = FilesClientMessage::CreateFile { dir: String::new(), name: "Untitled.md".into() };
            assert!(resolve_files_workspace_root(notes.to_str(), &create, [notes.clone()]).await.is_err());
            assert!(!outside.exists());
        }
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn uncreated_notes_root_matches_windows_wire_separators() {
        let temporary = tempfile::tempdir().unwrap();
        let notes = temporary.path().join("Vaults").join("Default");
        let wire_root = notes.to_str().unwrap().replace('\\', "/");
        let create = FilesClientMessage::CreateFile {
            dir: String::new(),
            name: "Untitled.md".into(),
        };
        let root = resolve_files_workspace_root(Some(&wire_root), &create, [notes.clone()])
            .await
            .unwrap();
        assert_eq!(root, crate::path::canonicalize(&notes).unwrap());
        let replies = files_handler::handle_with_root(&root, create).await;
        assert!(matches!(replies.as_slice(), [FilesServerMessage::FileCreated { is_dir: false, .. }]));
        assert!(notes.join("Untitled.md").is_file());
    }
}

/// Bundle of state passed into every handler. Cheap to clone.
///
#[derive(Clone)]
pub struct AppState {
    pub lsp_runtime: neoism_agent_server::language_server::LspRuntime,
    pub auth: AuthService,
    /// Daemon-owned PTY/session registry. Shared by every websocket so
    /// reconnecting or roaming clients see the same live sessions and
    /// retained output backlog.
    pub sessions: SessionRegistry,
    /// Cross-connection workspace registry. Shared by every WebSocket
    /// upgrade so workspace open/close/list operations see a
    /// consistent view.
    pub workspaces: WorkspaceManager,
    /// Pairing-token store consulted by the per-connection `Hello`
    /// handshake arm. When `NEOISM_REQUIRE_AUTH=1` is set, the
    /// dispatcher rejects `Hello` frames whose token does not appear
    /// in this set; with the env var unset the store is consulted but
    /// always degrades to "trust local" (legacy clients still connect).
    pub pairing_tokens: PairingTokenStore,
    /// Daemon-authoritative CRDT sync and presence hub. The hub is
    /// process-wide so every websocket sees the same buffer replicas
    /// and ephemeral peer-presence channel.
    pub crdt: CrdtSyncHub,
    /// Wave 6B: remote daemons this daemon has paired with (name →
    /// base URL + bearer). `POST /hosts/pair` writes it;
    /// `POST /workspace/promote` resolves targets through it.
    pub paired_hosts: PairedHostStore,
}

/// Re-export for embedders (the desktop's in-process daemon) that
/// need to name the router type without depending on axum directly.
pub use axum::Router as AppRouter;

/// Attach the TCP peer so extractors like `ConnectInfo<SocketAddr>` work
/// on hyper-util connections that skip `into_make_service_with_connect_info`.
pub fn attach_tcp_peer<B>(req: &mut axum::http::Request<B>, peer: SocketAddr) {
    req.extensions_mut().insert(ConnectInfo(peer));
}

pub fn router(state: AppState) -> Router {
    Router::new()
        .route("/health", get(health))
        .route("/workspace/from-git", post(workspace_from_git))
        .route("/workspace/receive", post(workspace_receive))
        .route("/workspace/docker-sandbox", post(workspace_docker_sandbox))
        .route("/workspace/receive-agent", post(workspace_receive_agent))
        .route("/workspace/promote", post(workspace_promote_route))
        .route("/workspace/demote", post(workspace_demote_route))
        // Wave 6B automated pairing: `POST /hosts/pair` claims a code minted
        // on a remote daemon's `POST /pair` and persists the granted device
        // token, so `promote { target: "<name>" }` needs no env plumbing.
        // `GET /hosts` lists pairings (tokens redacted).
        .route("/hosts/pair", post(hosts_pair))
        .route("/hosts", get(hosts_list))
        .route("/session", get(session_upgrade))
        // Phase 10 additions — see module comment for rationale.
        .route("/pair", post(pair_mint))
        .route("/pair/claim", post(pair_claim))
        .route("/devices/:id", delete(device_revoke))
        .route("/sessions", get(sessions_list))
        // Clipboard image serving. The websocket-side
        // `MaterializeClipboardImage` writes bytes to the daemon's
        // tempdir and replies with the absolute path; this route
        // exposes the same bytes over HTTP so browser frontends (no
        // shared filesystem with the daemon) can preview the paste in
        // a fresh tab via `<img src="/clipboard-image/<filename>">`.
        .route("/clipboard-image/:filename", get(clipboard_image_serve))
        // Tailscale peer discovery for the multi-workplace switcher in
        // the web frontend. Returns `{ peers: [...] }` parsed from
        // `tailscale status --json`, or an empty list when the
        // binary is missing / errors. See `crate::tailnet`.
        .route("/tailnet-peers", get(tailnet_peers))
        .route("/hosted-server-ports", get(hosted_server_ports))
        // Reverse proxy to this host's local Neoism Agent server
        // (127.0.0.1:4096). The agent-server binds loopback only, but
        // a GUEST in a shared workspace needs the HOST's chats/threads
        // and SSE event streams — this route makes them reachable over
        // the same tailnet surface as the daemon itself. Streaming
        // both ways so SSE flows live.
        .route(
            "/agent-gui/workspaces",
            post(agent_gui::agent_local_workspaces)
                .options(agent_gui::agent_share_preflight),
        )
        .route(
            "/agent-gui/share",
            post(agent_gui::agent_share).options(agent_gui::agent_share_preflight),
        )
        .route(
            "/agent-gui",
            get(agent_gui::agent_gui_root_get).head(agent_gui::agent_gui_root_get),
        )
        .route(
            "/agent-gui/",
            get(agent_gui::agent_gui_root_get).head(agent_gui::agent_gui_root_get),
        )
        .route(
            "/agent-gui/*path",
            get(agent_gui::agent_gui_asset).head(agent_gui::agent_gui_asset),
        )
        .route("/agent-workspaces", get(agent_workspaces))
        .route("/agent", any(agent_proxy_root))
        .route("/agent/", any(agent_proxy_root))
        .route(
            "/agent/workspaces/:workspace_id",
            any(agent_workspace_proxy_root),
        )
        .route(
            "/agent/workspaces/:workspace_id/",
            any(agent_workspace_proxy_root),
        )
        .route(
            "/agent/workspaces/:workspace_id/v2/plugins/dev.neoism.workflows/local-project-catalog",
            any(local_workflow_catalog_proxy).layer(axum::extract::DefaultBodyLimit::max(0)),
        )
        .route(
            "/agent/workspaces/:workspace_id/v2/plugins/dev.neoism.workflows/local-project-prompt",
            any(local_workflow_catalog_proxy).layer(axum::extract::DefaultBodyLimit::max(8192)),
        )
        .route(
            "/agent/workspaces/:workspace_id/v2/plugins/dev.neoism.workflows/local-catalog",
            any(local_workflow_catalog_proxy).layer(axum::extract::DefaultBodyLimit::max(0)),
        )
        .route(
            "/agent/workspaces/:workspace_id/v2/plugins/dev.neoism.workflows/local-prompt",
            any(local_workflow_catalog_proxy).layer(axum::extract::DefaultBodyLimit::max(8192)),
        )
        .route(
            "/agent/workspaces/:workspace_id/*path",
            any(agent_workspace_proxy)
                .layer(axum::extract::DefaultBodyLimit::max(25 * 1024 * 1024)),
        )
        .route("/agent/system/info", get(agent_system_info))
        .route("/agent/system", any(agent_system_proxy_root))
        .route("/agent/system/", any(agent_system_proxy_root))
        .route(
            "/agent/system/*path",
            any(agent_system_proxy)
                .layer(axum::extract::DefaultBodyLimit::max(25 * 1024 * 1024)),
        )
        .route("/agent/*path", any(agent_proxy))
        .fallback(web_fallback)
        .with_state(state)
}

/// Chat-only discovery. Unlike /sessions (device administration), this exposes
/// only explicitly shared workspaces, without paths, tabs, or terminal state.
async fn agent_workspaces(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if headers.get(header::AUTHORIZATION).is_none() {
        return (StatusCode::UNAUTHORIZED, "daemon credential required").into_response();
    }
    if let Err(response) = agent_proxy_principal(&state.auth, &headers, None) {
        return response;
    }
    let device = device_from_headers(&state.auth, &headers);
    let workspaces: Vec<_> = state
        .workspaces
        .list_host_workspaces(None)
        .into_iter()
        .filter(|w| {
            w.visibility == neoism_protocol::workspace::WorkspaceVisibility::Shared
        })
        .filter(|w| agent_workspace_root(&state.workspaces, &w.id).is_some())
        .filter(|w| {
            device.as_ref().is_none_or(|d| {
                d.workspace_id.as_deref().is_none_or(|bound| bound == w.id)
            })
        })
        .map(|w| serde_json::json!({ "id": w.id, "title": w.title }))
        .collect();
    Json(serde_json::json!({ "workspaces": workspaces })).into_response()
}

async fn agent_system_info(headers: HeaderMap) -> Response {
    if let Err(response) = require_system_master(&headers) {
        return response;
    }
    let home =
        match dirs::home_dir().and_then(|home| crate::path::canonicalize(&home).ok()) {
            Some(home) => home,
            None => {
                return (StatusCode::SERVICE_UNAVAILABLE, "daemon home unavailable")
                    .into_response()
            }
        };
    Json(serde_json::json!({
        "systemId": crate::workspace::machine_host_id(),
        "name": crate::workspace::machine_host_label(),
        "homeDirectory": home.to_string_lossy(),
        "capabilityVersion": neoism_agent_service_api::daemon_credential::SYSTEM_WORKFLOW_VERSION,
    })).into_response()
}

fn require_system_master(headers: &HeaderMap) -> Result<(), Response> {
    let bearer = cloud_auth::extract_bearer(headers).ok_or_else(|| {
        (StatusCode::UNAUTHORIZED, "master daemon bearer required").into_response()
    })?;
    if !cloud_auth::legacy_daemon_token_matches(&bearer) {
        return Err((
            StatusCode::FORBIDDEN,
            "system workflow requires master daemon token",
        )
            .into_response());
    }
    Ok(())
}

async fn agent_system_proxy_root(
    State(state): State<AppState>,
    method: axum::http::Method,
    headers: HeaderMap,
    query: axum::extract::RawQuery,
    body: axum::body::Bytes,
) -> Response {
    agent_proxy_inner(
        &state,
        true,
        None,
        String::new(),
        method,
        headers,
        query,
        body,
    )
    .await
}

async fn agent_system_proxy(
    State(state): State<AppState>,
    Path(path): Path<String>,
    method: axum::http::Method,
    headers: HeaderMap,
    query: axum::extract::RawQuery,
    body: axum::body::Bytes,
) -> Response {
    agent_proxy_inner(&state, true, None, path, method, headers, query, body).await
}

async fn agent_proxy_root(
    State(state): State<AppState>,
    method: axum::http::Method,
    headers: HeaderMap,
    query: axum::extract::RawQuery,
    body: axum::body::Bytes,
) -> Response {
    agent_proxy_inner(
        &state,
        false,
        None,
        String::new(),
        method,
        headers,
        query,
        body,
    )
    .await
}

async fn agent_proxy(
    State(state): State<AppState>,
    Path(path): Path<String>,
    method: axum::http::Method,
    headers: HeaderMap,
    query: axum::extract::RawQuery,
    body: axum::body::Bytes,
) -> Response {
    agent_proxy_inner(&state, false, None, path, method, headers, query, body).await
}

async fn agent_workspace_proxy_root(
    State(state): State<AppState>,
    Path(workspace_id): Path<String>,
    method: axum::http::Method,
    headers: HeaderMap,
    query: axum::extract::RawQuery,
    body: axum::body::Bytes,
) -> Response {
    agent_proxy_inner(
        &state,
        false,
        Some(workspace_id),
        String::new(),
        method,
        headers,
        query,
        body,
    )
    .await
}

async fn agent_workspace_proxy(
    State(state): State<AppState>,
    Path((workspace_id, path)): Path<(String, String)>,
    method: axum::http::Method,
    headers: HeaderMap,
    query: axum::extract::RawQuery,
    body: axum::body::Bytes,
) -> Response {
    agent_proxy_inner(
        &state,
        false,
        Some(workspace_id),
        path,
        method,
        headers,
        query,
        body,
    )
    .await
}

// Only the loopback desktop master can request a project scope. Never accept a
// directory override on the ordinary workspace endpoints or reuse their claims.
fn workflow_project(headers: &HeaderMap, body: &[u8]) -> Option<std::path::PathBuf> {
    let mut values = headers.get_all("x-neoism-workflow-project").iter();
    let path = std::str::from_utf8(values.next()?.as_bytes()).ok()?;
    let root = std::path::Path::new(path);
    if values.next().is_some() || path.len() > 4096 || !root.is_absolute() || root.parent().is_none()
        || root.components().any(|c| matches!(c, std::path::Component::ParentDir)) { return None; }
    // Agent independently requires an exact canonical root and resolves the
    // definition from its own direct, no-follow scan, not the requested path.
    if !body.is_empty() {
        let command: serde_json::Value = serde_json::from_slice(body).ok()?;
        if !matches!(command["operation"].as_str()?, "update" | "delete") { return None; }
        let source = std::path::Path::new(command["source"].as_str()?);
        let mut relative = source.strip_prefix(root).ok()?.iter();
        if !matches!(relative.next()?.to_str()?, ".neoism" | ".agent")
            || !matches!(relative.next()?.to_str()?, "workflows" | "workflow")
            || !relative.next()?.to_str()?.ends_with(".md") || relative.next().is_some() { return None; }
    }
    Some(root.to_owned())
}

#[test]
fn workflow_project_binds_only_direct_definition_edits() {
    let mut headers = HeaderMap::new();
    let key = "x-neoism-workflow-project";
    assert!(workflow_project(&headers, b"").is_none());
    headers.insert(key, "/work/team".parse().unwrap());
    let edit = br#"{"operation":"delete","source":"/work/team/.agent/workflow/other-name.md"}"#;
    assert_eq!(workflow_project(&headers, edit).unwrap(), std::path::Path::new("/work/team"));
    for source in ["/work/team2/.agent/workflow/a.md", "/work/team/.agent/workflow/../a.md", "/work/team/notes/a.md"] {
        let body = serde_json::json!({"source":source,"operation":"update"});
        assert!(workflow_project(&headers, body.to_string().as_bytes()).is_none());
    }
    assert!(workflow_project(&headers, br#"{"operation":"run","source":"/work/team/.agent/workflow/a.md"}"#).is_none());
    headers.append(key, "/work/a".parse().unwrap());
    assert!(workflow_project(&headers, edit).is_none());
}

async fn local_workflow_catalog_proxy(
    State(state): State<AppState>,
    Path(workspace_id): Path<String>,
    peer: Option<axum::Extension<ConnectInfo<std::net::SocketAddr>>>,
    method: axum::http::Method,
    headers: HeaderMap,
    axum::extract::RawQuery(query): axum::extract::RawQuery,
    axum::extract::OriginalUri(uri): axum::extract::OriginalUri,
    body: axum::body::Bytes,
) -> Response {
    use neoism_agent_service_api::daemon_credential::{DaemonCredentialClaims, LOCAL_WORKFLOW_CATALOG_PATH, LOCAL_PROMPT_WORKFLOW_PATH};
    let project = uri.path().ends_with("/local-project-catalog") || uri.path().ends_with("/local-project-prompt");
    let management = uri.path().ends_with(LOCAL_PROMPT_WORKFLOW_PATH) || uri.path().ends_with("/local-project-prompt");
    if query.is_some() || if management { method != axum::http::Method::POST || body.is_empty() }
        else { method != axum::http::Method::GET || !body.is_empty() }
    {
        return (StatusCode::BAD_REQUEST, "Invalid local workflow method, query or body").into_response();
    }
    if !peer.is_some_and(|axum::Extension(ConnectInfo(peer))| peer.ip().is_loopback())
        || headers.contains_key(header::ORIGIN)
        || cloud_auth::provision_token_configured()
        || std::env::var_os(crate::standalone::HOSTED_READINESS_NONCE_ENV).is_some()
        || std::env::var_os(crate::standalone::FAST_READINESS_NONCE_ENV).is_some()
        || std::env::var("NEOISM_FAST_SERVER").as_deref() == Ok("1")
    {
        return (StatusCode::FORBIDDEN, "Local desktop workflow catalog only").into_response();
    }
    if let Err(response) = require_system_master(&headers) { return response; }
    let Some(root) = agent_workspace_root(&state.workspaces, &workspace_id) else {
        return (StatusCode::NOT_FOUND, "unknown workspace").into_response();
    };
    let root = if project {
        let Some(project) = workflow_project(&headers, &body) else {
            return (StatusCode::BAD_REQUEST, "Invalid workflow project scope").into_response();
        };
        project
    } else { root };
    let Ok(base) = reqwest::Url::parse(&agent_handler::configured_agent_server()) else { return StatusCode::BAD_GATEWAY.into_response() };
    if !matches!(base.host_str(), Some("127.0.0.1" | "[::1]" | "localhost"))
        || !matches!(base.scheme(), "http" | "https") || base.query().is_some() || base.fragment().is_some()
        || !base.username().is_empty() || base.password().is_some()
    {
        return (StatusCode::FORBIDDEN, "Local Agent required for workflow catalog").into_response();
    }
    let base = base.as_str().trim_end_matches('/');
    crate::agent::ensure_agent_server_started(state.workspaces.clone());
    let Ok(client) = agent_handler::agent_http_client(base) else { return StatusCode::INTERNAL_SERVER_ERROR.into_response() };
    if let Err(error) = agent_handler::wait_for_configured_local_agent(client, base).await {
        return (StatusCode::SERVICE_UNAVAILABLE, error).into_response();
    }
    let Some(root) = root.to_str() else { return StatusCode::BAD_REQUEST.into_response() };
    let root_header = match axum::http::HeaderValue::from_bytes(root.as_bytes()) {
        Ok(value) => value,
        Err(_) => return StatusCode::BAD_REQUEST.into_response(),
    };
    let issue = if management { DaemonCredentialClaims::local_prompt_workflow } else { DaemonCredentialClaims::local_workflow_catalog };
    let Ok(claims) = issue(&workspace_id, root.to_owned(), time::OffsetDateTime::now_utc().unix_timestamp(), AGENT_CREDENTIAL_LIFETIME_SECS) else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    let token = match sign_agent_credential(&claims) { Ok(token) => token, Err(response) => return response };
    let upstream = if management { client.post(format!("{base}{LOCAL_PROMPT_WORKFLOW_PATH}")).header(header::CONTENT_TYPE, "application/json").body(body) }
        else { client.get(format!("{base}{LOCAL_WORKFLOW_CATALOG_PATH}")) };
    let reply = match upstream.bearer_auth(token)
        .header("x-neoism-directory", root_header).header("x-neoism-workspace-id", workspace_id)
        .header(header::ACCEPT, "application/json").send().await {
        Ok(reply) => reply,
        Err(_) => return StatusCode::BAD_GATEWAY.into_response(),
    };
    let status = reply.status();
    let content_type = reply.headers().get(header::CONTENT_TYPE).cloned();
    let mut response = (status, axum::body::Body::from_stream(reply.bytes_stream())).into_response();
    if let Some(value) = content_type { response.headers_mut().insert(header::CONTENT_TYPE, value); }
    response.headers_mut().insert(header::CACHE_CONTROL, axum::http::HeaderValue::from_static("no-store"));
    response
}

async fn agent_proxy_inner(
    state: &AppState,
    system: bool,
    workspace_id: Option<String>,
    path: String,
    method: axum::http::Method,
    headers: HeaderMap,
    axum::extract::RawQuery(query): axum::extract::RawQuery,
    body: axum::body::Bytes,
) -> Response {
    let (workspace_id, root, subject) = if system {
        // Browser redirects carry OAuth state, not the desktop's master bearer.
        // Only this exact callback reaches Agent's one-time state validator.
        if method == axum::http::Method::GET
            && body.is_empty()
            && mcp_oauth_callback_name(&path).is_some()
        {
            return proxy_mcp_oauth_callback(state, &path, query.as_deref()).await;
        }
        if let Err(response) = require_system_master(&headers) {
            return response;
        }
        if !neoism_agent_service_api::daemon_credential::system_workflow_allows(
            method.as_str(),
            &format!("/{path}"),
        ) {
            return (
                StatusCode::FORBIDDEN,
                "operation outside system workflow capability",
            )
                .into_response();
        }
        (String::new(), std::path::PathBuf::new(), String::new())
    } else {
        let Some(workspace_id) = workspace_id else {
            // Authenticate before disclosing route shape, but never fall back to
            // the process-global workspace root: that root can change underneath
            // a long-lived joined client.
            if agent_proxy_principal(&state.auth, &headers, None).is_err() {
                return (StatusCode::UNAUTHORIZED, "invalid daemon authentication")
                    .into_response();
            }
            return (
                StatusCode::BAD_REQUEST,
                "workspace-scoped Agent endpoint required",
            )
                .into_response();
        };
        // No proxy caller (including guests and trust-local clients) can invoke
        // the daemon-operator association endpoint or receive its signing subject.
        if path.trim_start_matches('/').starts_with("v2/hosting/") {
            return StatusCode::FORBIDDEN.into_response();
        }
        let root = match agent_workspace_root(&state.workspaces, &workspace_id) {
            Some(root) => root,
            None => return (StatusCode::NOT_FOUND, "unknown workspace").into_response(),
        };
        let shared = state
            .workspaces
            .get_host_workspace(&workspace_id)
            .is_some_and(|workspace| {
                workspace.visibility
                    == neoism_protocol::workspace::WorkspaceVisibility::Shared
            });
        // OAuth redirects are unauthenticated browser navigations. Only the exact
        // GET callback with a code and state may bypass the daemon bearer gate;
        // the Agent consumes the one-time state before exchanging any credentials.
        if shared
            && method == axum::http::Method::GET
            && body.is_empty()
            && mcp_oauth_callback_name(&path).is_some()
        {
            return proxy_mcp_oauth_callback(state, &path, query.as_deref()).await;
        }
        let subject = match agent_proxy_principal(
            &state.auth,
            &headers,
            Some((&workspace_id, shared)),
        ) {
            Ok(subject) => subject,
            Err(response) => return response,
        };
        (workspace_id, root, subject)
    };
    crate::agent::ensure_agent_server_started(state.workspaces.clone());
    let base = agent_handler::configured_agent_server();
    let client = match agent_handler::agent_http_client(&base) {
        Ok(client) => client,
        Err(()) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    };
    // Health probes must stay short; actual work can wait off-thread for a
    // slow cold boot rather than fail just because the socket is not up yet.
    if path != "v2/health" && path != "global/health" {
        if let Err(error) =
            agent_handler::wait_for_configured_local_agent(client, &base).await
        {
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                [(header::RETRY_AFTER, "1")],
                error,
            )
                .into_response();
        }
    }
    let mut target = if path.is_empty() {
        base
    } else {
        format!("{base}/{path}")
    };
    if let Some(query) = query {
        target.push('?');
        target.push_str(&query);
    }
    let method = match reqwest::Method::from_bytes(method.as_str().as_bytes()) {
        Ok(method) => method,
        Err(_) => return StatusCode::METHOD_NOT_ALLOWED.into_response(),
    };
    if method == reqwest::Method::POST && mcp_oauth_auth_name(&path).is_some() {
        let Some(host) = headers
            .get(header::HOST)
            .and_then(|value| value.to_str().ok())
        else {
            return (StatusCode::BAD_REQUEST, "missing OAuth callback host")
                .into_response();
        };
        let scheme = if headers
            .get("x-forwarded-proto")
            .and_then(|value| value.to_str().ok())
            == Some("https")
        {
            "https"
        } else {
            "http"
        };
        let Ok(mut url) = reqwest::Url::parse(&target) else {
            return StatusCode::BAD_REQUEST.into_response();
        };
        let callback_prefix = if system {
            "/agent/system".to_string()
        } else {
            format!("/agent/workspaces/{workspace_id}")
        };
        let Ok(callback) = reqwest::Url::parse(&format!(
            "{scheme}://{host}{callback_prefix}/{path}/callback"
        )) else {
            return StatusCode::BAD_REQUEST.into_response();
        };
        if callback.username() != ""
            || callback.password().is_some()
            || callback.query().is_some()
            || callback.fragment().is_some()
        {
            return StatusCode::BAD_REQUEST.into_response();
        }
        let params: Vec<_> = url
            .query_pairs()
            .filter(|(key, _)| key != "redirectUri")
            .map(|(key, value)| (key.into_owned(), value.into_owned()))
            .collect();
        url.set_query(None);
        url.query_pairs_mut()
            .extend_pairs(params)
            .append_pair("redirectUri", callback.as_str());
        target = url.to_string();
    }
    // Authenticate before waiting, but issue the 60-second upstream credential
    // only when forwarding: a healthy cold boot can legitimately take longer.
    let namespace = crate::agent_hosting::namespace(&workspace_id, &root);
    let credential = match if system {
        mint_system_agent_credential()
    } else {
        mint_agent_credential(
            subject,
            namespace.as_deref().unwrap_or(&workspace_id),
            &root,
        )
    } {
        Ok(credential) => credential,
        Err(response) => return response,
    };
    let mut request = client.request(method.clone(), &target);
    // The inbound bearer and all caller-controlled scope headers terminate at
    // the daemon. Agent receives only the daemon-minted, short-lived identity.
    request = request.bearer_auth(credential);
    if !system {
        request = request.header("x-neoism-directory", root.to_string_lossy().as_ref());
    }
    // Forward canonical representation negotiation and SSE resume state only;
    // hop-by-hop, Authorization, and caller scope headers stay behind.
    for name in [
        header::CONTENT_TYPE,
        header::ACCEPT,
        header::HeaderName::from_static("last-event-id"),
    ] {
        if let Some(value) = headers.get(&name) {
            request = request.header(name.clone(), value.clone());
        }
    }
    request = forward_agent_upload_headers(request, &path, &method, &headers);
    if !body.is_empty() {
        request = request.body(body);
    }
    // Bound response headers without placing a total deadline on healthy SSE.
    // Provider callbacks can wait five minutes for interactive browser sign-in,
    // then complete a bounded token exchange. Ordinary requests remain at 120s.
    match tokio::time::timeout(agent_proxy_response_timeout(&method, &path), request.send()).await
    {
        Ok(Ok(upstream)) => {
            let status = StatusCode::from_u16(upstream.status().as_u16())
                .unwrap_or(StatusCode::BAD_GATEWAY);
            let mut response_headers = HeaderMap::new();
            for name in [
                header::CONTENT_TYPE,
                header::CACHE_CONTROL,
                header::RETRY_AFTER,
            ] {
                if let Some(value) = upstream.headers().get(name.as_str()) {
                    if let Ok(value) =
                        axum::http::HeaderValue::from_bytes(value.as_bytes())
                    {
                        response_headers.insert(name, value);
                    }
                }
            }
            let stream = upstream.bytes_stream();
            let mut response = Response::new(axum::body::Body::from_stream(stream));
            *response.status_mut() = status;
            *response.headers_mut() = response_headers;
            response
        }
        Ok(Err(error)) => agent_proxy_failure(&method, !error.is_connect(), false),
        Err(_) => agent_proxy_failure(&method, true, true),
    }
}

fn agent_proxy_response_timeout(method: &reqwest::Method, path: &str) -> std::time::Duration {
    let parts: Vec<_> = path.split('/').collect();
    let provider_callback = method == reqwest::Method::POST
        && matches!(parts.as_slice(), ["v2", "providers", provider, "oauth", "callback"] if !provider.is_empty());
    std::time::Duration::from_secs(if provider_callback { 345 } else { 120 })
}

fn agent_proxy_failure(
    method: &reqwest::Method,
    delivery_unknown: bool,
    timed_out: bool,
) -> Response {
    if delivery_unknown
        && method != reqwest::Method::GET
        && method != reqwest::Method::HEAD
    {
        return (
            if timed_out { StatusCode::GATEWAY_TIMEOUT } else { StatusCode::BAD_GATEWAY },
            "Agent response unavailable; delivery outcome is unknown. Reconcile the request before retrying.",
        ).into_response();
    }
    (
        StatusCode::SERVICE_UNAVAILABLE,
        [(header::RETRY_AFTER, "1")],
        "Agent is starting or temporarily unavailable; retry shortly",
    )
        .into_response()
}

#[cfg(test)]
mod agent_proxy_failure_tests {
    use super::*;

    #[test]
    fn only_provider_oauth_callbacks_get_the_interactive_response_budget() {
        let callback = "v2/providers/openai/oauth/callback";
        assert_eq!(agent_proxy_response_timeout(&reqwest::Method::POST, callback).as_secs(), 345);
        for (method, path) in [
            (reqwest::Method::GET, callback),
            (reqwest::Method::POST, "v2/providers/openai/oauth/authorize"),
            (reqwest::Method::POST, "v2/providers//oauth/callback"),
            (reqwest::Method::POST, "v2/providers/openai/oauth/callback/extra"),
            (reqwest::Method::GET, "v2/events"),
        ] {
            assert_eq!(agent_proxy_response_timeout(&method, path).as_secs(), 120);
        }
    }

    #[test]
    fn ambiguous_mutations_never_advertise_safe_replay() {
        for method in [
            reqwest::Method::POST,
            reqwest::Method::PATCH,
            reqwest::Method::DELETE,
        ] {
            for timed_out in [false, true] {
                let response = agent_proxy_failure(&method, true, timed_out);
                assert_eq!(
                    response.status(),
                    if timed_out {
                        StatusCode::GATEWAY_TIMEOUT
                    } else {
                        StatusCode::BAD_GATEWAY
                    }
                );
                assert!(response.headers().get(header::RETRY_AFTER).is_none());
            }
            let not_delivered = agent_proxy_failure(&method, false, false);
            assert_eq!(not_delivered.status(), StatusCode::SERVICE_UNAVAILABLE);
            assert_eq!(not_delivered.headers()[header::RETRY_AFTER], "1");
        }
        for method in [reqwest::Method::GET, reqwest::Method::HEAD] {
            let response = agent_proxy_failure(&method, true, true);
            assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
            assert_eq!(response.headers()[header::RETRY_AFTER], "1");
        }
    }
}

async fn proxy_mcp_oauth_callback(
    state: &AppState,
    path: &str,
    query: Option<&str>,
) -> Response {
    let Some(callback) = mcp_oauth_callback_target(path, query) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    crate::agent::ensure_agent_server_started(state.workspaces.clone());
    let base = agent_handler::configured_agent_server();
    let Ok(client) = agent_handler::agent_http_client(&base) else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    // Do not forward credentials or caller scope. The saved attempt determines
    // the credential owner, and the existing Agent handler renders the HTML.
    match client
        .get(format!("{base}{callback}"))
        .timeout(std::time::Duration::from_secs(120))
        .send()
        .await
    {
        Ok(upstream) => {
            let status = StatusCode::from_u16(upstream.status().as_u16())
                .unwrap_or(StatusCode::BAD_GATEWAY);
            let content_type = upstream.headers().get(header::CONTENT_TYPE).cloned();
            let mut response = Response::new(axum::body::Body::from_stream(
                upstream.bytes_stream(),
            ));
            *response.status_mut() = status;
            if let Some(content_type) = content_type {
                response.headers_mut().insert(header::CONTENT_TYPE, content_type);
            }
            response
        }
        Err(_) => StatusCode::BAD_GATEWAY.into_response(),
    }
}

fn mcp_oauth_auth_name(path: &str) -> Option<&str> {
    let name = path
        .strip_prefix("v2/plugins/dev.neoism.mcp/")?
        .strip_suffix("/auth")?;
    (!name.is_empty() && !name.contains('/') && !name.contains('?')).then_some(name)
}

fn mcp_oauth_callback_name(path: &str) -> Option<&str> {
    let name = path
        .strip_prefix("v2/plugins/dev.neoism.mcp/")?
        .strip_suffix("/auth/callback")?;
    (!name.is_empty() && !name.contains('/') && !name.contains('?')).then_some(name)
}

fn mcp_oauth_callback_target(path: &str, query: Option<&str>) -> Option<String> {
    mcp_oauth_callback_name(path)?;
    let parsed =
        reqwest::Url::parse(&format!("http://localhost/{path}?{}", query?)).ok()?;
    let code = parsed
        .query_pairs()
        .find(|(key, _)| key == "code")?
        .1
        .into_owned();
    let state = parsed
        .query_pairs()
        .find(|(key, _)| key == "state")?
        .1
        .into_owned();
    if code.is_empty() || state.is_empty() {
        return None;
    }
    let mut target = reqwest::Url::parse(&format!("http://localhost/{path}")).ok()?;
    target
        .query_pairs_mut()
        .append_pair("code", &code)
        .append_pair("state", &state);
    Some(format!("{}?{}", target.path(), target.query()?))
}

fn forward_agent_upload_headers(
    mut request: reqwest::RequestBuilder,
    path: &str,
    method: &reqwest::Method,
    headers: &HeaderMap,
) -> reqwest::RequestBuilder {
    // Scope and authorization always come from the daemon-minted credential.
    if path.trim_start_matches('/') == "v2/artifacts" && *method == reqwest::Method::POST
    {
        for name in ["x-neoism-filename", "x-neoism-session-id"] {
            if let Some(value) = headers.get(name) {
                request = request.header(name, value.clone());
            }
        }
    }
    request
}

const AGENT_CREDENTIAL_LIFETIME_SECS: i64 = 60;

#[cfg(test)]
fn agent_proxy_credential(
    auth: &AuthService,
    headers: &HeaderMap,
    workspace_id: &str,
    root: &std::path::Path,
    shared: bool,
) -> Result<String, Response> {
    let subject = agent_proxy_principal(auth, headers, Some((workspace_id, shared)))?;
    let namespace = crate::agent_hosting::namespace(workspace_id, root);
    mint_agent_credential(subject, namespace.as_deref().unwrap_or(workspace_id), root)
}

fn device_from_headers(
    auth: &AuthService,
    headers: &HeaderMap,
) -> Option<crate::auth::DeviceRecord> {
    cloud_auth::extract_bearer(headers)
        .and_then(|token| auth.authenticate_bearer(&token).ok())
}

fn agent_proxy_principal(
    auth: &AuthService,
    headers: &HeaderMap,
    scoped: Option<(&str, bool)>,
) -> Result<String, Response> {
    let bearer = cloud_auth::extract_bearer(headers);
    // Match the WebSocket Hello gate: the internal daemon signing token does
    // not turn a password-free local server into a password-required one.
    if bearer.is_none()
        && headers.get(header::AUTHORIZATION).is_none()
        && !handshake::require_auth_enabled()
        && !cloud_auth::provision_token_configured()
    {
        return Ok("trust-local".to_string());
    }
    let supplied = bearer.as_deref().ok_or_else(|| {
        (StatusCode::UNAUTHORIZED, "missing daemon authentication").into_response()
    })?;

    if cloud_auth::legacy_daemon_token_matches(supplied) {
        Ok("local-operator".to_string())
    } else {
        let device = auth.authenticate_bearer(supplied).map_err(|_| {
            (StatusCode::UNAUTHORIZED, "invalid daemon authentication").into_response()
        })?;
        if let Some((workspace_id, shared)) = scoped {
            if let Some(bound) = device.workspace_id.as_deref() {
                if bound != workspace_id {
                    return Err((
                        StatusCode::FORBIDDEN,
                        "workspace is not shared with this device",
                    )
                        .into_response());
                }
                if !shared {
                    return Err((StatusCode::FORBIDDEN, "workspace is not shared")
                        .into_response());
                }
                if !device.granted_permissions.contains(&Permission::AgentUse)
                    && !device
                        .granted_permissions
                        .contains(&Permission::DeviceManage)
                {
                    return Err((StatusCode::FORBIDDEN, "device token lacks AgentUse")
                        .into_response());
                }
            }
        }
        Ok(format!("device:{}", device.device_id))
    }
}

fn agent_workspace_root(
    workspaces: &WorkspaceManager,
    workspace_id: &str,
) -> Option<std::path::PathBuf> {
    let root = workspaces
        .get_host_workspace(workspace_id)
        .and_then(|workspace| workspace.root_dir)
        .or_else(|| {
            workspaces
                .project_root_summary(workspace_id)
                .map(|workspace| workspace.path)
        })?;
    crate::path::canonicalize(&root)
        .ok()
        .filter(|root| root.is_dir())
}

pub(crate) fn mint_agent_credential(
    subject: String,
    workspace_id: &str,
    root: &std::path::Path,
) -> Result<String, Response> {
    let now = time::OffsetDateTime::now_utc().unix_timestamp();
    let claims =
        neoism_agent_service_api::daemon_credential::DaemonCredentialClaims::new(
            subject,
            workspace_id,
            format!("workspace:{workspace_id}"),
            vec![root.to_string_lossy().into_owned()],
            true,
            now,
            AGENT_CREDENTIAL_LIFETIME_SECS,
        )
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())?;
    sign_agent_credential(&claims)
}

pub(crate) fn mint_system_agent_credential() -> Result<String, Response> {
    let claims = neoism_agent_service_api::daemon_credential::DaemonCredentialClaims::system_workflow(
        time::OffsetDateTime::now_utc().unix_timestamp(), AGENT_CREDENTIAL_LIFETIME_SECS,
    ).map_err(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())?;
    sign_agent_credential(&claims)
}

pub(crate) fn mint_cabinet_credential() -> Result<String, Response> {
    let claims = neoism_agent_service_api::daemon_credential::DaemonCredentialClaims::cabinet(
        time::OffsetDateTime::now_utc().unix_timestamp(), AGENT_CREDENTIAL_LIFETIME_SECS,
    ).map_err(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())?;
    sign_agent_credential(&claims)
}

pub(crate) fn mint_local_agent_credential() -> Result<String, Response> {
    let claims = neoism_agent_service_api::daemon_credential::DaemonCredentialClaims::local_agent(
        time::OffsetDateTime::now_utc().unix_timestamp(), AGENT_CREDENTIAL_LIFETIME_SECS,
    ).map_err(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())?;
    sign_agent_credential(&claims)
}

fn sign_agent_credential(
    claims: &neoism_agent_service_api::daemon_credential::DaemonCredentialClaims,
) -> Result<String, Response> {
    // The env var is captured once at daemon startup, but the canonical
    // token file is the live trust root shared with the (possibly separate)
    // agent-server process — and it rotates when the runtime dir is
    // recreated. Prefer the current file so a signer with a stale env can
    // never mint credentials the verifier must reject.
    let signing_key = neoism_agent_service_api::daemon_credential::agent_signing_key()
        .ok_or_else(|| {
            tracing::error!(
                "cannot mint Agent credential: shared Agent signing authority unavailable"
            );
            StatusCode::SERVICE_UNAVAILABLE.into_response()
        })?;
    let credential = neoism_agent_service_api::daemon_credential::issue(
        claims,
        signing_key.as_bytes(),
    )
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())?;

    Ok(credential)
}

/// Back-compat helper for tests that don't need a real auth service.
pub fn router_from_registry(sessions: SessionRegistry) -> Router {
    let dir = auth::data_dir();
    let auth = AuthService::bootstrap(&dir).unwrap_or_else(|err| {
        tracing::error!(error = %err, "auth service bootstrap failed; pairing routes will be degraded");
        let tmp = std::env::temp_dir().join("neoism-daemon-fallback");
        AuthService::bootstrap(&tmp).expect("temp auth bootstrap")
    });
    let workspaces = WorkspaceManager::bootstrap();
    // Tests don't need to persist tokens — an in-memory store keeps
    // the env-gated `Hello` arm functional without dropping a
    // pairing-tokens file under the operator's `$HOME`.
    let pairing_tokens = PairingTokenStore::in_memory();
    router(AppState {
        lsp_runtime: neoism_agent_server::language_server::LspRuntime::new(
            neoism_agent_neoism_adapter::neoism_services(),
        ),
        auth,
        sessions,
        workspaces,
        pairing_tokens,
        crdt: CrdtSyncHub::default(),
        paired_hosts: PairedHostStore::in_memory(),
    })
}

async fn health() -> impl IntoResponse {
    (StatusCode::OK, "neoism-daemon")
}

async fn web_fallback(req: axum::http::Request<axum::body::Body>) -> Response {
    if req.uri().path() == "/agent-gui" || req.uri().path().starts_with("/agent-gui/") {
        return (
            StatusCode::NOT_FOUND,
            "neoism agent GUI is not installed on this daemon",
        )
            .into_response();
    }
    let Some(root) = crate::web::web_root() else {
        return (
            StatusCode::NOT_FOUND,
            "neoism web UI is not installed on this daemon",
        )
            .into_response();
    };
    let index = root.join("index.html");
    let mut svc = tower_http::services::ServeDir::new(root)
        .append_index_html_on_directories(true)
        .fallback(tower_http::services::ServeFile::new(index));
    match tower::ServiceExt::oneshot(&mut svc, req).await {
        Ok(response) => response.into_response(),
        Err(error) => {
            tracing::warn!(%error, "web UI serve error");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

pub(crate) mod agent_gui;
pub(crate) mod hosts_routes;
pub(crate) mod session_routes;
pub(crate) mod socket;
pub(crate) mod workspace_routes;

pub(crate) use hosts_routes::*;
pub(crate) use session_routes::*;
pub(crate) use socket::*;
pub(crate) use workspace_routes::*;

pub use hosts_routes::HostPairRequest;
pub use session_routes::PairMintRequest;
pub use workspace_routes::{
    receive_workspace_blocking, ReceiveWorkspaceRequest, ReceiveWorkspaceResponse,
};

#[cfg(test)]
mod crdt_seed_tests;

#[cfg(test)]
mod agent_proxy_auth_tests {
    use super::*;
    use std::collections::BTreeSet;
    use std::sync::Mutex;
    use tower::ServiceExt;

    static ENV_LOCK: Mutex<()> = Mutex::new(());

    #[tokio::test]
    async fn system_mcp_oauth_round_trip_preserves_callback_html_without_browser_bearer() {
        let _lock = ENV_LOCK.lock().unwrap_or_else(|error| error.into_inner());
        let _token = DaemonTokenGuard::set("mcp-callback-test-key");
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let previous_agent = std::env::var_os("NEOISM_AGENT_SERVER");
        let previous_server = std::env::var_os("NEOISM_SERVER");
        std::env::set_var("NEOISM_AGENT_SERVER", format!("http://{}", listener.local_addr().unwrap()));
        let upstream = tokio::spawn(async move {
            axum::serve(listener, Router::new()
                .route("/v2/health", get(|| async { Json(serde_json::json!({"healthy": true, "version": "test", "providerCredentialStore": "test"})) }))
                .route("/v2/plugins/dev.neoism.mcp/vercel/auth", post(|Query(query): Query<HashMap<String, String>>, headers: HeaderMap| async move {
                    assert!(headers.contains_key(header::AUTHORIZATION));
                    Json(serde_json::json!({"redirectUri": query["redirectUri"]}))
                }))
                .route("/v2/plugins/dev.neoism.mcp/vercel/auth/callback", get(|Query(query): Query<HashMap<String, String>>, headers: HeaderMap| async move {
                    assert!(!headers.contains_key(header::AUTHORIZATION));
                    assert!(!headers.contains_key("x-neoism-directory"));
                    assert_eq!(query.len(), 2);
                    assert_eq!(query["code"], "test-code");
                    assert_eq!(query["state"], "test-state");
                    axum::response::Html(neoism_agent_service_api::browser_pages::mcp_connected())
                })))
                .await.unwrap();
        });
        let temp = tempfile::tempdir().unwrap();
        let app = router(test_state(AuthService::bootstrap(temp.path()).unwrap()));
        let start = app.clone().oneshot(axum::http::Request::post(
            "/agent/system/v2/plugins/dev.neoism.mcp/vercel/auth?directory=%2Fproject&redirectUri=http%3A%2F%2Fwrong.example",
        )
            .header(header::AUTHORIZATION, "Bearer mcp-callback-test-key")
            .header(header::HOST, "127.0.0.1:7878")
            .body(axum::body::Body::empty()).unwrap()).await.unwrap();
        assert_eq!(start.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(start.into_body(), 8192).await.unwrap();
        let start: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        let callback = reqwest::Url::parse(start["redirectUri"].as_str().unwrap()).unwrap();
        assert_eq!(callback.as_str(), "http://127.0.0.1:7878/agent/system/v2/plugins/dev.neoism.mcp/vercel/auth/callback");
        let response = app.clone().oneshot(axum::http::Request::get(format!(
            "{}?code=test-code&state=test-state&directory=%2Fspoofed", callback.path(),
        )).body(axum::body::Body::empty()).unwrap()).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()[header::CONTENT_TYPE], "text/html; charset=utf-8");
        let expected_html = neoism_agent_service_api::browser_pages::mcp_connected();
        let bytes = axum::body::to_bytes(response.into_body(), expected_html.len()).await.unwrap();
        assert_eq!(bytes.as_ref(), expected_html.as_bytes());

        // Only a state-bearing GET callback is exempt from the master bearer gate.
        for (method, path, body, expected) in [
            ("GET", "/agent/system/v2/plugins/dev.neoism.mcp/vercel/auth/callback?code=test-code", "", StatusCode::BAD_REQUEST),
            ("POST", "/agent/system/v2/plugins/dev.neoism.mcp/vercel/auth/callback?code=test-code&state=test-state", "", StatusCode::UNAUTHORIZED),
            ("GET", "/agent/system/v2/plugins/dev.neoism.mcp/vercel/auth/callback?code=test-code&state=test-state", "body", StatusCode::UNAUTHORIZED),
            ("GET", "/agent/system/v2/plugins/dev.neoism.mcp/catalog?code=test-code&state=test-state", "", StatusCode::UNAUTHORIZED),
        ] {
            let response = app.clone().oneshot(axum::http::Request::builder()
                .method(method).uri(path).body(axum::body::Body::from(body)).unwrap()).await.unwrap();
            assert_eq!(response.status(), expected, "{method} {path}");
        }
        upstream.abort();
        for (key, previous) in [("NEOISM_AGENT_SERVER", previous_agent), ("NEOISM_SERVER", previous_server)] {
            match previous {
                Some(value) => std::env::set_var(key, value),
                None => std::env::remove_var(key),
            }
        }
    }

    #[tokio::test]
    async fn system_proxy_master_only_even_with_spoofed_scope_and_denies_global_routes() {
        let _lock = ENV_LOCK.lock().unwrap();
        let previous = std::env::var_os("NEOISM_DAEMON_TOKEN");
        std::env::set_var("NEOISM_DAEMON_TOKEN", "system-proxy-master-test");
        let dir =
            std::env::temp_dir().join(format!("system-proxy-{}", uuid::Uuid::new_v4()));
        let auth = AuthService::bootstrap(&dir).unwrap();
        let device = auth.registry.issue("paired", BTreeSet::new()).unwrap();
        let visitor = auth
            .registry
            .issue_for_workspace(
                "visitor",
                BTreeSet::from([Permission::AgentUse]),
                Some("workspace-a".into()),
            )
            .unwrap();
        for token in [
            None,
            Some(device.raw_token.as_str()),
            Some(visitor.raw_token.as_str()),
            Some("neoism-daemon-v1.forged.signature"),
        ] {
            let mut headers = HeaderMap::new();
            if let Some(token) = token {
                headers.insert(
                    header::AUTHORIZATION,
                    format!("Bearer {token}").parse().unwrap(),
                );
            }
            headers.insert("x-neoism-tenant-id", "local".parse().unwrap());
            headers.insert("x-neoism-subject", "local-operator".parse().unwrap());
            headers.insert("x-neoism-directory", "/".parse().unwrap());
            assert!(require_system_master(&headers).is_err());
            assert!(agent_system_info(headers).await.status().is_client_error());
        }
        let mut master = HeaderMap::new();
        master.insert(
            header::AUTHORIZATION,
            "Bearer system-proxy-master-test".parse().unwrap(),
        );
        assert!(require_system_master(&master).is_ok());
        let info = agent_system_info(master.clone()).await;
        assert_eq!(info.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(info.into_body(), 8192).await.unwrap();
        let info: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(info["capabilityVersion"], 1);
        assert_eq!(info["systemId"], crate::workspace::machine_host_id());
        assert_eq!(
            info["homeDirectory"],
            crate::path::canonicalize(&dirs::home_dir().unwrap())
                .unwrap()
                .to_string_lossy()
                .as_ref()
        );
        assert_eq!(info.as_object().unwrap().len(), 4);
        let app = router_from_registry(SessionRegistry::shared());
        // Installation MCP is an explicitly allowed system workflow, but only
        // the master bearer may reach it (never paired or workspace visitors).
        assert!(neoism_agent_service_api::daemon_credential::system_workflow_allows(
            "GET", "/v2/plugins/dev.neoism.mcp/catalog",
        ));
        assert!(neoism_agent_service_api::daemon_credential::system_workflow_allows("POST", "/v2/neo/session"));
        for token in [None, Some(device.raw_token.as_str()), Some(visitor.raw_token.as_str()), Some("neoism-daemon-v1.forged.signature")] {
            let expected = if token.is_some() { StatusCode::FORBIDDEN } else { StatusCode::UNAUTHORIZED };
            let mut request = axum::http::Request::get("/agent/system/v2/plugins/dev.neoism.mcp/catalog")
                .header("x-neoism-tenant-id", "local")
                .header("x-neoism-subject", "local-operator")
                .header("x-neoism-directory", "/");
            if let Some(token) = token { request = request.header(header::AUTHORIZATION, format!("Bearer {token}")); }
            assert_eq!(app.clone().oneshot(request.body(axum::body::Body::empty()).unwrap()).await.unwrap().status(), expected);
            let mut request = axum::http::Request::post("/agent/system/v2/neo/session");
            if let Some(token) = token { request = request.header(header::AUTHORIZATION, format!("Bearer {token}")); }
            assert_eq!(app.clone().oneshot(request.body(axum::body::Body::empty()).unwrap()).await.unwrap().status(), expected);
        }
        for (method, path) in [
            ("GET", "/agent/system/v2/config"),
            ("GET", "/agent/system/v2/management/agents"),
            ("GET", "/agent/system/v2/providers/openai/auth"),
            ("POST", "/agent/system/v2/providers/openai/oauth/authorize"),
            ("POST", "/agent/system/v2/hosting/associate"),
            ("GET", "/agent/system/v2/plugins/dev.neoism.other/catalog"),
        ] {
            let req = axum::http::Request::builder()
                .method(method)
                .uri(path)
                .header(header::AUTHORIZATION, "Bearer system-proxy-master-test")
                .body(axum::body::Body::empty())
                .unwrap();
            assert_eq!(
                app.clone().oneshot(req).await.unwrap().status(),
                StatusCode::FORBIDDEN,
                "{path}"
            );
        }
        match previous {
            Some(value) => std::env::set_var("NEOISM_DAEMON_TOKEN", value),
            None => std::env::remove_var("NEOISM_DAEMON_TOKEN"),
        }
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn only_state_bearing_mcp_browser_callbacks_can_reach_agent_without_bearer() {
        let path = "v2/plugins/dev.neoism.mcp/github/auth/callback";
        assert_eq!(mcp_oauth_callback_name(path), Some("github"));
        assert_eq!(
            mcp_oauth_callback_target(
                path,
                Some("code=a%2Bb&state=nonce&directory=%2Fprivate")
            ),
            Some(format!("/{path}?code=a%2Bb&state=nonce")),
        );
        assert!(mcp_oauth_callback_target(path, Some("code=abc")).is_none());
        assert!(mcp_oauth_callback_target(path, Some("code=abc&state=")).is_none());
        assert!(mcp_oauth_callback_target(
            "v2/plugins/dev.neoism.mcp/github/auth",
            Some("code=abc&state=nonce")
        )
        .is_none());
        assert!(mcp_oauth_callback_name(
            "v2/plugins/dev.neoism.mcp/github/tools/auth/callback"
        )
        .is_none());
    }

    struct AuthPolicyGuard {
        require_auth: Option<std::ffi::OsString>,
        provision_token: Option<std::ffi::OsString>,
    }

    impl AuthPolicyGuard {
        // Call while holding ENV_LOCK; a signing key alone does not enable auth.
        fn set(required: bool) -> Self {
            let previous = Self {
                require_auth: std::env::var_os("NEOISM_REQUIRE_AUTH"),
                provision_token: std::env::var_os("NEOISM_CLOUD_PROVISION_TOKEN"),
            };
            std::env::set_var(
                "NEOISM_REQUIRE_AUTH",
                if required { "1" } else { "0" },
            );
            std::env::remove_var("NEOISM_CLOUD_PROVISION_TOKEN");
            previous
        }
    }

    impl Drop for AuthPolicyGuard {
        fn drop(&mut self) {
            for (key, previous) in [
                ("NEOISM_REQUIRE_AUTH", self.require_auth.take()),
                ("NEOISM_CLOUD_PROVISION_TOKEN", self.provision_token.take()),
            ] {
                match previous {
                    Some(value) => std::env::set_var(key, value),
                    None => std::env::remove_var(key),
                }
            }
        }
    }

    struct DaemonTokenGuard(Option<String>);

    impl DaemonTokenGuard {
        fn set(token: &str) -> Self {
            let previous = std::env::var("NEOISM_DAEMON_TOKEN").ok();
            std::env::set_var("NEOISM_DAEMON_TOKEN", token);
            Self(previous)
        }
    }

    impl Drop for DaemonTokenGuard {
        fn drop(&mut self) {
            match self.0.take() {
                Some(value) => std::env::set_var("NEOISM_DAEMON_TOKEN", value),
                None => std::env::remove_var("NEOISM_DAEMON_TOKEN"),
            }
        }
    }

    fn test_state(auth: AuthService) -> AppState {
        AppState {
            lsp_runtime: neoism_agent_server::language_server::LspRuntime::new(
                neoism_agent_neoism_adapter::neoism_services(),
            ),
            auth,
            sessions: SessionRegistry::shared(),
            workspaces: WorkspaceManager::bootstrap(),
            pairing_tokens: PairingTokenStore::in_memory(),
            crdt: CrdtSyncHub::default(),
            paired_hosts: PairedHostStore::in_memory(),
        }
    }

    #[test]
    fn proxy_forwards_upload_metadata_only_for_artifact_posts() {
        let client = reqwest::Client::new();
        let mut headers = HeaderMap::new();
        headers.insert("x-neoism-filename", "scan.pdf".parse().unwrap());
        headers.insert("x-neoism-session-id", "session-123".parse().unwrap());
        headers.insert("x-neoism-directory", "/private".parse().unwrap());
        headers.insert(header::AUTHORIZATION, "Bearer phone".parse().unwrap());
        for (path, method, expected) in [
            ("v2/artifacts", reqwest::Method::POST, true),
            ("v2/artifacts", reqwest::Method::GET, false),
            ("v2/sessions", reqwest::Method::POST, false),
        ] {
            let request = forward_agent_upload_headers(
                client.request(method.clone(), "http://127.0.0.1/v2/artifacts"),
                path,
                &method,
                &headers,
            )
            .build()
            .unwrap();
            assert_eq!(
                request.headers().contains_key("x-neoism-filename"),
                expected
            );
            assert_eq!(
                request.headers().contains_key("x-neoism-session-id"),
                expected
            );
            assert!(!request.headers().contains_key("x-neoism-directory"));
            assert!(!request.headers().contains_key(header::AUTHORIZATION));
        }
    }

    #[test]
    fn internal_daemon_token_does_not_require_password_for_joined_agent() {
        let _lock = ENV_LOCK.lock().unwrap_or_else(|error| error.into_inner());
        let _policy = AuthPolicyGuard::set(false);
        let _token = DaemonTokenGuard::set("internal-signing-key");
        let temp = tempfile::tempdir().unwrap();
        let auth = AuthService::bootstrap(temp.path()).unwrap();
        let headers = HeaderMap::new();
        assert_eq!(
            agent_proxy_principal(&auth, &headers, Some(("joined-workspace", false)))
                .unwrap(),
            "trust-local"
        );
        let mut invalid = HeaderMap::new();
        invalid.insert(header::AUTHORIZATION, "Bearer invalid".parse().unwrap());
        assert!(agent_proxy_principal(
            &auth,
            &invalid,
            Some(("joined-workspace", false))
        )
        .is_err());
    }

    #[tokio::test]
    async fn chat_discovery_requires_auth_and_only_returns_shared_workspace_labels() {
        let temp = tempfile::tempdir().unwrap();
        let auth = AuthService::bootstrap(temp.path()).unwrap();
        let issued = auth.registry.issue("chat guest", BTreeSet::new()).unwrap();
        let state = test_state(auth);
        for id in ["shared-chat", "private-chat"] {
            let root = temp.path().join(id);
            std::fs::create_dir_all(&root).unwrap();
            state.workspaces.create_host_workspace(
                "test-host".into(),
                Some(id.into()),
                Some(id.into()),
                Some(root),
            );
        }
        state.workspaces.set_host_workspace_visibility(
            "shared-chat",
            neoism_protocol::workspace::WorkspaceVisibility::Shared,
        );
        let app = router(state);
        for bearer in [None, Some("invalid")] {
            let mut request = axum::http::Request::get("/agent-workspaces");
            if let Some(bearer) = bearer {
                request =
                    request.header(header::AUTHORIZATION, format!("Bearer {bearer}"));
            }
            let response = app
                .clone()
                .oneshot(request.body(axum::body::Body::empty()).unwrap())
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        }
        let response = app
            .oneshot(
                axum::http::Request::get("/agent-workspaces")
                    .header(
                        header::AUTHORIZATION,
                        format!("Bearer {}", issued.raw_token),
                    )
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(response.into_body(), 65536)
            .await
            .unwrap();
        let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(
            body,
            serde_json::json!({ "workspaces": [{ "id": "shared-chat", "title": "shared-chat" }] })
        );
    }

    #[tokio::test]
    async fn local_agent_home_lists_real_private_workspaces_only_for_operator() {
        let temp = tempfile::tempdir().unwrap();
        let state = test_state(AuthService::bootstrap(temp.path()).unwrap());
        state.workspaces.create_host_workspace(
            "test-host".into(),
            Some("home-workspace".into()),
            Some("Home project".into()),
            Some(temp.path().to_path_buf()),
        );
        let app = router(state);
        for (peer, origin, expected) in [
            ("127.0.0.1:9", "http://127.0.0.1:5174", StatusCode::OK),
            (
                "100.64.0.9:9",
                "http://127.0.0.1:5174",
                StatusCode::FORBIDDEN,
            ),
            (
                "127.0.0.1:9",
                "http://127.0.0.1:8080",
                StatusCode::FORBIDDEN,
            ),
        ] {
            let mut request = axum::http::Request::post("/agent-gui/workspaces")
                .header(header::ORIGIN, origin)
                .body(axum::body::Body::empty())
                .unwrap();
            request
                .extensions_mut()
                .insert(ConnectInfo(peer.parse::<std::net::SocketAddr>().unwrap()));
            let response = app.clone().oneshot(request).await.unwrap();
            assert_eq!(response.status(), expected);
            if expected == StatusCode::OK {
                assert_eq!(
                    response.headers()[header::ACCESS_CONTROL_ALLOW_ORIGIN],
                    origin
                );
                assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
                let body = axum::body::to_bytes(response.into_body(), 65536)
                    .await
                    .unwrap();
                let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
                assert_eq!(value["workspaces"][0]["id"], "home-workspace");
                assert_eq!(
                    value["workspaces"][0]["directory"],
                    temp.path().to_string_lossy().as_ref()
                );
                assert_eq!(value["workspaces"][0]["shared"], false);
            }
        }
    }

    #[tokio::test]
    async fn phone_share_is_operator_local_and_serves_rewritten_agent_gui() {
        let _lock = ENV_LOCK.lock().unwrap_or_else(|error| error.into_inner());
        let _token = DaemonTokenGuard::set("phone-share-test-key");
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let agent_url = format!("http://{}", listener.local_addr().unwrap());
        let previous_agent = std::env::var("NEOISM_AGENT_SERVER").ok();
        let previous_server = std::env::var("NEOISM_SERVER").ok();
        std::env::set_var("NEOISM_AGENT_SERVER", &agent_url);
        let upstream = tokio::spawn(async move {
            axum::serve(listener, Router::new().route("/v2/hosting/associate", post(|| async {
                Json(serde_json::json!({"workspaceId": "phone-test-namespace"}))
            })).route("/v2/health", get(|| async { Json(serde_json::json!({"healthy": true, "version": "test", "providerCredentialStore": "test"})) })))
                .await.unwrap();
        });
        let temp = tempfile::tempdir().unwrap();
        let gui = temp.path().join("gui");
        std::fs::create_dir_all(gui.join("assets")).unwrap();
        std::fs::write(
            gui.join("index.html"),
            r#"<!doctype html><head></head><script src="./assets/app.js"></script>"#,
        )
        .unwrap();
        std::fs::write(gui.join("assets/app.js"), "export default 1;").unwrap();
        let previous = std::env::var("NEOISM_AGENT_GUI_ROOT").ok();
        std::env::set_var("NEOISM_AGENT_GUI_ROOT", &gui);
        let previous_host = std::env::var("NEOISM_HOST_URL").ok();
        std::env::set_var("NEOISM_HOST_URL", "ws://100.64.0.7:7878/session");
        let auth = AuthService::bootstrap(temp.path()).unwrap();
        let state = test_state(auth);
        let root = temp.path().join("ws");
        std::fs::create_dir_all(&root).unwrap();
        state.workspaces.create_host_workspace(
            "test-host".into(),
            Some("ws-1".into()),
            Some("ws-1".into()),
            Some(root),
        );
        let app = router(state);
        let remote = app
            .clone()
            .oneshot(
                axum::http::Request::post("/agent-gui/share")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(axum::body::Body::from(r#"{"workspace_id":"ws-1"}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(remote.status(), StatusCode::FORBIDDEN);
        let mut foreign = axum::http::Request::post("/agent-gui/share")
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::ORIGIN, "http://127.0.0.1:8080")
            .body(axum::body::Body::from(
                r#"{"workspace_id":"ws-1","share_workspace":true}"#,
            ))
            .unwrap();
        foreign.extensions_mut().insert(ConnectInfo(
            "127.0.0.1:9".parse::<std::net::SocketAddr>().unwrap(),
        ));
        let foreign = app.clone().oneshot(foreign).await.unwrap();
        assert_eq!(foreign.status(), StatusCode::FORBIDDEN);
        let mut missing_origin = axum::http::Request::post("/agent-gui/share")
            .header(header::CONTENT_TYPE, "application/json")
            .body(axum::body::Body::from(
                r#"{"workspace_id":"ws-1","share_workspace":true}"#,
            ))
            .unwrap();
        missing_origin.extensions_mut().insert(ConnectInfo(
            "127.0.0.1:9".parse::<std::net::SocketAddr>().unwrap(),
        ));
        let missing_origin = app.clone().oneshot(missing_origin).await.unwrap();
        assert_eq!(missing_origin.status(), StatusCode::FORBIDDEN);
        let mut local = axum::http::Request::post("/agent-gui/share")
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::ORIGIN, "http://127.0.0.1:5174")
            .body(axum::body::Body::from(
                r#"{"workspace_id":"ws-1","session_id":"chat-9","share_workspace":true}"#,
            ))
            .unwrap();
        local.extensions_mut().insert(ConnectInfo(
            "127.0.0.1:9".parse::<std::net::SocketAddr>().unwrap(),
        ));
        let shared = app.clone().oneshot(local).await.unwrap();
        assert_eq!(shared.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(shared.into_body(), 65536)
            .await
            .unwrap();
        let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["status"], "ready");
        assert_eq!(
            crate::agent_hosting::namespace("ws-1", &temp.path().join("ws")).as_deref(),
            Some("phone-test-namespace")
        );
        let url = body["url"].as_str().unwrap();
        assert!(url.contains("/agent-gui/?"));
        assert!(url.contains("pair="));
        assert!(!url.contains("token="));
        assert!(body["qr_svg"].as_str().unwrap().contains("<svg"));
        let asset = app
            .clone()
            .oneshot(
                axum::http::Request::get("/agent-gui/?pair=ABCD2345&workspace=ws-1")
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(asset.status(), StatusCode::OK);
        assert_eq!(asset.headers()["x-neoism-agent-gui"], "1");
        let html = String::from_utf8(
            axum::body::to_bytes(asset.into_body(), 65536)
                .await
                .unwrap()
                .to_vec(),
        )
        .unwrap();
        assert!(
            html.contains("./assets/app.js") || html.contains("src=\"./assets/app.js\"")
        );
        assert!(html.contains("__NEOISM_PAIR__"));
        assert!(!html.contains("src=\"/assets/app.js\""));
        assert!(!html.contains("/agent-gui/assets/app.js"));
        match previous {
            Some(value) => std::env::set_var("NEOISM_AGENT_GUI_ROOT", value),
            None => std::env::remove_var("NEOISM_AGENT_GUI_ROOT"),
        }
        upstream.abort();
        for (key, previous) in [
            ("NEOISM_AGENT_SERVER", previous_agent),
            ("NEOISM_SERVER", previous_server),
        ] {
            match previous {
                Some(value) => std::env::set_var(key, value),
                None => std::env::remove_var(key),
            }
        }
        match previous_host {
            Some(value) => std::env::set_var("NEOISM_HOST_URL", value),
            None => std::env::remove_var("NEOISM_HOST_URL"),
        }
    }

    #[tokio::test]
    async fn native_daemon_does_not_auto_host_browser_uis() {
        let _lock = ENV_LOCK.lock().unwrap_or_else(|error| error.into_inner());
        let _policy = AuthPolicyGuard::set(true);
        let _token = DaemonTokenGuard::set("daemon-test-key");
        let previous_web = std::env::var_os("NEOISM_WEB_ROOT");
        let previous_gui = std::env::var_os("NEOISM_AGENT_GUI_ROOT");
        std::env::remove_var("NEOISM_WEB_ROOT");
        std::env::remove_var("NEOISM_AGENT_GUI_ROOT");
        let temp = tempfile::tempdir().unwrap();
        let app = router(test_state(AuthService::bootstrap(temp.path()).unwrap()));
        for path in [
            "/", "/index.html", "/assets/app.js", "/web/app/manifest.json",
            "/agent-gui/", "/agent-gui/assets/app.js",
        ] {
            let response = app
                .clone()
                .oneshot(
                    axum::http::Request::get(path)
                        .body(axum::body::Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::NOT_FOUND, "{path}");
        }
        assert!(crate::web::candidate_web_roots().is_empty());
        assert!(crate::web::candidate_agent_gui_roots().is_empty());
        // Health and authenticated proxy APIs still exist. A plain HTTP
        // request to the WebSocket route is rejected as a bad upgrade, not 404.
        for (path, expected) in [
            ("/health", StatusCode::OK),
            ("/agent/v2/sessions", StatusCode::UNAUTHORIZED),
            ("/session", StatusCode::BAD_REQUEST),
        ] {
            let response = app
                .clone()
                .oneshot(
                    axum::http::Request::get(path)
                        .body(axum::body::Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), expected, "{path}");
        }
        for (key, previous) in [
            ("NEOISM_WEB_ROOT", previous_web),
            ("NEOISM_AGENT_GUI_ROOT", previous_gui),
        ] {
            if let Some(value) = previous {
                std::env::set_var(key, value);
            }
        }
    }

    #[tokio::test]
    async fn every_agent_proxy_route_rejects_an_unauthenticated_request() {
        let _lock = ENV_LOCK.lock().unwrap_or_else(|error| error.into_inner());
        let _policy = AuthPolicyGuard::set(true);
        let _token = DaemonTokenGuard::set("daemon-test-key");
        let temp = tempfile::tempdir().unwrap();
        let app = router(test_state(AuthService::bootstrap(temp.path()).unwrap()));
        for path in ["/agent", "/agent/", "/agent/v2/sessions"] {
            let response = app
                .clone()
                .oneshot(
                    axum::http::Request::get(path)
                        .body(axum::body::Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::UNAUTHORIZED, "{path}");
        }
    }

    #[tokio::test]
    async fn hosting_association_is_never_available_through_workspace_proxy() {
        let temp = tempfile::tempdir().unwrap();
        let app = router(test_state(AuthService::bootstrap(temp.path()).unwrap()));
        let response = app
            .oneshot(
                axum::http::Request::post("/agent/workspaces/any/v2/hosting/associate")
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
    }

    #[test]
    fn agent_proxy_denies_unauthenticated_and_mints_scoped_identities() {
        let _lock = ENV_LOCK.lock().unwrap_or_else(|error| error.into_inner());
        let _policy = AuthPolicyGuard::set(true);
        let _token = DaemonTokenGuard::set("daemon-test-key");
        let temp = tempfile::tempdir().unwrap();
        // Minting prefers the canonical on-disk token; point the runtime
        // dir at this test's sandbox so the machine's real token file
        // cannot shadow the env key under test.
        let prev_runtime = std::env::var_os("XDG_RUNTIME_DIR");
        std::env::set_var("XDG_RUNTIME_DIR", temp.path());
        struct RestoreRuntime(Option<std::ffi::OsString>);
        impl Drop for RestoreRuntime {
            fn drop(&mut self) {
                match self.0.take() {
                    Some(value) => std::env::set_var("XDG_RUNTIME_DIR", value),
                    None => std::env::remove_var("XDG_RUNTIME_DIR"),
                }
            }
        }
        let _restore = RestoreRuntime(prev_runtime);
        let auth = AuthService::bootstrap(temp.path()).unwrap();

        let root = temp.path();
        let denied =
            agent_proxy_credential(&auth, &HeaderMap::new(), "workspace-a", root, false)
                .unwrap_err();
        assert_eq!(denied.status(), StatusCode::UNAUTHORIZED);

        let mut local_headers = HeaderMap::new();
        local_headers.insert(
            header::AUTHORIZATION,
            "Bearer daemon-test-key".parse().unwrap(),
        );
        let local =
            agent_proxy_credential(&auth, &local_headers, "workspace-a", root, false)
                .unwrap();
        let now = time::OffsetDateTime::now_utc().unix_timestamp();
        let local = neoism_agent_service_api::daemon_credential::verify(
            &local,
            b"daemon-test-key",
            now,
        )
        .unwrap();
        assert_eq!(local.tenant_id, "workspace:workspace-a");
        assert_eq!(local.workspace_id.as_deref(), Some("workspace-a"));
        assert!(local.hosted);
        assert_eq!(local.directory_prefixes, vec![root.to_string_lossy()]);

        let issued = auth.registry.issue("paired", BTreeSet::new()).unwrap();
        let mut paired_headers = HeaderMap::new();
        paired_headers.insert(
            header::AUTHORIZATION,
            format!("Bearer {}", issued.raw_token).parse().unwrap(),
        );
        let paired =
            agent_proxy_credential(&auth, &paired_headers, "workspace-a", root, false)
                .unwrap();
        let paired = neoism_agent_service_api::daemon_credential::verify(
            &paired,
            b"daemon-test-key",
            now,
        )
        .unwrap();
        assert_eq!(paired.tenant_id, "workspace:workspace-a");
        assert_ne!(paired.subject, local.subject);
        assert!(paired.hosted);
        assert_eq!(paired.directory_prefixes.len(), 1);

        let second = auth
            .registry
            .issue("second guest", BTreeSet::new())
            .unwrap();
        let mut second_headers = HeaderMap::new();
        second_headers.insert(
            header::AUTHORIZATION,
            format!("Bearer {}", second.raw_token).parse().unwrap(),
        );
        let second =
            agent_proxy_credential(&auth, &second_headers, "workspace-a", root, false)
                .unwrap();
        let second = neoism_agent_service_api::daemon_credential::verify(
            &second,
            b"daemon-test-key",
            now,
        )
        .unwrap();
        assert_eq!(second.tenant_id, paired.tenant_id);
        assert_ne!(second.subject, paired.subject);

        let other =
            agent_proxy_credential(&auth, &local_headers, "workspace-b", root, false)
                .unwrap();
        let other = neoism_agent_service_api::daemon_credential::verify(
            &other,
            b"daemon-test-key",
            now,
        )
        .unwrap();
        assert_ne!(other.tenant_id, paired.tenant_id);

        let phone = auth
            .registry
            .issue_for_workspace(
                "phone",
                BTreeSet::from([Permission::AgentUse]),
                Some("workspace-a".into()),
            )
            .unwrap();
        let mut phone_headers = HeaderMap::new();
        phone_headers.insert(
            header::AUTHORIZATION,
            format!("Bearer {}", phone.raw_token).parse().unwrap(),
        );
        agent_proxy_credential(&auth, &phone_headers, "workspace-a", root, true).unwrap();
        let denied =
            agent_proxy_credential(&auth, &phone_headers, "workspace-b", root, true)
                .unwrap_err();
        assert_eq!(denied.status(), StatusCode::FORBIDDEN);
        let private =
            agent_proxy_credential(&auth, &phone_headers, "workspace-a", root, false)
                .unwrap_err();
        assert_eq!(private.status(), StatusCode::FORBIDDEN);
    }
}
