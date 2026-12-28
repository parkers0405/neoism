use super::*;
use crate::state::cabinet::{post, Change};
use axum::{extract::State, Json};
use neoism_agent_service_api::{Minister, NeoLook};
use rand::seq::IteratorRandom;

const USAGE: &str = "Ask for a standalone direct message: Appoint <session_id> as <role> | <description>";

fn avatar() -> u32 {
    NeoLook::CLAY_IDS.into_iter()
        .filter(|&id| NeoLook::clay_group(id).is_some())
        .choose(&mut rand::thread_rng())
        .expect("nonempty avatar picker") as u32
}

fn local_owner(chat: &SessionInfo) -> bool {
    chat.workspace_id.is_none()
        && chat.extra.get(crate::caller::TENANT_EXTRA_KEY).is_none_or(|v| v == "local")
        && chat.extra.get(crate::caller::CREATED_BY_EXTRA_KEY).is_none_or(|v| v == crate::neo::OWNER)
}

// The model supplies only the lookup coordinates. Neither the selection nor
// any persisted label can come from a tool argument or a quoted prior turn.
pub(super) async fn execute(
    state: &AppState,
    source: &SessionInfo,
    assistant: Option<&Id>,
    input: &Value,
    permissions: &[PermissionRule],
) -> Result<ToolExecutionResult, String> {
    let action = input["action"].as_str().ok_or(USAGE)?;
    ensure_tool_permission(permissions, "session_message", action).map_err(|e| e.to_string())?;
    if assistant.is_none() || source.parent_id.is_some() || !source.is_neo() || !local_owner(source) {
        return Err("Requires personal Neo".into());
    }
    let _traffic = state.inner.session_messaging.lock().await;
    // Match send's lock order and keep prompt admission serialized through the write.
    let slot = state.inner.direct_prompt.lock().await;
    let (_, parts) = direct_turn(state, source, assistant, slot.as_ref()).await?;
    let [PromptPart::Text { text }] = parts.as_slice() else { return Err(USAGE.into()) };
    let text = text.trim();
    if !enabled(state, source).await? {
        return Err("Cross-chat messaging is disabled".into());
    }
    let fields = input.as_object().ok_or(USAGE)?.len();
    let change = if action == "enable_cabinet" {
        if fields != 1 || !text.eq_ignore_ascii_case("Enable Cabinet") {
            return Err("Requires a separate direct message: Enable Cabinet".into());
        }
        Change::Setting { enabled: true }
    } else {
        let target = input["target"].as_str().ok_or(USAGE)?;
        let directory = input["directory"].as_str().ok_or("Exact directory required")?;
        if fields != 3 || target.is_empty() || target.contains(char::is_whitespace)
            || directory.is_empty() || text.contains(char::is_control) {
            return Err(USAGE.into());
        }
        let labels = text.strip_prefix(&format!("Appoint {target} as ")).ok_or(USAGE)?;
        let (role, description) = labels.split_once('|').unwrap_or((labels, ""));
        ensure_tool_permission(permissions, "session_message", target).map_err(|e| e.to_string())?;
        let invalid = "Requires the selected independent local Build in its exact directory";
        let chat = state.inner.store.get_session(target).await.map_err(|e| e.to_string())?.ok_or(invalid)?;
        if chat.id.as_str() != target || chat.directory != directory || chat.agent.as_deref() != Some("build")
            || !local_owner(&chat) || !can_share(source, &chat) || !independent_recipient(source, &chat) || !enabled(state, &chat).await? {
            return Err(invalid.into());
        }
        let catalog = state.inner.store.cabinet(Some(source), Some(directory)).await.map_err(|e| e.to_string())?;
        if !catalog.enabled {
            return Err("Cabinet disabled. Ask for 'Enable Cabinet', then a fresh appointment request.".into());
        }
        let existing = catalog.items.into_iter().find(|e| e.session_id == target);
        let minister = Minister {
            name: role.trim().into(),
            responsibility: description.trim().into(),
            avatar: existing.map(|e| e.minister.avatar).unwrap_or_else(avatar),
        };
        if !minister.valid() {
            return Err("Expected a role of 1–48 characters and description up to 240 characters".into());
        }
        Change::Assignment { session_id: target.into(), directory: directory.into(), minister: Some(minister) }
    };

    // Reuse the local Cabinet mutation and private invalidation, never a session update.
    let run = state.inner.session_coordinator.active_run(source.id.as_str()).await.ok_or(USAGE)?;
    if !slot.as_ref().is_some_and(|d| d.run.as_ref() == Some(&run.id))
        || run.cancel.load(std::sync::atomic::Ordering::SeqCst) {
        return Err("Direct request expired".into());
    }
    let Json(catalog) = post(State(state.clone()), None, Json(change)).await.map_err(|e| e.to_string())?;
    if action == "enable_cabinet" {
        return result("Cabinet", json!({"enabled":catalog.enabled}));
    }
    let entry = catalog.items.into_iter().find(|e| input["target"] == e.session_id && input["directory"] == e.directory)
        .ok_or("Appointment unavailable after save")?;
    result("Cabinet appointment", json!(entry))
}