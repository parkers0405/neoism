use super::*;
use crate::state::cabinet::{post, Change};
use axum::{extract::State, Json};
use neoism_agent_service_api::{Minister, NeoLook};
use rand::seq::IteratorRandom;

const INVALID: &str = "Requires the selected independent local Build in its exact directory";
const INTENT: &str = "Requires a current direct Cabinet request";

#[derive(serde::Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum Request {
    EnableCabinet {},
    Appoint {
        target: String,
        directory: String,
        role: String,
        description: Option<String>,
    },
}

fn words(text: &str) -> HashSet<String> {
    text.split(|c: char| !c.is_alphanumeric()).filter(|s| !s.is_empty()).map(str::to_lowercase).collect()
}

fn mentions(tokens: &HashSet<String>, terms: &[&str]) -> bool {
    terms.iter().any(|t| tokens.contains(*t))
}

fn cabinet_topic(text: &str) -> bool {
    mentions(&words(text), &["cabinet", "minister", "ministers"])
}

// Only the immediately preceding completed Neo answer can supply topic.
// Never mix its words into the user's decision or target evidence.
async fn cabinet_context(state: &AppState, direct: &DirectPrompt) -> Result<bool, String> {
    let Some(parent) = &direct.previous_direct else { return Ok(false) };
    let prior = state.inner.store.list_messages_page(direct.source.as_str(), Some(direct.prompt.as_str()), Some(1), true)
        .await.map_err(|e| e.to_string())?;
    let Some(MessageWithParts { info: MessageInfo::Assistant(a), parts }) = prior.first() else { return Ok(false) };
    Ok(&a.parent_id == parent && a.session_id == direct.source && a.agent == "neo"
        && a.error.is_none() && a.time.completed.is_some()
        && matches!(a.finish.as_deref(), Some("stop" | "end_turn" | "complete" | "completed"))
        && !parts.iter().any(|p| matches!(p, Part::Tool(_)))
        && parts.iter().any(|p| matches!(p, Part::Text(t) if t.synthetic != Some(true) && cabinet_topic(&t.text))))
}

// The native agent supplies the operation and labels, never the evidence.
// Reject attributed, conditional and negative turns independently of tool arguments.
fn intent(text: &str, request: &Request, context: bool) -> Result<HashSet<String>, String> {
    let tokens = words(text);
    if text.contains(['"', '“', '”', '>', '\u{60}']) || text.trim_start().starts_with('\'')
        || mentions(&tokens, &["no", "not", "don", "dont", "never", "unless", "if", "maybe", "later",
            "without", "until", "before", "after", "example", "quote", "quoted", "said", "tool", "peer",
            "output", "hypothetically", "disable", "remove", "off", "explain", "why", "whether", "how",
            "summarize", "summary", "describe", "inspect", "read", "what", "which", "when", "who"]) {
        return Err(INTENT.into());
    }
    let explicit = match request {
        Request::EnableCabinet {} => tokens.contains("cabinet") && (mentions(&tokens, &["enable", "activate", "start", "use", "restore", "unlock"])
            || tokens.contains("on") && mentions(&tokens, &["turn", "switch", "put"])),
        Request::Appoint { .. } => mentions(&tokens, &["appoint", "nominate", "promote", "designate"])
            || (context || cabinet_topic(text)) && mentions(&tokens, &["make", "put", "add", "give", "use", "set", "assign", "edit", "change", "rename", "update", "call", "pick", "choose", "bring", "let", "want", "name", "seat", "select", "go", "start"]),
    };
    if !explicit { return Err(INTENT.into()); }
    Ok(tokens)
}

// A supplied ID cannot break a tie. Compare meaningful title and project
// evidence across the entire eligible catalog, not just the recent list.
async fn candidates(state: &AppState, source: &SessionInfo, tokens: &HashSet<String>,
    permissions: &[PermissionRule], entries: &[neoism_agent_service_api::CabinetEntry]) -> Result<Vec<SessionInfo>, String> {
    let mut matches = Vec::new();
    for chat in state.inner.store.list_sessions().await.map_err(|e| e.to_string())? {
        if !eligible(source, &chat) { continue; }
        let mut labels = words(&chat.title);
        if let Some(entry) = entries.iter().find(|e| e.session_id == chat.id.as_str()) {
            labels.extend(words(&entry.minister.name));
        }
        labels.retain(|w| tokens.contains(w) && !matches!(w.as_str(), "a" | "an" | "the" | "in" | "of" | "to" | "as" | "our" | "chat" | "build" | "minister" | "cabinet"));
        if labels.is_empty() || !enabled(state, &chat).await? { continue; }
        ensure_tool_permission(permissions, "session_message", chat.id.as_str()).map_err(|e| e.to_string())?;
        labels.extend(words(project(&chat)).intersection(tokens).cloned());
        matches.push((chat, labels));
    }
    Ok(matches.iter().filter(|(_, evidence)| !matches.iter().any(|(_, other)|
        evidence.len() < other.len() && evidence.is_subset(other)))
        .map(|(chat, _)| chat.clone()).collect())
}

fn project(chat: &SessionInfo) -> &str {
    std::path::Path::new(&chat.directory).file_name().and_then(|s| s.to_str()).unwrap_or(&chat.directory)
}

fn eligible(source: &SessionInfo, chat: &SessionInfo) -> bool {
    chat.agent.as_deref() == Some("build") && chat.time.archived.is_none()
        && !chat.directory.is_empty() && local_owner(chat) && can_share(source, chat)
        && independent_recipient(source, chat)
}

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

pub(super) async fn execute(
    state: &AppState,
    source: &SessionInfo,
    assistant: Option<&Id>,
    input: &Value,
    permissions: &[PermissionRule],
) -> Result<ToolExecutionResult, String> {
    let request: Request = serde_json::from_value(input.clone()).map_err(|e| e.to_string())?;
    let action = input["action"].as_str().ok_or(INTENT)?;
    ensure_tool_permission(permissions, "session_message", action).map_err(|e| e.to_string())?;
    if assistant.is_none() || source.parent_id.is_some() || !source.is_neo() || !local_owner(source) {
        return Err("Requires personal Neo".into());
    }
    let _traffic = state.inner.session_messaging.lock().await;
    // Match send's lock order and keep prompt admission serialized through the write.
    let mut slot = state.inner.direct_prompt.lock().await;
    let (_, parts) = direct_turn(state, source, assistant, slot.as_ref()).await?;
    let [PromptPart::Text { text }] = parts.as_slice() else { return Err(INTENT.into()) };
    let direct = slot.as_mut().ok_or(INTENT)?;
    if direct.appointed || !enabled(state, source).await? { return Err(INTENT.into()); }
    let context = matches!(request, Request::Appoint { .. }) && !cabinet_topic(text) && cabinet_context(state, direct).await?;
    let tokens = intent(text, &request, context)?;
    let mut selected = None;
    let change = match request {
        Request::EnableCabinet {} => Change::Setting { enabled: true },
        Request::Appoint { target, directory, role, description } => {
            ensure_tool_permission(permissions, "session_message", &target).map_err(|e| e.to_string())?;
            let catalog = state.inner.store.cabinet(Some(source), None).await.map_err(|e| e.to_string())?;
            if !catalog.enabled { return Err("Cabinet is off. Only enable on explicit opt-in.".into()); }
            let matches = candidates(state, source, &tokens, permissions, &catalog.items).await?;
            if matches.len() > 1 {
                let choices = matches.iter().map(|c| json!({"chat":c.title,"project":project(c)})).collect::<Vec<_>>();
                return result("Which Cabinet chat?", json!({"status":"ambiguous","choices":choices}));
            }
            let [choice] = matches.as_slice() else { return Err(INVALID.into()) };
            if choice.id.as_str() != target || choice.directory != directory { return Err(INVALID.into()); }
            let chat = state.inner.store.get_session(&target).await.map_err(|e| e.to_string())?.ok_or(INVALID)?;
            if chat.id != choice.id || chat.title != choice.title || chat.directory != directory
                || !eligible(source, &chat) || !enabled(state, &chat).await? { return Err(INVALID.into()); }
            let existing = catalog.items.into_iter().find(|e| e.session_id == target);
            let minister = Minister {
                name: role.trim().into(),
                responsibility: description.map(|d| d.trim().to_owned())
                    .or_else(|| existing.as_ref().map(|e| e.minister.responsibility.clone())).unwrap_or_default(),
                avatar: existing.map(|e| e.minister.avatar).unwrap_or_else(avatar),
            };
            if !minister.valid() || minister.name.contains(char::is_control) || minister.responsibility.contains(char::is_control) {
                return Err("Expected a role of 1–48 characters and description up to 240 characters".into());
            }
            selected = Some(chat.id);
            Change::Assignment { session_id: target, directory, minister: Some(minister) }
        }
    };

    // Reuse the local Cabinet mutation and private invalidation, never a session update.
    let run = state.inner.session_coordinator.active_run(source.id.as_str()).await.ok_or(INTENT)?;
    if !slot.as_ref().is_some_and(|d| d.run.as_ref() == Some(&run.id))
        || run.cancel.load(std::sync::atomic::Ordering::SeqCst) {
        return Err("Direct request expired".into());
    }
    let Json(catalog) = post(State(state.clone()), None, Json(change)).await.map_err(|e| e.to_string())?;
    slot.as_mut().ok_or(INTENT)?.appointed = true;
    if action == "enable_cabinet" {
        return result("Cabinet", json!({"enabled":catalog.enabled}));
    }
    let entry = catalog.items.into_iter().find(|e| selected.as_ref().is_some_and(|id| id.as_str() == e.session_id))
        .ok_or("Appointment unavailable after save")?;
    result("Cabinet appointment", json!(entry))
}