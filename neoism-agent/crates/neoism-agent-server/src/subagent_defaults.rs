//! Workspace configuration endpoints for the subagent picker.
use axum::extract::{Query, State};
use axum::http::HeaderMap;
use axum::{Extension, Json};
use neoism_agent_core::{ModelRef, SubagentDefaultConfig};
use neoism_agent_service_api::{ConfigDiscoveryScope, ConfigUpdate, ConfigUpdateRequest};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::sync::Mutex;
use crate::error::ApiError;
use crate::external_agent::{options, ExternalRuntime};
use crate::state::AppState;

#[derive(Deserialize)]
pub(crate) struct DefaultDirectory {
    directory: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct DefaultSelection {
    provider: String,
    model: Option<String>,
    reasoning: Option<String>,
}

fn default_directory(
    state: &AppState,
    query: DefaultDirectory,
    headers: &HeaderMap,
    claims: Option<&Extension<crate::caller::CallerClaims>>,
) -> Result<String, ApiError> {
    if !std::path::Path::new(&query.directory).is_absolute() {
        return Err(ApiError::bad_request("An absolute workspace directory is required"));
    }
    let directory = options::admitted_request_directory(
        state,
        claims.map(|Extension(claims)| claims),
        Some(query.directory),
        headers,
    )?;
    guard_config_paths(std::path::Path::new(&directory))?;
    Ok(directory)
}

/// The config service can migrate a legacy project document during a read and
/// writes a sibling temp file. Do not follow symlinks in any of those paths.
fn guard_config_paths(root: &std::path::Path) -> Result<(), ApiError> {
    for (relative, directory) in [
        (".neoism", true), (".neoism/config.json", false),
        (".neoism/mcp.json", false), ("neoism.json", false),
        (".agent", true), (".agent/agent.json", false),
    ] {
        match std::fs::symlink_metadata(root.join(relative)) {
            Ok(metadata) if if directory { metadata.is_dir() } else { metadata.is_file() } => {},
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {},
            _ => return Err(ApiError::forbidden("Unsafe workspace configuration path")),
        }
    }
    Ok(())
}

fn provider_id(provider: &str) -> Result<&'static str, ApiError> {
    match provider.trim() {
        "" | "neoism" => Ok("neoism"),
        provider => ExternalRuntime::resolve(provider)
            .map(ExternalRuntime::provider_id)
            .ok_or_else(|| ApiError::bad_request("Unknown subagent harness")),
    }
}

pub(crate) fn native_model_ref(model: &str) -> Option<ModelRef> {
    crate::model_ref_from_config(model).filter(|model| {
        [&model.provider_id, &model.id]
            .into_iter()
            .all(|id| !id.is_empty() && id.trim() == id)
    })
}

async fn validate_native_model(
    state: &AppState,
    directory: &str,
    model: &str,
) -> Result<(), ApiError> {
    let model_ref = native_model_ref(model).ok_or_else(|| {
        ApiError::bad_request("A Neoism subagent model must use provider/model syntax")
    })?;
    let snapshot = state.plugin_snapshot(directory).await;
    let provider = snapshot
        .provider_services_by_priority()
        .into_iter()
        .next()
        .ok_or_else(|| ApiError::bad_request("No model provider is registered for this workspace"))?;
    let descriptor = provider.descriptor();
    if descriptor.id == model_ref.provider_id && descriptor.models.contains(&model_ref.id) {
        return Ok(());
    }
    let user_model = crate::user_model_from_model_ref(&model_ref);
    let metadata = provider
        .model_metadata(&user_model)
        .await
        .map_err(|error| ApiError::internal(error.to_string()))?;
    if metadata.api.is_none() {
        return Err(ApiError::bad_request(format!(
            "Unknown Neoism subagent model {model:?}"
        )));
    }
    Ok(())
}

pub(crate) async fn get_default(
    State(state): State<AppState>,
    Query(query): Query<DefaultDirectory>,
    headers: HeaderMap,
    claims: Option<Extension<crate::caller::CallerClaims>>,
) -> Result<Json<DefaultSelection>, ApiError> {
    let directory = default_directory(&state, query, &headers, claims.as_ref())?;
    let config = crate::config::load(state.services(), &directory)
        .map_err(|error| ApiError::internal(error.to_string()))?
        .info;
    let provider = provider_id(config.default_subagent_harness.as_deref().unwrap_or("neoism"))?;
    let (model, reasoning) = config
        .default_subagent
        .map(|selection| (selection.model, selection.reasoning))
        .unwrap_or_default();
    Ok(Json(DefaultSelection {
        provider: provider.into(),
        model,
        reasoning,
    }))
}

pub(crate) async fn set_default(
    State(state): State<AppState>,
    Query(query): Query<DefaultDirectory>,
    headers: HeaderMap,
    claims: Option<Extension<crate::caller::CallerClaims>>,
    Json(mut selection): Json<DefaultSelection>,
) -> Result<Json<DefaultSelection>, ApiError> {
    let directory = default_directory(&state, query, &headers, claims.as_ref())?;
    if std::env::var("NEOISM_DISABLE_PROJECT_CONFIG").as_deref() == Ok("1") {
        return Err(ApiError::forbidden("Workspace configuration is disabled"));
    }
    selection.provider = provider_id(&selection.provider)?.into();
    if selection.reasoning.as_deref().is_some_and(|value| value.trim().is_empty()) {
        return Err(ApiError::bad_request("A reasoning value must not be empty"));
    }
    let (option_id, reasoning_option_id) = if let Some(runtime) = ExternalRuntime::from_provider_id(&selection.provider) {
        options::validate_subagent_selection(
            &state, runtime, &directory, selection.model.as_deref(), selection.reasoning.as_deref(),
        ).await?
    } else {
        if let Some(model) = &selection.model {
            validate_native_model(&state, &directory, model).await?;
        }
        (None, None)
    };
    // Serialize this read/modify/write path, and repeat the path check after
    // async provider validation. Never fall back to an installation target.
    static SAVE: Mutex<()> = Mutex::const_new(());
    let _save = SAVE.lock().await;
    guard_config_paths(std::path::Path::new(&directory))?;
    let snapshot = crate::config::snapshot(state.services(), &directory)
        .map_err(|error| ApiError::internal(error.to_string()))?;
    let source_id = snapshot.writable_target.source_id;
    if snapshot.workspace != std::path::Path::new(&directory)
        || !snapshot.layers.iter().any(|layer| {
            layer.source_id == source_id && layer.scope == ConfigDiscoveryScope::Workspace && layer.writable
        })
    {
        return Err(ApiError::forbidden("No writable configuration for this workspace"));
    }
    state.services().config.update(&ConfigUpdateRequest {
        workspace: snapshot.workspace,
        source_id,
        update: ConfigUpdate::SetValue {
            path: vec!["defaultSubagent".into()],
            value: json!(SubagentDefaultConfig {
                provider: selection.provider.clone(), model: selection.model.clone(), option_id,
                reasoning: selection.reasoning.clone(), reasoning_option_id,
            }),
        },
    }).await.map_err(|error| ApiError::internal(error.to_string()))?;
    state.publish_config_mutation(&directory).await.map_err(ApiError::internal)?;
    Ok(Json(selection))
}

#[tokio::test]
async fn subagent_picker_persists_only_in_the_selected_workspace() {
    use std::sync::Arc;
    use neoism_agent_service_api::{AgentServices, StandardConfigSourceService, StandardExecutableService};

    let temp = tempfile::tempdir().unwrap();
    let first = temp.path().join("first");
    let second = temp.path().join("second");
    let user = temp.path().join("user");
    for directory in [&first, &second, &user] {
        std::fs::create_dir(directory).unwrap();
    }
    let host_settings = user.join("agent.json");
    std::fs::write(&host_settings, r#"{"defaultSubagentHarness":"claude-code"}"#).unwrap();
    let project = first.join(neoism_agent_service_api::STANDARD_AGENT_PROJECT_DIRECTORY);
    std::fs::create_dir(&project).unwrap();
    std::fs::write(
        project.join(neoism_agent_service_api::STANDARD_AGENT_CONFIG_FILENAME),
        r#"{"provider":{"picker-test":{"options":{"baseURL":"http://localhost:9999/v1"},"models":{"vendor/model":{}}}}}"#,
    ).unwrap();
    let services = AgentServices::new(Arc::new(StandardExecutableService), crate::standard_workspace_search())
        .with_config(Arc::new(StandardConfigSourceService::new(user)));
    let state = AppState::open_database_with_services(&temp.path().join("agent.db"), services).await.unwrap();
    let query = |directory: &std::path::Path| Query(DefaultDirectory { directory: directory.to_str().unwrap().into() });

    let Json(saved) = set_default(State(state.clone()), query(&first), HeaderMap::new(), None,
        Json(serde_json::from_value(json!({"provider":"neoism","model":"picker-test/vendor/model","reasoning":"high"})).unwrap())).await.unwrap();
    assert_eq!(saved.provider, "neoism");
    for invalid in ["bare-model", "picker-test/", "picker-test/unknown", "missing-provider/vendor/model"] {
        let result = set_default(State(state.clone()), query(&first), HeaderMap::new(), None,
            Json(DefaultSelection { provider: "neoism".into(), model: Some(invalid.into()), reasoning: None })).await;
        assert_eq!(result.err().expect("invalid model must be rejected").into_plugin_response().status, 400);
    }
    let Json(other) = get_default(State(state.clone()), query(&second), HeaderMap::new(), None).await.unwrap();
    assert_eq!(other.provider, "claude");
    let Json(reloaded) = get_default(State(state.clone()), query(&first), HeaderMap::new(), None).await.unwrap();
    assert_eq!(reloaded.provider, "neoism");
    assert_eq!(reloaded.model.as_deref(), Some("picker-test/vendor/model"));
    assert_eq!(reloaded.reasoning.as_deref(), Some("high"));
    let _ = set_default(State(state.clone()), query(&first), HeaderMap::new(), None,
        Json(serde_json::from_value(json!({"provider":"neoism","model":null})).unwrap())).await.unwrap();
    let Json(cleared) = get_default(State(state), query(&first), HeaderMap::new(), None).await.unwrap();
    assert!(cleared.model.is_none());
    assert!(cleared.reasoning.is_none());
    assert_eq!(std::fs::read_to_string(host_settings).unwrap(), r#"{"defaultSubagentHarness":"claude-code"}"#);
    assert!(!second.join(".agent/agent.json").exists());
}

#[cfg(unix)]
#[test]
fn subagent_picker_rejects_a_symlinked_workspace_config_directory() {
    let workspace = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    std::os::unix::fs::symlink(outside.path(), workspace.path().join(".neoism")).unwrap();
    assert!(guard_config_paths(workspace.path()).is_err());
}