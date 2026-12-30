use super::{caller, local_host, neo, ApiError, AppState, SessionInfo, LOCAL_AGENT_SUBJECT, SYSTEM_WORKFLOW_SUBJECT};
use neoism_agent_service_api::CabinetRejection as Reason;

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