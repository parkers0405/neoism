#![recursion_limit = "512"]

#[cfg(feature = "reviewed-store-smoke")]
pub use tool_composition::run_reviewed_store_smoke;
#[cfg(feature = "reviewed-local")]
pub use tool_composition::{local_reviewed_intent, LocalIntentCommand, LocalIntentOutcome};

#[cfg(test)]
use std::collections::{BTreeMap, HashMap, HashSet};
use std::net::SocketAddr;
#[cfg(test)]
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(test)]
use std::sync::Arc;

mod agent_tool_registry;
mod app_router;
mod subagent_defaults;
pub mod client_projection;
mod artifact_routes;
mod attachments;
mod audit_routes;
pub mod auth_cli;
mod background_job;
mod caller;
mod wake_pair;
mod command_routes;
mod computer_use;
mod config;
mod custom_tool;
mod error;
mod executable;
mod catalog_activity;
mod execution_activity;
mod external_acp;
mod external_agent;
mod global_routes;
pub mod gui;
mod instruction;
mod interaction;
pub mod language_server;
mod local_gui;
mod local_process;
mod workload;
mod lsp;
mod lsp_routes;
mod management;
mod mcp;
mod mcp_auth;
#[allow(dead_code)] // Wire models only; no Events transport or workflow consumer yet.
mod mcp_events;
mod mcp_routes;
mod message_model;
mod message_part_mutation;
mod model_selection;
mod openapi;
pub use openapi::canonical_openapi;
pub mod db_maintenance;
mod perf;
mod permission;
mod permission_runtime;
mod platform_shell;
mod plugin;
mod plugin_adapters;
mod plugin_host_process;
mod plugin_package;
mod plugins;
mod project;
mod project_routes;
mod provider_stream_message;
mod provider_stream_processor;
mod scoped_plugin_runtime;

mod provider {
    pub(crate) use neoism_agent_builtins::provider::{
        estimate_tokens, ProviderEventStream, ProviderStream,
    };
}
mod provider_error {
    pub(crate) use neoism_agent_builtins::provider_error::ProviderError;
}
mod context_epoch;
mod directory_routes;
mod hosting;
mod identity;
mod pty;
mod pty_routes;
mod route_query;
mod semantic;
mod server_util;
mod session_actions;
mod session_context;
mod session_control;
mod session_coordinator;
mod session_export_route;
mod session_helpers;
mod session_import_route;
mod session_loop;
mod session_message_routes;
mod session_move;
mod session_prompt;
mod session_prompt_routes;
mod session_queue;
mod session_retry;
mod session_routes;
mod neo;
mod office_sync;
pub mod device_build;
mod session_run;
mod session_transfer;
mod session_undo;
mod skill;
mod snapshot;
mod state;
mod sync;
mod tool;
mod tool_routes;
mod tool_composition;
mod tool_runtime;
mod session_messaging;
mod tool_selection;
mod utility_runtime;
mod v2_routes;
pub(crate) mod windows_process;
mod workflow;
mod local_prompt_workflow;
#[allow(dead_code)] // Admission prerequisite only; no workflow dispatch is wired yet.
mod workflow_action;
mod workspace_runtime;
mod workspace_worker;
pub use workspace_worker::workspace_worker_services;

pub(crate) use agent_tool_registry::{
    available_tools_for_directory, execute_mcp_gateway, provider_tools_for_agent,
};
use anyhow::Context;
pub use app_router::app;
mod embedded;
pub use embedded::{EmbeddedAgent, EmbeddedOptions};
mod local_events;
pub use local_events::local_event_response;
#[cfg(test)]
use command_routes::{command_arguments, expand_command_template};
pub use management::ManagementPolicy;
#[cfg(test)]
use message_part_mutation::{
    append_text_delta, append_tool_input_delta, finish_text_part,
    mark_interrupted_tool_parts, set_tool_completed, set_tool_running,
};
pub(crate) use model_selection::{
    model_ref_from_config, model_ref_from_config_with_variant, model_ref_from_user_model,
    user_model_from_model_ref,
};
#[cfg(test)]
use neoism_agent_core::event_type;
#[cfg(test)]
use neoism_agent_core::{
    AssistantMessage, AssistantPath, CompletedTime, PartTime, PermissionAction,
    PermissionRequestInfo, ProviderStreamEvent, QuestionRequestInfo, ReasoningPart,
    SessionQueueStatus, SessionStatus, TimeInfo, TodoInfo, TokenUsage, ToolListItem,
    ToolPart, ToolState,
};
#[cfg(test)]
use neoism_agent_core::{
    CompactionPart, CreatedTime, EventPayload, Id, IdKind, MessageInfo, MessageWithParts,
    Page, Part, PermissionRule, PromptPart, PromptRequest, ProviderRole, SessionInfo,
    TextPart, UserMessage, UserModel,
};
pub(crate) use permission_runtime::{
    ask_permission_for_tool, parse_permission_required_error, permission_grants,
    permission_request_allowed,
};
pub use route_query::{InstanceQuery, VcsDiffQuery};
#[cfg(test)]
use serde_json::json;
#[cfg(test)]
use serde_json::Value;
pub(crate) use server_util::{default_state_dir, now_millis, resolve_directory, slug};
#[cfg(test)]
use session_context::build_session_summary;
#[cfg(test)]
use session_context::provider_messages_for_session;
#[cfg(test)]
use session_context::compact_session_context;
use session_context::title_from_parts;
pub(crate) use session_helpers::{
    ensure_session, filter_sessions, message_id_of, part_id_of,
};
pub(crate) use session_prompt::append_prompt;
#[cfg(test)]
use session_queue::queued_prompt_count;
pub(crate) use session_routes::SessionListQuery;
#[cfg(test)]
use session_run::busy_status;
#[cfg(test)]
use session_run::finish_session_run;
use session_run::publish_idle_if_no_run;
pub use session_transfer::{
    export_session, export_sessions_under_workspace_root, import_session, SessionBundle,
    SESSION_BUNDLE_VERSION,
};
pub use state::AppState;
#[cfg(test)]
use state::SessionRun;
use tokio::net::TcpListener;
use tool_runtime::ensure_tool_permission;
#[cfg(test)]
use tool_runtime::execute_tool_call;
#[cfg(test)]
use tool_runtime::execute_tool_call_with_permission_wait;
#[cfg(test)]
use tool_selection::normalize_provider_tool_name;
use tool_selection::{tool_allowed_for_model, use_apply_patch_for_model};

pub fn services_with_workspace_search(
    workspace_search: std::sync::Arc<
        dyn neoism_agent_service_api::WorkspaceSearchService,
    >,
) -> neoism_agent_service_api::AgentServices {
    neoism_agent_service_api::AgentServices::new(
        std::sync::Arc::new(neoism_agent_service_api::StandardExecutableService),
        workspace_search,
    )
}

pub fn standard_workspace_search(
) -> std::sync::Arc<dyn neoism_agent_service_api::WorkspaceSearchService> {
    std::sync::Arc::new(UnavailableWorkspaceSearch)
}

/// Minimal services for server-internal helpers which do not perform workspace
/// search. Standalone binaries explicitly inject their chosen search adapter.
pub fn standard_services() -> neoism_agent_service_api::AgentServices {
    services_with_workspace_search(standard_workspace_search())
}

struct UnavailableWorkspaceSearch;

impl neoism_agent_service_api::WorkspaceSearchService for UnavailableWorkspaceSearch {
    fn warm(
        &self,
        _root: &std::path::Path,
    ) -> Result<(), neoism_agent_service_api::ServiceError> {
        Ok(())
    }
    fn pin_root(
        &self,
        _root: &std::path::Path,
    ) -> Result<
        std::sync::Arc<dyn neoism_agent_service_api::WorkspaceSearchRootPin>,
        neoism_agent_service_api::ServiceError,
    > {
        Err(neoism_agent_service_api::ServiceError::new(
            "workspace search service was not injected",
        ))
    }
    fn find_files(
        &self,
        _request: &neoism_agent_service_api::FindFilesRequest,
    ) -> Result<
        neoism_agent_service_api::FindFilesResult,
        neoism_agent_service_api::ServiceError,
    > {
        Err(neoism_agent_service_api::ServiceError::new(
            "workspace search service was not injected",
        ))
    }
    fn grep(
        &self,
        _request: &neoism_agent_service_api::GrepWorkspaceRequest,
    ) -> Result<
        neoism_agent_service_api::GrepWorkspaceResult,
        neoism_agent_service_api::ServiceError,
    > {
        Err(neoism_agent_service_api::ServiceError::new(
            "workspace search service was not injected",
        ))
    }
    fn search_directories(
        &self,
        _request: &neoism_agent_service_api::DirectorySearchRequest,
    ) -> Result<
        neoism_agent_service_api::DirectorySearchResult,
        neoism_agent_service_api::ServiceError,
    > {
        Err(neoism_agent_service_api::ServiceError::new(
            "workspace search service was not injected",
        ))
    }
}

#[derive(Clone)]
pub struct ServerOptions {
    pub hostname: String,
    pub port: u16,
    pub cors: Vec<String>,
}

impl Default for ServerOptions {
    fn default() -> Self {
        Self {
            hostname: "127.0.0.1".to_string(),
            port: 4096,
            cors: Vec::new(),
        }
    }
}

pub async fn listen(
    options: ServerOptions,
    services: neoism_agent_service_api::AgentServices,
) -> anyhow::Result<SocketAddr> {
    // Normal native/daemon listeners are API-only. Explicit `gui` / `web`
    // commands opt in via listen_with_gui; installed assets never opt us in.
    listen_with_gui(options, services, None).await
}

/// Serve the same API with an optional public standalone GUI dist.
pub async fn listen_with_gui(
    options: ServerOptions,
    services: neoism_agent_service_api::AgentServices,
    gui: Option<gui::GuiRoot>,
) -> anyhow::Result<SocketAddr> {
    listen_impl(options, services, gui, None, std::future::pending()).await
}

/// Serve the API using an already-bound socket without releasing its reservation.
/// The options must describe the actual listener, including its resolved port.
pub async fn listen_with_listener(
    options: ServerOptions,
    services: neoism_agent_service_api::AgentServices,
    listener: TcpListener,
) -> anyhow::Result<SocketAddr> {
    listen_impl(
        options,
        services,
        None,
        Some(listener),
        std::future::pending(),
    )
    .await
}

/// Stop accepting requests and retire all state before releasing this server generation.
pub async fn listen_with_shutdown(
    options: ServerOptions,
    services: neoism_agent_service_api::AgentServices,
    listener: Option<TcpListener>,
    shutdown: impl std::future::Future<Output = ()> + Send,
) -> anyhow::Result<SocketAddr> {
    listen_impl(options, services, None, listener, shutdown).await
}

/// Standalone HTTP/browser hosting with an application-owned shutdown signal.
pub async fn listen_with_gui_and_shutdown(
    options: ServerOptions,
    services: neoism_agent_service_api::AgentServices,
    gui: Option<gui::GuiRoot>,
    shutdown: impl std::future::Future<Output = ()> + Send,
) -> anyhow::Result<SocketAddr> {
    listen_impl(options, services, gui, None, shutdown).await
}

/// A replacement server must not open the database after incomplete retirement.
#[derive(Debug)]
pub struct AgentShutdownError;

impl std::fmt::Display for AgentShutdownError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("agent state could not be safely retired")
    }
}

impl std::error::Error for AgentShutdownError {}

fn validate_listener_address(actual: SocketAddr, expected: SocketAddr) -> anyhow::Result<()> {
    anyhow::ensure!(
        actual == expected,
        "reserved agent listener {actual} does not match configured address {expected}"
    );
    Ok(())
}

async fn listen_impl(
    options: ServerOptions,
    services: neoism_agent_service_api::AgentServices,
    gui: Option<gui::GuiRoot>,
    listener: Option<TcpListener>,
    shutdown: impl std::future::Future<Output = ()> + Send,
) -> anyhow::Result<SocketAddr> {
    if services.workspace_worker.is_some() && gui.is_some() {
        anyhow::bail!(
            "workspace workers expose only the Agent API, not standalone GUI assets"
        );
    }
    services
        .validate()
        .map_err(anyhow::Error::msg)
        .context("invalid agent service configuration")?;
    let started = crate::perf::now();
    let address = SocketAddr::new(
        options
            .hostname
            .parse()
            .with_context(|| format!("invalid listen IP address {}", options.hostname))?,
        options.port,
    );
    if !address.ip().is_loopback()
        && services.tenant_resolver.is_none()
        && std::env::var_os("NEOISM_AGENT_TOKEN").is_none()
        && std::env::var_os("NEOISM_AGENT_AUTH_CONFIG").is_none()
        && std::env::var("NEOISM_AGENT_ALLOW_UNAUTHENTICATED_REMOTE").as_deref()
            != Ok("1")
    {
        anyhow::bail!(
            "refusing unauthenticated non-loopback agent server; set NEOISM_AGENT_TOKEN or explicitly set NEOISM_AGENT_ALLOW_UNAUTHENTICATED_REMOTE=1"
        );
    }
    tracing::info!(
        target: "neoism_agent::perf",
        host = %options.hostname,
        port = options.port,
        perf_enabled = crate::perf::enabled(),
        "server listen starting"
    );
    let bind_started = crate::perf::now();
    let listener = match listener {
        Some(listener) => {
            validate_listener_address(listener.local_addr()?, address)?;
            listener
        }
        None => TcpListener::bind(address)
            .await
            .with_context(|| format!("failed to bind agent listener {address}"))?,
    };
    let actual = listener.local_addr()?;
    tracing::info!(
        target: "neoism_agent::perf",
        listen_addr = %actual,
        bind_ms = crate::perf::elapsed_ms(bind_started),
        "server socket bound"
    );
    let state_started = crate::perf::now();
    let state = AppState::open_default_for_server(services)
        .await
        .context("agent listener bound but state initialization failed")?;
    tracing::info!(
        target: "neoism_agent::perf",
        listen_addr = %actual,
        state_open_ms = crate::perf::elapsed_ms(state_started),
        total_start_ms = crate::perf::elapsed_ms(started),
        "server state opened"
    );
    state.start_session_list_backfill();
    neo::resume(&state);
    if actual.ip().is_loopback() {
        let _ = state.inner.wake_listener.set(actual);
    }
    // Single-workspace containers need scheduler recovery before any client connects.
    if let Ok(root) = std::env::var("NEOISM_AGENT_STARTUP_WORKSPACE") {
        anyhow::ensure!(std::path::Path::new(&root).is_absolute() && std::path::Path::new(&root).is_dir(),
            "NEOISM_AGENT_STARTUP_WORKSPACE must name an absolute workspace directory");
        state.try_workspace_runtime(&root).await
            .map_err(|error| anyhow::anyhow!("cannot initialize startup workspace: {error}"))?;
    }
    let api = app_router::app_with_cors(state.clone(), &options.cors);
    let app = match gui {
        Some(root) => gui::with_gui(api, root.for_listener(actual)),
        None => api,
    };
    let result = serve_agent(listener, app, state, shutdown).await;
    tracing::warn!(
        target: "neoism_agent::perf",
        listen_addr = %actual,
        total_ms = crate::perf::elapsed_ms(started),
        error = result.as_ref().err().map(|error| error.to_string()),
        "server serve loop exited"
    );
    result?;
    Ok(actual)
}

async fn serve_agent(
    listener: TcpListener,
    app: axum::Router,
    state: AppState,
    shutdown: impl std::future::Future<Output = ()> + Send,
) -> anyhow::Result<()> {
    let shared_events = local_events::register(listener.local_addr()?, &app);
    // Keep small streamed updates responsive on direct remote TCP connections.
    let (stop_server, server_stopping) = tokio::sync::oneshot::channel();
    let server = std::future::IntoFuture::into_future(
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .tcp_nodelay(true)
        .with_graceful_shutdown(async {
            let _ = server_stopping.await;
        }),
    );
    tokio::pin!(server);
    let worker_stopping = async {
        if let Some(worker) = &state.services().workspace_worker {
            workspace_worker::wait_for_shutdown(worker).await
        } else {
            std::future::pending().await
        }
    };
    let (result, server_finished) = tokio::select! {
        result = &mut server => (result.map_err(anyhow::Error::from), true),
        result = worker_stopping => (result, false),
        _ = shutdown => (Ok(()), false),
    };
    drop(shared_events);
    let _ = stop_server.send(());
    tokio::time::timeout(std::time::Duration::from_secs(30), async {
        state.shutdown().await?;
        if !server_finished {
            server.await?;
        }
        anyhow::Ok(())
    })
    .await
    .map_err(|_| anyhow::anyhow!("agent shutdown exceeded its deadline"))
    .and_then(|result| result)
    .context(AgentShutdownError)?;
    result
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod reserved_listener_tests {
    use super::*;

    #[tokio::test]
    async fn reservation_requires_exact_address_and_resolved_port() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let actual = listener.local_addr().unwrap();
        assert!(validate_listener_address(actual, actual).is_ok());
        assert!(validate_listener_address(actual, SocketAddr::new(actual.ip(), 0)).is_err());
        assert!(validate_listener_address(
            actual,
            SocketAddr::new("0.0.0.0".parse().unwrap(), actual.port())
        ).is_err());
        // Validation must not release or replace the caller's bound socket.
        assert!(TcpListener::bind(actual).await.is_err());
    }

    #[tokio::test]
    async fn shutdown_retires_streams_and_state_before_reopening_database() {
        let root = std::env::temp_dir().join(format!(
            "neoism-server-retirement-{}",
            neoism_agent_core::Id::ascending(neoism_agent_core::IdKind::Event)
        ));
        tokio::fs::create_dir_all(&root).await.unwrap();
        let database = root.join("agent.db");
        let state = AppState::open_database(&database).await.unwrap();
        let old_state = std::sync::Arc::downgrade(&state.inner);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let app = app_router::app_with_cors(state.clone(), &[]);
        let (stop, stopping) = tokio::sync::oneshot::channel();
        let server = tokio::spawn(serve_agent(listener, app, state, async {
            let _ = stopping.await;
        }));
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let mut stream = client
            .get(format!("http://{address}/v2/events"))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
        client
            .post(format!("http://{address}/v2/sessions"))
            .query(&[("directory", root.to_str().unwrap())])
            .json(&serde_json::json!({"title": "before restart"}))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .bytes()
            .await
            .unwrap();
        stop.send(()).unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(5), server)
            .await
            .expect("retirement must close the live event stream")
            .unwrap()
            .unwrap();
        while stream.chunk().await.unwrap().is_some() {}
        assert!(
            old_state.upgrade().is_none(),
            "old state must not survive retirement"
        );
        let replacement = AppState::open_database(&database).await.unwrap();
        replacement
            .publish_persisted(neoism_agent_core::EventPayload::new(
                "session.updated",
                serde_json::json!({"sessionID": "replacement"}),
            ))
            .await
            .unwrap();
        replacement.shutdown().await.unwrap();
        drop(replacement);
        tokio::fs::remove_dir_all(root).await.unwrap();
    }

    #[tokio::test]
    async fn reserved_listener_api_rejects_mismatch_before_state_initialization() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let options = ServerOptions {
            port: 0,
            ..ServerOptions::default()
        };
        let error = listen_with_listener(options, standard_services(), listener)
            .await
            .unwrap_err();
        assert!(error.to_string().contains("does not match configured address"));
    }
}
