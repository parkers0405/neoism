use super::*;
use crate::{caller::CallerClaims, error::ApiError, session_queue, session_routes};
use axum::{extract::State, Extension, Json};
use neoism_agent_core::{MessageInfo, PermissionAction, PromptRequest};
use std::{collections::BTreeMap, path::Path};

pub(super) const TOOLS: &[&str] = &["read", "glob", "grep", "edit", "write", "apply_patch"];

pub(super) fn identity(root: &str) -> Option<(String, String)> {
    let dir = Path::new(root);
    if !dir.is_absolute()
        || dir.parent().is_none()
        || crate::windows_process::canonicalize_path(dir).ok()?.as_os_str() != dir.as_os_str()
    {
        return None;
    }
    let git = dir.join(".git");
    if !git.symlink_metadata().ok()?.is_dir() {
        return None;
    }
    let read = |name: &str| {
        let path = git.join(name);
        let m = path.symlink_metadata().ok()?;
        if !m.is_file() || m.len() > 262144 {
            return None;
        }
        std::fs::read_to_string(path).ok()
    };
    let key = neoism_agent_service_api::git_identity::from_config(&read("config")?)?;
    let head = read("HEAD")?;
    let branch = head.trim_end_matches(['\r', '\n']).strip_prefix("ref: refs/heads/")?;
    if !valid_name(branch) || branch.contains("..") || branch.starts_with('/') {
        return None;
    }
    Some((key, branch.into()))
}

pub(super) fn valid_name(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 160
        && safe(s)
        && s.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-/:+".contains(&b))
}

pub(super) async fn capability(state: &AppState, root: &str) -> Option<Capability> {
    if state.services().hosted || state.services().workspace_worker.is_some() || state.is_retired() {
        return None;
    }
    let path = root.to_owned();
    let (git_key, branch) = tokio::task::spawn_blocking(move || {
        identity(&path).filter(|(key, _)| policy().allows_project(Feature::Compute, key))
    }).await.ok()??;
    let snapshot = state.try_plugin_snapshot_for_tenant("local", root).await.ok()?;
    let agents = crate::plugins::agent_catalog(&snapshot, root).ok()?;
    let build = agents.get("build")?;
    if !build.native || build.mode != "primary" || snapshot.provider_services_by_priority().is_empty() {
        return None;
    }
    let config = snapshot.config();
    let model = if let Some(name) = &config.model {
        crate::model_selection::model_ref_from_config_with_variant(name, config.variant.clone())?
    } else if let Some(model) = build.model.clone() {
        model
    } else {
        crate::model_selection::model_ref_from_user_model(&crate::model_selection::default_user_model())
    };
    if model.provider_id == "neoism" && model.id == "stub" {
        return None;
    }
    if model.connection_id.is_some()
        || !valid_name(&model.provider_id)
        || !valid_name(&model.id)
        || model.variant.as_deref().is_some_and(|v| !valid_name(v))
        || config.disabled_providers.contains(&model.provider_id)
        || config
            .enabled_providers
            .as_ref()
            .is_some_and(|p| !p.contains(&model.provider_id))
    {
        return None;
    }
    if let Some(provider) = config.provider.get(&model.provider_id) {
        if !provider.models.is_empty() && !provider.models.contains_key(&model.id) {
            return None;
        }
    }
    let rules = crate::permission::from_config_map(&build.permission);
    let tools = TOOLS
        .iter()
        .copied()
        .filter(|name| {
            crate::agent_tool_registry::tool_contribution(&snapshot, name).is_some_and(|c| {
                c.plugin_id != neoism_agent_builtins::plugin::mcp::ID
                    && c.plugin_id != neoism_agent_builtins::plugin::custom_tools::ID
            }) && crate::permission::evaluate(permission(name), "*", &rules).action != PermissionAction::Deny
        })
        .map(str::to_owned)
        .collect();
    Some(Capability {
        enabled: true,
        desktop: cfg!(any(target_os = "macos", target_os = "windows", target_os = "linux")),
        platform: std::env::consts::OS.into(),
        provider: model.provider_id,
        model: model.id,
        variant: model.variant,
        tools,
        git_key,
        branch,
    })
}

pub(super) fn permission(tool: &str) -> &str {
    match tool {
        "apply_patch" | "write" => "edit",
        other => other,
    }
}

pub(crate) async fn handle(
    State(state): State<AppState>,
    claims: Option<Extension<CallerClaims>>,
    Json(env): Json<Envelope>,
) -> Result<Json<Reply>, ApiError> {
    if state.services().hosted
        || state.services().workspace_worker.is_some()
        || state.is_retired()
        || !claims.is_some_and(|Extension(c)| c.is_system_workflow() && c.directory_prefixes.is_empty())
        || !valid_hash(&env.peer)
    {
        return Err(ApiError::forbidden("Local system workflow required"));
    }
    Ok(Json(dispatch(&state, env).await.unwrap_or(Reply::Unavailable)))
}

async fn dispatch(state: &AppState, env: Envelope) -> Option<Reply> {
    if !enabled().await {
        return None;
    }
    let Envelope {
        peer,
        root,
        label,
        request,
    } = env;
    let store = &state.inner.store;
    match request {
        Request::Capabilities {} => Some(Reply::Capabilities {
            capability: capability(state, &root).await?,
        }),
        Request::Receipt { request_id } if valid_hash(&request_id) => {
            let r = store.device_inbox(&peer, &root, &request_id, false).await.ok()??;
            Some(Reply::Receipt {
                receipt: status(state, &root, r).await?,
            })
        }
        Request::Status { session_id } if valid_session(&session_id) => {
            let r = store.device_inbox(&peer, &root, &session_id, true).await.ok()??;
            Some(match status(state, &root, r).await?.outcome {
                Outcome::Completed => Reply::Idle,
                Outcome::Failed | Outcome::Interrupted => Reply::Failed,
                _ => Reply::Running,
            })
        }
        Request::Submit {
            request_id,
            prompt,
            expected,
        } if valid_hash(&request_id) && valid_prompt(&prompt) => Some(Reply::Receipt {
            receipt: submit(state, &root, &peer, label, request_id, prompt, expected).await?,
        }),
        // Legacy senders do not have request IDs. Repeated identical requests
        // on the same pairing deliberately resolve to one host-owned session.
        Request::Start { prompt } if valid_prompt(&prompt) => {
            let id = hash(json!(["legacy", peer, root, prompt]).to_string());
            let cap = capability(state, &root).await?;
            let r = submit(state, &root, &peer, label, id, prompt, cap).await?;
            Some(if r.outcome == Outcome::Pending {
                Reply::Unconfirmed {
                    session_id: r.session_id,
                }
            } else {
                Reply::Accepted {
                    session_id: r.session_id,
                }
            })
        }
        _ => None,
    }
}

async fn submit(
    state: &AppState,
    root: &str,
    peer: &str,
    label: String,
    id: String,
    prompt: String,
    expected: Capability,
) -> Option<Receipt> {
    let fingerprint = fingerprint(&id, &prompt, &expected);
    let store = &state.inner.store;
    if let Some(r) = store.device_inbox(peer, root, &id, false).await.ok()? {
        if r.fingerprint != fingerprint {
            return None;
        }
        return status(state, root, r).await;
    }
    let actual = capability(state, root).await?;
    let mut restricted = actual.clone();
    restricted.tools.retain(|t| expected.tools.contains(t));
    if restricted != expected || !actual.desktop {
        return None;
    }
    let mut extra = BTreeMap::new();
    extra.insert(crate::caller::DIRECTORY_PREFIXES_EXTRA_KEY.into(), json!([root]));
    extra.insert("deviceBuildTools".into(), json!(expected.tools));
    extra.insert("deviceBuildOrigin".into(), json!(hash(peer)));
    let deny = |name: &str| PermissionRule {
        permission: name.into(),
        pattern: "*".into(),
        action: PermissionAction::Deny,
    };
    let request = neoism_agent_core::CreateSessionRequest {
        parent_id: None,
        title: Some("Build from paired Neo".into()),
        agent: Some("build".into()),
        model: Some(neoism_agent_core::ModelRef {
            provider_id: actual.provider.clone(),
            id: actual.model.clone(),
            connection_id: None,
            variant: actual.variant.clone(),
        }),
        permission: Some(
            [
                "external_directory",
                "bash",
                "task",
                "session_message",
                "workflow",
                "compose",
            ]
            .map(deny)
            .into(),
        ),
        workspace_id: None,
        external_provider: None,
        external_options: None,
    };
    let info = session_routes::prepare_session(state, root, request, extra, None, true)
        .await
        .ok()?;
    if info.directory != root
        || info.agent.as_deref() != Some("build")
        || info.parent_id.is_some()
        || crate::caller::session_tenant(&info) != "local"
    {
        return None;
    }
    let sid = info.id.to_string();
    let label = if label.len() <= 96 && !label.contains(char::is_control) && safe(&label) {
        label
    } else {
        "Paired Neo".into()
    };
    let body:PromptRequest=serde_json::from_value(json!({"messageId":format!("msg_device_{sid}"),"agent":"build","author":label,
        "model":{"providerId":actual.provider,"modelId":actual.model,"variant":actual.variant},"parts":[{"type":"text","text":prompt}]})).ok()?;
    if !enabled().await || capability(state, root).await? != actual {
        return None;
    }
    // The unique reservation and chat share one transaction. Only its winner
    // can enter the durable queue; a retried submission never calls enqueue.
    if store.admit_device_job(peer, &id, &fingerprint, &info).await.is_err() {
        return store
            .device_inbox(peer, root, &id, false)
            .await
            .ok()?
            .filter(|r| r.fingerprint == fingerprint);
    }
    let state = state.clone();
    let mut receipt = Receipt {
        session_id: sid.clone(),
        request_id: id,
        fingerprint,
        outcome: Outcome::Pending,
    };
    let accepted = tokio::spawn(async move {
        session_routes::finish_session_creation(&state, &info, true).await;
        if !enabled().await || capability(&state, &info.directory).await != Some(actual) {
            return false;
        }
        session_queue::enqueue_client_prompt(&state, &sid, body, "queue", true, None)
            .await
            .is_ok()
    })
    .await
    .unwrap_or(false);
    if accepted {
        receipt.outcome = Outcome::Running;
    }
    Some(receipt)
}

async fn status(state: &AppState, root: &str, mut r: Receipt) -> Option<Receipt> {
    let store = &state.inner.store;
    let sid = &r.session_id;
    let info = store.get_session(sid).await.ok()??;
    if info.directory != root
        || info.agent.as_deref() != Some("build")
        || !info.extra.contains_key("deviceBuildTools")
        || info.time.archived.is_some()
    {
        return None;
    }
    if r.outcome.terminal() {
        return Some(r);
    }
    let prompt = format!("msg_device_{sid}");
    if !store
        .mobile_prompt_receipt(&prompt)
        .await
        .ok()?
        .is_some_and(|(session, _)| session == *sid)
    {
        return Some(r);
    }
    r.outcome = Outcome::Running;
    if session_queue::queued_prompt_count(state, sid).await > 0
        || state.inner.session_coordinator.queue_identity(sid).await.0.is_some()
    {
        return Some(r);
    }
    if let Some(MessageInfo::Assistant(m)) = store.device_answer(sid, &prompt).await.ok()? {
        if m.error.is_some() {
            r.outcome = Outcome::Failed;
        } else if m.time.completed.is_some() && m.finish.as_deref() == Some("stop") {
            r.outcome = Outcome::Completed;
        } else {
            r.outcome = Outcome::Interrupted;
        }
        store.device_finish(&r).await.ok()?;
    }
    Some(r)
}
