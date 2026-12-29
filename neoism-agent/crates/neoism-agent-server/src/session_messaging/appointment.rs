use super::*;
use crate::state::cabinet::{post, Change};
use axum::{extract::State, Json};
use neoism_agent_service_api::{Minister, NeoLook};
use rand::seq::IteratorRandom;

const USAGE: &str = "Ask the user to name the Build chat, project and role, e.g. Appoint the Neoism release chat as Minister of Releases.";
const INVALID: &str = "Requires the selected independent local Build in its exact directory";

pub(super) struct Proposal {
    created: Instant,
    request: String,
    choices: Vec<Choice>,
}

#[derive(PartialEq)]
struct Choice {
    id: Id,
    directory: String,
    title: String,
    reply: String,
}

fn normalized(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase()
}

fn parse(text: &str) -> Result<(&str, &str, &str), String> {
    let lower = text.to_ascii_lowercase();
    let start = ["appoint ", "please appoint ", "make ", "please make "]
        .into_iter().find(|prefix| lower.starts_with(prefix)).ok_or(USAGE)?;
    let (separator, skip) = if start.ends_with("make ") {
        if lower.contains(" the minister of ") { (" the minister of ", " the ") }
        else { (" minister of ", " ") }
    } else { (" as ", " as ") };
    let end = lower.find(separator).ok_or(USAGE)?;
    if end <= start.len() { return Err(USAGE.into()); }
    let subject = text[start.len()..end].trim();
    let labels = &text[end + skip.len()..];
    let (role, description) = labels.split_once('|').unwrap_or((labels, ""));
    let role = role.trim();
    if role.is_empty() || role.chars().count() > 48 || description.trim().chars().count() > 240
        || !role.chars().all(|c| c.is_alphanumeric() || " -&'".contains(c))
        || role.split_whitespace().any(|w| matches!(w.to_ascii_lowercase().as_str(),
            "if" | "unless" | "but" | "not" | "instead" | "then" | "when" | "or" | "don't" | "without"
            | "after" | "before" | "once" | "until" | "maybe" | "later" | "only" | "as")) {
        return Err(USAGE.into());
    }
    Ok((subject, role, description.trim()))
}

fn eligible(source: &SessionInfo, chat: &SessionInfo) -> bool {
    chat.agent.as_deref() == Some("build") && chat.time.archived.is_none()
        && !chat.directory.is_empty() && local_owner(chat) && can_share(source, chat)
        && independent_recipient(source, chat)
}

// Search the full host catalog, not the model's (limited, recency-ranked) list.
async fn resolve(state: &AppState, source: &SessionInfo, subject: &str, role: &str,
    permissions: &[PermissionRule]) -> Result<(Vec<Choice>, bool), String> {
    let query = normalized(subject);
    let name = query.strip_prefix("the ").unwrap_or(&query);
    let name = name.strip_suffix(" chat").unwrap_or(name);
    if name.is_empty() { return Err(USAGE.into()); }
    let mut choices = Vec::new();
    let mut exact = false;
    for chat in state.inner.store.list_sessions().await.map_err(|e| e.to_string())? {
        if !eligible(source, &chat) { continue; }
        let project = std::path::Path::new(&chat.directory).file_name().and_then(|s| s.to_str()).unwrap_or(&chat.directory);
        let title = normalized(&chat.title);
        let short = title.strip_suffix(" chat").unwrap_or(&title);
        let qualified = format!("{} {short}", normalized(project));
        let full = name == short || query == title || name == qualified || name == format!("{short} in {}", normalized(project));
        if !full && !name.split_whitespace().all(|word| qualified.split_whitespace().any(|w| w == word)) { continue; }
        if !enabled(state, &chat).await? { continue; }
        ensure_tool_permission(permissions, "session_message", chat.id.as_str()).map_err(|e| e.to_string())?;
        if chat.title.trim().is_empty() || chat.title.contains(char::is_control) || chat.directory.contains(char::is_control) {
            return Err(USAGE.into());
        }
        exact |= full;
        choices.push(Choice {
            reply: format!("Yes, appoint {} in {project} as {role}", chat.title.trim()),
            id: chat.id, directory: chat.directory, title: chat.title,
        });
        if choices.len() > 10 { return Err("Too many matches. Ask for the project and full chat title.".into()); }
    }
    if choices.is_empty() { return Err(INVALID.into()); }
    let mut seen = HashSet::new();
    if choices.iter().any(|c| !seen.insert(normalized(&c.reply))) {
        return Err("Indistinguishable chat names. Ask the user to rename one before appointing.".into());
    }
    Ok((choices, exact))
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

// Optional legacy coordinates are assertions, never a tie-breaker.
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
    let mut slot = state.inner.direct_prompt.lock().await;
    let (_, parts) = direct_turn(state, source, assistant, slot.as_ref()).await?;
    let [PromptPart::Text { text }] = parts.as_slice() else { return Err(USAGE.into()) };
    let text = text.trim();
    if !enabled(state, source).await? {
        return Err("Cross-chat messaging is disabled".into());
    }
    let fields = input.as_object().ok_or(USAGE)?.len();
    let mut selected = None;
    let change = if action == "enable_cabinet" {
        if fields != 1 || !text.eq_ignore_ascii_case("Enable Cabinet") {
            return Err("Requires a separate direct message: Enable Cabinet".into());
        }
        Change::Setting { enabled: true }
    } else {
        let direct = slot.as_mut().ok_or(USAGE)?;
        if direct.appointed || text.contains(char::is_control) || !(fields == 1 || fields == 3
            && input["target"].is_string() && input["directory"].is_string()) {
            return Err(USAGE.into());
        }
        let catalog = state.inner.store.cabinet(Some(source), None).await.map_err(|e| e.to_string())?;
        if !catalog.enabled {
            return Err("Cabinet disabled. Ask for 'Enable Cabinet', then a fresh appointment request.".into());
        }
        let text = text.strip_suffix(['.', '!']).unwrap_or(text);
        let reply = normalized(text);
        let confirmation = ["yes, ", "yes ", "i confirm ", "confirm "].into_iter()
            .find_map(|prefix| reply.strip_prefix(prefix))
            .map(|answer| answer.strip_prefix("appoint ").unwrap_or(answer));
        let previous = if confirmation.is_some() {
            Some(direct.confirming.as_ref().filter(|p| p.created.elapsed() < Duration::from_secs(600))
                .ok_or("Expired appointment proposal. Ask for a fresh request.")?)
        } else { None };
        let request = previous.map_or(text, |p| p.request.as_str());
        let (subject, role, description) = parse(request)?;
        let choice = if subject.starts_with("ses_") {
            if previous.is_some() || fields != 3 || input["target"] != subject { return Err(INVALID.into()); }
            None // Existing explicit ID requests still require the exact directory below.
        } else {
            let (mut choices, exact) = resolve(state, source, subject, role, permissions).await?;
            if let Some(proposal) = previous {
                Some(choices.into_iter().find(|c| normalized(&c.reply).strip_prefix("yes, appoint ") == confirmation
                    && proposal.choices.contains(c)).ok_or("Appointment confirmation does not match")?)
            } else if choices.len() == 1 && exact && direct.proposed.is_none() {
                choices.pop()
            } else {
                let replies = choices.iter().map(|c| &c.reply).collect::<Vec<_>>();
                let data = json!({"status":"confirmation_required", "choices":replies, "description":description});
                direct.proposed = Some(Proposal { created: Instant::now(), request: request.into(), choices });
                return result("Confirm Cabinet appointment", data);
            }
        };
        let (target, directory) = choice.as_ref().map_or((subject, input["directory"].as_str().unwrap_or_default()),
            |c| (c.id.as_str(), c.directory.as_str()));
        if fields == 3 && (input["target"] != target || input["directory"] != directory) { return Err(INVALID.into()); }
        ensure_tool_permission(permissions, "session_message", target).map_err(|e| e.to_string())?;
        let chat = state.inner.store.get_session(target).await.map_err(|e| e.to_string())?.ok_or(INVALID)?;
        if chat.id.as_str() != target || chat.directory != directory || !eligible(source, &chat)
            || choice.as_ref().is_some_and(|c| c.title != chat.title) || !enabled(state, &chat).await? {
            return Err(INVALID.into());
        }
        selected = Some(chat.id);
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
    let direct = slot.as_mut().ok_or(USAGE)?;
    direct.appointed = true;
    direct.proposed = None;
    let entry = catalog.items.into_iter().find(|e| selected.as_ref().is_some_and(|id| id.as_str() == e.session_id))
        .ok_or("Appointment unavailable after save")?;
    result("Cabinet appointment", json!(entry))
}