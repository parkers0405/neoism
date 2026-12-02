use axum::extract::{OriginalUri, Path, Query, State};
use axum::http::{header, StatusCode, Uri};
use axum::{Extension, Json};
use neoism_agent_core::SessionInfo;
use serde_json::Value;

use crate::error::ApiError;
use crate::session_actions::abort_session_run;
use crate::state::AppState;

pub(crate) async fn session_abort(
    State(state): State<AppState>,
    Path(session_id): Path<String>,
) -> Json<bool> {
    let aborted = abort_session_run(&state, &session_id).await;
    crate::interaction::cancel_session_interactions(&state, &session_id).await;
    Json(aborted)
}

pub(crate) async fn session_compose_pause(
    State(state): State<AppState>,
    OriginalUri(uri): OriginalUri,
    Path((session_id, run_id)): Path<(String, String)>,
    claims: Option<Extension<crate::caller::CallerClaims>>,
) -> Result<StatusCode, ApiError> {
    let session = compose_pause_session(&state, &uri, &session_id).await?;
    if state.inner.composition_pauses.request(
        &state,
        &run_id,
        &session,
        claims.as_ref().map(|Extension(claims)| claims),
    ) {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(compose_pause_not_found())
    }
}

pub(crate) async fn session_compose_pause_status(
    State(state): State<AppState>,
    OriginalUri(uri): OriginalUri,
    Path((session_id, run_id)): Path<(String, String)>,
    claims: Option<Extension<crate::caller::CallerClaims>>,
) -> Result<impl axum::response::IntoResponse, ApiError> {
    let session = compose_pause_session(&state, &uri, &session_id).await?;
    let status = state
        .inner
        .composition_pauses
        .status(
            &state,
            &run_id,
            &session,
            claims.as_ref().map(|Extension(claims)| claims),
        )
        .ok_or_else(compose_pause_not_found)?;
    Ok(([(header::CACHE_CONTROL, "no-store")], Json(status)))
}

fn compose_pause_not_found() -> ApiError {
    ApiError::not_found("Active durable composition not found")
}

pub(crate) async fn session_compose_checkpoint_discard(
    State(state): State<AppState>,
    OriginalUri(uri): OriginalUri,
    Path((session_id, checkpoint_id)): Path<(String, String)>,
) -> Result<StatusCode, ApiError> {
    let not_found = || ApiError::not_found("SillyScript checkpoint not found");
    if crate::app_router::session_id_from_path(uri.path()) != Some(session_id.as_str()) {
        return Err(not_found());
    }
    crate::state::composition_checkpoints::ensure_available(&state).map_err(ApiError::forbidden)?;
    let session = state.inner.store.get_session(&session_id).await?.ok_or_else(not_found)?;
    let discarded = crate::state::composition_checkpoints::discard(
        &state, &session.id, &session.directory, &checkpoint_id,
    ).await.map_err(ApiError::internal)?;
    if discarded { Ok(StatusCode::NO_CONTENT) } else { Err(not_found()) }
}

#[derive(serde::Deserialize)]
pub(crate) struct CheckpointListQuery {
    #[serde(default)]
    details: bool,
}

pub(crate) async fn session_compose_checkpoint_list(
    State(state): State<AppState>,
    OriginalUri(uri): OriginalUri,
    Path(session_id): Path<String>,
    Query(query): Query<CheckpointListQuery>,
) -> Result<impl axum::response::IntoResponse, ApiError> {
    let not_found = || ApiError::not_found("Session not found");
    if crate::app_router::session_id_from_path(uri.path()) != Some(session_id.as_str()) {
        return Err(not_found());
    }
    crate::state::composition_checkpoints::ensure_available(&state).map_err(ApiError::forbidden)?;
    let session = state.inner.store.get_session(&session_id).await?.ok_or_else(not_found)?;
    let checkpoints = crate::state::composition_checkpoints::list(&state, &session.id, &session.directory)
        .await.map_err(ApiError::internal)?;
    let response = if query.details {
        serde_json::json!(checkpoints)
    } else {
        serde_json::json!(checkpoints.into_iter().map(|entry| entry.checkpoint_id).collect::<Vec<_>>())
    };
    Ok(([(header::CACHE_CONTROL, "no-store")], Json(response)))
}

async fn compose_pause_session(
    state: &AppState,
    uri: &Uri,
    session_id: &str,
) -> Result<SessionInfo, ApiError> {
    // Use the exact same session ID that auth and the control-lease gate saw.
    // Axum decodes captures; the middleware's session lookup uses the raw path.
    if crate::app_router::session_id_from_path(uri.path()) != Some(session_id) {
        return Err(compose_pause_not_found());
    }
    crate::state::composition_checkpoints::ensure_available(state).map_err(ApiError::forbidden)?;
    state
        .inner
        .store
        .get_session(session_id)
        .await?
        .ok_or_else(compose_pause_not_found)
}

pub(crate) async fn session_summarize(
    State(state): State<AppState>,
    Path(session_id): Path<String>,
    Json(_body): Json<Value>,
) -> Result<Json<bool>, ApiError> {
    crate::session_queue::enqueue_manual_compaction(&state, &session_id).await?;
    Ok(Json(true))
}
