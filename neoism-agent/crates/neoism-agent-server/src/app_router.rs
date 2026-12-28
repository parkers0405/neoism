use axum::body::{to_bytes, Body};
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{FromRequestParts, State};
use axum::http::{header, HeaderValue, Method, Request, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::Router;
use tower_http::cors::{Any, CorsLayer};
use tower_http::trace::{DefaultOnRequest, DefaultOnResponse, TraceLayer};
use tracing::Level;

use crate::artifact_routes::{
    artifact_content, artifact_create, artifact_delete, artifact_get, artifact_list,
};
use crate::audit_routes::audit_list;
use crate::global_routes::global_health;
use crate::interaction::{
    permission_list, permission_reply, question_list, question_reject, question_reply,
};
use crate::openapi::canonical_openapi_doc;
use crate::session_actions::{session_command, session_shell, session_shell_capabilities};
use crate::session_export_route::sessions_export;
use crate::session_import_route::session_import;
use crate::session_message_routes::{
    message_delete, message_get, part_delete, part_update,
};
use crate::session_prompt_routes::{session_abort, session_summarize};
use crate::session_queue::{session_queue, session_queue_clear, session_queue_pop};
use crate::session_routes::{
    session_create, session_delete, session_diff, session_directory_options,
    session_fork, session_get, session_set_pin, session_status, session_todo_list,
    session_update,
};
use crate::session_undo::{
    session_redo, session_revert, session_undo, session_undo_tree, session_unrevert,
};
use crate::state::AppState;
use crate::tool_routes::tool_list;
use crate::v2_routes::{
    v2_capabilities, v2_compact, v2_context, v2_events, v2_message_list, v2_meta,
    v2_plugin, v2_plugin_lifecycle, v2_plugins, v2_prompt, v2_prompt_async,
    v2_session_catalog_events, v2_session_children, v2_session_list, v2_session_projects, v2_session_runtime,
    v2_wait,
};

pub fn app(state: AppState) -> Router {
    app_with_cors(state, &[])
}

pub(crate) fn app_with_cors(state: AppState, allowed_origins: &[String]) -> Router {
    let middleware_state = state.clone();
    let router = Router::new()
        .route("/v2/hosting/associate", post(crate::hosting::associate))
        .route("/v2/directories", get(crate::directory_routes::list))
        .route("/v2/health", get(global_health))
        .route("/v2/runtime", get(crate::global_routes::runtime_info))
        .route("/v2/meta", get(v2_meta))
        .route("/v2/identity", get(crate::identity::get))
        .route("/v2/openapi.json", get(canonical_openapi_doc))
        .route("/v2/audit", get(audit_list))
        .route("/v2/capabilities", get(v2_capabilities))
        .route("/v2/plugins", get(v2_plugins))
        .route("/v2/plugins/lifecycle", get(v2_plugin_lifecycle))
        .route("/v2/plugins/:plugin_id/manifest", get(v2_plugin))
        .route(
            "/v2/execution-activity",
            get(crate::execution_activity::aggregate_snapshot),
        )
        .route(
            "/v2/execution-activity/events",
            get(crate::execution_activity::aggregate_events),
        )
        .route("/v2/events", get(v2_events))
        .route("/v2/session-catalog/events", get(v2_session_catalog_events))
        .route(
            "/v2/artifacts",
            get(artifact_list).post(artifact_create).layer(
                axum::extract::DefaultBodyLimit::max(
                    crate::artifact_routes::MAX_ARTIFACT_BYTES,
                ),
            ),
        )
        .route(
            "/v2/artifacts/:artifact_id",
            get(artifact_get).delete(artifact_delete),
        )
        .route("/v2/artifacts/:artifact_id/content", get(artifact_content))
        .route("/v2/interactions/permissions", get(permission_list))
        .route(
            "/v2/interactions/permissions/:request_id/reply",
            post(permission_reply),
        )
        .route("/v2/interactions/questions", get(question_list))
        .route(
            "/v2/interactions/questions/:request_id/reply",
            post(question_reply),
        )
        .route(
            "/v2/interactions/questions/:request_id/reject",
            post(question_reject),
        )
        .route("/v2/tools", get(tool_list))
        .route(
            "/v2/external/options/preview",
            get(crate::external_agent::options::preview)
                .post(crate::external_agent::options::preview_selected),
        )
        .route(
            "/v2/subagents/default",
            get(crate::subagent_defaults::get_default)
                .post(crate::subagent_defaults::set_default),
        )
        .route("/v2/session-projects", get(v2_session_projects))
        .route("/v2/sessions", get(v2_session_list).post(session_create))
        .route("/v2/neo/session", post(crate::session_routes::neo_session))
        // Private local operator endpoint, not a public SDK operation.
        .route("/cabinet", get(crate::state::cabinet::get).post(crate::state::cabinet::post))
        .route(
            "/v2/sessions/external/catalog",
            get(crate::external_agent::external_catalog),
        )
        .route(
            "/v2/sessions/external/import",
            post(crate::external_agent::external_import),
        )
        .route("/v2/sessions/status", get(session_status))
        .route("/v2/sessions/import", post(session_import))
        .route("/v2/sessions/export", post(sessions_export))
        .route(
            "/v2/sessions/:session_id",
            get(session_get)
                .patch(session_update)
                .delete(session_delete),
        )
        .route(
            "/v2/sessions/:session_id/external/options",
            get(crate::external_agent::external_options_get)
                .post(crate::external_agent::external_options_set),
        )
        .route("/v2/sessions/:session_id/messages", get(v2_message_list))
        .route(
            "/v2/sessions/:session_id/messages/:message_id",
            get(message_get).delete(message_delete),
        )
        .route(
            "/v2/sessions/:session_id/messages/:message_id/parts/:part_id",
            delete(part_delete).patch(part_update),
        )
        .route(
            "/v2/sessions/:session_id/children",
            get(v2_session_children),
        )
        .route("/v2/sessions/:session_id/runtime", get(v2_session_runtime))
        .route(
            "/v2/sessions/:session_id/control",
            get(crate::session_control::get_control)
                .post(crate::session_control::claim_control)
                .delete(crate::session_control::release_control),
        )
        .route(
            "/v2/sessions/:session_id/participants",
            get(crate::session_control::list_participants),
        )
        .route(
            "/v2/sessions/:session_id/directory-options",
            get(session_directory_options),
        )
        .route("/v2/sessions/:session_id/todos", get(session_todo_list))
        .route("/v2/sessions/:session_id/fork", post(session_fork))
        .route("/v2/sessions/:session_id/diff", get(session_diff))
        .route("/v2/sessions/:session_id/undo-tree", get(session_undo_tree))
        .route(
            "/v2/sessions/:session_id/prompt",
            // The composer allows 20 MiB raw; base64 and JSON need additional room.
            post(v2_prompt).layer(axum::extract::DefaultBodyLimit::max(28 * 1024 * 1024)),
        )
        .route(
            "/v2/sessions/:session_id/mobile-prompt",
            post(crate::v2_routes::v2_mobile_prompt)
                .layer(axum::extract::DefaultBodyLimit::max(28 * 1024 * 1024)),
        )
        .route("/v2/sessions/:session_id/prompt-if-idle", post(crate::v2_routes::v2_prompt_if_idle))
        .route(
            "/v2/sessions/:session_id/prompt-async",
            post(v2_prompt_async),
        )
        .route("/v2/sessions/:session_id/abort", post(session_abort))
        .route(
            "/v2/sessions/:session_id/compose-checkpoints",
            get(crate::session_prompt_routes::session_compose_checkpoint_list),
        )
        .route(
            "/v2/sessions/:session_id/compose-checkpoints/:checkpoint_id",
            delete(crate::session_prompt_routes::session_compose_checkpoint_discard),
        )
        .route(
            "/v2/sessions/:session_id/compose/:run_id/pause",
            post(crate::session_prompt_routes::session_compose_pause)
                .get(crate::session_prompt_routes::session_compose_pause_status),
        )
        .route(
            "/v2/sessions/:session_id/compose-jobs",
            get(crate::tool_composition::background::list),
        )
        .route(
            "/v2/sessions/:session_id/compose-jobs/:job_id",
            get(crate::tool_composition::background::status)
                .delete(crate::tool_composition::background::stop),
        )
        .route("/v2/sessions/:session_id/compact", post(v2_compact))
        .route("/v2/sessions/:session_id/wait", post(v2_wait))
        .route("/v2/sessions/:session_id/context", get(v2_context))
        .route(
            "/v2/sessions/:session_id/queue",
            get(session_queue).delete(session_queue_clear),
        )
        .route(
            "/v2/sessions/:session_id/queue/pop",
            post(session_queue_pop),
        )
        .route("/v2/sessions/:session_id/commands", post(session_command))
        .route("/v2/sessions/:session_id/shell", post(session_shell).get(session_shell_capabilities))
        .route("/v2/sessions/:session_id/revert", post(session_revert))
        .route("/v2/sessions/:session_id/unrevert", post(session_unrevert))
        .route("/v2/sessions/:session_id/undo", post(session_undo))
        .route("/v2/sessions/:session_id/redo", post(session_redo))
        .route(
            "/v2/sessions/:session_id/summarize",
            post(session_summarize),
        )
        .route("/v2/sessions/:session_id/pin", post(session_set_pin))
        .route(
            "/v2/sessions/:session_id/jobs/:job_id",
            delete(crate::background_job::stop_background_task),
        )
        .merge(management_routes(&state))
        .fallback(plugin_route_dispatch)
        .with_state(state)
        .layer(middleware::from_fn(crate::client_projection::project_json_response))
        .layer(
            TraceLayer::new_for_http()
                .make_span_with(|request: &axum::http::Request<_>| {
                    tracing::info_span!(
                        target: "neoism_agent::perf",
                        "http_request",
                        method = %request.method(),
                        // OAuth browser redirects contain codes and state in
                        // their query. Request spans must never record those
                        // admission capabilities (or other query secrets).
                        uri = %request.uri().path(),
                    )
                })
                .on_request(DefaultOnRequest::new().level(Level::TRACE))
                .on_response(DefaultOnResponse::new().level(Level::INFO)),
        )
        .layer(middleware::from_fn_with_state(
            middleware_state,
            authenticate_request,
        ));
    if allowed_origins.is_empty() {
        router.layer(
            CorsLayer::new()
                .allow_origin(Any)
                .allow_methods(Any)
                .allow_headers(Any),
        )
    } else {
        let origins = allowed_origins
            .iter()
            .filter_map(|origin| origin.parse::<HeaderValue>().ok())
            .collect::<Vec<_>>();
        router.layer(
            CorsLayer::new()
                .allow_origin(origins)
                .allow_methods(Any)
                .allow_headers(Any),
        )
    }
}

fn management_routes(state: &AppState) -> Router<AppState> {
    if !state.management_enabled() {
        return Router::new();
    }
    use crate::management;
    Router::new()
        .route(
            "/v2/management/workspaces",
            get(management::list_workspaces).post(management::create_workspace),
        )
        .route(
            "/v2/management/workspaces/:id",
            get(management::get_workspace)
                .put(management::update_workspace)
                .delete(management::delete_workspace),
        )
        .route(
            "/v2/management/repositories",
            get(management::list_repositories).post(management::create_repository),
        )
        .route(
            "/v2/management/repositories/:id",
            get(management::get_repository)
                .put(management::update_repository)
                .delete(management::delete_repository),
        )
        .route("/v2/management/agents", get(management::list_agents))
        .route(
            "/v2/management/agents/:id",
            get(management::get_agent)
                .post(management::create_agent)
                .put(management::update_agent)
                .delete(management::delete_agent),
        )
        .route("/v2/management/commands", get(management::list_commands))
        .route(
            "/v2/management/commands/:id",
            get(management::get_command)
                .post(management::create_command)
                .put(management::update_command)
                .delete(management::delete_command),
        )
        .route("/v2/management/skills", get(management::list_skills))
        .route(
            "/v2/management/skills/install",
            post(management::install_skill),
        )
        .route(
            "/v2/management/skills/:id",
            get(management::get_skill)
                .post(management::create_skill)
                .put(management::update_skill)
                .delete(management::delete_skill),
        )
        .route(
            "/v2/management/skills/:id/versions",
            get(management::list_skill_versions),
        )
        .route(
            "/v2/management/skills/:id/versions/:version",
            get(management::get_skill_version),
        )
        .route(
            "/v2/management/skills/:id/versions/:version/restore",
            post(management::restore_skill_version),
        )
}

async fn plugin_route_dispatch(
    State(state): State<AppState>,
    request: Request<Body>,
) -> Response {
    // Browser callbacks must resolve their scope/directory from one-time state
    // BEFORE loading any plugin generation. The browser has no worker bearer
    // token, and its query must never select an arbitrary workspace directory.
    if request.method() == Method::GET {
        if let Some(name) = mcp_callback_name(request.uri().path()) {
            let query = match axum::extract::Query::try_from_uri(request.uri()) {
                Ok(query) => query,
                Err(error) => return error.into_response(),
            };
            let claims = request
                .extensions()
                .get::<crate::caller::CallerClaims>()
                .cloned()
                .map(axum::extract::Extension);
            let mut response = crate::mcp_routes::mcp_auth_callback_get(
                State(state),
                claims,
                axum::extract::Path(name),
                query,
                request.headers().clone(),
            )
            .await
            .into_response();
            response.headers_mut().insert(
                header::CACHE_CONTROL,
                HeaderValue::from_static("no-store"),
            );
            response.headers_mut().insert(
                "referrer-policy",
                HeaderValue::from_static("no-referrer"),
            );
            return response;
        }
    }
    let tenant_id = request
        .extensions()
        .get::<crate::caller::CallerClaims>()
        .map_or("local", |claims| claims.tenant_id.as_str())
        .to_string();
    let installation = installation_resource_request(&request);
    let directory = if installation {
        let context = match crate::workflow::installation_context(state.services()) {
            Ok(context) => context,
            Err(error) => return error.into_response(),
        };
        if let Some(claims) = request.extensions().get::<crate::caller::CallerClaims>() {
            if claims.hosted {
                return auth_error(
                    StatusCode::FORBIDDEN,
                    "management.hosted_unsupported",
                    "Global resources are not available to hosted callers",
                );
            }
            let root = context
                .strip_prefix(neoism_agent_service_api::INSTALLATION_CONTEXT_PREFIX)
                .expect("installation context");
            if let Err(error) =
                crate::management::authorize_root(claims, std::path::Path::new(root))
            {
                return error.into_response();
            }
        }
        context
    } else if let Some(directory) = request_directory(&request) {
        if directory.starts_with(neoism_agent_service_api::INSTALLATION_CONTEXT_PREFIX) {
            return auth_error(
                StatusCode::BAD_REQUEST,
                "request.invalid_directory",
                "Use scope=installation for global resources",
            );
        }
        directory
    } else if let Some(matched) = request.extensions().get::<MatchedPluginSession>() {
        matched.directory.clone()
    } else if request.uri().path().starts_with("/v2/plugins/") {
        // Descriptor-validated only: a session may resolve the dispatching
        // workspace solely through a route that declares RouteScope::Session
        // and binds this segment as `session_id`. Guessing from the path let a
        // plugin resource id that collides with a session id teleport dispatch
        // into that session's workspace.
        match find_scoped_plugin_session(
            &state,
            request.uri().path(),
            request.method().as_str(),
            &tenant_id,
        )
        .await
        {
            Some(session) => session.directory,
            None => std::env::current_dir()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned(),
        }
    } else if let Some(session_id) = session_id_from_path(request.uri().path()) {
        match state.inner.store.get_session(session_id).await {
            Ok(Some(session)) => session.directory,
            _ => return StatusCode::NOT_FOUND.into_response(),
        }
    } else {
        std::env::current_dir()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned()
    };
    let snapshot = match state
        .try_plugin_snapshot_for_tenant(&tenant_id, &directory)
        .await
    {
        Ok(snapshot) => snapshot,
        Err(error) => {
            tracing::error!(%error, %tenant_id, %directory, "failed to initialize plugin generation");
            return auth_error(
                StatusCode::SERVICE_UNAVAILABLE,
                "plugin.generation_unavailable",
                "The plugin generation could not be initialized",
            );
        }
    };
    if !snapshot.is_active() {
        return auth_error(
            StatusCode::GONE,
            "plugin.generation_closed",
            "The plugin generation is shut down",
        );
    }
    let websocket_route =
        snapshot
            .runtime_websocket_routes
            .values()
            .find_map(|registered| {
                (registered.route.descriptor.method.as_str() == request.method().as_str())
                    .then(|| {
                        match_plugin_path(
                            &registered.route.descriptor.path,
                            request.uri().path(),
                        )
                    })
                    .flatten()
                    .map(|params| (registered, params))
            });
    if let Some((registered, path_params)) = websocket_route {
        return dispatch_websocket_route(
            registered,
            path_params,
            directory,
            request,
            snapshot.clone(),
            state.clone(),
        )
        .await;
    }
    let runtime_route = snapshot.runtime_routes.values().find_map(|registered| {
        (registered.route.descriptor.method.as_str() == request.method().as_str())
            .then(|| {
                match_plugin_path(&registered.route.descriptor.path, request.uri().path())
            })
            .flatten()
            .map(|params| (registered, params))
    });
    if let Some((registered, path_params)) = runtime_route {
        return dispatch_runtime_route(
            registered,
            path_params,
            directory,
            request,
            snapshot.clone(),
            state.clone(),
        )
        .await;
    }
    StatusCode::NOT_FOUND.into_response()
}

#[derive(Clone, Debug)]
struct MatchedPluginSession {
    session_id: String,
    directory: String,
}

/// Find the session a plugin route path is scoped to, accepting a path
/// segment as a session id ONLY when a registered route descriptor declares
/// `RouteScope::Session` and binds that exact segment as `session_id`. A
/// plugin resource id that merely collides with a session id never matches:
/// its route's descriptor binds a different parameter.
async fn find_scoped_plugin_session(
    state: &AppState,
    path: &str,
    method: &str,
    tenant_id: &str,
) -> Option<neoism_agent_core::SessionInfo> {
    for candidate_id in path.split('/').filter(|segment| !segment.is_empty()).rev() {
        let Some(session) = state
            .inner
            .store
            .get_session(candidate_id)
            .await
            .ok()
            .flatten()
        else {
            continue;
        };
        let snapshot = state
            .try_plugin_snapshot_for_session_tenant(
                tenant_id,
                &session.directory,
                session.id.as_str(),
            )
            .await
            .ok()?;
        if snapshot_matches_session_route(&snapshot, method, path, session.id.as_str()) {
            return Some(session);
        }
    }
    None
}

async fn resolve_scoped_plugin_session(
    state: &AppState,
    path: &str,
    method: &str,
    claims: &crate::caller::CallerClaims,
) -> Result<Option<MatchedPluginSession>, Response> {
    let Some(session) =
        find_scoped_plugin_session(state, path, method, &claims.tenant_id).await
    else {
        return Ok(None);
    };
    if !allows_session_or_ancestor(state, claims, &session)
        .await
        .map_err(|error| {
            tracing::warn!(%error, "failed to authorize plugin session ancestry");
            auth_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "auth.lookup_failed",
                "Failed to authorize the session",
            )
        })?
    {
        return Err(auth_error(
            StatusCode::FORBIDDEN,
            "auth.session_forbidden",
            "The caller is not authorized for this session or directory",
        ));
    }
    Ok(Some(MatchedPluginSession {
        session_id: session.id.to_string(),
        directory: session.directory,
    }))
}

fn snapshot_matches_session_route(
    snapshot: &neoism_agent_plugin_api::RegistrySnapshot,
    method: &str,
    path: &str,
    session_id: &str,
) -> bool {
    snapshot.runtime_routes.values().any(|registered| {
        registered.route.descriptor.scope == neoism_agent_plugin_api::RouteScope::Session
            && registered.route.descriptor.method.as_str() == method
            && match_plugin_path(&registered.route.descriptor.path, path)
                .and_then(|params| params.get("session_id").cloned())
                .as_deref()
                == Some(session_id)
    }) || snapshot
        .runtime_websocket_routes
        .values()
        .any(|registered| {
            registered.route.descriptor.scope
                == neoism_agent_plugin_api::RouteScope::Session
                && registered.route.descriptor.method.as_str() == method
                && match_plugin_path(&registered.route.descriptor.path, path)
                    .and_then(|params| params.get("session_id").cloned())
                    .as_deref()
                    == Some(session_id)
        })
}

struct HostWebSocket(WebSocket);

impl neoism_agent_plugin_api::PluginWebSocket for HostWebSocket {
    fn receive<'a>(
        &'a mut self,
    ) -> neoism_agent_plugin_api::PluginFuture<
        'a,
        Option<neoism_agent_plugin_api::WebSocketMessage>,
    > {
        Box::pin(async move {
            use neoism_agent_plugin_api::WebSocketMessage as PluginMessage;
            Ok(match self.0.recv().await {
                Some(Ok(Message::Text(value))) => {
                    Some(PluginMessage::Text(value.to_string()))
                }
                Some(Ok(Message::Binary(value))) => {
                    Some(PluginMessage::Binary(value.to_vec()))
                }
                Some(Ok(Message::Ping(value))) => {
                    Some(PluginMessage::Ping(value.to_vec()))
                }
                Some(Ok(Message::Pong(value))) => {
                    Some(PluginMessage::Pong(value.to_vec()))
                }
                Some(Ok(Message::Close(_))) | None => Some(PluginMessage::Close),
                Some(Err(error)) => {
                    return Err(neoism_agent_plugin_api::PluginRuntimeError::new(
                        error.to_string(),
                    ))
                }
            })
        })
    }

    fn send<'a>(
        &'a mut self,
        message: neoism_agent_plugin_api::WebSocketMessage,
    ) -> neoism_agent_plugin_api::PluginFuture<'a, ()> {
        Box::pin(async move {
            use neoism_agent_plugin_api::WebSocketMessage as PluginMessage;
            let message = match message {
                PluginMessage::Text(value) => Message::Text(value.into()),
                PluginMessage::Binary(value) => Message::Binary(value.into()),
                PluginMessage::Ping(value) => Message::Ping(value.into()),
                PluginMessage::Pong(value) => Message::Pong(value.into()),
                PluginMessage::Close => Message::Close(None),
            };
            self.0.send(message).await.map_err(|error| {
                neoism_agent_plugin_api::PluginRuntimeError::new(error.to_string())
            })
        })
    }
}

async fn dispatch_websocket_route(
    registered: &neoism_agent_plugin_api::RegisteredWebSocketRouteContribution,
    path: std::collections::BTreeMap<String, String>,
    directory: String,
    request: Request<Body>,
    generation_lease: crate::workspace_runtime::PluginGenerationLease,
    state: AppState,
) -> Response {
    if generation_lease.ensure_active().is_err() {
        return auth_error(
            StatusCode::GONE,
            "plugin.generation_closed",
            "The plugin generation is shut down",
        );
    }
    if let Err(response) = validate_plugin_route_scope(
        &registered.route.descriptor,
        &path,
        &directory,
        &state,
    )
    .await
    {
        return response;
    }
    let (mut parts, _) = request.into_parts();
    let query =
        url::form_urlencoded::parse(parts.uri.query().unwrap_or_default().as_bytes())
            .fold(
                std::collections::BTreeMap::<String, Vec<String>>::new(),
                |mut output, (key, value)| {
                    output
                        .entry(key.into_owned())
                        .or_default()
                        .push(value.into_owned());
                    output
                },
            );
    let headers = parts
        .headers
        .iter()
        .filter_map(|(name, value)| {
            value
                .to_str()
                .ok()
                .map(|value| (name.to_string(), value.to_string()))
        })
        .collect();
    let claims = parts.extensions.get::<crate::caller::CallerClaims>();
    let route_request = neoism_agent_plugin_api::RouteRequest {
        tenant_id: claims.map(|claims| claims.tenant_id.clone()),
        hosted: claims.is_some_and(|claims| claims.hosted),
        workspace_id: claims.and_then(|claims| claims.workspace_id.clone()),
        workspace: Some(std::path::PathBuf::from(directory)),
        session_id: path.get("session_id").cloned(),
        actor: claims.map(|claims| claims.subject.clone()),
        generation: Some(generation_lease.generation),
        path,
        query,
        headers,
        body: serde_json::Value::Null,
    };
    let session = match crate::workspace_runtime::scope_generation(
        generation_lease.clone(),
        registered.route.handler.prepare(route_request),
    )
    .await
    {
        Ok(session) => session,
        Err(error) => {
            return auth_error(
                StatusCode::BAD_REQUEST,
                "plugin.websocket_rejected",
                &error.to_string(),
            )
        }
    };
    let upgrade = match WebSocketUpgrade::from_request_parts(&mut parts, &()).await {
        Ok(upgrade) => upgrade,
        Err(error) => return error.into_response(),
    };
    let mut cancellation = generation_lease.websocket_cancellation();
    upgrade
        .on_upgrade(move |socket| async move {
            let _ = crate::workspace_runtime::scope_generation(
                generation_lease,
                async move {
                    tokio::select! {
                        result = session.run(Box::new(HostWebSocket(socket))) => result,
                        _ = cancellation.changed() => Ok(()),
                    }
                },
            )
            .await;
        })
        .into_response()
}

async fn dispatch_runtime_route(
    registered: &neoism_agent_plugin_api::RegisteredRouteContribution,
    path_params: std::collections::BTreeMap<String, String>,
    directory: String,
    request: Request<Body>,
    generation: crate::workspace_runtime::PluginGenerationLease,
    state: AppState,
) -> Response {
    if generation.ensure_active().is_err() {
        return auth_error(
            StatusCode::GONE,
            "plugin.generation_closed",
            "The plugin generation is shut down",
        );
    }
    if let Err(response) = validate_plugin_route_scope(
        &registered.route.descriptor,
        &path_params,
        &directory,
        &state,
    )
    .await
    {
        return response;
    }
    let (parts, body) = request.into_parts();
    let mut query = std::collections::BTreeMap::<String, Vec<String>>::new();
    for (key, value) in
        url::form_urlencoded::parse(parts.uri.query().unwrap_or_default().as_bytes())
    {
        query
            .entry(key.into_owned())
            .or_default()
            .push(value.into_owned());
    }
    let headers = parts
        .headers
        .iter()
        .filter_map(|(name, value)| {
            value
                .to_str()
                .ok()
                .map(|value| (name.to_string(), value.to_string()))
        })
        .collect();
    let body = match to_bytes(body, 16 * 1024 * 1024).await {
        Ok(bytes) if bytes.is_empty() => serde_json::Value::Null,
        Ok(bytes) => match serde_json::from_slice(&bytes) {
            Ok(value) => value,
            Err(error) => {
                return auth_error(
                    StatusCode::BAD_REQUEST,
                    "request.invalid_json",
                    &error.to_string(),
                )
            }
        },
        Err(error) => {
            return auth_error(
                StatusCode::PAYLOAD_TOO_LARGE,
                "request.body_too_large",
                &error.to_string(),
            )
        }
    };
    let claims = parts.extensions.get::<crate::caller::CallerClaims>();
    let actor = claims.map(|claims| claims.subject.clone());
    let workspace_id = claims
        .and_then(|claims| claims.workspace_id.clone())
        .or_else(|| {
            (!claims.is_some_and(|claims| claims.hosted))
                .then(|| {
                    query
                        .get("workspaceId")
                        .and_then(|values| values.first())
                        .cloned()
                })
                .flatten()
        });
    let session_id = path_params.get("session_id").cloned();
    let request = neoism_agent_plugin_api::RouteRequest {
        tenant_id: claims.map(|claims| claims.tenant_id.clone()),
        hosted: claims.is_some_and(|claims| claims.hosted),
        workspace_id,
        workspace: Some(std::path::PathBuf::from(directory)),
        session_id,
        actor,
        generation: Some(generation.generation),
        path: path_params,
        query,
        headers,
        body,
    };
    match crate::workspace_runtime::scope_generation(
        generation,
        registered.route.handler.handle(request),
    )
    .await
    {
        Ok(plugin_response) => {
            let status = StatusCode::from_u16(plugin_response.status)
                .unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
            let content_type = plugin_response
                .headers
                .get("content-type")
                .map(String::as_str)
                .unwrap_or("application/json");
            let body = if content_type.starts_with("text/") {
                plugin_response
                    .body
                    .as_str()
                    .unwrap_or_default()
                    .to_string()
            } else {
                plugin_response.body.to_string()
            };
            let mut response = Response::builder().status(status);
            for (name, value) in plugin_response.headers {
                response = response.header(name, value);
            }
            response.body(Body::from(body)).unwrap_or_else(|error| {
                auth_error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "plugin.invalid_response",
                    &error.to_string(),
                )
            })
        }
        Err(error) => auth_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "plugin.route_failed",
            &error.to_string(),
        ),
    }
}

async fn validate_plugin_route_scope(
    descriptor: &neoism_agent_plugin_api::RouteDescriptor,
    path: &std::collections::BTreeMap<String, String>,
    directory: &str,
    state: &AppState,
) -> Result<(), Response> {
    match descriptor.scope {
        neoism_agent_plugin_api::RouteScope::Workspace => Ok(()),
        neoism_agent_plugin_api::RouteScope::Session => {
            let session_id = path.get("session_id").ok_or_else(|| {
                auth_error(
                    StatusCode::BAD_REQUEST,
                    "plugin.session_scope_required",
                    "This plugin route requires a session scope",
                )
            })?;
            match state.inner.store.get_session(session_id).await {
                Ok(Some(session))
                    if crate::workspace_runtime::canonical_location(
                        &session.directory,
                    ) == crate::workspace_runtime::canonical_location(directory) =>
                {
                    Ok(())
                }
                Ok(Some(_)) => Err(auth_error(
                    StatusCode::FORBIDDEN,
                    "plugin.session_workspace_mismatch",
                    "The session does not belong to this workspace",
                )),
                Ok(None) => Err(auth_error(
                    StatusCode::NOT_FOUND,
                    "plugin.session_not_found",
                    "Session not found",
                )),
                Err(error) => Err(auth_error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "plugin.session_lookup_failed",
                    &error.to_string(),
                )),
            }
        }
    }
}

fn match_plugin_path(
    pattern: &str,
    path: &str,
) -> Option<std::collections::BTreeMap<String, String>> {
    let pattern = pattern.trim_matches('/').split('/').collect::<Vec<_>>();
    let path = path.trim_matches('/').split('/').collect::<Vec<_>>();
    if pattern.len() != path.len() {
        return None;
    }
    let mut params = std::collections::BTreeMap::new();
    for (pattern, value) in pattern.into_iter().zip(path) {
        if let Some(name) = pattern.strip_prefix(':') {
            params.insert(name.to_string(), value.to_string());
        } else if pattern != value {
            return None;
        }
    }
    Some(params)
}

/// Authorize a session directly, or through an authorized ancestor in the
/// same workspace and directory. Older internally-spawned subagent sessions
/// did not copy the tenant marker from their parent, so direct authorization
/// alone makes a legitimately shared child impossible to open.
async fn allows_session_or_ancestor(
    state: &AppState,
    claims: &crate::caller::CallerClaims,
    session: &neoism_agent_core::SessionInfo,
) -> anyhow::Result<bool> {
    if crate::caller::allows_session(claims, session) {
        return Ok(true);
    }
    if !crate::caller::allows_directory(claims, &session.directory) {
        return Ok(false);
    }
    if claims.workspace_id.as_ref().is_some_and(|workspace_id| {
        session
            .workspace_id
            .as_ref()
            .is_none_or(|session_workspace| {
                session_workspace.to_string() != *workspace_id
            })
    }) {
        return Ok(false);
    }

    let descendant_directory =
        crate::workspace_runtime::canonical_location(&session.directory);
    let descendant_workspace = session.workspace_id.clone();
    let mut parent_id = session.parent_id.clone();
    let mut seen = std::collections::BTreeSet::new();
    for _ in 0..16 {
        let Some(id) = parent_id else {
            return Ok(false);
        };
        if !seen.insert(id.to_string()) {
            return Ok(false);
        }
        let Some(parent) = state.inner.store.get_session(id.as_str()).await? else {
            return Ok(false);
        };
        if parent.workspace_id != descendant_workspace
            || crate::workspace_runtime::canonical_location(&parent.directory)
                != descendant_directory
        {
            return Ok(false);
        }
        if crate::caller::allows_session(claims, &parent) {
            return Ok(true);
        }
        parent_id = parent.parent_id;
    }
    Ok(false)
}

async fn authenticate_request(
    State(state): State<AppState>,
    mut request: Request<Body>,
    next: Next,
) -> Response {
    use neoism_agent_service_api::daemon_credential::{LOCAL_WORKFLOW_CATALOG_PATH, LOCAL_PROMPT_WORKFLOW_PATH};
    let management = request.uri().path() == LOCAL_PROMPT_WORKFLOW_PATH;
    let signed_daemon = request
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| {
            v.starts_with(&format!(
                "Bearer {}.",
                neoism_agent_service_api::daemon_credential::PREFIX
            ))
        });
    if !signed_daemon && !management && request.uri().path() != LOCAL_WORKFLOW_CATALOG_PATH
        && (request.method() == Method::OPTIONS
            || request.uri().path() == "/v2/health"
            || is_ticketed_pty_connect(&request)
            || is_mcp_oauth_callback_get(&request))
    {
        return next.run(request).await;
    }
    let supplied = request
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "));
    let authenticated = if let Some(token) = supplied.filter(|v| v.starts_with(crate::wake_pair::PREFIX)) {
        let scope = crate::wake_pair::authorize(&state, request.method(), request.uri(), token).await;
        if scope.is_some() && request.method() == Method::POST
            && !crate::wake_pair::allow_text_prompt(request.body_mut()).await
        {
            return auth_error(StatusCode::BAD_REQUEST, "wake.invalid_prompt", "Local wake accepts only prompt text");
        }
        scope.map(Some).ok_or_else(|| "invalid local wake scope".to_owned())
    } else { state.inner.caller_policy.authenticate_request(supplied).await };
    let claims = match authenticated {
        Ok(claims) => claims,
        Err(message) => {
            return auth_error(StatusCode::UNAUTHORIZED, "auth.invalid_token", &message)
        }
    };
    if claims.as_ref().is_some_and(|c| c.subject == neoism_agent_service_api::daemon_credential::CABINET_SUBJECT)
        && (!signed_daemon || request.uri().path() != "/cabinet" || !matches!(*request.method(), Method::GET | Method::POST))
    {
        return auth_error(StatusCode::FORBIDDEN, "auth.cabinet_forbidden", "Operation outside Cabinet capability");
    }
    if request.uri().path() == LOCAL_WORKFLOW_CATALOG_PATH || management
        || claims.as_ref().is_some_and(|claims| claims.is_local_workflow_catalog() || claims.is_local_prompt_workflow())
    {
        let Some(root) = local_workflow_catalog_root(claims.as_ref().filter(|_| signed_daemon), &request, state.services().hosted || state.services().workspace_worker.is_some()) else {
            return auth_error(StatusCode::FORBIDDEN, "auth.local_workflow_catalog_forbidden", "Local workflow catalog requires its dedicated workspace credential");
        };
        if management {
            return crate::local_prompt_workflow::handle(&state, root, request.into_body()).await;
        }
        if !to_bytes(request.into_body(), 0).await.is_ok_and(|bytes| bytes.is_empty()) {
            return auth_error(StatusCode::BAD_REQUEST, "auth.local_workflow_catalog_body", "Workflow catalog accepts no request body");
        }
        return match crate::workflow::local_workspace_catalog(&state, root).await {
            Ok(value) => axum::Json(value).into_response(),
            Err(error) => error.into_response(),
        };
    }
    let system_metadata = claims.as_ref().is_some_and(|c| c.is_system_workflow())
        && system_metadata_path(request.uri().path());
    let mut request_guard = None;
    let mut audit_tenant = None;
    let mut audit_subject = None;
    if let Some(claims) = claims {
        if claims.is_system_workflow()
            && !neoism_agent_service_api::daemon_credential::system_workflow_allows(
                request.method().as_str(),
                request.uri().path(),
            )
        {
            return auth_error(
                StatusCode::FORBIDDEN,
                "auth.system_workflow_forbidden",
                "Operation outside system workflow capability",
            );
        }
        request_guard = match state.inner.caller_policy.begin_request(&claims) {
            Ok(guard) => Some(guard),
            Err(message) => {
                return auth_error(
                    StatusCode::TOO_MANY_REQUESTS,
                    "quota.exceeded",
                    message,
                )
            }
        };
        audit_tenant = Some(claims.tenant_id.clone());
        audit_subject = Some(claims.subject.clone());
        if state.services().workspace_worker.is_some() {
            if !worker_scope_allows(&claims, &request) {
                return auth_error(
                    StatusCode::FORBIDDEN,
                    "auth.worker_scope",
                    "The worker credential does not permit this operation",
                );
            }
            if request.uri().path() == "/v2/events"
                && request_session_id(request.uri()).is_none()
                && state
                    .services()
                    .workspace_worker
                    .as_ref()
                    .is_some_and(|worker| {
                        claims.directory_prefixes.first().is_none_or(|prefix| {
                            std::fs::canonicalize(prefix).ok().as_deref()
                                != Some(worker.root())
                        })
                    })
            {
                return auth_error(
                    StatusCode::FORBIDDEN,
                    "auth.event_scope",
                    "Directory-restricted worker streams must select a session",
                );
            }
            if requires_directory_scope(request.uri().path())
                && request_directory(&request).is_none()
            {
                let Some(prefix) = claims.directory_prefixes.first() else {
                    return auth_error(
                        StatusCode::FORBIDDEN,
                        "auth.directory_scope",
                        "The worker credential has no directory scope",
                    );
                };
                let root = match axum::http::HeaderValue::from_str(prefix) {
                    Ok(root) => root,
                    Err(_) => {
                        return auth_error(
                            StatusCode::INTERNAL_SERVER_ERROR,
                            "worker.invalid_root",
                            "The worker directory cannot be represented as a header",
                        )
                    }
                };
                request.headers_mut().insert("x-neoism-directory", root);
            }
        }
        // Installation scope authorizes the adapter's real storage root, not
        // an optional project directory used by older clients for config lookup.
        let requested_directory = if installation_resource_request(&request) {
            match crate::workflow::installation_context(state.services()) {
                Ok(context) => context
                    .strip_prefix(neoism_agent_service_api::INSTALLATION_CONTEXT_PREFIX)
                    .map(str::to_owned),
                Err(error) => return error.into_response(),
            }
        } else {
            request_directory(&request)
        };
        if let Some(directory) = requested_directory.as_deref() {
            if !crate::caller::allows_directory(&claims, &directory) {
                return auth_error(
                    StatusCode::FORBIDDEN,
                    "auth.directory_forbidden",
                    "The caller is not authorized for this directory",
                );
            }
        }
        let peer_provider_auth = workspace_peer_provider_auth(
            &claims.tenant_id,
            claims.workspace_id.as_deref(),
            request.uri().path(),
        );
        if claims.hosted
            && !peer_provider_auth
            && !(state.services().workspace_worker.is_some()
                && (request
                    .uri()
                    .path()
                    .starts_with("/v2/plugins/dev.neoism.workflows")
                    || (provider_auth_path(request.uri().path())
                        && worker_scope_allows(&claims, &request))
                    || claims.resolved.as_ref().is_some_and(|resolved| {
                        resolved
                            .scopes
                            .iter()
                            .any(|scope| scope == "workspace:admin")
                    })))
            && matches!(
                operation_class(&request),
                OperationClass::HostedUnsupported
                    | OperationClass::ManagementRead
                    | OperationClass::ManagementMutation
            )
        {
            return auth_error(
                StatusCode::FORBIDDEN,
                "auth.hosted_route_forbidden",
                "This global credential or configuration route is unavailable in hosted mode",
            );
        }
        // Process-global observation is local-only. In particular a signed
        // workspace credential must never expose another workspace's runs.
        if request.uri().path().starts_with("/v2/execution-activity")
            && !allows_global_execution_observation(&claims)
        {
            return auth_error(
                StatusCode::FORBIDDEN,
                "auth.aggregate_scope_forbidden",
                "Global execution observation requires unscoped local access",
            );
        }
        let query_session_id = request_session_id(request.uri());
        let plugin_path = request.uri().path().starts_with("/v2/plugins/");
        let matched_plugin_session = if plugin_path {
            match resolve_scoped_plugin_session(
                &state,
                request.uri().path(),
                request.method().as_str(),
                &claims,
            )
            .await
            {
                Ok(matched) => matched,
                Err(response) => return response,
            }
        } else {
            None
        };
        let mut owned_session = if plugin_path {
            matched_plugin_session
                .as_ref()
                .map(|matched| matched.session_id.clone())
                .or(query_session_id)
        } else {
            session_id_from_path(request.uri().path())
                .map(str::to_string)
                .or(query_session_id)
        };
        if owned_session.is_none() {
            if let Some(request_id) = interaction_id_from_path(request.uri().path()) {
                match state.inner.store.interaction_session_id(request_id).await {
                    Ok(session_id) => owned_session = session_id,
                    Err(error) => {
                        tracing::warn!(%error, "failed to authorize interaction owner");
                        return auth_error(
                            StatusCode::INTERNAL_SERVER_ERROR,
                            "auth.lookup_failed",
                            "Failed to authorize the interaction",
                        );
                    }
                }
            }
        }
        let mut authorized_session = false;
        if let Some(session_id) = owned_session.as_deref() {
            let session = if claims.hosted || claims.tenant_id != "local" {
                state
                    .inner
                    .store
                    .get_session_for_tenant(&claims.tenant_id, session_id)
                    .await
            } else {
                state.inner.store.get_session(session_id).await
            };
            match session {
                Ok(Some(session)) => {
                    let allowed = if claims.hosted || claims.tenant_id != "local" {
                        Ok(crate::caller::allows_session(&claims, &session))
                    } else {
                        allows_session_or_ancestor(&state, &claims, &session).await
                    };
                    match allowed {
                        Ok(true) => authorized_session = true,
                        Ok(false) => {
                            return auth_error(
                            StatusCode::FORBIDDEN,
                            "auth.session_forbidden",
                            "The caller is not authorized for this session or directory",
                        );
                        }
                        Err(error) => {
                            tracing::warn!(%error, "failed to authorize session ancestry");
                            return auth_error(
                                StatusCode::INTERNAL_SERVER_ERROR,
                                "auth.lookup_failed",
                                "Failed to authorize the session",
                            );
                        }
                    }
                }
                Err(error) => {
                    tracing::warn!(%error, "failed to authorize session owner");
                    return auth_error(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        "auth.lookup_failed",
                        "Failed to authorize the session",
                    );
                }
                Ok(None) if claims.hosted || claims.tenant_id != "local" => {
                    return auth_error(
                        StatusCode::NOT_FOUND,
                        "auth.session_not_found",
                        "Session not found",
                    );
                }
                _ => {}
            }
        }
        if authorized_session && requires_session_control(&request) {
            if let Some(session_id) = owned_session.as_deref() {
                match state
                    .inner
                    .store
                    .session_control(&claims.tenant_id, session_id)
                    .await
                {
                    Ok(Some(control))
                        if control.lease_expires_at > crate::now_millis()
                            && control.controller_subject != claims.subject =>
                    {
                        return auth_error(
                            StatusCode::CONFLICT,
                            "session.controlled",
                            "Another actor currently controls this session",
                        );
                    }
                    Ok(_) => {}
                    Err(error) => {
                        tracing::warn!(%error, "failed to authorize session control");
                        return auth_error(
                            StatusCode::INTERNAL_SERVER_ERROR,
                            "auth.lookup_failed",
                            "Failed to authorize session control",
                        );
                    }
                }
            }
        }
        if claims.hosted
            && authorized_session
            && !matches!(
                *request.method(),
                Method::GET | Method::HEAD | Method::OPTIONS
            )
        {
            if let Some(session_id) = owned_session.as_deref() {
                if let Err(error) = state
                    .inner
                    .store
                    .record_session_participant(
                        &claims.tenant_id,
                        session_id,
                        &claims.subject,
                        claims.actor_type_label(),
                    )
                    .await
                {
                    tracing::warn!(%error, "failed to record session participant");
                }
            }
        }
        if claims.hosted
            && requested_directory.is_none()
            && !authorized_session
            && requires_directory_scope(request.uri().path())
        {
            return auth_error(
                StatusCode::BAD_REQUEST,
                "auth.directory_scope_required",
                "This hosted route requires an authorized session or directory scope",
            );
        }
        if let Some(matched) = matched_plugin_session {
            request.extensions_mut().insert(matched);
        }
        request.extensions_mut().insert(claims);
    }
    let method = request.method().to_string();
    let path = request.uri().path().to_string();
    let response = next.run(request).await;
    let response = if system_metadata && response.status().is_success() {
        redact_system_metadata_response(response).await
    } else {
        response
    };
    if let Some(tenant_id) = audit_tenant {
        let entry = neoism_agent_core::AuditEntry {
            id: neoism_agent_core::Id::ascending(neoism_agent_core::IdKind::Audit)
                .to_string(),
            tenant_id,
            subject: audit_subject,
            method,
            path,
            status: response.status().as_u16(),
            created: crate::now_millis(),
        };
        if let Err(error) = state.inner.store.append_audit(&entry).await {
            tracing::warn!(%error, "failed to append hosted audit entry");
        }
    }
    drop(request_guard);
    response
}

fn system_metadata_path(path: &str) -> bool {
    matches!(
        path,
        "/v2/health"
            | "/v2/meta"
            | "/v2/capabilities"
            | "/v2/providers"
            | "/v2/providers/configured"
            | "/v2/agents"
            | "/v2/models"
            | "/v2/commands"
            | "/v2/tools"
    )
}

async fn redact_system_metadata_response(response: Response) -> Response {
    let (mut parts, body) = response.into_parts();
    let value = match axum::body::to_bytes(body, 32 * 1024 * 1024)
        .await
        .ok()
        .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
    {
        Some(value) => safe_system_metadata(value),
        None => {
            return auth_error(
                StatusCode::BAD_GATEWAY,
                "system.invalid_metadata",
                "Invalid catalog response",
            )
        }
    };
    parts.headers.remove(header::CONTENT_LENGTH);
    parts.headers.remove(header::SET_COOKIE);
    Response::from_parts(
        parts,
        Body::from(serde_json::to_vec(&value).unwrap_or_default()),
    )
}

/// Positive projection: never forward provider keys, URLs, headers, options,
/// agent prompts, command templates, tool schemas/defaults or arbitrary config.
fn safe_system_metadata(value: serde_json::Value) -> serde_json::Value {
    use serde_json::Value;
    match value {
        Value::Array(values) => {
            Value::Array(values.into_iter().map(safe_system_metadata).collect())
        }
        Value::Object(values) => Value::Object(
            values
                .into_iter()
                .filter_map(|(key, value)| {
                    let value = match key.as_str() {
                        // Capability consumers require these flags to distinguish
                        // available plugins from explicitly disabled ones.
                        "enabled" | "disableable" => match value {
                            Value::Bool(_) => value,
                            _ => return None,
                        },
                        "models" | "variants" | "default" => match value {
                            Value::Object(map) => Value::Object(
                                map.into_iter()
                                    .map(|(k, v)| (k, safe_system_metadata(v)))
                                    .collect(),
                            ),
                            other => safe_system_metadata(other),
                        },
                        "all" | "providers" | "connected" | "agents" | "commands"
                        | "tools" | "items" | "id" | "name" | "label" | "description"
                        | "source" | "providerId" | "providerID" | "model"
                        | "modelID" | "mode" | "hidden" | "native" | "color"
                        | "status" | "releaseDate" | "limit" | "context" | "input"
                        | "output" | "cost" | "capabilities" | "attachment"
                        | "reasoning" | "temperature" | "toolcall" | "modalities"
                        | "text" | "image" | "audio" | "video" | "pdf" | "healthy"
                        | "version" | "deployment" | "executionAvailable"
                        | "defaultAgent" | "variant" => safe_system_metadata(value),
                        _ => return None,
                    };
                    Some((key, value))
                })
                .collect(),
        ),
        other => other,
    }
}

#[cfg(test)]
mod system_metadata_tests {
    use super::*;

    #[tokio::test]
    async fn workflow_capabilities_preserve_enabled_and_disabled_flags() {
        let capabilities = vec![
            neoism_agent_core::CapabilityInfo {
                id: "neoism.mcp".into(), version: "1.0.0".into(),
                enabled: true, disableable: true, source: "internal-plugin".into(),
                plugin_id: None, api_prefix: None, reason: None,
            },
            neoism_agent_core::CapabilityInfo {
                id: "neoism.goals".into(), version: "1.0.0".into(),
                enabled: false, disableable: false, source: "internal-plugin".into(),
                plugin_id: None, api_prefix: None, reason: None,
            },
        ];
        let response = redact_system_metadata_response(axum::Json(&capabilities).into_response()).await;
        assert_eq!(response.status(), StatusCode::OK);
        let body = axum::body::to_bytes(response.into_body(), 4096).await.unwrap();
        let projected: Vec<neoism_agent_core::CapabilityInfo> = serde_json::from_slice(&body).unwrap();
        assert_eq!(projected, capabilities);
    }

    #[test]
    fn capability_flags_cannot_smuggle_configuration_through_redaction() {
        assert_eq!(safe_system_metadata(serde_json::json!({
            "id":"neoism.mcp", "enabled":{"key":"secret"},
            "disableable":"secret", "options":{"token":"secret"}
        })), serde_json::json!({"id":"neoism.mcp"}));
    }

    #[test]
    fn workflow_catalog_projection_drops_secrets_and_executable_configuration() {
        let safe = safe_system_metadata(serde_json::json!({
            "all": [{"id":"p", "name":"Provider", "key":"secret", "env":["SECRET"],
                "options":{"apiKey":"secret"}, "models":{"m":{
                    "id":"m", "name":"Model", "limit":{"context":1234},
                    "headers":{"Authorization":"secret"}, "api":{"url":"https://secret.invalid"},
                    "options":{"token":"secret"}, "variants":{"fast":{"name":"Fast","headers":{"key":"secret"}}}
                }}}],
            "default":{"p":"m"}, "connected":["p"],
            "agents":[{"name":"build","prompt":"private prompt","options":{"key":"secret"}}],
            "commands":[{"name":"review","template":"private shell","description":"Review"}]
        }));
        assert_eq!(safe["all"][0]["models"]["m"]["limit"]["context"], 1234);
        assert_eq!(safe["default"]["p"], "m");
        assert_eq!(safe["connected"][0], "p");
        let text = safe.to_string();
        for private in [
            "secret",
            "private prompt",
            "private shell",
            "apiKey",
            "Authorization",
        ] {
            assert!(!text.contains(private), "{text}");
        }
    }
}

fn requires_session_control(request: &Request<Body>) -> bool {
    let path = request.uri().path();
    if matches!(*request.method(), Method::GET | Method::HEAD) {
        // Composition status/results use the same control lease as pause/stop.
        return path.strip_prefix("/v2/sessions/").is_some_and(|rest| {
            let mut parts = rest.split('/');
            matches!(rest.split_once('/'), Some((session, "compose-checkpoints" | "compose-jobs")) if !session.is_empty()) || matches!(
                (parts.next(), parts.next(), parts.next(), parts.next(), parts.next()),
                (Some(session), Some("compose"), Some(run), Some("pause"), None)
                | (Some(session), Some("compose-jobs"), Some(run), None, None)
                    if !session.is_empty() && !run.is_empty()
            )
        });
    }
    if *request.method() == Method::OPTIONS {
        return false;
    }
    !path.ends_with("/control")
        && (path.contains("/sessions/")
            || path.starts_with("/session/")
            || interaction_id_from_path(path).is_some())
}

fn is_mcp_oauth_callback_get(request: &Request<Body>) -> bool {
    request.method() == Method::GET
        && mcp_callback_name(request.uri().path()).is_some()
        && url::form_urlencoded::parse(
            request.uri().query().unwrap_or_default().as_bytes(),
        )
        .any(|(key, value)| key == "state" && !value.is_empty())
}

fn mcp_callback_name(path: &str) -> Option<String> {
    let name = path
        .strip_prefix("/v2/plugins/dev.neoism.mcp/")?
        .strip_suffix("/auth/callback")?;
    if name.is_empty() || name.contains('/') {
        return None;
    }
    // Decode one path segment, preserving literal '+' (not query whitespace).
    let encoded = format!("name={}", name.replace('+', "%2B").replace('&', "%26"));
    url::form_urlencoded::parse(encoded.as_bytes())
        .next()
        .map(|(_, name)| name.into_owned())
}

fn is_ticketed_pty_connect(request: &Request<Body>) -> bool {
    let path = request.uri().path();
    request.method() == Method::GET
        && path.starts_with("/v2/plugins/dev.neoism.pty/")
        && path.ends_with("/connect")
        && url::form_urlencoded::parse(
            request.uri().query().unwrap_or_default().as_bytes(),
        )
        .any(|(key, value)| key == "ticket" && !value.is_empty())
}

#[cfg(test)]
mod ticket_auth_tests {
    use super::*;

    fn request(uri: &str) -> Request<Body> {
        Request::builder().uri(uri).body(Body::empty()).unwrap()
    }

    #[test]
    fn only_exact_ticketed_pty_connect_bypasses_bearer_auth() {
        assert!(is_ticketed_pty_connect(&request(
            "/v2/plugins/dev.neoism.pty/pty-1/connect?ticket=single-use"
        )));
        assert!(!is_ticketed_pty_connect(&request(
            "/v2/plugins/dev.neoism.pty/pty-1/connect"
        )));
        assert!(!is_ticketed_pty_connect(&request(
            "/v2/plugins/dev.neoism.pty/pty-1/connect?ticket="
        )));
        assert!(!is_ticketed_pty_connect(&request(
            "/v2/plugins/dev.example/pty-1/connect?ticket=single-use"
        )));
        assert!(!is_ticketed_pty_connect(&request(
            "/v2/plugins/dev.neoism.pty/pty-1?ticket=single-use"
        )));
    }

    #[test]
    fn only_state_bearing_mcp_oauth_get_callback_bypasses_bearer_auth() {
        assert!(is_mcp_oauth_callback_get(&request(
            "/v2/plugins/dev.neoism.mcp/github/auth/callback?code=abc&state=nonce"
        )));
        assert!(!is_mcp_oauth_callback_get(&request(
            "/v2/plugins/dev.neoism.mcp/github/auth/callback?code=abc"
        )));
        let post = Request::builder()
            .method(Method::POST)
            .uri("/v2/plugins/dev.neoism.mcp/github/auth/callback?state=nonce")
            .body(Body::empty())
            .unwrap();
        assert!(!is_mcp_oauth_callback_get(&post));
        for path in [
            "/v2/plugins/dev.neoism.mcp//auth/callback?state=nonce",
            "/v2/plugins/dev.neoism.mcp/a/other/auth/callback?state=nonce",
            "/v2/plugins/dev.example/a/auth/callback?state=nonce",
        ] {
            assert!(!is_mcp_oauth_callback_get(&request(path)));
        }
        assert_eq!(mcp_callback_name("/v2/plugins/dev.neoism.mcp/team%20%2B%20one%2Ftwo/auth/callback").as_deref(), Some("team + one/two"));
        assert_eq!(mcp_callback_name("/v2/plugins/dev.neoism.mcp/a&b/auth/callback").as_deref(), Some("a&b"));
        assert_eq!(mcp_callback_name("/v2/plugins/dev.neoism.mcp/a%26b/auth/callback").as_deref(), Some("a&b"));
    }
}

fn auth_error(status: StatusCode, code: &str, message: &str) -> Response {
    (
        status,
        axum::Json(serde_json::json!({
            "code": code,
            "message": message,
            "retryable": false,
            "details": {}
        })),
    )
        .into_response()
}

fn installation_resource_request(request: &Request<Body>) -> bool {
    let path = request.uri().path();
    let supported = matches!(
        path,
        "/v2/capabilities"
            | "/v2/agents"
            | "/v2/skills"
            | "/v2/providers/configured"
            | "/v2/management/skills"
            | "/v2/plugins/dev.neoism.workflows"
    ) || path.starts_with("/v2/management/skills/")
        || path.starts_with("/v2/plugins/dev.neoism.workflows/");
    supported
        && url::form_urlencoded::parse(
            request.uri().query().unwrap_or_default().as_bytes(),
        )
        .any(|(key, value)| key == "scope" && value == "installation")
}

fn worker_scope_allows(
    claims: &crate::caller::CallerClaims,
    request: &Request<Body>,
) -> bool {
    let Some(resolved) = &claims.resolved else {
        return false;
    };
    let has = |required: &str| resolved.scopes.iter().any(|scope| scope == required);
    if has("workspace:admin") {
        return true;
    }
    let path = request.uri().path();
    if provider_auth_path(path) {
        // These handlers use the worker's tenant/workspace credential store,
        // not installation credentials. Read-only tokens cannot manage auth.
        return has("agent:use");
    }
    if hosted_restricted_path(path)
        && !path.starts_with("/v2/plugins/dev.neoism.workflows")
    {
        return false;
    }
    if matches!(
        *request.method(),
        Method::GET | Method::HEAD | Method::OPTIONS
    ) {
        has("agent:read") || has("agent:use")
    } else {
        has("agent:use")
    }
}

fn request_directory(request: &Request<Body>) -> Option<String> {
    // An explicit query is the route input and must never be hidden by a
    // transport-added default directory header. Both are still checked against
    // the signed caller prefixes.
    url::form_urlencoded::parse(request.uri().query().unwrap_or_default().as_bytes())
        .find(|(key, _)| key == "directory")
        .map(|(_, value)| value.into_owned())
        .or_else(|| {
            request
                .headers()
                .get("x-neoism-directory")
                .and_then(|value| value.to_str().ok())
                .map(str::to_string)
        })
}

fn request_session_id(uri: &axum::http::Uri) -> Option<String> {
    url::form_urlencoded::parse(uri.query()?.as_bytes())
        .find(|(key, _)| key == "sessionId")
        .map(|(_, value)| value.into_owned())
}

pub(crate) fn session_id_from_path(path: &str) -> Option<&str> {
    // Plugin routes (/v2/plugins/...) are excluded on purpose: their session
    // scope is resolved via `find_scoped_plugin_session`, which validates the
    // segment against a RouteScope::Session descriptor instead of guessing
    // from position. Core routes like /v2/sessions/{id}/... resolve here.
    if path.starts_with("/v2/plugins/") {
        return None;
    }
    let parts = path
        .split('/')
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>();
    if let Some(index) = parts.iter().position(|part| *part == "sessions") {
        let id = *parts.get(index + 1)?;
        return (!matches!(id, "status" | "workspace" | "project" | "external"))
            .then_some(id);
    }
    None
}

fn interaction_id_from_path(path: &str) -> Option<&str> {
    let parts = path
        .split('/')
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>();
    let index = parts
        .iter()
        .position(|part| *part == "permissions" || *part == "questions")?;
    parts.get(index + 1).copied()
}

fn allows_global_execution_observation(claims: &crate::caller::CallerClaims) -> bool {
    !claims.hosted
        && claims.workspace_id.is_none()
        && claims.directory_prefixes.is_empty()
}

fn workspace_peer_provider_auth(
    tenant_id: &str,
    workspace_id: Option<&str>,
    path: &str,
) -> bool {
    workspace_id
        .is_some_and(|workspace_id| tenant_id == format!("workspace:{workspace_id}"))
        && path.starts_with("/v2/providers/")
        && hosted_restricted_path(path)
}

fn hosted_restricted_path(path: &str) -> bool {
    matches!(path, "/v2/config" | "/v2/config/validate" | "/v2/identity")
        || (path.starts_with("/v2/providers/")
            && (path.ends_with("/auth") || path.contains("/oauth/")))
}

fn provider_auth_path(path: &str) -> bool {
    let Some(rest) = path.strip_prefix("/v2/providers/") else {
        return false;
    };
    let Some((provider, operation)) = rest.split_once('/') else {
        return false;
    };
    !provider.is_empty()
        && matches!(operation, "auth" | "oauth/authorize" | "oauth/callback")
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum OperationClass {
    Standard,
    HostedUnsupported,
    ManagementRead,
    ManagementMutation,
}

fn local_workflow_catalog_root(
    claims: Option<&crate::caller::CallerClaims>,
    request: &Request<Body>,
    hosted: bool,
) -> Option<std::path::PathBuf> {
    use neoism_agent_service_api::daemon_credential::{LOCAL_WORKFLOW_CATALOG_PATH, LOCAL_PROMPT_WORKFLOW_PATH};
    let claims = claims?;
    let allowed = (request.method() == Method::GET && request.uri().path() == LOCAL_WORKFLOW_CATALOG_PATH && claims.is_local_workflow_catalog())
        || (request.method() == Method::POST && request.uri().path() == LOCAL_PROMPT_WORKFLOW_PATH && claims.is_local_prompt_workflow());
    if hosted || !allowed || request.uri().query().is_some() {
        return None;
    }
    let [root] = claims.directory_prefixes.as_slice() else { return None };
    let mut directories = request.headers().get_all("x-neoism-directory").iter();
    if directories.next()?.as_bytes() != root.as_bytes() || directories.next().is_some() { return None; }
    let mut ids = request.headers().get_all("x-neoism-workspace-id").iter();
    if Some(ids.next()?.to_str().ok()?) != claims.workspace_id.as_deref() || ids.next().is_some() { return None; }
    let canonical = std::fs::canonicalize(root).ok()?;
    (canonical.to_str()? == root && canonical.is_dir()).then_some(canonical)
}

fn operation_class(request: &Request<Body>) -> OperationClass {
    let path = request.uri().path();
    // Workflow activations are process-global and directory-keyed today. Keep
    // them local-only until activation and run records carry tenant ownership.
    if path.starts_with("/v2/plugins/dev.neoism.workflows") {
        return OperationClass::HostedUnsupported;
    }
    if path.starts_with("/v2/management/") {
        return if matches!(
            *request.method(),
            Method::GET | Method::HEAD | Method::OPTIONS
        ) {
            OperationClass::ManagementRead
        } else {
            OperationClass::ManagementMutation
        };
    }
    if hosted_restricted_path(path) {
        OperationClass::HostedUnsupported
    } else {
        OperationClass::Standard
    }
}

fn requires_directory_scope(path: &str) -> bool {
    !path.starts_with("/v2/sessions")
        && path != "/v2/session-projects"
        && !path.starts_with("/v2/interactions")
        && !path.starts_with("/v2/artifacts")
        && !path.starts_with("/v2/events")
        && !path.starts_with("/v2/audit")
        && !path.starts_with("/v2/meta")
        && path != "/v2/runtime"
        && !path.starts_with("/v2/openapi")
        && !path.starts_with("/v2/capabilities")
        // This handler resolves and authorizes its canonical path itself,
        // including the caller's default root before the first session exists.
        && path != "/v2/identity"
        && path != "/v2/directories"
        && path != "/v2/health"
}

#[cfg(test)]
mod hosted_plugin_authorization_tests {
    use super::*;

    #[test]
    fn worker_provider_auth_exception_is_narrow() {
        for path in ["/v2/providers/openai/auth", "/v2/providers/openai/oauth/authorize", "/v2/providers/openai/oauth/callback"] {
            assert!(provider_auth_path(path));
            // Shared control-plane classification is unchanged.
            assert!(hosted_restricted_path(path));
        }
        for path in ["/v2/config", "/v2/identity", "/v2/providers/openai/oauth/unknown", "/v2/providers//auth", "/v2/providers/openai/extra/auth"] {
            assert!(!provider_auth_path(path));
        }
    }

    #[test]
    fn session_projects_discovery_authorizes_each_root_not_a_request_directory() {
        assert!(!requires_directory_scope("/v2/session-projects"));
        assert_eq!(session_id_from_path("/v2/session-projects"), None);
    }

    #[test]
    fn compose_pause_reads_share_the_post_control_gate() {
        let path = "/v2/sessions/ses_123/compose/tool_123/pause";
        assert_eq!(session_id_from_path(path), Some("ses_123"));
        for method in [Method::POST, Method::GET, Method::HEAD] {
            let request = Request::builder().method(method).uri(path).body(Body::empty()).unwrap();
            assert!(requires_session_control(&request));
        }
        let request = Request::get("/v2/sessions/ses_123/runtime").body(Body::empty()).unwrap();
        assert!(!requires_session_control(&request));
    }

    #[test]
    fn compose_job_reads_share_the_stop_control_gate() {
        let path = "/v2/sessions/ses_123/compose-jobs/tool_123";
        assert_eq!(session_id_from_path(path), Some("ses_123"));
        for method in [Method::DELETE, Method::GET, Method::HEAD] {
            let request = Request::builder().method(method).uri(path).body(Body::empty()).unwrap();
            assert!(requires_session_control(&request));
        }
        let collection = "/v2/sessions/ses_123/compose-jobs";
        assert_eq!(session_id_from_path(collection), Some("ses_123"));
        for method in [Method::GET, Method::HEAD] {
            let request = Request::builder().method(method).uri(collection).body(Body::empty()).unwrap();
            assert!(requires_session_control(&request));
        }
    }

    #[test]
    fn only_workspace_daemon_peers_can_use_host_provider_auth() {
        let path = "/v2/providers/openai/oauth/authorize";
        assert!(workspace_peer_provider_auth(
            "workspace:abc",
            Some("abc"),
            path
        ));
        assert!(workspace_peer_provider_auth(
            "workspace:abc",
            Some("abc"),
            "/v2/providers/openai/auth"
        ));
        assert!(!workspace_peer_provider_auth("tenant-a", Some("abc"), path));
        assert!(!workspace_peer_provider_auth("workspace:abc", None, path));
        assert!(!workspace_peer_provider_auth(
            "workspace:abc",
            Some("abc"),
            "/v2/config"
        ));
    }

    #[test]
    fn identity_is_global_read_only_and_not_a_hosted_account_identity() {
        assert!(hosted_restricted_path("/v2/identity"));
        assert!(!requires_directory_scope("/v2/identity"));
        let request = Request::get("/v2/identity").body(Body::empty()).unwrap();
        assert_eq!(operation_class(&request), OperationClass::HostedUnsupported);
    }

    struct NoopRoute;
    impl neoism_agent_plugin_api::RouteHandler for NoopRoute {
        fn handle<'a>(
            &'a self,
            _: neoism_agent_plugin_api::RouteRequest,
        ) -> neoism_agent_plugin_api::PluginFuture<
            'a,
            neoism_agent_plugin_api::RouteResponse,
        > {
            Box::pin(async {
                Ok(neoism_agent_plugin_api::RouteResponse::json(
                    200,
                    serde_json::Value::Null,
                ))
            })
        }
    }

    fn route(
        id: &str,
        path: &str,
        scope: neoism_agent_plugin_api::RouteScope,
    ) -> neoism_agent_plugin_api::RegisteredRouteContribution {
        neoism_agent_plugin_api::RegisteredRouteContribution {
            plugin_id: "dev.example.route-auth".into(),
            route: neoism_agent_plugin_api::RouteContribution {
                metadata: neoism_agent_plugin_api::ContributionMetadata::new(
                    id,
                    "dev.example.route-auth",
                    neoism_agent_plugin_api::PluginScope::Workspace,
                ),
                descriptor: neoism_agent_plugin_api::RouteDescriptor {
                    id: id.into(),
                    method: neoism_agent_plugin_api::RouteMethod::Get,
                    path: path.into(),
                    scope,
                    request_schema: None,
                    response_schema: None,
                },
                handler: std::sync::Arc::new(NoopRoute),
            },
        }
    }

    #[test]
    fn hosted_plugin_session_fallback_requires_a_matched_session_descriptor() {
        assert!(requires_directory_scope("/v2/plugins/dev.example/items"));
        let mut snapshot = neoism_agent_plugin_api::RegistrySnapshot::empty();
        snapshot.runtime_routes.insert(
            "workspace".into(),
            route(
                "workspace",
                "/v2/plugins/dev.example.route-auth/:resource_id",
                neoism_agent_plugin_api::RouteScope::Workspace,
            ),
        );
        assert!(!snapshot_matches_session_route(
            &snapshot,
            "GET",
            "/v2/plugins/dev.example.route-auth/ses_fake",
            "ses_fake"
        ));
        snapshot.runtime_routes.insert(
            "session".into(),
            route(
                "session",
                "/v2/plugins/dev.example.route-auth/sessions/:session_id",
                neoism_agent_plugin_api::RouteScope::Session,
            ),
        );
        assert!(snapshot_matches_session_route(
            &snapshot,
            "GET",
            "/v2/plugins/dev.example.route-auth/sessions/ses_real",
            "ses_real"
        ));
    }

    #[test]
    fn hosted_clients_can_read_safe_defaults_but_not_full_config() {
        assert!(hosted_restricted_path("/v2/config"));
        assert!(hosted_restricted_path("/v2/config/validate"));
        assert!(!hosted_restricted_path("/v2/config/defaults"));
    }

    fn scoped_claims(directory: String, tenant_id: &str) -> crate::caller::CallerClaims {
        crate::caller::CallerClaims {
            subject: "scoped-test".into(),
            workspace_id: None,
            tenant_id: tenant_id.into(),
            directory_prefixes: vec![directory],
            hosted: false,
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

    #[test]
    fn global_execution_observation_never_accepts_hosted_or_scoped_claims() {
        let mut claims = scoped_claims("/tmp/authorized".into(), "local");
        assert!(!allows_global_execution_observation(&claims));
        claims.directory_prefixes.clear();
        assert!(allows_global_execution_observation(&claims));
        claims.workspace_id = Some("workspace".into());
        assert!(!allows_global_execution_observation(&claims));
        claims.workspace_id = None;
        claims.hosted = true;
        assert!(!allows_global_execution_observation(&claims));
    }

    #[tokio::test]
    async fn joined_and_hosted_catalogs_use_distinct_active_tenant_generations() {
        let root = std::env::temp_dir().join(format!(
            "neoism-plugin-tenant-catalog-{}",
            neoism_agent_core::Id::ascending(neoism_agent_core::IdKind::Event)
        ));
        std::fs::create_dir_all(&root).unwrap();
        let state = AppState::open_database(root.join("state.sqlite3"))
            .await
            .unwrap();
        let directory = root.to_string_lossy().into_owned();

        for (tenant_id, hosted) in [("workspace:joined", false), ("hosted:tenant", true)]
        {
            let mut request = Request::builder()
                .method(Method::GET)
                .uri(format!("/v2/agents?directory={directory}"))
                .body(Body::empty())
                .unwrap();
            let mut claims = scoped_claims(directory.clone(), tenant_id);
            claims.hosted = hosted;
            request.extensions_mut().insert(claims);
            let response = plugin_route_dispatch(State(state.clone()), request).await;
            assert_eq!(response.status(), StatusCode::OK, "{tenant_id}");
            assert!(state
                .try_plugin_snapshot_for_tenant(tenant_id, &directory)
                .await
                .unwrap()
                .is_active());
        }

        let joined = state
            .workspace_runtime_for_tenant("workspace:joined", &directory)
            .await
            .unwrap();
        let hosted = state
            .workspace_runtime_for_tenant("hosted:tenant", &directory)
            .await
            .unwrap();
        assert!(!std::sync::Arc::ptr_eq(&joined, &hosted));
        state.shutdown().await.unwrap();
        let _ = std::fs::remove_dir_all(root);
    }

    async fn session_route_fixture(
    ) -> (AppState, neoism_agent_core::SessionInfo, std::path::PathBuf) {
        let root = std::env::temp_dir().join(format!(
            "neoism-plugin-route-auth-{}",
            neoism_agent_core::Id::ascending(neoism_agent_core::IdKind::Event)
        ));
        std::fs::create_dir_all(&root).unwrap();
        let state = AppState::open_database(root.join("state.sqlite3"))
            .await
            .unwrap();
        let now = crate::now_millis();
        let mut extra = std::collections::BTreeMap::new();
        extra.insert(
            crate::caller::TENANT_EXTRA_KEY.into(),
            serde_json::Value::String("tenant-a".into()),
        );
        let session = neoism_agent_core::SessionInfo {
            id: neoism_agent_core::Id::ascending(neoism_agent_core::IdKind::Session),
            slug: "route-auth".into(),
            project_id: "global".into(),
            workspace_id: None,
            directory: root.to_string_lossy().into_owned(),
            path: None,
            parent_id: None,
            title: "Route auth".into(),
            agent: None,
            model: None,
            version: env!("CARGO_PKG_VERSION").into(),
            time: neoism_agent_core::TimeInfo {
                created: now,
                updated: now,
                compacting: None,
                archived: None,
            },
            permission: None,
            extra,
        };
        state.inner.store.insert_session(&session).await.unwrap();
        (state, session, root)
    }

    #[test]
    fn session_id_from_path_never_guesses_on_plugin_routes() {
        assert_eq!(
            session_id_from_path("/v2/plugins/dev.neoism.goals/ses_123"),
            None
        );
        assert_eq!(
            session_id_from_path("/v2/plugins/dev.neoism.mcp/ses_123/tools"),
            None
        );
        assert_eq!(
            session_id_from_path(
                "/v2/plugins/dev.neoism.subagents/sessions/ses_123/tasks"
            ),
            None
        );
        assert_eq!(
            session_id_from_path("/v2/sessions/ses_123/messages"),
            Some("ses_123")
        );
        assert_eq!(session_id_from_path("/v2/sessions/external/catalog"), None);
        assert_eq!(session_id_from_path("/v2/sessions/external/import"), None);
    }

    #[tokio::test]
    async fn workspace_scoped_plugin_route_ignores_colliding_session_id_segment() {
        let (state, session, root) = session_route_fixture().await;
        // The MCP tools route binds `:name`, not `:session_id`, and is
        // workspace-scoped — a server name that collides with a real session
        // id must not resolve dispatch into that session's workspace.
        let path = format!("/v2/plugins/dev.neoism.mcp/{}/tools", session.id);
        assert!(find_scoped_plugin_session(&state, &path, "GET", "local")
            .await
            .is_none());
        // The same session id on a genuinely session-scoped route resolves.
        let scoped = format!(
            "/v2/plugins/{}/{}",
            neoism_agent_builtins::plugin::goals::ID,
            session.id
        );
        let matched = find_scoped_plugin_session(&state, &scoped, "GET", "local")
            .await
            .expect("session-scoped descriptor must resolve");
        assert_eq!(matched.id, session.id);
        state.shutdown().await.unwrap();
        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn denied_scoped_non_hosted_credential_cannot_use_session_plugin_route() {
        let (state, session, root) = session_route_fixture().await;
        let path = format!(
            "/v2/plugins/{}/{}",
            neoism_agent_builtins::plugin::goals::ID,
            session.id
        );
        let denied = scoped_claims(root.to_string_lossy().into_owned(), "tenant-b");
        let response = resolve_scoped_plugin_session(&state, &path, "GET", &denied)
            .await
            .unwrap_err();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        state.shutdown().await.unwrap();
        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn allowed_scoped_non_hosted_credential_resolves_session_plugin_route() {
        let (state, session, root) = session_route_fixture().await;
        let path = format!(
            "/v2/plugins/{}/{}",
            neoism_agent_builtins::plugin::goals::ID,
            session.id
        );
        let allowed = scoped_claims(root.to_string_lossy().into_owned(), "tenant-a");
        let matched = resolve_scoped_plugin_session(&state, &path, "GET", &allowed)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(matched.session_id, session.id.to_string());
        assert_eq!(
            crate::workspace_runtime::canonical_location(&matched.directory),
            crate::workspace_runtime::canonical_location(&session.directory)
        );
        state.shutdown().await.unwrap();
        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn shared_parent_authorizes_legacy_child_without_tenant_marker() {
        let (state, mut parent, root) = session_route_fixture().await;
        parent.workspace_id = Some("workspace-a".into());
        state.inner.store.update_session(&parent).await.unwrap();
        let mut child = parent.clone();
        child.id = neoism_agent_core::Id::ascending(neoism_agent_core::IdKind::Session);
        child.parent_id = Some(parent.id.clone());
        child.title = "Legacy subagent".into();
        child.extra.clear();
        state.inner.store.insert_session(&child).await.unwrap();

        let mut allowed = scoped_claims(root.to_string_lossy().into_owned(), "tenant-a");
        allowed.workspace_id = Some("workspace-a".into());
        assert!(!crate::caller::allows_session(&allowed, &child));
        assert!(allows_session_or_ancestor(&state, &allowed, &child)
            .await
            .unwrap());

        let denied = scoped_claims(root.to_string_lossy().into_owned(), "tenant-b");
        assert!(!allows_session_or_ancestor(&state, &denied, &child)
            .await
            .unwrap());
        let mut wrong_workspace = allowed.clone();
        wrong_workspace.workspace_id = Some("workspace-b".into());
        assert!(
            !allows_session_or_ancestor(&state, &wrong_workspace, &child)
                .await
                .unwrap()
        );

        state.shutdown().await.unwrap();
        let _ = std::fs::remove_dir_all(root);
    }
}
