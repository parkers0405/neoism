//! Daemon-side agent proxy.
//!
//! Two layers live here:
//!
//! 1. The original **direct Claude proxy** that POSTs to
//!    `https://api.anthropic.com/v1/messages` with `stream=true`,
//!    parses SSE `data:` lines, and forwards each event as an
//!    [`AgentServerMessage`]. This is preserved verbatim so the web
//!    frontend keeps working in the no-agent-server / no-API-key
//!    fallback path.
//! 2. The **agent-server proxy** that forwards every new
//!    [`AgentClientMessage`] variant (session lifecycle, prompts,
//!    permissions, edits, config, catalogs, maintenance) to the
//!    embedded `neoism-agent-server` HTTP API on
//!    `http://127.0.0.1:4096` and translates its SSE event stream
//!    into typed [`AgentServerMessage`] variants. This mirrors the
//!    desktop pane's `neoism::agent::api` + `updates` pipeline but
//!    runs inside the daemon so the web chrome can drive the full
//!    Claude-Code-style runtime over the WebSocket.
//!
//! API-key gating only applies to layer 1 — the agent-server brings
//! its own auth/provider story, so layer-2 envelopes pass through
//! even when `NEOISM_AGENT_API_KEY` is unset.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::OnceLock;
use std::time::Duration;

use neoism_protocol::agent::{
    AgentClientMessage, AgentInfo, AgentServerMessage, Attachment, CompactionPhase,
    ContentKind, HistoryMessage, ModelInfo, NoticeLevel,
    PermissionDecision, ProviderInfo, Role, SkillInfo, StreamingState, SubagentStatus,
    ThreadSummary, TodoItem, ToolStatus, Usage,
};
use parking_lot::Mutex;
use serde::Deserialize;
use serde_json::{json, Value};
pub mod reply_queue;
use reply_queue::AgentReplySender;
use tokio::task::JoinHandle;

/// Anthropic streaming endpoint (layer 1 — direct proxy).
const ANTHROPIC_URL: &str = "https://api.anthropic.com/v1/messages";
/// Anthropic API version pin (matches their docs as of 2026-Q2).
const ANTHROPIC_VERSION: &str = "2023-06-01";
/// Default per-request output budget. Conservative; the model can
/// always end the turn earlier with `end_turn`.
const DEFAULT_MAX_TOKENS: u32 = 4096;
/// Default agent-server base URL when `NEOISM_AGENT_SERVER` is unset.
const DEFAULT_AGENT_SERVER: &str = "http://127.0.0.1:4096";
const AGENT_SERVER_HEALTH_PATH: &str = "/v2/health";
pub(crate) const AGENT_SERVER_READY_TIMEOUT: Duration =
    Duration::from_secs(if cfg!(windows) { 180 } else { 120 });
const AGENT_HEALTH_PROBE_TIMEOUT: Duration =
    Duration::from_millis(if cfg!(windows) { 2000 } else { 500 });
const AGENT_UNHEALTHY_TIMEOUT: Duration =
    Duration::from_secs(if cfg!(windows) { 90 } else { 30 });
const AGENT_SERVER_READY_POLL: Duration = Duration::from_millis(100);
const AGENT_READ_TIMEOUT: Duration = Duration::from_secs(30);
const AGENT_MUTATION_TIMEOUT: Duration = Duration::from_secs(120);

/// One-shot guard that boots the embedded agent-server exactly once
/// per process. Mirrors `frontends/neoism/src/agent_server.rs::ensure_started`.
static AGENT_SERVER_STARTED: OnceLock<()> = OnceLock::new();

/// Resolve automatic loopback fallback before any AgentInner captures its URL.
/// Explicit upstreams always retain the regular startup policy.
pub(crate) async fn ensure_managed_agent_server_started(
    workspaces: crate::workspace::WorkspaceManager,
) -> anyhow::Result<()> {
    static STARTUP: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let _startup = STARTUP.lock().await;
    if AGENT_SERVER_STARTED.get().is_some() {
        return Ok(());
    }
    if std::env::var_os("NEOISM_AGENT_SERVER").is_some()
        || std::env::var_os("NEOISM_SERVER").is_some()
    {
        ensure_agent_server_started(workspaces);
        return Ok(());
    }
    let probe = reqwest::Client::builder()
        .timeout(AGENT_HEALTH_PROBE_TIMEOUT)
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .build()?;
    // The installed app's default port belongs to a different signing domain.
    let private = std::env::var("NEOISM_DEV_PRIVATE_AGENT").as_deref() == Ok("1");
    let published = published_agent_server();
    for server in published
        .iter()
        .map(String::as_str)
        .chain((!private).then_some(DEFAULT_AGENT_SERVER))
    {
        if agent_health_ready(&probe, &format!("{server}{AGENT_SERVER_HEALTH_PATH}")).await {
            if AGENT_SERVER_STARTED.set(()).is_err() {
                return Ok(());
            }
            std::env::set_var("NEOISM_AGENT_SERVER", server);
            std::env::set_var("NEOISM_SERVER", server);
            // Both candidates are validated loopback URLs. Keep supervising an
            // external owner without acquiring its publication or changing ports.
            let (hostname, port) = local_bind_target(server)
                .expect("managed agent candidates are concrete loopback endpoints");
            spawn_agent_server_supervisor(
                workspaces,
                neoism_agent_neoism_adapter::neoism_services(),
                server.to_owned(),
                hostname,
                port,
                None,
                AgentServerOwnership::ManagedBorrowed,
            );
            return Ok(());
        }
    }
    // Serialize ownership independently of the daemon listener: fixed-address
    // daemons may also opt into automatic Agent ports. Do not open a second
    // Agent database or claim a new URL when another owner is still starting.
    // Preserve WouldBlock as a retryable I/O error for the caller.
    let ownership = crate::local_service::lock("agent")?;
    let preferred = if private { "127.0.0.1:0" } else { "127.0.0.1:4096" }.parse()?;
    let listener = crate::local_service::bind(preferred, true).await?;
    let address = listener.local_addr()?;
    if AGENT_SERVER_STARTED.get().is_some() {
        return Ok(());
    }
    let publication = crate::local_service::Publication::publish("agent", address)?;
    let server = format!("http://{address}");
    // Do not change URLs after a synchronous caller has captured the target.
    if AGENT_SERVER_STARTED.set(()).is_err() {
        return Ok(());
    }
    std::env::set_var("NEOISM_AGENT_SERVER", &server);
    std::env::set_var("NEOISM_SERVER", &server);
    spawn_agent_server_supervisor(
        workspaces,
        neoism_agent_neoism_adapter::neoism_services(),
        server,
        address.ip().to_string(),
        address.port(),
        Some(listener),
        AgentServerOwnership::ManagedOwned {
            _publication: publication,
            _lock: ownership,
        },
    );
    Ok(())
}

/// Start the managed Agent server without ever failing the daemon for it.
///
/// The Agent has its own ownership lock and port. When another owner holds the lock and is
/// not answering yet (still starting, shutting down, stuck), or the port cannot be bound,
/// `ensure_managed_agent_server_started` returns an error; daemon startup used to return it
/// and exit, taking files, notes and terminals down with the chats. Local editing and
/// terminals must survive an unavailable Agent: it is retried here for a short while (later
/// sockets capture its address when they open), then the daemon serves without it and keeps
/// trying in the background.
pub(crate) async fn start_managed_agent_server(workspaces: crate::workspace::WorkspaceManager) {
    const PATIENCE: Duration = Duration::from_secs(20);
    let began = std::time::Instant::now();
    let mut warned = false;
    loop {
        let error = match ensure_managed_agent_server_started(workspaces.clone()).await {
            Ok(()) => return,
            Err(error) => error,
        };
        if !warned {
            tracing::warn!(%error, "managed Agent server is not available yet; retrying");
            warned = true;
        }
        if began.elapsed() >= PATIENCE {
            tracing::error!(%error, "managed Agent server still unavailable; serving files and terminals without it and retrying in the background");
            tokio::spawn(async move {
                loop {
                    tokio::time::sleep(Duration::from_secs(2)).await;
                    if ensure_managed_agent_server_started(workspaces.clone()).await.is_ok() {
                        tracing::info!("managed Agent server started after a delayed start");
                        return;
                    }
                }
            });
            return;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

/// Spawn the embedded `neoism-agent-server` on `127.0.0.1:4096` if
/// `NEOISM_AGENT_SERVER` points at a local host and the daemon hasn't
/// already booted one. Safe to call repeatedly — the first call wins.
/// Each WebSocket connection invokes this so an agent-server is
/// guaranteed to be reachable before the first envelope is routed.
pub fn ensure_agent_server_started(workspaces: crate::workspace::WorkspaceManager) {
    ensure_agent_server_started_with_services(
        workspaces,
        neoism_agent_neoism_adapter::neoism_services(),
    );
}

pub fn ensure_agent_server_started_with_services(
    workspaces: crate::workspace::WorkspaceManager,
    services: neoism_agent_service_api::AgentServices,
) {
    if AGENT_SERVER_STARTED.get().is_some() {
        return;
    }
    let server = configured_agent_server();
    // Re-publish the resolved URL so child crates (e.g. agent-server
    // helpers in this module) read the same value.
    std::env::set_var("NEOISM_SERVER", &server);
    std::env::set_var("NEOISM_AGENT_SERVER", &server);
    let Some((hostname, port)) = local_bind_target(&server) else {
        tracing::warn!(
            target: "neoism_workspace_daemon::agent",
            "skipping embedded agent-server start (non-local NEOISM_AGENT_SERVER)"
        );
        let _ = AGENT_SERVER_STARTED.set(());
        return;
    };
    if AGENT_SERVER_STARTED.set(()).is_err() {
        return;
    }
    spawn_agent_server_supervisor(
        workspaces,
        services,
        server,
        hostname,
        port,
        None,
        AgentServerOwnership::Legacy,
    );
}

enum AgentServerOwnership {
    Legacy,
    ManagedBorrowed,
    ManagedOwned {
        _publication: crate::local_service::Publication,
        _lock: std::fs::File,
    },
}

impl AgentServerOwnership {
    /// Managed servers always reserve the already-selected address. Taking over
    /// a borrowed endpoint additionally requires independent database ownership.
    async fn reserve(
        &mut self,
        address: std::net::SocketAddr,
    ) -> std::io::Result<Option<tokio::net::TcpListener>> {
        match self {
            Self::Legacy => Ok(None),
            Self::ManagedBorrowed => {
                let ownership = crate::local_service::lock("agent")?;
                let listener = crate::local_service::bind(address, false).await?;
                let publication = crate::local_service::Publication::publish("agent", address)?;
                *self = Self::ManagedOwned {
                    _publication: publication,
                    _lock: ownership,
                };
                Ok(Some(listener))
            }
            Self::ManagedOwned { .. } => {
                crate::local_service::bind(address, false).await.map(Some)
            }
        }
    }
}

fn spawn_agent_server_supervisor(
    workspaces: crate::workspace::WorkspaceManager,
    services: neoism_agent_service_api::AgentServices,
    server: String,
    hostname: String,
    port: u16,
    mut reserved_listener: Option<tokio::net::TcpListener>,
    mut ownership: AgentServerOwnership,
) {
    let services = services.with_workspace_management(Arc::new(
        crate::workspace::DaemonWorkspaceManagementService::new(workspaces),
    ));
    // Supervisor rather than a one-shot: when another process (usually
    // the desktop app) already owns the port, `listen` exits with
    // AddrInUse immediately — that's fine while the desktop serves the
    // same API, but the daemon must take the port over once the
    // desktop exits or the web agent goes dark. Probe health between
    // attempts so we never fight a healthy owner.
    //
    // This must remain the linked Neoism server. The standalone
    // `neoism-agent serve` binary intentionally uses the product-neutral
    // `~/.config/agent/agent.json` service. Launching it as a sidecar here
    // bypasses `NeoismConfigSourceService` and makes release builds ignore
    // the GUI-owned `~/.config/neoism/config.json` while debug builds work.
    tokio::spawn(async move {
        // Managed ownership retains publication and the independent Agent lock
        // for the entire supervisor lifetime, including server restarts.
        tracing::info!(target: "neoism_workspace_daemon::agent", "using linked Neoism Agent server with product config services");
        let health_url = format!("{server}{AGENT_SERVER_HEALTH_PATH}");
        let probe = reqwest::Client::builder()
            .timeout(AGENT_HEALTH_PROBE_TIMEOUT)
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .build()
            .ok();
        loop {
            let healthy = if reserved_listener.is_some() {
                // Our reservation cannot serve health until handed to listen.
                false
            } else {
                match &probe {
                    Some(client) => agent_health_ready(client, &health_url).await,
                    None => false,
                }
            };
            if !healthy {
                if reserved_listener.is_none() {
                    // Never let a managed borrowed endpoint fall through to
                    // legacy listen: another daemon may already own the DB.
                    let address = std::net::SocketAddr::new(
                        hostname.parse().expect("validated local Agent listen IP"),
                        port,
                    );
                    match ownership.reserve(address).await {
                        Ok(listener) => reserved_listener = listener,
                        Err(error) => {
                            tracing::debug!(target: "neoism_workspace_daemon::agent", %address, %error, "managed Agent ownership or selected port unavailable; retrying");
                            tokio::time::sleep(Duration::from_secs(2)).await;
                            continue;
                        }
                    }
                }
                let options = neoism_agent_server::ServerOptions {
                    hostname: hostname.clone(),
                    port,
                    cors: Vec::new(),
                };
                // Isolate a listen-task panic from this process-local supervisor.
                // Monitor only the task we own. A healthy external listener is
                // left alone; a bind failure cannot give us ownership of it.
                let services = services.clone();
                let listener = reserved_listener.take();
                let (stop_server, server_stopping) = tokio::sync::oneshot::channel();
                let mut task = tokio::spawn(async move {
                    neoism_agent_server::listen_with_shutdown(
                        options,
                        services,
                        listener,
                        async {
                            let _ = server_stopping.await;
                        },
                    )
                    .await
                });
                let monitor = async {
                    let mut health = AgentHealthDeadline::new(tokio::time::Instant::now());
                    loop {
                        tokio::select! {
                            result = &mut task => return Some(result),
                            _ = tokio::time::sleep(Duration::from_millis(500)) => {}
                        }
                        let ready = match &probe {
                            Some(client) => agent_health_ready(client, &health_url).await,
                            None => false,
                        };
                        if health.expired(tokio::time::Instant::now(), ready) {
                            return None;
                        }
                    }
                };
                match monitor.await {
                    Some(result) => {
                        if result.is_err()
                            || result.as_ref().is_ok_and(|result| {
                                result.as_ref().is_err_and(|error| {
                                    error.is::<neoism_agent_server::AgentShutdownError>()
                                })
                            })
                        {
                            tracing::error!(target: "neoism_workspace_daemon::agent", "Agent retirement failed; exiting daemon instead of reopening a possibly live database");
                            std::process::exit(1);
                        }
                        log_agent_server_exit("supervision", result);
                    }
                    None => {
                        tracing::warn!(target: "neoism_workspace_daemon::agent", "owned embedded Neoism Agent health deadline exceeded; retiring before retry");
                        let _ = stop_server.send(());
                        match tokio::time::timeout(Duration::from_secs(35), &mut task).await {
                            Ok(Ok(Ok(_))) => {}
                            result => {
                                tracing::error!(target: "neoism_workspace_daemon::agent", ?result, "Agent retirement failed; exiting daemon instead of reopening a possibly live database");
                                std::process::exit(1);
                            }
                        }
                    }
                }
            }
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
    });
}

#[cfg(test)]
mod startup_recovery_tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[test]
    fn discovery_accepts_only_concrete_loopback_endpoints() {
        assert_eq!(
            published_agent_url("127.0.0.1:43210".parse().unwrap()).as_deref(),
            Some("http://127.0.0.1:43210")
        );
        assert_eq!(
            published_agent_url("[::1]:43210".parse().unwrap()).as_deref(),
            Some("http://[::1]:43210")
        );
        for address in [
            "127.0.0.1:0",
            "0.0.0.0:4096",
            "192.0.2.1:4096",
            "[::]:4096",
        ] {
            assert!(published_agent_url(address.parse().unwrap()).is_none());
        }
    }

    #[test]
    fn health_deadline_distinguishes_cold_start_and_sustained_failure() {
        let now = tokio::time::Instant::now();
        let mut health = AgentHealthDeadline::new(now);
        let cold_deadline = now + AGENT_SERVER_READY_TIMEOUT;
        let epsilon = Duration::from_millis(1);
        assert!(!health.expired(cold_deadline - epsilon, false));
        assert!(health.expired(cold_deadline, false));
        let ready_at = cold_deadline + epsilon;
        assert!(!health.expired(ready_at, true));
        let recovered_at = ready_at + AGENT_UNHEALTHY_TIMEOUT - epsilon;
        assert!(!health.expired(recovered_at, false));
        // A transient failure must not trigger restart after health recovers.
        assert!(!health.expired(recovered_at, true));
        let recovery_deadline = recovered_at + AGENT_UNHEALTHY_TIMEOUT;
        assert!(!health.expired(recovery_deadline - epsilon, false));
        assert!(health.expired(recovery_deadline, false));
        // Healthy servers can run indefinitely, even beyond the cold budget.
        assert!(!health.expired(recovery_deadline + AGENT_SERVER_READY_TIMEOUT, true));
    }

    #[tokio::test]
    async fn readiness_retries_fast_failures_past_thirty_attempts() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            for attempt in 0..=32 {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut request = [0; 2048];
                let n = stream.read(&mut request).await.unwrap();
                assert!(String::from_utf8_lossy(&request[..n]).starts_with("GET /v2/health "));
                let (status, body) = if attempt < 32 {
                    ("503 Service Unavailable", "{}")
                } else {
                    ("200 OK", r#"{"healthy":true,"version":"test","provider_credential_store":"test"}"#)
                };
                let response = format!("HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
                stream.write_all(response.as_bytes()).await.unwrap();
            }
        });
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        wait_for_agent_health(&client, &base, Duration::from_secs(10)).await.unwrap();
        server.await.unwrap();
    }

    #[tokio::test]
    async fn fast_connection_refusal_uses_elapsed_budget() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        drop(listener);
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let started = tokio::time::Instant::now();
        assert!(wait_for_agent_health(&client, &base, Duration::from_millis(350)).await.is_err());
        assert!(started.elapsed() >= Duration::from_millis(350));
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    #[tokio::test]
    async fn readiness_deadline_caps_stalled_response_body() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut request = [0; 2048];
            stream.read(&mut request).await.unwrap();
            stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\n{").await.unwrap();
            tokio::time::sleep(Duration::from_secs(5)).await;
        });
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let started = tokio::time::Instant::now();
        assert!(wait_for_agent_health(&client, &base, Duration::from_millis(150)).await.is_err());
        assert!(started.elapsed() < Duration::from_secs(1));
        server.abort();
        let _ = server.await;
    }
}

type AgentServerExit =
    Result<anyhow::Result<std::net::SocketAddr>, tokio::task::JoinError>;

/// Cold startup has its own budget; after readiness, require a continuous
/// unhealthy interval before restarting. Never apply this policy to external owners.
struct AgentHealthDeadline {
    deadline: tokio::time::Instant,
}

impl AgentHealthDeadline {
    fn new(now: tokio::time::Instant) -> Self {
        Self {
            deadline: now + AGENT_SERVER_READY_TIMEOUT,
        }
    }

    fn expired(&mut self, now: tokio::time::Instant, ready: bool) -> bool {
        if ready {
            self.deadline = now + AGENT_UNHEALTHY_TIMEOUT;
            false
        } else {
            now >= self.deadline
        }
    }
}

pub(crate) async fn wait_for_agent_health(
    client: &reqwest::Client,
    base: &str,
    budget: Duration,
) -> anyhow::Result<()> {
    let deadline = tokio::time::Instant::now() + budget;
    let url = format!("{base}{AGENT_SERVER_HEALTH_PATH}");
    loop {
        // Includes body reads and caps the last probe to the remaining budget.
        match tokio::time::timeout_at(deadline, agent_health_ready(client, &url)).await {
            Ok(true) => return Ok(()),
            Err(_) => anyhow::bail!("Agent health readiness deadline exceeded"),
            Ok(false) => {}
        }
        tokio::time::sleep_until(
            (tokio::time::Instant::now() + AGENT_SERVER_READY_POLL).min(deadline),
        )
        .await;
        anyhow::ensure!(
            tokio::time::Instant::now() < deadline,
            "Agent health readiness deadline exceeded"
        );
    }
}

fn agent_server_exit_detail(result: AgentServerExit) -> String {
    match result {
        Ok(Ok(address)) => format!("serve loop returned normally ({address})"),
        // Display alone drops the source chain (e.g. the actual Turso lock
        // error underneath 'failed to open database'). Keep the whole chain.
        Ok(Err(error)) => format!("{error:#}"),
        Err(error) => format!("listen task failed: {error}"),
    }
}

fn log_agent_server_exit(phase: &str, result: AgentServerExit) {
    tracing::warn!(
        target: "neoism_workspace_daemon::agent",
        phase,
        error = %agent_server_exit_detail(result),
        "embedded Neoism Agent exited; retrying"
    );
}

async fn agent_health_ready(client: &reqwest::Client, url: &str) -> bool {
    tokio::time::timeout(AGENT_HEALTH_PROBE_TIMEOUT, async {
        let Ok(mut response) = client.get(url).send().await else {
            return false;
        };
        if response.status() != reqwest::StatusCode::OK {
            return false;
        }
        let mut body = Vec::new();
        loop {
            match response.chunk().await {
                Ok(Some(chunk)) if body.len() + chunk.len() <= 16 * 1024 => {
                    body.extend_from_slice(&chunk)
                }
                Ok(None) => break,
                _ => return false,
            }
        }
        let Ok(value) = serde_json::from_slice::<Value>(&body) else {
            return false;
        };
        value["healthy"] == true
            && value["version"]
                .as_str()
                .is_some_and(|version| !version.is_empty())
            && (value["provider_credential_store"].is_string()
                || value["providerCredentialStore"].is_string())
    })
    .await
    .unwrap_or(false)
}

pub(crate) fn configured_agent_server() -> String {
    std::env::var("NEOISM_AGENT_SERVER")
        .ok()
        .or_else(|| std::env::var("NEOISM_SERVER").ok())
        .map(|server| server.trim().trim_end_matches('/').to_string())
        .filter(|server| !server.is_empty())
        .or_else(|| {
            if std::env::var_os("NEOISM_AGENT_SERVER").is_none()
                && std::env::var_os("NEOISM_SERVER").is_none()
            {
                published_agent_server()
            } else {
                None
            }
        })
        .unwrap_or_else(|| DEFAULT_AGENT_SERVER.to_string())
}

fn published_agent_server() -> Option<String> {
    let address = crate::local_service::read("agent")?;
    published_agent_url(address)
}

fn published_agent_url(address: std::net::SocketAddr) -> Option<String> {
    // Runtime files are discovery hints, never authority to contact a remote host.
    (address.ip().is_loopback() && address.port() != 0)
        .then(|| format!("http://{address}"))
}

pub(crate) fn agent_http_client(base: &str) -> Result<&'static reqwest::Client, ()> {
    // Separate local and remote pools so loopback never traverses a system
    // proxy, while configured remote upstreams retain environment proxy support.
    static LOCAL: OnceLock<Result<reqwest::Client, reqwest::Error>> = OnceLock::new();
    static REMOTE: OnceLock<Result<reqwest::Client, reqwest::Error>> = OnceLock::new();
    let local = std::env::var("NEOISM_FAST_SERVER").as_deref() == Ok("1")
        || reqwest::Url::parse(base).ok().is_some_and(|url| {
            matches!(url.host_str(), Some("127.0.0.1" | "localhost" | "[::1]"))
        });
    let pool = if local { &LOCAL } else { &REMOTE };
    pool.get_or_init(|| {
        let mut builder = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(5))
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .pool_idle_timeout(Duration::from_secs(60));
        if local {
            builder = builder.no_proxy();
        }
        builder.build()
    })
    .as_ref()
    .map_err(|_| ())
}

fn local_bind_target(server: &str) -> Option<(String, u16)> {
    let url = url::Url::parse(server).ok()?;
    if url.scheme() != "http"
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || !matches!(url.path(), "" | "/")
    {
        return None;
    }
    // URL syntax brackets IPv6; the listener requires a bare IP address.
    let host = match url.host()? {
        url::Host::Domain("localhost") => "127.0.0.1".to_string(),
        url::Host::Ipv4(ip) if ip == std::net::Ipv4Addr::LOCALHOST => ip.to_string(),
        url::Host::Ipv6(ip) if ip.is_loopback() => ip.to_string(),
        _ => return None,
    };
    // Bind the same port the request URL addresses (HTTP's default is 80).
    Some((host, url.port_or_known_default()?))
}

include!("agent/session.rs");

struct SessionHost {
    authority: Mutex<AgentAuthority>,
    /// `None` when `NEOISM_AGENT_API_KEY` was unset at spawn time.
    api_key: Option<String>,
    /// Model id (e.g. `"claude-opus-4-5-20250929"`). Empty string =
    /// fall back to the Anthropic default the SDK ships.
    model: String,
    /// HTTP client for the direct provider proxy.
    http: reqwest::Client,
    /// Conversation history accumulated across direct-proxy turns.
    history: Mutex<Vec<HistoryTurn>>,
    /// Handle to the most recently spawned direct-proxy turn.
    /// Replaced on every `send_message`; `cancel` aborts it via the
    /// join handle.
    current: Mutex<Option<JoinHandle<()>>>,
}

#[derive(Clone, Debug)]
struct HistoryTurn {
    role: &'static str,
    content: String,
}

impl AgentSession {
    fn spawn_request(&self, future: impl std::future::Future<Output = ()> + Send + 'static) {
        tokio::spawn(future);
    }

    /// Spawn a new agent session. If `NEOISM_AGENT_API_KEY` is unset
    /// the session emits exactly one [`AgentServerMessage::Disabled`]
    /// on `tx` before parking; the chrome surfaces this as an inline
    /// "no key" banner.
    ///
    /// `model` may be the empty string to defer to Anthropic's
    /// server-side default.
    pub fn spawn(
        api_key: Option<String>,
        model: String,
        tx: AgentReplySender,
    ) -> AgentSession {
        if api_key.as_ref().map(String::is_empty).unwrap_or(true) {
            // Tell the chrome why the direct proxy is parked. The
            // agent-server-backed layer can still serve envelopes —
            // the chrome paints this as informational chrome rather
            // than fatal.
            let _ = tx.send(AgentServerMessage::Disabled {
                reason: "set NEOISM_AGENT_API_KEY".to_string(),
            });
        }
        Self::with_endpoint(api_key, model, tx, configured_agent_server())
    }

    fn with_endpoint(
        api_key: Option<String>,
        model: String,
        tx: AgentReplySender,
        agent_server: String,
    ) -> AgentSession {
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(5))
            .redirect(reqwest::redirect::Policy::none())
            .pool_idle_timeout(Some(std::time::Duration::from_secs(30)))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        let agent_http = agent_http_client(&agent_server)
            .cloned()
            .unwrap_or_else(|_| http.clone());
        let host = SessionHost {
            authority: Mutex::new(AgentAuthority::Operator),
            api_key: api_key.filter(|s| !s.is_empty()),
            model,
            http,
            history: Mutex::new(Vec::new()),
            current: Mutex::new(None),
        };
        let token = std::env::var("NEOISM_AGENT_TOKEN").ok().filter(|token| !token.trim().is_empty());
        Self::connect(host, tx, agent_http, agent_server, token)
    }

    /// Send a user prompt to the direct Claude proxy (layer 1).
    pub fn send_message(&self, text: String, _attachments: Vec<Attachment>) {
        if self.inner.host.api_key.is_none() {
            tracing::warn!("agent send_message dropped: no API key");
            let _ = self.inner.tx.send(AgentServerMessage::Disabled {
                reason: "set NEOISM_AGENT_API_KEY".to_string(),
            });
            return;
        }
        if let Some(prev) = self.inner.host.current.lock().take() {
            prev.abort();
        }
        self.inner.host.history.lock().push(HistoryTurn {
            role: "user",
            content: text,
        });
        let inner = self.inner.clone();
        let handle = tokio::spawn(async move { run_turn(inner).await });
        *self.inner.host.current.lock() = Some(handle);
    }

    /// Reset the direct-proxy conversation history.
    pub fn new_thread(&self) {
        if let Some(prev) = self.inner.host.current.lock().take() {
            prev.abort();
        }
        self.inner.host.history.lock().clear();
    }

    /// Abort the in-flight direct-proxy request, if any. Does not
    /// touch agent-server sessions — those are cancelled via
    /// [`AgentClientMessage::CancelInflight`].
    pub fn cancel(&self) {
        if let Some(prev) = self.inner.host.current.lock().take() {
            prev.abort();
        }
    }
}

impl AgentSession {
    pub(crate) fn authorize_as_root(&self) {
        *self.inner.host.authority.lock() = AgentAuthority::Operator;
    }

    pub(crate) fn authorize_as_peer(&self, full_device: bool, workspace: Option<(String, std::path::PathBuf)>) {
        *self.inner.host.authority.lock() = match (full_device, workspace) {
            (_, Some((id, root))) => AgentAuthority::Workspace(id, root),
            (true, None) => AgentAuthority::LocalPeer,
            (false, None) => AgentAuthority::RestrictedPeer,
        };
    }
}

#[derive(Clone)]
enum AgentAuthority {
    Operator,
    // Only the authenticated, allowlisted mobile chat bridge, never general WS dispatch.
    MobileChat,
    LocalPeer,
    RestrictedPeer,
    Workspace(String, std::path::PathBuf),
}

impl AgentInner {
    fn permits_cabinet(&self, editing: bool) -> bool {
        local_bind_target(&self.agent_server).is_some() && match &*self.host.authority.lock() {
            AgentAuthority::Operator => true,
            AgentAuthority::MobileChat | AgentAuthority::LocalPeer => !editing,
            AgentAuthority::RestrictedPeer | AgentAuthority::Workspace(..) => false,
        }
    }

    fn authorize_agent_path(&self, path: &str, request: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        let authority = self.host.authority.lock().clone();
        let local = local_bind_target(&self.agent_server).is_some();
        let token = match authority {
            // Never disclose a local capability to a remote server.
            AgentAuthority::Operator if !local => self.agent_server_token.clone(),
            _ if !local => Some("invalid-remote-peer-agent-capability".into()),
            // Never fall back to static or unauthenticated access if signing fails.
            _ if path == "/cabinet" => {
                let credential = match authority {
                    AgentAuthority::Operator => crate::server::mint_cabinet_credential().ok(),
                    AgentAuthority::MobileChat | AgentAuthority::LocalPeer => crate::server::mint_local_agent_credential().ok(),
                    AgentAuthority::RestrictedPeer | AgentAuthority::Workspace(..) => None,
                };
                Some(credential.unwrap_or_else(|| format!("{}.invalid", neoism_agent_service_api::daemon_credential::PREFIX)))
            }
            // Desktop account management belongs to the local agent, not a workflow.
            AgentAuthority::Operator | AgentAuthority::MobileChat if path.starts_with("/v2/providers")
                && reqwest::Url::parse(&format!("{}{path}", self.agent_server)).is_ok_and(|url| {
                    url.path() == "/v2/providers" || url.path().starts_with("/v2/providers/")
                }) => Some(crate::server::mint_local_agent_credential().unwrap_or_else(|_| "invalid-local-agent-capability".into())),
            AgentAuthority::Operator | AgentAuthority::MobileChat => crate::server::mint_system_agent_credential().ok()
                .or_else(|| self.agent_server_token.clone()),
            AgentAuthority::LocalPeer | AgentAuthority::RestrictedPeer => Some(crate::server::mint_local_agent_credential().unwrap_or_else(|_| "invalid-peer-agent-capability".into())),
            AgentAuthority::Workspace(id, root) => {
                let namespace = crate::agent_hosting::namespace(&id, &root).unwrap_or(id);
                Some(crate::server::mint_agent_credential("paired-agent".into(), &namespace, &root)
                    .unwrap_or_else(|_| "invalid-peer-agent-capability".into()))
            }
        };
        match token { Some(token) => request.bearer_auth(token), None => request }
    }
}

mod preferences;
mod readiness;
mod error;
use preferences::*;
pub(crate) use readiness::*;
pub(crate) use error::emit_error;
pub(crate) mod dispatcher;
pub(crate) mod events;
mod goals;
pub(crate) mod handlers;
pub(crate) mod mobile;
mod chat_image;
pub(crate) mod subagent_picker;
pub(crate) mod http;
pub(crate) mod turn;

pub(crate) use events::*;
pub(crate) use handlers::*;
pub(crate) use http::*;
pub(crate) use turn::*;

pub use dispatcher::dispatch;

#[cfg(test)]
mod readiness_tests {
    use super::*;

    #[tokio::test]
    async fn cabinet_missing_signer_fails_closed() {
        const CHILD: &str = "NEOISM_TEST_CABINET_NO_SIGNER";
        let Some(root) = std::env::var_os(CHILD) else {
            let dir = tempfile::tempdir().unwrap();
            let mut child = std::process::Command::new(std::env::current_exe().unwrap());
            child.env_clear();
            #[cfg(windows)]
            child.env("SystemRoot", std::env::var_os("SystemRoot").unwrap());
            assert!(child.arg("cabinet_missing_signer_fails_closed")
                .env(CHILD, dir.path()).env("HOME", dir.path()).env("XDG_RUNTIME_DIR", dir.path())
                .status().unwrap().success());
            return;
        };
        assert!(crate::server::mint_local_agent_credential().is_err());
        let root = std::path::PathBuf::from(root);
        let services = neoism_agent_server::standard_services().with_config(Arc::new(
            neoism_agent_service_api::StandardConfigSourceService::new(&root),
        ));
        let db = neoism_agent_server::AppState::open_database_with_services(root.join("agent.db"), services).await.unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, neoism_agent_server::app(db)).await.unwrap() });
        let (tx, _rx) = reply_queue::channel();
        let session = AgentSession::with_endpoint(None, String::new(), tx, endpoint.clone());
        let inner = &session.inner;
        // No static bearer is configured: an unsigned request would succeed here.
        assert_eq!(inner.agent_http.get(format!("{endpoint}/cabinet")).send().await.unwrap().status(), 200);
        for authority in [AgentAuthority::Operator, AgentAuthority::LocalPeer, AgentAuthority::MobileChat] {
            *inner.host.authority.lock() = authority;
            assert_eq!(get_json_response(inner, "/cabinet").await.unwrap().status(), 401);
        }
        server.abort();
    }

    #[tokio::test]
    async fn desktop_cabinet_authenticated_relaunch() {
        const CHILD: &str = "NEOISM_TEST_CABINET_RUNTIME";
        let Some(root) = std::env::var_os(CHILD) else {
            let dir = tempfile::tempdir().unwrap();
            let mut child = std::process::Command::new(std::env::current_exe().unwrap());
            child.env_clear();
            #[cfg(windows)]
            child.env("SystemRoot", std::env::var_os("SystemRoot").unwrap());
            let status = child.args(["desktop_cabinet_authenticated_relaunch", "--nocapture"])
                .env(CHILD, dir.path()).env("HOME", dir.path())
                .env("XDG_RUNTIME_DIR", dir.path()).env("TMP", dir.path()).env("TEMP", dir.path())
                .env("NEOISM_DAEMON_TOKEN", "inherited-test-token")
                .status().unwrap();
            assert!(status.success());
            return;
        };
        let root = std::path::PathBuf::from(root);
        let path = crate::daemon_token::ensure_managed_token(true);
        let mut expected = None;
        let mut existing = None;
        for relaunch in [false, true] {
            let services = neoism_agent_server::standard_services().with_config(Arc::new(
                neoism_agent_service_api::StandardConfigSourceService::new(&root),
            ));
            let state = neoism_agent_server::AppState::open_database_with_services(
                root.join("test.db"), services,
            ).await.unwrap();
            let app = neoism_agent_server::app(state.clone());
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
            if relaunch {
                std::fs::remove_file(&path).unwrap();
                crate::daemon_token::repair_managed_token();
            }
            let token = std::fs::read_to_string(&path).unwrap();
            assert!(crate::auth::verify(Some(token.trim())).is_ok());
            assert_eq!(crate::server::legacy_upgrade_auth_reason(Some(token.trim())), Some("valid daemon token"));
            let (tx, mut rx) = reply_queue::channel();
            let desktop = AgentSession::with_endpoint(Some("test".into()), String::new(), tx, format!("http://{address}"));
            let inner = &desktop.inner;
            if relaunch {
                start_catalog_event_stream(inner, None);
            } else {
                for (credential, status) in [
                    (crate::server::mint_agent_credential("paired-agent".into(), "test", &root).unwrap(), 400),
                    (crate::server::mint_system_agent_credential().unwrap(), 403),
                ] {
                    let denied = inner.agent_http.get(format!("http://{address}/cabinet"))
                        .bearer_auth(credential).send().await.unwrap();
                    assert_eq!(denied.status(), status);
                }
                // Bypass the daemon edit guard and check the server independently.
                let denied = inner.agent_http.post(format!("http://{address}/cabinet"))
                    .bearer_auth(crate::server::mint_local_agent_credential().unwrap())
                    .json(&json!({"enabled":true})).send().await.unwrap();
                assert_eq!(denied.status(), 403);
                let outside = inner.agent_http.get(format!("http://{address}/v2/sessions"))
                    .bearer_auth(crate::server::mint_cabinet_credential().unwrap()).send().await.unwrap();
                assert_eq!(outside.status(), 403);
                dispatcher::dispatch(&desktop, AgentClientMessage::SetCabinetEnabled { enabled: true });
            }
            let snapshot = async |rx: &mut reply_queue::AgentReplyReceiver| {
                loop {
                    match rx.recv().await.unwrap() {
                        AgentServerMessage::Cabinet(catalog) => return catalog,
                        AgentServerMessage::CabinetError(reason) => panic!("{reason:?}"),
                        AgentServerMessage::CabinetRejected { reason, .. } => panic!("{reason:?}"),
                        AgentServerMessage::CabinetUpdateFailed => panic!("Cabinet update failed"),
                        _ => continue, // Catalog SSE also replays the persisted thread families.
                    }
                }
            };
            let initial = tokio::time::timeout(Duration::from_secs(10), snapshot(&mut rx)).await.unwrap();
            assert!(initial.enabled);
            if relaunch {
                assert_eq!(Some(initial.items), expected.take());
                let change: Value = existing.take().unwrap();
                let stored = http_get_json(inner, &format!("/v2/sessions/{}", change["session_id"].as_str().unwrap())).await.unwrap();
                assert_eq!(stored["neoismCreatedBy"], "daemon:local-agent");
                assert_eq!(stored["neoismTenantId"], "local");
                assert_eq!(stored["neoismDirectoryPrefixes"], json!([]));
                assert!(stored["workspaceId"].is_null() && stored["parentId"].is_null());
                let msg = AgentClientMessage::SetMinister {
                    session_id: change["session_id"].as_str().unwrap().into(),
                    directory: change["directory"].as_str().unwrap().into(),
                    minister: Some(serde_json::from_value(change["minister"].clone()).unwrap()),
                };
                dispatcher::dispatch(&desktop, serde_json::from_slice(&serde_json::to_vec(&msg).unwrap()).unwrap());
                let saved = tokio::time::timeout(Duration::from_secs(10), snapshot(&mut rx)).await.unwrap();
                assert_eq!(saved.items.len(), 2);
                assert!(saved.items.iter().any(|entry| json!(entry) == change));
            } else {
                handlers::handle_create_thread(inner.clone(), Some("NPCs".into()), Some(root.to_string_lossy().into_owned()),
                    None, None, None, None, None, false).await;
                let created = rx.recv().await.unwrap();
                let AgentServerMessage::ThreadCreated { session_id, directory: Some(directory), agent, .. } = created
                    else { panic!("{created:?}") };
                assert_eq!(agent.as_deref(), Some("build"));
                assert!(matches!(rx.recv().await, Some(AgentServerMessage::ProviderState { .. })));
                let profile = neoism_protocol::agent::Minister {
                    name: "Minister of NPCs'".into(), responsibility: "Making all NPCs' in the Land of Oo".into(), avatar: 2,
                };
                let msg = AgentClientMessage::SetMinister { session_id: session_id.clone(), directory: directory.clone(), minister: Some(profile.clone()) };
                dispatcher::dispatch(&desktop, serde_json::from_slice(&serde_json::to_vec(&msg).unwrap()).unwrap());
                let saved = tokio::time::timeout(Duration::from_secs(10), snapshot(&mut rx)).await.unwrap();
                assert_eq!(saved.items.len(), 1);
                assert_eq!(saved.items[0].session_id, session_id);
                assert_eq!(saved.items[0].directory, directory);
                assert_eq!(saved.items[0].minister, profile);
                expected = Some(saved.items);
                handlers::handle_create_thread(inner.clone(), None, Some(directory), Some("plan".into()),
                    None, None, None, None, false).await;
                let Some(AgentServerMessage::ThreadCreated { session_id, directory: Some(directory), .. }) = rx.recv().await
                    else { panic!("expected Plan chat") };
                assert!(matches!(rx.recv().await, Some(AgentServerMessage::ProviderState { .. })));
                handle_cabinet(inner.clone(), Some(json!({"session_id":session_id,"directory":directory,"minister":profile}))).await;
                assert!(matches!(rx.recv().await, Some(AgentServerMessage::CabinetRejected {
                    reason: neoism_protocol::agent::CabinetRejection::Agent, ..
                })));
            }
            let (tx, mut peer_rx) = reply_queue::channel();
            let peer = AgentSession::with_endpoint(Some("paired".into()), String::new(), tx, format!("http://{address}"));
            peer.authorize_as_peer(false, None);
            handle_cabinet(peer.inner.clone(), None).await;
            assert!(matches!(peer_rx.recv().await, Some(AgentServerMessage::Cabinet(c)) if !c.enabled && c.items.is_empty() && c.governors.is_empty()));
            peer.authorize_as_peer(true, None);
            if !relaunch {
                // A chat created on this host via the historical full-device local peer route.
                handlers::handle_create_thread(peer.inner.clone(), Some("Existing project".into()),
                    Some(root.to_string_lossy().into_owned()), None, None, None, None, None, false).await;
                let created = peer_rx.recv().await.unwrap();
                let AgentServerMessage::ThreadCreated { session_id, directory: Some(directory), agent, .. } = created
                    else { panic!("{created:?}") };
                assert_eq!(agent.as_deref(), Some("build"));
                assert!(matches!(peer_rx.recv().await, Some(AgentServerMessage::ProviderState { .. })));
                let change = json!({"session_id":session_id, "directory":directory,
                    "minister":{"name":"Minister of NPCs'", "responsibility":"Making all NPCs'", "avatar":2}});
                handle_cabinet(peer.inner.clone(), Some(change.clone())).await;
                assert!(matches!(peer_rx.recv().await, Some(AgentServerMessage::CabinetError(neoism_protocol::agent::CabinetFailure::LocalOnly))));
                existing = Some(change);
            }
            handle_cabinet(peer.inner.clone(), Some(json!({"enabled":false}))).await;
            assert!(matches!(peer_rx.recv().await.unwrap(), AgentServerMessage::CabinetError(
                neoism_protocol::agent::CabinetFailure::LocalOnly
            )));
            start_catalog_event_stream(&peer.inner, None);
            assert!(tokio::time::timeout(Duration::from_secs(10), snapshot(&mut peer_rx)).await.unwrap().enabled);
            if relaunch {
                // A change outside this socket must trigger a fresh snapshot over the catalog SSE stream.
                http_post_json(inner, "/cabinet", &json!({"enabled":false})).await.unwrap();
                assert!(tokio::time::timeout(Duration::from_secs(10), snapshot(&mut rx)).await.unwrap().enabled);
                assert!(tokio::time::timeout(Duration::from_secs(10), snapshot(&mut peer_rx)).await.unwrap().enabled);
                stop_event_stream(inner, "catalog:all");
            }
            stop_event_stream(&peer.inner, "catalog:all");
            server.abort();
            let _ = server.await;
            state.shutdown().await.unwrap();
        }
    }

    #[test]
    fn server_exit_preserves_database_error_chain() {
        let error = anyhow::anyhow!("File is locked by another process")
            .context("failed to open turso database /state/agent.turso.db");
        let detail = agent_server_exit_detail(Ok(Err(error)));
        assert!(detail.contains("failed to open turso database"));
        assert!(detail.contains("File is locked by another process"));
    }

    #[tokio::test]
    async fn server_exit_reports_panics_and_cancellation() {
        let panic = tokio::spawn(async { panic!("listen startup panic") })
            .await
            .unwrap_err();
        assert!(agent_server_exit_detail(Err(panic)).contains("listen startup panic"));
        let task = tokio::spawn(std::future::pending::<()>());
        task.abort();
        let cancelled = task.await.unwrap_err();
        assert!(agent_server_exit_detail(Err(cancelled)).contains("cancelled"));
    }

    #[test]
    fn server_exit_reports_normal_return() {
        let detail = agent_server_exit_detail(Ok(Ok("127.0.0.1:4096".parse().unwrap())));
        assert!(detail.contains("returned normally (127.0.0.1:4096)"));
    }

    #[test]
    fn only_root_local_agent_urls_are_owned() {
        assert_eq!(
            local_bind_target("http://127.0.0.1:4096"),
            Some(("127.0.0.1".into(), 4096))
        );
        assert_eq!(
            local_bind_target("http://[::1]:4096"),
            Some(("::1".into(), 4096))
        );
        let (host, _) = local_bind_target("http://[::1]:4096").unwrap();
        let ip: std::net::IpAddr = host.parse().expect("listener requires a bare IP");
        assert_eq!(ip, std::net::IpAddr::V6(std::net::Ipv6Addr::LOCALHOST));
        assert!(local_bind_target("http://127.0.0.1:7878/agent").is_none());
        assert!(local_bind_target("https://host.example/agent").is_none());
        assert!(local_bind_target("http://secret@localhost:4096").is_none());
        assert!(local_bind_target("http://localhost:4096?token=secret").is_none());
    }

    #[tokio::test]
    async fn existing_healthy_agent_is_reusable() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        // Both released spellings identify an existing shared agent owner.
        for credential_field in ["provider_credential_store", "providerCredentialStore"] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("http://{}/v2/health", listener.local_addr().unwrap());
            let body = serde_json::json!({
                "healthy": true,
                "version": "0.7.104",
                (credential_field): "test"
            })
            .to_string();
            let server = tokio::spawn(async move {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut request = [0; 1024];
                let _ = stream.read(&mut request).await;
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                stream.write_all(response.as_bytes()).await.unwrap();
            });
            let client = reqwest::Client::builder().no_proxy().build().unwrap();
            assert!(agent_health_ready(&client, &url).await);
            server.await.unwrap();
        }
    }

    #[tokio::test]
    async fn unrelated_http_ok_is_not_an_agent() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/v2/health", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut request = [0; 1024];
            let _ = stream.read(&mut request).await;
            stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nOK").await.unwrap();
        });
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        assert!(!agent_health_ready(&client, &url).await);
        server.await.unwrap();
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod status_hydration_tests;
