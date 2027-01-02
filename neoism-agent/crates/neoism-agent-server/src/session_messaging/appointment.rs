use super::*;
use crate::state::cabinet::Change;
use neoism_agent_service_api::{Minister, NeoLook};
use rand::seq::IteratorRandom;

const INVALID: &str = "Select a chat you manage in its exact directory";

#[derive(serde::Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum Request {
    Appoint {
        #[serde(default)]
        create: bool,
        target: Option<String>,
        target_title: Option<String>,
        directory: String,
        role: Option<String>,
        description: Option<String>,
        #[serde(default)]
        remove: bool,
        #[serde(default)]
        office: Office,
    },
}

#[derive(Default, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
enum Office { #[default] Minister, Governor }

fn avatar() -> u32 {
    NeoLook::CLAY_IDS.into_iter()
        .filter(|&id| NeoLook::clay_group(id).is_some())
        .choose(&mut rand::thread_rng())
        .expect("nonempty avatar picker") as u32
}

async fn local_owner(state: &AppState, chat: &SessionInfo) -> bool {
    if !chat.is_neo() { return cabinet::check(state, chat).await.is_ok(); }
    chat.workspace_id.is_none()
        && chat.extra.get(crate::caller::TENANT_EXTRA_KEY).is_none_or(|v| v == "local")
        && chat.extra.get(crate::caller::CREATED_BY_EXTRA_KEY).is_none_or(|v| v == crate::neo::OWNER)
}

fn validate_profile(profile: &Minister) -> Result<(), String> {
    if !profile.valid() || profile.name.contains(char::is_control) || profile.responsibility.contains(char::is_control) {
        return Err("Expected a role of 1–48 characters and description up to 240 characters".into());
    }
    Ok(())
}

async fn prepare_minister(
    state: &AppState,
    source: &SessionInfo,
    directory: &str,
    profile: &Minister,
    permissions: &[PermissionRule],
) -> Result<SessionInfo, String> {
    use crate::caller;
    let path = std::path::Path::new(directory);
    if !path.is_absolute() || (source.is_neo() && path.starts_with(&source.directory))
        || (!source.is_neo() && directory != source.directory) {
        return Err("Select the exact authorized project directory".into());
    }
    ensure_tool_permission(permissions, "session_message", directory).map_err(|e| e.to_string())?;
    // Independent local root: no task lineage, external runtime, caller grants or prompt.
    let request = neoism_agent_core::CreateSessionRequest {
        title: Some(profile.name.clone()), agent: Some("build".into()),
        parent_id: None, workspace_id: None, model: None, permission: None,
        external_provider: None, external_options: None,
    };
    let extra = std::collections::BTreeMap::from([
        (caller::TENANT_EXTRA_KEY.into(), json!("local")),
        (caller::CREATED_BY_EXTRA_KEY.into(), json!(crate::neo::OWNER)),
        (caller::DIRECTORY_PREFIXES_EXTRA_KEY.into(), json!([])),
        (caller::EXECUTION_POLICY_EXTRA_KEY.into(), json!({"mode":"native-local"})),
    ]);
    let chat = crate::session_routes::prepare_session(state, directory, request, extra, None, true)
        .await.map_err(|e| e.to_string())?;
    ensure_tool_permission(permissions, "session_message", chat.id.as_str()).map_err(|e| e.to_string())?;
    if !can_share(source, &chat) || cabinet::check(state, &chat).await.is_err()
        || cabinet::managed(state, &chat).await.is_err() {
        return Err(INVALID.into());
    }
    Ok(chat)
}

pub(super) async fn execute(
    state: &AppState,
    source: &SessionInfo,
    assistant: Option<&Id>,
    input: &Value,
    permissions: &[PermissionRule],
) -> Result<ToolExecutionResult, String> {
    let request: Request = serde_json::from_value(input.clone()).map_err(|e| e.to_string())?;
    let action = input["action"].as_str().ok_or(INVALID)?;
    ensure_tool_permission(permissions, "session_message", action).map_err(|e| e.to_string())?;
    if assistant.is_none() || source.parent_id.is_some() || !local_owner(state, source).await
        || !cabinet::can_receive_invalidation(state, None) {
        return Err("Requires personal Neo or a directory Governor".into());
    }
    let traffic = state.inner.session_messaging.lock().await;
    // Match send's lock order and keep prompt admission serialized through the write.
    let mut slot = state.inner.direct_prompt.lock().await;
    let direct = slot.get_mut(&source.id).ok_or("Requires a direct personal Neo or Governor turn")?;
    if direct.upstream.is_some() || direct.appointed || !enabled(state, source).await? {
        return Err("Cabinet action unavailable for this turn".into());
    }
    direct_turn(state, source, assistant, Some(direct)).await?;
    let removing = matches!(request, Request::Appoint { remove: true, .. });
    let is_governor = matches!(request, Request::Appoint { office: Office::Governor, .. });
    let scope = direct.generation.as_ref().map(|_| source.directory.as_str());
    if is_governor && scope.is_some() { return Err("Only personal Neo can appoint Governors".into()); }
    if removing && scope.is_some() { return Err("Only personal Neo can remove titles".into()); }
    if let Request::Appoint { create: true, directory, role, description, .. } = &request {
        if is_governor || ["target", "target_title", "remove"].iter().any(|key| input.get(*key).is_some()) {
            return Err("create:true requires a new Minister without target, target_title or remove".into());
        }
        let name = role.as_deref().map(|s| s.trim().to_owned()).unwrap_or_else(|| Minister::suggested_title(""));
        let responsibility = description.as_deref().map(str::trim).filter(|s| !s.is_empty()).unwrap_or(&name).to_owned();
        let profile = Minister { name, responsibility, avatar: avatar() };
        validate_profile(&profile)?;

        // Do not block cancellation, new turns or revocations during project discovery.
        let prompt = direct.prompt.clone();
        drop(slot);
        drop(traffic);
        let chat = prepare_minister(state, source, directory, &profile, permissions).await?;
        let traffic = state.inner.session_messaging.lock().await;
        let mut slot = state.inner.direct_prompt.lock().await;
        let direct = slot.get_mut(&source.id).filter(|d| d.prompt == prompt && !d.appointed && d.upstream.is_none())
            .ok_or("Cabinet action unavailable for this turn")?;
        if !enabled(state, source).await? { return Err("Messaging disabled".into()); }
        direct_turn(state, source, assistant, Some(direct)).await?;
        direct.appointed = true;
        state.inner.store.insert_session_with_minister(&chat, Some(&profile)).await.map_err(|e| e.to_string())?;
        state.inner.cabinet_changes.send_replace(());
        drop(slot);
        drop(traffic);
        crate::session_routes::finish_session_creation(state, &chat, true).await;
        let catalog = state.cabinet(Some(source), scope).await.map_err(|e| e.to_string())?;
        let entry = catalog.items.into_iter().find(|e| chat.id.as_str() == e.session_id)
            .ok_or("Appointment unavailable after save")?;
        return result("Minister created", json!(entry));
    }

    let selected;
    let change = match request {
        Request::Appoint { target, target_title, directory, role, description, .. } => {
            if scope.is_some_and(|path| path != directory) { return Err(INVALID.into()); }
            let target = match (target, target_title) {
                (Some(id), None) => id,
                (None, Some(title)) if !title.trim().is_empty() => state.appointment_target(source, &directory, &title).await.map_err(|_| INVALID)?.ok_or(INVALID)?,
                _ => return Err(INVALID.into()),
            };
            if target == source.id.as_str() { return Err(INVALID.into()); }
            ensure_tool_permission(permissions, "session_message", &target).map_err(|e| e.to_string())?;
            let chat = state.inner.store.get_session(&target).await.map_err(|e| e.to_string())?.ok_or(INVALID)?;
            if chat.id.as_str() != target || directory.is_empty() || chat.directory != directory
                || cabinet::managed(state, &chat).await.is_err() {
                return Err(INVALID.into());
            }
            if scope.is_some() && (!can_share(source, &chat) || !enabled(state, &chat).await?
                || cabinet::check(state, &chat).await.is_err()) { return Err(INVALID.into()); }
            let catalog = state.cabinet(Some(source), scope).await.map_err(|e| e.to_string())?;
            let profiles = if is_governor { catalog.governors } else { catalog.items };
            let existing = profiles.into_iter().find(|e| e.session_id == target).map(|e| e.minister);
            if removing && (existing.is_none() || role.is_some() || description.is_some()) {
                return Err("Removal requires the existing office without profile changes".into());
            }
            let minister = Minister {
                name: role.map(|name| name.trim().to_owned())
                    .or_else(|| existing.as_ref().map(|m| m.name.clone()))
                    .unwrap_or_else(|| if is_governor { Minister::governor_title(&chat.directory) }
                        else { Minister::suggested_title(&chat.title) }),
                responsibility: description.as_ref().map(|d| d.trim().to_owned())
                    .or_else(|| existing.as_ref().map(|m| m.responsibility.clone())).unwrap_or_default(),
                avatar: existing.as_ref().map(|m| m.avatar).unwrap_or_else(avatar),
            };
            validate_profile(&minister)?;
            selected = chat.id;
            let profile = (!removing).then_some(minister);
            if is_governor { Change::Governor { session_id: target, directory, governor: profile } }
            else { Change::Assignment { session_id: target, directory, minister: profile } }
        }
    };

    // Recheck cancellation and the active native step immediately before committing.
    direct_turn(state, source, assistant, Some(direct)).await?;
    direct.appointed = true;
    state.change_cabinet(change).await.map_err(|e| e.to_string())?;
    state.inner.cabinet_changes.send_replace(());
    let catalog = state.cabinet(Some(source), scope).await.map_err(|e| e.to_string())?;
    let profiles = if is_governor { catalog.governors } else { catalog.items };
    if removing {
        if profiles.iter().any(|e| selected.as_str() == e.session_id) { return Err("Title still present".into()); }
        return result("Cabinet title removed", json!({"session_id":selected,"removed":true}));
    }
    let entry = profiles.into_iter().find(|e| selected.as_str() == e.session_id)
        .ok_or("Appointment unavailable after save")?;
    result("Cabinet appointment", json!(entry))
}