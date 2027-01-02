//! The daemon owns bilateral consent and resolves the local project grants.
//! Never accept a pairing, a project caller or a session as an HTTP credential.
use crate::{caller::CallerClaims, error::ApiError, AppState};
use axum::{extract::State, Extension, Json};
use neoism_protocol::office_sync::{Reply, Request};

pub(crate) async fn handle(
    State(state): State<AppState>,
    claims: Option<Extension<CallerClaims>>,
    Json(request): Json<Request>,
) -> Result<Json<Reply>, ApiError> {
    if state.services().hosted
        || state.services().workspace_worker.is_some()
        || state.is_retired()
        || !claims.is_some_and(|Extension(c)| c.is_system_workflow() && c.directory_prefixes.is_empty())
    {
        return Err(ApiError::forbidden("Local system workflow required"));
    }
    state
        .office_sync(request)
        .await
        .map(Json)
        .map_err(|_| ApiError::conflict("Office sync scope or checkpoint changed"))
}
