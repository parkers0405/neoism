//! The daemon owns bilateral consent and resolves the local project grants.
//! Never accept a pairing, a project caller or a session as an HTTP credential.
use crate::{caller::CallerClaims, error::ApiError, AppState};
use axum::{extract::State, Extension, Json};
use neoism_protocol::office_sync::{Reply, Request};
use tokio::sync::RwLock;

pub(crate) const UNSYNC: &str = "/v2/office-sync/unsync";

// Covers callbacks from retiring AppStates as well as current requests.
pub(crate) static BRIDGE: RwLock<()> = RwLock::const_new(());

pub(crate) async fn master() -> Option<bool> {
    let path = neoism_agent_service_api::server_registry::config_directory().join("config.json");
    let config = neoism_protocol::jsonc_edit::parse_config(&tokio::fs::read_to_string(path).await.ok()?).ok()?;
    config["agent"]["all-devices"].as_bool()
}

pub(crate) async fn unsync(
    State(state): State<AppState>,
    claims: Option<Extension<CallerClaims>>,
) -> Result<Json<serde_json::Value>, ApiError> {
    if state.services().hosted || state.services().workspace_worker.is_some() || state.is_retired()
        || !claims.is_some_and(|Extension(c)| c.is_system_workflow() && c.directory_prefixes.is_empty())
    {
        return Err(ApiError::forbidden("Local system workflow required"));
    }
    let _exclusive = BRIDGE.try_write().map_err(|_| ApiError::conflict(
        "Device sync or handoff still active. Wait for it to settle and retry Unsync."))?;
    if master().await != Some(false) {
        return Err(ApiError::conflict("Turn All Devices off and save settings before Unsync."));
    }
    state.unsync_local().await?;
    Ok(Json(serde_json::json!({"status":"restored"})))
}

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
    let _sync = BRIDGE.read().await;
    if !matches!(request.op, neoism_protocol::office_sync::Operation::Revoke)
        && master().await != Some(true)
    {
        return Err(ApiError::forbidden("All Devices is disabled"));
    }
    state
        .office_sync(request)
        .await
        .map(Json)
        .map_err(|_| ApiError::conflict("Office sync scope or checkpoint changed"))
}
