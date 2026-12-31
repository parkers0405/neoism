use super::{caller, local_host, neo, ApiError, AppState, SessionInfo, LOCAL_AGENT_SUBJECT, SYSTEM_WORKFLOW_SUBJECT};
use neoism_agent_service_api::CabinetRejection as Reason;

// Title management follows the local owner's visibility, not execution scope.
// Only use sessions hydrated by the store: it strips untrusted host-access flags.
pub(crate) async fn managed(state: &AppState, chat: &SessionInfo) -> Result<(), Reason> {
    if !local_host(state) { return Err(Reason::Scope); }
    let mut current = chat.clone();
    let mut seen = std::collections::HashSet::new();
    loop {
        if !seen.insert(current.id.clone()) { return Err(Reason::Owner); }
        if current.is_neo() || current.extra.contains_key("neoOwnerKey") || current.agent.as_deref() == Some("neo") {
            return Err(Reason::Neo);
        }
        let tenant = caller::session_tenant(&current);
        if current.extra.get(caller::TENANT_EXTRA_KEY).is_some_and(|v| v != tenant)
            || current.workspace_id != chat.workspace_id || tenant != caller::session_tenant(chat)
            || !(tenant == "local" && current.workspace_id.is_none()
                || current.extra.get(caller::HOST_LOCAL_ACCESS_KEY).is_some_and(|v| v == true)) {
            return Err(Reason::Scope);
        }
        if current.extra.get(caller::CREATED_BY_EXTRA_KEY).is_some_and(|v|
            v != neo::OWNER && v != SYSTEM_WORKFLOW_SUBJECT && v != LOCAL_AGENT_SUBJECT) {
            return Err(Reason::Owner);
        }
        if let Some(id) = current.extra.get("neoSessionId") {
            let key = serde_json::json!(["local", neo::OWNER]).to_string();
            let root = state.inner.store.neo_session(&key).await.map_err(|_| Reason::Owner)?.ok_or(Reason::Owner)?;
            if id != root.id.as_str() || !neo::personal(state, &root).await.unwrap_or(false) {
                return Err(Reason::Owner);
            }
        }
        let Some(parent) = current.parent_id else { return Ok(()); };
        current = state.inner.store.get_session(parent.as_str()).await.map_err(|_| Reason::Owner)?.ok_or(Reason::Owner)?;
        if current.id != parent { return Err(Reason::Owner); }
    }
}

// Stored provenance is not write authority. Both unscoped local daemon
// credentials create chats on this host. Neither may POST /cabinet.
pub(super) fn candidate(chat: &SessionInfo) -> Result<(), Reason> {
    let tenant = chat.extra.get(caller::TENANT_EXTRA_KEY);
    let prefixes = chat.extra.get(caller::DIRECTORY_PREFIXES_EXTRA_KEY);
    if chat.workspace_id.is_some() || caller::session_tenant(chat) != "local"
        || tenant.is_some_and(|v| v != "local")
        || !prefixes.is_none_or(|v| v.as_array().is_some_and(Vec::is_empty))
    {
        return Err(Reason::Scope);
    }
    match chat.extra.get(caller::CREATED_BY_EXTRA_KEY) {
        None => {} // Legacy local sessions predate authenticated creation.
        Some(v) if v == neo::OWNER => {}
        Some(v) if (v == SYSTEM_WORKFLOW_SUBJECT || v == LOCAL_AGENT_SUBJECT)
            && tenant.is_some() && prefixes.is_some() => {}
        _ => return Err(Reason::Owner),
    }
    if chat.is_neo() || chat.extra.contains_key("neoOwnerKey") || chat.agent.as_deref() == Some("neo") {
        return Err(Reason::Neo);
    }
    if chat.parent_id.is_some() || chat.task_parent_id().is_some() || chat.extra.contains_key("neoSessionId") {
        return Err(Reason::Child);
    }
    if chat.extra.contains_key("externalAgent") { return Err(Reason::External); }
    if chat.time.archived.is_some() { return Err(Reason::Archived); }
    if chat.directory.is_empty() { return Err(Reason::Directory); }
    if chat.agent.as_deref().is_some_and(|name| !name.eq_ignore_ascii_case("build")) {
        return Err(Reason::Agent);
    }
    Ok(())
}

pub(crate) async fn check(state: &AppState, chat: &SessionInfo) -> Result<(), Reason> {
    if !local_host(state) { return Err(Reason::Scope); }
    candidate(chat)?;
    if chat.agent.as_deref() == Some("build") { return Ok(()); }

    // As in session_prompt, a missing identity uses the project's default,
    // not the last message, the editor selection, or a temporary Plan mode.
    let snapshot = state.try_plugin_snapshot_for_session_tenant("local", &chat.directory, chat.id.as_str())
        .await.map_err(|_| Reason::Unresolved)?;
    let agents = crate::plugins::agent_catalog(&snapshot, &chat.directory).map_err(|_| Reason::Unresolved)?;
    resolve(chat.agent.as_deref(), &agents)
}

fn resolve(stored: Option<&str>, agents: &neoism_agent_plugin_api::AgentSourceSnapshot) -> Result<(), Reason> {
    let name = stored.unwrap_or_else(|| agents.default_agent());
    if !name.eq_ignore_ascii_case("build") { return Err(Reason::Agent); }
    // Never fold a distinct registered agent into the built-in one.
    if name != "build" && agents.get(name).is_some() { return Err(Reason::Agent); }
    if !agents.get("build").is_some_and(|a| a.native && a.mode == "primary") {
        return Err(Reason::Unresolved);
    }
    Ok(())
}

#[tokio::test]
async fn cabinet_legacy_identity_uses_the_native_project_default() {
    let dir = tempfile::tempdir().unwrap();
    let state = AppState::open_database(dir.path().join("agents.db")).await.unwrap();
    let path = dir.path().to_str().unwrap();
    let snapshot = state.plugin_snapshot(path).await;
    let mut agents = crate::plugins::agent_catalog(&snapshot, path).unwrap();
    agents.default_agent = "plan".into();
    assert_eq!(resolve(None, &agents), Err(Reason::Agent));
    assert_eq!(resolve(Some("Build"), &agents), Ok(()));
    let mut other = agents.get("build").unwrap();
    other.name = "Build".into();
    other.native = false;
    agents.agents.push(other);
    assert_eq!(resolve(Some("Build"), &agents), Err(Reason::Agent));
    drop(snapshot);
    state.shutdown().await.unwrap();
}

pub(super) fn rejection(reason: Reason) -> ApiError {
    let code = match reason {
        Reason::Scope => "cabinet.Scope",
        Reason::Owner => "cabinet.Owner",
        Reason::Child => "cabinet.Child",
        Reason::Neo => "cabinet.Neo",
        Reason::External => "cabinet.External",
        Reason::Archived => "cabinet.Archived",
        Reason::Agent => "cabinet.Agent",
        Reason::Unresolved => "cabinet.Unresolved",
        Reason::Directory => "cabinet.Directory",
        Reason::Profile => "cabinet.Profile",
        Reason::Conflict => "cabinet.Conflict",
    };
    ApiError::cabinet_rejection(code, reason.guidance())
}