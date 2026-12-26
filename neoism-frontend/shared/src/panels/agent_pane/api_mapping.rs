#[path = "composition.rs"]
mod composition;

use std::collections::HashMap;

use neoism_agent_core::{AssistantMessage, MessageInfo};
use serde_json::{json, Value};

use super::state::{
    picker::NeoismAgentPickerOption, NeoismAgentImage, NeoismAgentMessage,
    NeoismAgentMessageKind, NeoismAgentOutputKind, NeoismAgentTodo, NeoismAgentUsage,
};

/// Typed view of a message's `info` envelope. The wire is always serialized
/// from `neoism_agent_core` message types by the server, so a parse failure
/// means a malformed message (rendered as a bare system row), never an
/// alternate field casing.
pub(crate) fn message_info(message: &Value) -> Option<MessageInfo> {
    let mut info = message.get("info")?.clone();
    // A malformed display snapshot must not invalidate an otherwise valid turn.
    if info.get("sender").is_some() && sender_profile(&info).is_none() {
        info.as_object_mut()?.remove("sender");
    }
    serde_json::from_value(info).ok()
}

pub(super) fn sender_profile(value: &Value) -> Option<neoism_protocol::agent::SenderProfile> {
    serde_json::from_value(value.get("sender")?.clone()).ok()
        .filter(neoism_protocol::agent::SenderProfile::valid)
}

const SUBTASK_COMPLETION_SYSTEM_MARKER: &str =
    "Neoism runtime notification: background subagent completion.";
const SUBTASK_COMPLETION_MESSAGE_PREFIX: &str = "msg_subtask_completion_";
const PEER_MESSAGE_SYSTEM_MARKER: &str = "runtime notification: inter-session message.";

fn is_peer_message(system: &str, message_id: &str) -> bool {
    system.contains(PEER_MESSAGE_SYSTEM_MARKER) || message_id.starts_with("msg_peer_")
}

fn peer_message_notice(text: &str, id: &str, system: &str, author: Option<&str>) -> NeoismAgentMessage {
    let envelope = serde_json::from_str::<Value>(text).ok();
    let body = envelope.as_ref().and_then(|value| value.get("message")).and_then(Value::as_str)
        .unwrap_or("Internal agent message");
    // Human display names are arbitrary. Require both server peer markers;
    // the envelope (including sender_session_id) is content, not identity.
    if id.starts_with("msg_peer_") && system.contains(PEER_MESSAGE_SYSTEM_MARKER) && author == Some("Neo") {
        return neo_notice(body);
    }
    agent_message_system("Agent message", body)
}

fn neo_notice(body: &str) -> NeoismAgentMessage {
    let mut notice = agent_message_system("Agent message", body);
    notice.tool = "neo_message".into();
    notice.author = Some("Neo".into());
    notice
}
/// Marker the agent-server stamps on a background-job completion prompt's
/// `info.system` (see `background_job.rs`). The prompt is injected with
/// `role: "user"` so the model sees the captured output, but the human did
/// NOT type it — so we render it as a system notice, never a user bubble.
const BACKGROUND_TASK_COMPLETION_SYSTEM_MARKER: &str =
    "Neoism runtime notification: background shell task completion.";
const BACKGROUND_TASK_COMPLETION_MESSAGE_PREFIX: &str = "msg_background_completion_";

fn is_background_task_completion(system: &str, message_id: &str) -> bool {
    system.contains(BACKGROUND_TASK_COMPLETION_SYSTEM_MARKER)
        || message_id.starts_with(BACKGROUND_TASK_COMPLETION_MESSAGE_PREFIX)
}

/// The compact, durable transcript card for a finished background shell
/// task. The agent-server persists the completion as a user-role
/// runtime-notification prompt (`msg_background_completion_{job}`, see
/// `background_job.rs`); the desktop's live SSE path synthesizes a
/// `background_task_result` tool card with id `background-task-{job}` the
/// moment `session.background_task.completed` fires. Mapping the persisted
/// prompt to that SAME card (same id, same shape) means every history
/// snapshot REGENERATES the card in place of the client-injected copy —
/// the server copy replaces it instead of a refresh wiping it — and the
/// web host gets the identical card from the daemon's shared mapping.
fn background_completion_card(fallback_id: &str, text: &str) -> NeoismAgentMessage {
    let job_id = text
        .lines()
        .find_map(|line| line.trim().strip_prefix("job_id:"))
        .map(str::trim)
        .and_then(|value| value.split_whitespace().next())
        .filter(|value| !value.is_empty())
        .map(str::to_string)
        .or_else(|| {
            fallback_id
                .strip_prefix(BACKGROUND_TASK_COMPLETION_MESSAGE_PREFIX)
                .filter(|suffix| !suffix.is_empty())
                .map(str::to_string)
        });
    let status = text
        .lines()
        .find_map(|line| line.trim().strip_prefix("status:"))
        .map(str::trim)
        .and_then(|value| value.split_whitespace().next())
        .unwrap_or("completed");
    let summary = match job_id.as_deref() {
        Some(job_id) => {
            format!("job_id: {job_id}\nstatus: {status}\nbackground shell task finished")
        }
        None => format!("status: {status}\nbackground shell task finished"),
    };
    let mut card = agent_message_tool(
        "background_task_result",
        summary,
        status,
        "background_task_result",
        NeoismAgentOutputKind::Text,
        "text",
        Vec::new(),
    );
    card.detail = text.to_string();
    card.id = match job_id {
        Some(job_id) => format!("background-task-{job_id}"),
        None => fallback_id.to_string(),
    };
    card
}

/// The notice's own opening line. Live `message.part.updated` events
/// carry the part, not the parent message's `info`, so the `system`
/// marker can be absent and `messageID` can still be empty on the first
/// delta. Without a text-based check the part fell through to
/// `agent_message_user` and painted a USER BUBBLE for a frame or two,
/// which the next history refresh then re-mapped to a hidden System row
/// - the "it shows up and then gets torn out while I'm looking at it"
/// flicker. Matching the text too keeps live and history agreeing from
/// the very first frame.
const SUBTASK_COMPLETION_TEXT_MARKER: &str = "Subagent finished.";

fn is_subtask_completion(system: &str, message_id: &str) -> bool {
    system.contains(SUBTASK_COMPLETION_SYSTEM_MARKER)
        || message_id.starts_with(SUBTASK_COMPLETION_MESSAGE_PREFIX)
}

/// `is_subtask_completion`, plus the text fallback for live parts whose
/// envelope carries neither marker yet.
fn is_subtask_completion_text(system: &str, message_id: &str, text: &str) -> bool {
    is_subtask_completion(system, message_id)
        || text
            .trim_start()
            .starts_with(SUBTASK_COMPLETION_TEXT_MARKER)
}

#[derive(Default, Debug, Clone, PartialEq, Eq)]
pub struct ConfigDefaults {
    pub agent: Option<String>,
    pub model: Option<String>,
    pub thinking: Option<String>,
    pub input_help_visible: Option<bool>,
    pub sidebar_visible: Option<bool>,
    pub provider_readiness: Option<ProviderReadiness>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportedHistory {
    pub tool_events: u64,
    pub incomplete_content: bool,
}

impl ImportedHistory {
    /// Context about persisted import limitations, never a synthetic timeline event.
    pub fn detail(&self) -> String {
        let tools = if self.tool_events > 0 {
            format!("{} historical tool events are not shown", self.tool_events)
        } else {
            "Historical tool cards were not replayed".to_string()
        };
        if self.incomplete_content {
            format!("{tools}; some non-text content is missing.")
        } else {
            format!("{tools}; non-text content may be missing.")
        }
    }
}

#[derive(Default, Debug, Clone, PartialEq, Eq)]
pub struct SessionState {
    /// Authoritative server session title; absent/blank uses the host fallback.
    pub title: Option<String>,
    pub agent: Option<String>,
    pub model: Option<String>,
    /// Opaque provider credential selection. Kept separate from the model ref
    /// so account labels and connection identity never leak into model IDs.
    pub connection_id: Option<String>,
    pub thinking: Option<String>,
    pub parent_id: Option<String>,
    pub directory: Option<String>,
    pub source: crate::panels::agent_pane::state::side_panel::ConversationSource,
    /// Only persisted imported provider roots have a text-only disclosure.
    pub imported_history: Option<ImportedHistory>,
    /// None = provider did not report a plan; Some([]) = explicit clear.
    pub plan_todos: Option<Vec<NeoismAgentTodo>>,
}

/// Authoritative `/providers` readiness, independent of stored auth accounts.
/// `None` on the pane means the catalog has not loaded (not disconnected).
#[derive(Default, Debug, Clone, PartialEq, Eq)]
pub struct ProviderReadiness {
    pub connected: Vec<String>,
    pub models: Vec<String>,
    /// Models are a basic-catalog fallback while optional discovery is unavailable.
    pub pending: bool,
    /// Opaque discovery credential/account/source fingerprint; not a UI label.
    pub identity: Option<String>,
}

impl ProviderReadiness {
    pub fn from_json(value: &Value) -> Option<Self> {
        // Pending discovery still has authoritative connection information and
        // basic-catalog model IDs. Validate those rather than dropping all guards.
        let pending = value.get("readinessPending").and_then(Value::as_bool) == Some(true);
        let connected = value
            .get("connected")?
            .as_array()?
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect::<Vec<_>>();
        let models = model_options_from_providers_json(value)
            .into_iter()
            .filter(|option| option.is_selectable())
            .map(|option| option.value)
            .filter(|model| {
                model.split_once('/').is_some_and(|(provider, _)| {
                    connected.iter().any(|id| id == provider)
                })
            })
            .collect::<Vec<_>>();
        Some(Self { connected, models, pending, identity: value.get("readinessIdentity").and_then(Value::as_str).map(str::to_owned) })
    }

    /// Retain only proven same-credential metadata, never merely matching labels.
    pub fn can_retain_over(&self, incoming: &Self) -> bool {
        !self.pending && incoming.pending && self.connected == incoming.connected
            && self.identity.is_some() && self.identity == incoming.identity
    }

    pub fn prompt_error(&self, model: &str) -> Option<&'static str> {
        let usable_model = !model.trim().is_empty()
            && self.models.iter().any(|candidate| candidate == model.trim());
        if self.connected.is_empty() {
            Some("Use /connect to connect a provider before sending a prompt.")
        } else if !usable_model {
            Some("Use /models to select a usable model before sending a prompt.")
        } else {
            None
        }
    }
}

#[cfg(test)]
mod pending_readiness_tests {
    use super::*;

    #[test]
    fn pending_refresh_retention_requires_exact_credential_identity() {
        let complete = ProviderReadiness {
            connected: vec!["openai".into()], models: vec!["openai/account-only".into()],
            pending: false, identity: Some("token-a-account-a-source-a".into()),
        };
        let mut incoming = complete.clone();
        incoming.pending = true;
        incoming.models.clear();
        assert!(complete.can_retain_over(&incoming));
        for identity in [None, Some("token-b-account-a-source-a".into()), Some("token-a-account-b-source-a".into()), Some("token-a-account-a-source-b".into())] {
            incoming.identity = identity;
            assert!(!complete.can_retain_over(&incoming));
        }
        incoming.identity = complete.identity.clone();
        incoming.connected.clear();
        assert!(!complete.can_retain_over(&incoming));
        incoming.connected = complete.connected.clone();
        incoming.pending = false;
        assert!(!complete.can_retain_over(&incoming));
    }

    #[test]
    fn pending_discovery_validates_basic_catalog_and_connections() {
        let mut catalog = serde_json::json!({
            "connected": ["openai"],
            "all": [{"id":"openai", "models":{"example":{}}},
                    {"id":"other", "models":{"example":{}}}],
            "readinessPending": true
        });
        let readiness = ProviderReadiness::from_json(&catalog).unwrap();
        assert!(readiness.pending);
        assert_eq!(readiness.prompt_error("openai/example"), None);
        assert!(readiness.prompt_error("openai/invalid").is_some());
        assert!(readiness.prompt_error("other/example").is_some());
        assert!(readiness.prompt_error("").is_some());
        catalog["connected"] = serde_json::json!([]);
        assert!(ProviderReadiness::from_json(&catalog).unwrap()
            .prompt_error("openai/example").unwrap().contains("/connect"));
        catalog["connected"] = serde_json::json!(["openai"]);
        catalog["all"][0]["models"] = serde_json::json!({});
        catalog["readinessPending"] = Value::Bool(false);
        let readiness = ProviderReadiness::from_json(&catalog).unwrap();
        assert!(!readiness.pending);
        assert!(readiness.prompt_error("openai/example").is_some());
    }
}

pub fn model_options_from_providers_json(value: &Value) -> Vec<NeoismAgentPickerOption> {
    let providers = provider_catalog_entries(value);
    let mut groups = Vec::new();
    for provider in providers {
        let provider_id = provider.get("id").and_then(Value::as_str).unwrap_or("");
        if provider_id.is_empty() {
            continue;
        }
        let provider_name = provider
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or(provider_id);
        let Some(models) = provider.get("models").and_then(Value::as_object) else {
            continue;
        };
        let mut options = Vec::new();
        for (model_key, model) in models {
            let model_id = model.get("id").and_then(Value::as_str).unwrap_or(model_key);
            let title = model
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or(model_id);
            let context = model
                .get("limit")
                .and_then(|limit| limit.get("context"))
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let free = model_is_free(provider_id, model);
            let footer = match (free, context > 0) {
                (true, true) => "Free".to_string(),
                (true, false) => "Free".to_string(),
                (false, true) => {
                    format!("{}k ctx", (context as f32 / 1000.0).round() as u64)
                }
                (false, false) => String::new(),
            };
            options.push(NeoismAgentPickerOption::model(
                title,
                provider_name,
                &footer,
                &format!("{provider_id}/{model_id}"),
            ));
        }
        if !options.is_empty() {
            options.sort_by(|a, b| {
                model_option_rank(a)
                    .cmp(&model_option_rank(b))
                    .then_with(|| a.title.to_lowercase().cmp(&b.title.to_lowercase()))
            });
            groups.push((provider_id.to_string(), provider_name.to_string(), options));
        }
    }
    groups.sort_by(|(left_id, left_name, _), (right_id, right_name, _)| {
        provider_rank(left_id)
            .cmp(&provider_rank(right_id))
            .then_with(|| left_name.to_lowercase().cmp(&right_name.to_lowercase()))
    });
    let mut out = Vec::new();
    for (_, provider_name, options) in groups {
        out.push(NeoismAgentPickerOption::header(&provider_name));
        out.extend(options);
    }
    out
}

fn provider_catalog_entries(value: &Value) -> &[Value] {
    value
        .get("providers")
        .or_else(|| value.get("all"))
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[])
}

/// Resolve the catalog's concrete default model. Connected non-OpenCode
/// providers win over OpenCode; otherwise provider order is preserved. This is
/// used only when workspace config has no explicit model.
pub fn default_model_from_providers_json(value: &Value) -> Option<String> {
    let defaults = value.get("default").and_then(Value::as_object)?;
    let providers = provider_catalog_entries(value);
    let connected = value.get("connected").and_then(Value::as_array);
    let is_connected = |provider_id: &str| {
        connected.is_some_and(|items| {
            items.iter().any(|item| item.as_str() == Some(provider_id))
        })
    };
    let has_connected = connected.is_some_and(|items| !items.is_empty());

    for prefer_fallback in [false, true] {
        for provider in providers {
            let Some(provider_id) = provider.get("id").and_then(Value::as_str) else {
                continue;
            };
            let is_fallback = provider_id == "opencode";
            if is_fallback != prefer_fallback
                || (has_connected && !is_connected(provider_id))
            {
                continue;
            }
            let Some(model_id) = defaults
                .get(provider_id)
                .and_then(Value::as_str)
                .filter(|model| !model.trim().is_empty())
            else {
                continue;
            };
            return Some(format!("{provider_id}/{model_id}"));
        }
    }
    None
}

fn model_is_free(provider_id: &str, model: &Value) -> bool {
    if provider_id != "opencode" {
        return false;
    }
    let Some(cost) = model.get("cost") else {
        return false;
    };
    cost.get("input").and_then(Value::as_f64).unwrap_or(1.0) == 0.0
        && cost.get("output").and_then(Value::as_f64).unwrap_or(1.0) == 0.0
}

fn model_option_rank(option: &NeoismAgentPickerOption) -> usize {
    if option.value.starts_with("opencode/") && option.footer.starts_with("Free") {
        0
    } else if option.value.starts_with("openai/") {
        1
    } else if option.value.starts_with("anthropic/") {
        2
    } else if option.value.starts_with("claude-code/") {
        3
    } else {
        4
    }
}

fn provider_rank(provider_id: &str) -> usize {
    match provider_id {
        "opencode" => 0,
        "openai" => 1,
        "anthropic" => 2,
        "claude-code" => 3,
        _ => 4,
    }
}

pub fn model_context_limit_from_providers_json(
    value: &Value,
    model_ref: &str,
) -> Option<u64> {
    let (provider_id, model_id) = split_model_ref(model_ref)?;
    let providers = provider_catalog_entries(value);
    for provider in providers {
        if provider.get("id").and_then(Value::as_str) != Some(provider_id.as_str()) {
            continue;
        }
        let Some(models) = provider.get("models").and_then(Value::as_object) else {
            continue;
        };
        for (key, model) in models {
            let candidate_id = model.get("id").and_then(Value::as_str).unwrap_or(key);
            if candidate_id != model_id.as_str() {
                continue;
            }
            return model
                .get("limit")
                .and_then(|limit| limit.get("context"))
                .and_then(Value::as_u64)
                .filter(|limit| *limit > 0);
        }
    }
    None
}

pub fn config_defaults_from_json(value: &Value) -> ConfigDefaults {
    let agent = value
        .get("defaultAgent")
        .and_then(Value::as_str)
        .map(str::to_string)
        .filter(|s| !s.is_empty());
    let model = value
        .get("model")
        .and_then(Value::as_str)
        .map(str::to_string)
        .filter(|s| !s.is_empty());
    let thinking = value
        .get("variant")
        .and_then(Value::as_str)
        .map(str::to_string)
        .filter(|s| !s.is_empty());
    let input_help_visible = value.get("input-hints").and_then(Value::as_bool);
    let sidebar_visible = value.get("sidebar").and_then(Value::as_bool);
    ConfigDefaults {
        agent,
        model,
        thinking,
        input_help_visible,
        sidebar_visible,
        provider_readiness: None,
    }
}

pub fn imported_history_from_json(value: &Value) -> Option<ImportedHistory> {
    use crate::panels::agent_pane::state::side_panel::ConversationSource;
    if value
        .get("parentId")
        .or_else(|| value.get("parentID"))
        .and_then(Value::as_str)
        .is_some()
    {
        return None;
    }
    let external = value
        .get("externalAgent")
        .or_else(|| value.pointer("/extra/externalAgent"))?;
    if external.get("historyState").and_then(Value::as_str) != Some("text_only")
        || ConversationSource::from_session_json(value)
            .provider()
            .is_none()
    {
        return None;
    }
    Some(ImportedHistory {
        tool_events: external
            .get("historyToolEvents")
            .and_then(Value::as_u64)
            .unwrap_or(0),
        incomplete_content: external
            .get("historyIncompleteContent")
            .and_then(Value::as_bool)
            .unwrap_or(false),
    })
}

pub fn session_state_from_json(value: &Value) -> SessionState {
    let agent = value
        .get("agent")
        .and_then(Value::as_str)
        .map(str::to_string)
        .filter(|s| !s.is_empty());
    let model_ref = value.get("model").and_then(|model| {
        let provider = model
            .get("providerId")
            .or_else(|| model.get("provider_id"))
            .and_then(Value::as_str)?;
        let model_id = model
            .get("id")
            .or_else(|| model.get("modelId"))
            .or_else(|| model.get("model_id"))
            .and_then(Value::as_str)?;
        Some(format!("{provider}/{model_id}"))
    });
    let thinking = value
        .get("model")
        .and_then(|m| m.get("variant"))
        .and_then(Value::as_str)
        .map(str::to_string)
        .filter(|s| !s.is_empty());
    let connection_id = value
        .get("model")
        .and_then(|m| m.get("connectionId").or_else(|| m.get("connection_id")))
        .and_then(Value::as_str)
        .map(str::to_string)
        .filter(|s| !s.is_empty());
    let parent_id = value
        .get("parentId")
        .or_else(|| value.get("parentID"))
        .and_then(Value::as_str)
        .map(str::to_string)
        .filter(|s| !s.is_empty());
    let directory = value
        .get("directory")
        .and_then(Value::as_str)
        .map(str::to_string)
        .filter(|s| !s.is_empty());
    SessionState {
        title: value
            .get("title")
            .and_then(Value::as_str)
            .map(str::to_string),
        agent,
        model: model_ref,
        connection_id,
        thinking,
        parent_id,
        directory,
        source: crate::panels::agent_pane::state::side_panel::ConversationSource::from_session_json(value),
        imported_history: imported_history_from_json(value),
        plan_todos: value.pointer("/externalAgent/planTodos")
            .or_else(|| value.pointer("/extra/externalAgent/planTodos"))
            .and_then(Value::as_array).map(|todos| todos.iter()
            .filter_map(|todo| Some(NeoismAgentTodo {
                status: todo.get("status")?.as_str()?.to_owned(),
                content: todo.get("content")?.as_str()?.to_owned(),
            })).collect()),
    }
}

pub fn prompt_model_json(model: &str, thinking: Option<&str>) -> Option<Value> {
    prompt_model_json_with_connection(model, thinking, None)
}

pub fn prompt_model_json_with_connection(
    model: &str,
    thinking: Option<&str>,
    connection_id: Option<&str>,
) -> Option<Value> {
    split_model_ref(model).map(|(provider_id, model_id)| {
        let mut value = json!({
            "providerId": provider_id,
            "modelId": model_id,
            "variant": thinking.filter(|value| !value.is_empty()),
        });
        if let Some(connection_id) = connection_id.filter(|value| !value.is_empty()) {
            value["connectionId"] = Value::String(connection_id.to_string());
        }
        value
    })
}

pub fn session_model_json(model: &str, thinking: Option<&str>) -> Option<Value> {
    session_model_json_with_connection(model, thinking, None)
}

pub fn session_model_json_with_connection(
    model: &str,
    thinking: Option<&str>,
    connection_id: Option<&str>,
) -> Option<Value> {
    split_model_ref(model).map(|(provider_id, model_id)| {
        let mut value = json!({
            "providerId": provider_id,
            "id": model_id,
            "variant": thinking.filter(|value| !value.is_empty()),
        });
        if let Some(connection_id) = connection_id.filter(|value| !value.is_empty()) {
            value["connectionId"] = Value::String(connection_id.to_string());
        }
        value
    })
}

pub fn normalize_model_ref(model: &str) -> String {
    let model = model.trim();
    if model.is_empty()
        || matches!(
            model.to_ascii_lowercase().as_str(),
            "default" | "server-default" | "server" | "model-default"
        )
    {
        return String::new();
    }
    if model.contains('/') {
        model.to_string()
    } else {
        format!("openai/{model}")
    }
}

pub fn normalize_thinking(value: &str) -> String {
    let value = value.trim().to_ascii_lowercase();
    match value.as_str() {
        "" | "default" | "model" | "none" | "off" => String::new(),
        "max" => "xhigh".to_string(),
        _ => value,
    }
}

fn split_model_ref(model: &str) -> Option<(String, String)> {
    let model = model.trim();
    if model.is_empty() || model == "server default" {
        return None;
    }
    if let Some((provider_id, model_id)) = model.split_once('/') {
        if provider_id.is_empty() || model_id.is_empty() {
            return None;
        }
        return Some((provider_id.to_string(), model_id.to_string()));
    }
    Some(("openai".to_string(), model.to_string()))
}

fn agent_message_new(
    kind: NeoismAgentMessageKind,
    text: impl Into<String>,
) -> NeoismAgentMessage {
    NeoismAgentMessage {
        id: String::new(),
        kind,
        title: String::new(),
        text: text.into(),
        status: String::new(),
        tool: String::new(),
        tool_batch_id: None,
        agent_kind: None,
        mcp: None,
            composition_children: Vec::new(),
            composition_child: false,
        output_kind: NeoismAgentOutputKind::Text,
        lang: String::new(),
        line_offset: None,
        todos: Vec::new(),
        detail: String::new(),
        usage: None,
        author: None,
        sender: None,
        images: Vec::new(),
    }
}

fn agent_message_user(text: impl Into<String>) -> NeoismAgentMessage {
    agent_message_new(NeoismAgentMessageKind::User, text)
}

fn agent_message_assistant(text: impl Into<String>) -> NeoismAgentMessage {
    agent_message_new(NeoismAgentMessageKind::Assistant, text)
}

fn agent_message_reasoning(text: impl Into<String>) -> NeoismAgentMessage {
    let mut message = agent_message_new(NeoismAgentMessageKind::Reasoning, text);
    message.title = "Thinking".to_string();
    message
}

fn agent_message_tool(
    title: impl Into<String>,
    text: impl Into<String>,
    status: impl Into<String>,
    tool: impl Into<String>,
    output_kind: NeoismAgentOutputKind,
    lang: impl Into<String>,
    todos: Vec<NeoismAgentTodo>,
) -> NeoismAgentMessage {
    let mut message = agent_message_new(NeoismAgentMessageKind::Tool, text);
    message.title = title.into();
    message.status = status.into();
    message.tool = tool.into();
    message.output_kind = output_kind;
    message.lang = lang.into();
    message.todos = todos;
    message
}

fn agent_message_subtask(
    title: impl Into<String>,
    text: impl Into<String>,
) -> NeoismAgentMessage {
    let mut message = agent_message_new(NeoismAgentMessageKind::Subtask, text);
    message.title = title.into();
    message
}

fn agent_message_system(
    title: impl Into<String>,
    text: impl Into<String>,
) -> NeoismAgentMessage {
    let mut message = agent_message_new(NeoismAgentMessageKind::System, text);
    message.title = title.into();
    message
}

pub fn message_blocks_from_response(
    messages: &[Value],
    newest_first: bool,
) -> Vec<NeoismAgentMessage> {
    // Measure an answer from its parent user prompt, rather than from the
    // instant the provider-side assistant record opened. Build the lookup
    // before ordering the response so this works in either message order.
    let infos = messages.iter().map(message_info).collect::<Vec<_>>();
    let user_created = infos
        .iter()
        .filter_map(|info| match info {
            Some(MessageInfo::User(user)) => {
                Some((user.id.to_string(), user.time.created))
            }
            _ => None,
        })
        .collect::<HashMap<_, _>>();
    // Background completion replies are parented to a synthetic runtime user
    // message, not the human request that launched the task. Recover that
    // durable origin through the parent task part so the final footer measures
    // the whole user-visible operation (including the subagent wait).
    let task_origins = messages
        .iter()
        .zip(&infos)
        .filter_map(|(message, info)| match info {
            Some(MessageInfo::Assistant(assistant)) => Some((message, assistant)),
            _ => None,
        })
        .flat_map(|(message, assistant)| {
            let created = user_created.get(assistant.parent_id.as_str()).copied();
            message
                .get("parts")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(move |part| {
                    Some((task_session_id_from_part(part)?, created?))
                })
        })
        .collect::<HashMap<_, _>>();
    let runtime_origins =
        messages
            .iter()
            .zip(&infos)
            .filter_map(|(message, info)| {
                let Some(MessageInfo::User(user)) = info else {
                    return None;
                };
                if !user.system.as_deref().is_some_and(|system| {
                    system.contains(SUBTASK_COMPLETION_SYSTEM_MARKER)
                }) {
                    return None;
                }
                let message_id = user.id.to_string();
                let origin = message
                    .get("parts")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(|part| part.get("text").and_then(Value::as_str))
                    .flat_map(task_ids_from_completion_text)
                    .filter_map(|task_id| task_origins.get(task_id).copied())
                    .min()?;
                Some((message_id, origin))
            })
            .collect::<HashMap<_, _>>();
    let mut indexes = (0..messages.len()).collect::<Vec<_>>();
    if newest_first {
        indexes.reverse();
    }
    let mut out = Vec::new();
    for (position, &index) in indexes.iter().enumerate() {
        let message = &messages[index];
        let tokens_per_second = turn_tokens_per_second(&infos, &indexes, position);
        let response_started_at = match &infos[index] {
            Some(MessageInfo::Assistant(assistant)) => runtime_origins
                .get(assistant.parent_id.as_str())
                .or_else(|| user_created.get(assistant.parent_id.as_str()))
                .copied(),
            _ => None,
        };
        out.extend(message_blocks_with_start(
            message,
            infos[index].as_ref(),
            response_started_at,
            tokens_per_second,
        ));
    }
    out
}

fn task_session_id_from_part(part: &Value) -> Option<String> {
    if part.get("type").and_then(Value::as_str) != Some("tool")
        || part.get("tool").and_then(Value::as_str) != Some("task")
    {
        return None;
    }
    let state = part.get("state").unwrap_or(&Value::Null);
    resolved_task_session_id(state, part.get("metadata")).map(str::to_owned)
}

fn resolved_task_session_id<'a>(
    state: &'a Value,
    part_metadata: Option<&'a Value>,
) -> Option<&'a str> {
    for metadata in [state.get("metadata"), part_metadata].into_iter().flatten() {
        if let Some(session_id) = metadata
            .get("sessionId")
            .or_else(|| metadata.get("sessionID"))
            .or_else(|| metadata.get("session_id"))
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty())
        {
            return Some(session_id);
        }
    }
    state
        .get("output")
        .and_then(Value::as_str)
        .and_then(|output| task_ids_from_completion_text(output).next())
}

fn task_ids_from_completion_text(text: &str) -> impl Iterator<Item = &str> {
    text.lines().filter_map(|line| {
        line.trim()
            .strip_prefix("task_id:")
            .and_then(|value| value.trim().split_whitespace().next())
            .filter(|value| !value.is_empty())
    })
}

pub fn message_blocks(message: &Value) -> Vec<NeoismAgentMessage> {
    message_blocks_with_start(message, message_info(message).as_ref(), None, None)
}

fn message_blocks_with_start(
    message: &Value,
    info: Option<&MessageInfo>,
    response_started_at: Option<u64>,
    tokens_per_second: Option<f64>,
) -> Vec<NeoismAgentMessage> {
    let role = match info {
        Some(MessageInfo::User(_)) => "user",
        Some(MessageInfo::Assistant(_)) => "assistant",
        None => "system",
    };
    let parts = message
        .get("parts")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);

    if role == "user" {
        if parts
            .iter()
            .any(|part| part.get("type").and_then(Value::as_str) == Some("compaction"))
        {
            return parts.iter()
                .filter(|part| part.get("type").and_then(Value::as_str) == Some("compaction"))
                .filter_map(part_block)
                .map(|mut marker| {
                    if let Some(MessageInfo::User(user)) = info {
                        marker.id = user.id.to_string();
                    }
                    marker
                })
                .collect();
        }
        let Some(MessageInfo::User(user)) = info else {
            return Vec::new();
        };
        let goal_notices = || {
            parts.iter()
                .filter(|part| {
                    part.get("type").and_then(Value::as_str) == Some("tool")
                        && part.get("tool").and_then(Value::as_str) == Some("goal_started")
                })
                .filter_map(part_block)
        };
        let text = parts
            .iter()
            .filter(|part| part.get("type").and_then(Value::as_str) == Some("text"))
            .filter_map(|part| part.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("\n")
            .trim()
            .to_string();
        let id = user.id.to_string();
        let images = parts
            .iter()
            .filter(|part| {
                part.get("type").and_then(Value::as_str) == Some("file")
                    && part
                        .get("mime")
                        .and_then(Value::as_str)
                        .is_some_and(|mime| mime.starts_with("image/"))
            })
            .filter_map(image_from_part)
            .collect::<Vec<_>>();
        if text.is_empty() && images.is_empty() {
            return goal_notices().collect();
        }
        let system = user.system.as_deref().unwrap_or("");
        if is_background_task_completion(system, &id) {
            // Injected as a user-role turn so the model sees the captured
            // output, but the user didn't send it. Map it to the durable
            // completion card (NOT a user bubble, and not a hidden system
            // notice) so the card the live event painted survives every
            // history refresh under the same identity.
            return std::iter::once(background_completion_card(&id, &text))
                .chain(goal_notices()).collect();
        }
        let sender = sender_profile(&message["info"]);
        let message = if is_peer_message(system, &id) {
            peer_message_notice(&text, &id, system, user.author.as_deref())
        } else if user.author.as_deref() == Some(neoism_agent_core::UserMessage::NEO_TASK_AUTHOR) {
            neo_notice(&text)
        } else if is_subtask_completion_text(system, &id, &text) {
            agent_message_system("Subagent", text)
        } else {
            agent_message_user(text)
        };
        let mut message = message;
        message.images = images;
        message.id = id;
        // Shared-session author (wired): the agent-server stamps the true
        // sender's display name onto the user message `info` under the key
        // `author` (from `PromptRequest.author` in `session_prompt::
        // append_prompt`), so a peer's prompt shows THEIR presence orb + name
        // on history reload. Absent (older client, or the local sender's own
        // message) → `None`, and the renderer falls back to the local
        // presence name / "You".
        if message.author.is_none() { message.author = user.author.clone(); }
        if message.kind == NeoismAgentMessageKind::User { message.sender = sender; }
        return std::iter::once(message).chain(goal_notices()).collect();
    }

    if role == "assistant" && is_compaction_summary_message(parts) {
        // Keep normal reasoning part identities on snapshot/reconnect. The
        // summary remains one message-keyed row after the reasoning trace.
        // The start marker owns the divider; summary and reasoning stay hidden.
        let mut blocks = parts
            .iter()
            .filter(|part| part.get("type").and_then(Value::as_str) == Some("reasoning"))
            .filter_map(part_block)
            .map(|mut block| {
                block.tool = "compaction_reasoning".to_string();
                block
            })
            .collect::<Vec<_>>();
        let text = parts
            .iter()
            .filter(|part| part.get("type").and_then(Value::as_str) == Some("text"))
            .filter_map(|part| part.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("\n");
        if text.is_empty() {
            if let Some(error) = info
                .and_then(|info| match info {
                    MessageInfo::Assistant(assistant) => assistant.error.as_ref(),
                    MessageInfo::User(_) => None,
                })
                .and_then(assistant_error_message)
            {
                blocks.push(agent_message_system("Agent error", error));
                return blocks;
            }
        }
        let mut block = NeoismAgentMessage::compaction(text, "summary");
        block.id = match info {
            Some(MessageInfo::Assistant(assistant)) => assistant.id.to_string(),
            _ => parts
                .iter()
                .find(|part| part.get("type").and_then(Value::as_str) == Some("text"))
                .and_then(|part| part.get("id"))
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
        };
        blocks.push(block);
        return blocks;
    }

    let mut blocks = parts.iter().filter_map(part_block).collect::<Vec<_>>();
    if let Some(MessageInfo::Assistant(assistant)) = info {
        normalize_assistant_reasoning_order(&mut blocks);
        if let Some(footer) =
            assistant_response_footer(assistant, response_started_at, tokens_per_second)
        {
            if let Some(answer) = blocks
                .iter_mut()
                .rfind(|block| block.kind == NeoismAgentMessageKind::Assistant)
            {
                answer.status = footer;
            }
        }
        // Show a run that ended in a TERMINAL error. Transient errors retry
        // silently (see session_retry) and, if they recover, leave no
        // `info.error` — so nothing shows and the run just keeps going. An
        // `info.error` is present only when the error was fatal (non-retryable)
        // or a transient one that exhausted every retry — exactly the
        // "errors that have to stop", which the user DOES want to see. Render
        // it here so it's visible even from a reloaded snapshot (the live
        // `session.error` broadcast is lost if the SSE dropped when it fired).
        if let Some(text) = assistant.error.as_ref().and_then(assistant_error_message) {
            blocks.push(agent_message_system("Agent error", text));
        }
    }
    blocks
}

fn assistant_response_footer(
    assistant: &AssistantMessage,
    response_started_at: Option<u64>,
    tokens_per_second: Option<f64>,
) -> Option<String> {
    let intermediate_tool_step = assistant
        .finish
        .as_deref()
        .is_some_and(|finish| matches!(finish, "tool-calls" | "unknown"));
    if intermediate_tool_step && assistant.error.as_ref().is_none_or(Value::is_null) {
        return None;
    }
    let completed = assistant.time.completed?;
    let created = response_started_at.unwrap_or(assistant.time.created);
    let agent = Some(display_agent_name(if assistant.agent.is_empty() {
        &assistant.mode
    } else {
        &assistant.agent
    }))
    .filter(|value| !value.is_empty())?;
    let placeholder = assistant.provider_id == "external"
        && (assistant.model_id.eq_ignore_ascii_case(&assistant.agent)
            || assistant.model_id.eq_ignore_ascii_case(&assistant.mode));
    let model = if placeholder {
        String::new()
    } else {
        display_model_name(&assistant.model_id)
    };
    let duration = display_response_duration(completed.saturating_sub(created));
    let throughput = tokens_per_second
        .map(|value| format!(" · {value:.1} tok/s"))
        .unwrap_or_default();
    let model_segment = if model.is_empty() {
        String::new()
    } else {
        format!(" · {model}")
    };
    Some(format!("{agent}{model_segment} · {duration}{throughput}"))
}

fn turn_tokens_per_second(
    infos: &[Option<MessageInfo>],
    chronological_indices: &[usize],
    assistant_position: usize,
) -> Option<f64> {
    let assistant_index = *chronological_indices.get(assistant_position)?;
    if !matches!(infos.get(assistant_index)?, Some(MessageInfo::Assistant(_))) {
        return None;
    }
    let turn_start = chronological_indices[..=assistant_position]
        .iter()
        .rposition(|index| matches!(&infos[*index], Some(MessageInfo::User(_))))?;
    let mut output = 0_u64;
    let mut duration_ms = 0_u64;
    let mut steps = 0_usize;
    for index in &chronological_indices[turn_start + 1..=assistant_position] {
        let Some(MessageInfo::Assistant(assistant)) = &infos[*index] else {
            continue;
        };
        let streamed = assistant.time.streamed?;
        output = output.saturating_add(assistant.tokens.output);
        duration_ms =
            duration_ms.saturating_add(streamed.saturating_sub(assistant.time.created));
        steps += 1;
    }
    (steps > 0 && output > 0 && duration_ms > 0)
        .then_some(output as f64 / (duration_ms as f64 / 1_000.0))
}

fn display_agent_name(value: &str) -> String {
    value
        .split(|ch: char| ch == '-' || ch == '_' || ch.is_whitespace())
        .filter(|part| !part.is_empty())
        .map(capitalize_word)
        .collect::<Vec<_>>()
        .join(" ")
}

fn display_model_name(value: &str) -> String {
    let value = value.rsplit('/').next().unwrap_or(value);
    if let Some(rest) = value
        .strip_prefix("gpt-")
        .or_else(|| value.strip_prefix("GPT-"))
    {
        let mut parts = rest.split(['-', '_']).filter(|part| !part.is_empty());
        let Some(version) = parts.next() else {
            return "GPT".to_string();
        };
        let suffix = parts.map(capitalize_word).collect::<Vec<_>>().join(" ");
        return if suffix.is_empty() {
            format!("GPT-{version}")
        } else {
            format!("GPT-{version} {suffix}")
        };
    }
    value
        .split(|ch: char| ch == '-' || ch == '_' || ch.is_whitespace())
        .filter(|part| !part.is_empty())
        .map(|part| match part.to_ascii_lowercase().as_str() {
            "gpt" => "GPT".to_string(),
            "api" => "API".to_string(),
            "ai" => "AI".to_string(),
            _ if part.chars().all(|ch| ch.is_ascii_digit() || ch == '.') => {
                part.to_string()
            }
            _ => capitalize_word(part),
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn capitalize_word(value: &str) -> String {
    let mut chars = value.chars();
    let Some(first) = chars.next() else {
        return String::new();
    };
    first.to_uppercase().chain(chars).collect()
}

fn display_response_duration(milliseconds: u64) -> String {
    if milliseconds < 1_000 {
        return format!("{milliseconds}ms");
    }
    if milliseconds < 60_000 {
        return format!("{:.1}s", milliseconds as f64 / 1_000.0);
    }
    if milliseconds < 3_600_000 {
        let minutes = milliseconds / 60_000;
        let seconds = (milliseconds % 60_000) / 1_000;
        return format!("{minutes}m {seconds}s");
    }
    if milliseconds < 86_400_000 {
        let hours = milliseconds / 3_600_000;
        let minutes = (milliseconds % 3_600_000) / 60_000;
        return format!("{hours}h {minutes}m");
    }
    let days = milliseconds / 86_400_000;
    let hours = (milliseconds % 86_400_000) / 3_600_000;
    format!("{days}d {hours}h")
}

/// Extract a human-readable message from an assistant `info.error`, tolerating
/// the shapes it can take: a plain string, `{message}`, `{data:{message}}`, or
/// `{name, data:{message}}`. Returns `None` for an absent/empty error or cancellation.
fn assistant_error_message(error: &Value) -> Option<String> {
    if error.get("name").and_then(Value::as_str) == Some("MessageAbortedError") {
        return None;
    }
    [
        Some(error),
        error.get("message"),
        error.pointer("/data/message"),
    ]
    .into_iter()
    .flatten()
    .filter_map(Value::as_str)
    .map(str::trim)
    .find(|text| !text.is_empty())
    .map(str::to_string)
}

fn normalize_assistant_reasoning_order(blocks: &mut Vec<NeoismAgentMessage>) {
    let mut index = 0;
    while index < blocks.len() {
        if blocks[index].kind != NeoismAgentMessageKind::Reasoning {
            index += 1;
            continue;
        }
        let Some(insert_at) = blocks[..index]
            .iter()
            .rposition(|message| message.kind == NeoismAgentMessageKind::Assistant)
        else {
            index += 1;
            continue;
        };
        let assistant = blocks.remove(insert_at);
        let reasoning_index = index.saturating_sub(1);
        blocks.insert(reasoning_index + 1, assistant);
        index += 1;
    }
}

fn is_compaction_summary_message(parts: &[Value]) -> bool {
    parts.iter().any(|part| {
        part.get("type").and_then(Value::as_str) == Some("compaction")
            && part
                .get("summary")
                .and_then(Value::as_bool)
                .unwrap_or(false)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn goal_started_notice_has_same_system_identity_live_and_history() {
        let part = json!({
            "id": "prt_goal_started_msg-user", "messageId": "msg-user",
            "sessionId": "ses_test", "type": "tool", "tool": "goal_started",
            "metadata": {"transcriptOnly": true},
            "state": {"status": "completed", "title": "Goal Started",
                "input": {}, "output": "ship it", "time": {"start": 12, "end": 12}}
        });
        let live = part_block(&part).unwrap();
        let history = message_blocks_from_response(&[json!({
            "info": canonical_user_info(json!({})),
            "parts": [{"id": "text", "type": "text", "text": "ship it"}, part]
        })], false);
        assert_eq!(history.len(), 2);
        assert_eq!(history[0].kind, NeoismAgentMessageKind::User);
        assert_eq!(history[0].id, "msg-user");
        for notice in [&live, &history[1]] {
            assert_eq!(notice.id, "prt_goal_started_msg-user");
            assert_eq!(notice.kind, NeoismAgentMessageKind::System);
            assert_eq!(notice.title, "Goal Started");
            assert_eq!(notice.text, "ship it");
            assert_eq!(notice.tool, "goal_started");
            assert_eq!(notice.status, "completed");
        }
        // A marker-only user envelope must not disappear on hydration either.
        let only_notice = message_blocks(&json!({
            "info": canonical_user_info(json!({})), "parts": [part]
        }));
        assert_eq!(only_notice.len(), 1);
        assert_eq!(only_notice[0].id, live.id);
    }

    #[test]
    fn goal_started_notice_requires_completed_transcript_confirmation() {
        let mut part = json!({"id": "notice", "type": "tool", "tool": "goal_started",
            "metadata": {"transcriptOnly": true},
            "state": {"status": "pending", "title": "Goal Started", "output": "ship"}});
        for status in ["pending", "running", "error"] {
            part["state"]["status"] = json!(status);
            assert!(part_block(&part).is_none());
        }
        part["state"]["status"] = json!("completed");
        part["metadata"] = json!({});
        assert!(part_block(&part).is_none());
        part["state"]["metadata"] = json!({"transcriptOnly": true});
        assert_eq!(part_block(&part).unwrap().title, "Goal Started");
    }

    #[test]
    fn terminal_error_message_shapes_and_empty_fallback() {
        for error in [
            json!("  provider failed  "),
            json!({"message": "  provider failed  "}),
            json!({"data": {"message": "  provider failed  "}}),
            json!({"message": "  ", "data": {"message": "provider failed"}}),
        ] {
            assert_eq!(
                assistant_error_message(&error).as_deref(),
                Some("provider failed")
            );
        }
        for error in [
            Value::Null,
            json!(" "),
            json!({"message": "", "data": {"message": " "}}),
        ] {
            assert_eq!(assistant_error_message(&error), None);
        }
        assert_eq!(
            assistant_error_message(&json!({"message": "primary", "data": {"message": "secondary"}})).as_deref(),
            Some("primary")
        );
    }

    #[test]
    fn persisted_nested_terminal_error_survives_history_mapping() {
        for (name, text) in [
            ("APIError", "Provider rejected the request"),
            ("ProviderAuthError", "OAuth refresh token expired; sign in again"),
        ] {
            let message = json!({
                "info": canonical_assistant_info(json!({
                    "id": "failed-assistant", "error": {"name": name, "data": {"message": text}}
                })),
                "parts": []
            });
            let blocks = message_blocks_from_response(&[message], true);
            assert_eq!(blocks.len(), 1);
            assert_eq!(blocks[0].kind, NeoismAgentMessageKind::System);
            assert_eq!(blocks[0].title, "Agent error");
            assert_eq!(blocks[0].text, text);
        }
    }

    #[test]
    fn persisted_terminal_error_does_not_surface_cancellation() {
        let message = json!({
            "info": canonical_assistant_info(json!({
                "id": "aborted-assistant",
                "error": {"name": "MessageAbortedError", "data": {"message": "Aborted"}}
            })),
            "parts": []
        });
        assert!(message_blocks_from_response(&[message], true).is_empty());
    }

    #[test]
    fn mcp_timeline_identity_uses_routing_metadata_not_display_names() {
        for status in ["pending", "running", "completed", "error", "interrupted"] {
            let part = json!({"tool":"mcp__old__search", "state":{
                "status":status, "input":{}, "metadata":{"mcp":{"client":"custom-service", "tool":"lookup",
                    "presentation":{"brand":"firecrawl"}}}},
                "metadata":{"toolResult":{"mcp":{"client":"wrong", "tool":"lookup"}}}});
            let message = tool_block(&part);
            let mcp = message.mcp.unwrap();
            assert_eq!(mcp.server.as_deref(), Some("custom-service"));
            assert_eq!(mcp.to_wire()["presentation"]["brand"], "firecrawl");
        }
        let message = tool_block(&json!({"tool":"execute", "state":{"status":"error", "input":{}},
            "metadata":{"toolResult":{"mcp":{"runtimeId":"mcp__webflow__lookup"}}}}));
        assert_eq!(message.mcp.unwrap().server.as_deref(), Some("webflow"));
    }

    #[test]
    fn mcp_timeline_call_targets_are_delimited_and_native_tools_stay_native() {
        for (tool, input, expected) in [
            ("execute", json!({"action":"call","tool":"firecrawl.scrape"}), Some("firecrawl")),
            ("execute", json!({"action":"call","tool":"mcp__webflow__lookup"}), Some("webflow")),
            ("execute", json!({"action":"search","namespace":"vercel"}), Some("vercel")),
            ("mcp__local__lookup", json!({}), Some("local")),
            ("mcp__bad", json!({}), None),
            ("execute", json!({"action":"call","tool":"firecrawl_scrape"}), None),
        ] {
            let message = tool_block(&json!({"tool":tool,"state":{"status":"running","input":input}}));
            assert_eq!(message.mcp.unwrap().server.as_deref(), expected);
        }
        for tool in ["read", "bash", "webfetch", "firecrawl_scrape", "my_mcp__webflow__tool"] {
            let message = tool_block(&json!({"tool":tool,"state":{"status":"running","input":{"tool":"firecrawl.scrape"}}}));
            assert!(message.mcp.is_none(), "{tool}");
        }
    }

    #[test]
    fn mcp_headers_are_identity_only_across_statuses() {
        for status in ["pending", "running", "completed", "error"] {
            let part = json!({"type": "tool", "tool": "execute", "state": {
                "status": status,
                "input": {"action": "call", "tool": "docs.search", "query": "SECRET_QUERY",
                    "description": "SECRET_DESCRIPTION", "arguments": {"token": "SECRET_ARG"}},
                "title": "SECRET_TITLE", "output": "<path>/SECRET_OUTPUT</path><content>answer</content>",
                "error": "SECRET_ERROR"
            }});
            let block = tool_block(&part);
            assert_eq!(block.title, "Docs Search", "{status}");
            assert_eq!(block.status, status);
        }
    }

    #[test]
    fn mcp_headers_prefer_structured_success_and_error_metadata() {
        let mut part = json!({"tool": "mcp__old__search", "state": {
            "status": "completed", "input": {"action": "call", "tool": "wrong.search"},
            "metadata": {"mcp": {"client": "docs", "tool": "search", "runtimeId": "mcp__wrong__tool"}}
        }, "metadata": {"toolResult": {"mcp": {"client": "error", "tool": "lookup"}}}});
        assert_eq!(tool_block(&part).title, "Docs Search");
        part["state"]["metadata"] = Value::Null;
        part["state"]["status"] = json!("error");
        assert_eq!(tool_block(&part).title, "Error Lookup");
        part["metadata"]["toolResult"]["mcp"] = json!({"runtimeId": "mcp__docs__search"});
        assert_eq!(tool_block(&part).title, "Docs Search");
    }

    #[test]
    fn mcp_headers_discovery_direct_and_malformed_fallback() {
        for (tool, input, expected) in [
            (
                "execute",
                json!({"action": "search", "query": "SECRET"}),
                "Find Tools",
            ),
            (
                "execute",
                json!({"action": "search", "namespace": "docs"}),
                "Find Docs Tools",
            ),
            (
                "execute",
                json!({"action": "search", "namespace": "bad(code)"}),
                "Find Tools",
            ),
            (
                "mcp__docs__search",
                json!({"query": "SECRET"}),
                "Docs Search",
            ),
            (
                "execute",
                json!({"action": "call", "tool": "mcp__docs__search"}),
                "Docs Search",
            ),
            (
                "execute",
                json!({"action": "call", "tool": "mcp__bad"}),
                "Execute",
            ),
            (
                "execute",
                json!({"action": "call", "tool": {"name": "docs.search"}}),
                "Execute",
            ),
            (
                "execute",
                json!({"action": "call", "tool": "run(secret)"}),
                "Execute",
            ),
            (
                "execute",
                json!({"code": "SECRET_CODE", "command": "SECRET_CMD", "path": "SECRET_PATH"}),
                "Execute",
            ),
        ] {
            let part = json!({"tool": tool, "state": {"status": "completed", "input": input,
                "output": "<path>/SECRET_PATH</path><content>answer</content>"}});
            assert_eq!(tool_block(&part).title, expected);
        }
    }

    #[test]
    fn mcp_headers_humanize_any_service_without_semantic_or_brand_tables() {
        for (service, identifier, expected) in [
            ("docs", "search", "Docs Search"),
            ("firecrawl", "firecrawl_search", "Firecrawl Search"),
            ("my_service", "my_service_get_item", "My Service Get Item"),
            ("my_service", "MY_SERVICE_get_item", "My Service Get Item"),
            (
                "my_service",
                "my_service2_get_item",
                "My Service My Service2 Get Item",
            ),
            (
                "new-service",
                "get.item_details",
                "New Service Get Item Details",
            ),
            (
                "unknownService",
                "unknownServiceGetHTTPResponse",
                "Unknown Service Get Http Response",
            ),
            ("api", "HTTPServer_getURL", "Api Http Server Get Url"),
            ("gmail", "list_messages", "Gmail List Messages"),
            ("supabase", "execute_sql", "Supabase Execute Sql"),
            ("computer", "windows", "Computer Windows"),
            ("étude", "getÉlément", "Étude Get Élément"),
            ("文档", "查找_项目", "文档 查找 项目"),
            ("𐐨_service", "get_item", "𐐀 Service Get Item"),
        ] {
            for status in ["pending", "running", "completed", "error"] {
                let state = json!({"status": status, "input": {"action": "call", "tool": format!("{service}.{identifier}"),
                    "description": "SECRET_DESCRIPTION", "query": "SECRET_QUERY"},
                    "title": "SECRET_TITLE", "output": "<path>/SECRET_PATH</path><content>answer</content>"});
                assert_eq!(tool_title("execute", &state), expected);
                assert_eq!(
                    tool_title(&format!("mcp__{service}__{identifier}"), &state),
                    expected
                );
                let mut part = json!({"tool": "execute", "state": state});
                part["state"]["metadata"] =
                    json!({"mcp": {"client": service, "tool": identifier}});
                assert_eq!(tool_block(&part).title, expected);
            }
        }
        assert_eq!(
            mcp_discovery_title(Some("firecrawl")),
            "Find Firecrawl Tools"
        );
        assert_eq!(
            mcp_discovery_title(Some("new_service")),
            "Find New Service Tools"
        );
    }

    #[test]
    fn mcp_headers_sanitize_controls_and_bound_unicode_identity() {
        assert_eq!(
            tool_title(
                "execute",
                &json!({"input": {"action": "call", "tool": "文档.查\n询\u{202e}\u{0000}"}})
            ),
            "文档 查 询"
        );
        let title = tool_title(
            "execute",
            &json!({"input": {"action": "call", "tool": format!("docs.{}", "文".repeat(10000))}}),
        );
        assert!(title.chars().count() <= TOOL_TITLE_TARGET_MAX_CHARS + 1);
        assert!(title.ends_with('…') && !title.contains('\u{fffd}'));
        assert_eq!(
            tool_title("read", &json!({"input": {"path": "a.rs"}})),
            "Read(a.rs)"
        );
    }

    fn task_projection_part(id: &str, requested: Option<&str>) -> Value {
        json!({"id": id, "type": "tool", "tool": "task", "state": {
            "status": "pending", "input": {"task_id": requested,
                "subagent_type": "explore", "description": "Check parser"}
        }})
    }

    #[test]
    fn task_provider_identity_survives_live_and_reconstructed_history() {
        use crate::panels::agent_pane::icon::AgentKind;
        for (agent, kind) in [
            ("opencode", AgentKind::OpenCode),
            ("claude", AgentKind::Claude),
            ("codex", AgentKind::Codex),
            ("general", AgentKind::Neoism),
            ("explore", AgentKind::Neoism),
        ] {
            for status in ["pending", "running", "completed", "error"] {
                let mut part = task_projection_part("provider-task", None);
                part["state"]["input"]["subagent_type"] = json!(agent);
                part["state"]["input"]["description"] = json!("Compare Claude Code and Codex");
                part["state"]["status"] = json!(status);
                let live = part_block(&part).unwrap();
                assert_eq!(live.agent_kind, Some(kind));
                let history = message_blocks(&json!({
                    "info": canonical_assistant_info(json!({})), "parts": [part]
                }));
                assert_eq!(history.iter().find(|row| row.id == live.id).unwrap().agent_kind, Some(kind));
            }
        }
        let mut part = task_projection_part("provider-task", None);
        part["state"]["input"]["subagent_type"] = json!("claude");
        part["state"]["metadata"] = json!({"provider":"codex", "agent":"claude"});
        assert_eq!(part_block(&part).unwrap().agent_kind, Some(AgentKind::Codex));
        part["state"]["metadata"]["provider"] = json!("unknown-provider");
        assert_eq!(part_block(&part).unwrap().agent_kind, Some(AgentKind::Neoism));
    }

    #[test]
    fn task_projection_launch_and_provisional_followup() {
        for requested in [None, Some(""), Some("  "), Some("ses-child")] {
            let part = task_projection_part("prt-pending", requested);
            let block = part_block(&part).unwrap();
            let name = if requested == Some("ses-child") {
                "Follow-up"
            } else {
                "Task"
            };
            assert_eq!(block.title, format!("{name}(@explore · Check parser)"));
            assert_eq!(tool_title("task", &part["state"]), block.title);
            assert_eq!(block.id, "prt-pending");
            assert_eq!(block.tool, "task");
            assert_eq!(block.status, "pending");
        }
    }

    #[test]
    fn task_projection_continuation_live_history_and_click_identity() {
        for runtime in ["queued", "running", "completed"] {
            let mut part = task_projection_part("prt-followup", Some("ses-child"));
            let output =
                format!("task_id: ses-child\nstatus: {runtime}\nresult unchanged");
            part["state"]["status"] = json!("completed");
            part["state"]["output"] = json!(output);
            part["state"]["metadata"] =
                json!({"sessionId": "ses-child", "agent": "explore", "status": runtime});
            let live = part_block(&part).unwrap();
            let history = message_blocks(&json!({
                "info": canonical_assistant_info(json!({})), "parts": [part]
            }));
            let historical = history.iter().find(|block| block.id == live.id).unwrap();
            assert_eq!(live.title, "Follow-up(@explore · Check parser)");
            assert_eq!(historical.title, live.title);
            assert_eq!(historical.detail, live.detail);
            assert_eq!(historical.status, runtime);
            assert_eq!(live.status, runtime);
            assert_eq!(live.tool, "task");
            assert_eq!(live.detail, output);
            assert_eq!(
                crate::panels::agent_pane::message_policy::task_id_from_text(
                    &live.detail,
                    &live.text
                ),
                Some("ses-child".to_owned())
            );
        }
    }

    #[test]
    fn task_projection_resolved_identity_overrides_missing_id_fallback() {
        for source in ["state", "part", "output"] {
            for resolved in ["ses-child", "ses-new"] {
                let mut part = task_projection_part("prt-resolved", Some("ses-child"));
                part["state"]["status"] = json!("completed");
                part["state"]["output"] =
                    json!(format!("task_id: {resolved}\nstatus: running"));
                if source != "output" {
                    // Metadata is authoritative even if an older output disagrees.
                    part["state"]["output"] =
                        json!("task_id: ses-stale\nstatus: running");
                    let metadata = json!({"sessionId": resolved, "agent": "build"});
                    if source == "state" {
                        part["state"]["metadata"] = metadata;
                    } else {
                        part["metadata"] = metadata;
                    }
                }
                let block = part_block(&part).unwrap();
                let name = if resolved == "ses-child" {
                    "Follow-up"
                } else {
                    "Task"
                };
                let agent = if source == "output" {
                    "explore"
                } else {
                    "build"
                };
                assert_eq!(block.title, format!("{name}(@{agent} · Check parser)"));
                assert_eq!(task_session_id_from_part(&part).as_deref(), Some(resolved));
                assert_eq!(block.id, "prt-resolved");
                assert_eq!(block.tool, "task");
                assert_eq!(block.status, "running");
                assert_eq!(block.detail, part["state"]["output"].as_str().unwrap());
            }
        }
    }

    #[test]
    fn task_projection_keeps_launch_and_continuation_as_chronological_parts() {
        let launch = task_projection_part("prt-launch", None);
        let followup = task_projection_part("prt-followup", Some("ses-child"));
        let history = message_blocks(&json!({
            "info": canonical_assistant_info(json!({})), "parts": [launch, followup]
        }));
        let tasks: Vec<_> = history
            .iter()
            .filter(|block| block.tool == "task")
            .collect();
        assert_eq!(tasks.len(), 2);
        assert_eq!(tasks[0].id, "prt-launch");
        assert_eq!(tasks[1].id, "prt-followup");
        assert!(tasks[0].title.starts_with("Task("));
        assert!(tasks[1].title.starts_with("Follow-up("));
    }

    #[test]
    fn tool_batch_mapping_requires_explicit_nonempty_top_level_provenance() {
        for metadata in [
            Value::Null,
            json!({}),
            json!({"toolBatchID": ""}),
            json!({"toolBatchID": "  "}),
            json!({"toolBatchID": 42}),
        ] {
            let part = json!({"type": "tool", "tool": "read", "messageID": "external-turn",
                "metadata": metadata, "state": {"status": "running", "input": {},
                    "metadata": {"toolBatchID": "not-top-level"}}});
            assert_eq!(tool_block(&part).tool_batch_id, None);
        }
        let part = json!({"type": "tool", "tool": "read", "messageID": "external-turn",
            "state": {"status": "pending", "input": {}}});
        assert_eq!(tool_block(&part).tool_batch_id, None);
    }

    #[test]
    fn tool_batch_mapping_preserves_provenance_across_statuses() {
        for status in ["pending", "running", "completed", "error"] {
            let part = json!({"type": "tool", "tool": "read",
                "metadata": {"toolBatchID": "msg_native_batch"},
                "state": {"status": status, "input": {}, "output": "ok", "error": "failed"}});
            assert_eq!(
                tool_block(&part).tool_batch_id.as_deref(),
                Some("msg_native_batch")
            );
        }
    }

    #[test]
    fn direct_shell_mapping_preserves_full_output_and_distinguishes_model_tools() {
        let output = format!("  first\n\n{}\nlast", "line\n".repeat(100));
        for status in ["running", "completed", "error"] {
            let mut part = json!({"type":"tool", "tool":"bash", "state":{"status":status,
                "input":{"command":"printf test"}, "output":output, "metadata":{"directShell":true,"cwd":"/project","exitCode":7}}});
            let message = tool_block(&part);
            assert_eq!(message.tool, "user_shell");
            assert_eq!(message.title, "printf test");
            assert_eq!(message.detail, output);
            assert_eq!(message.status, "error");
            assert!(message.text.contains("exit 7"));
            part["state"]["metadata"] = json!({});
            assert_eq!(tool_block(&part).tool, "bash");
        }
        let message = tool_block(&json!({"tool":"bash", "state":{"status":"running","input":{"command":"build"},
            "metadata":{"directShell":true,"cwd":"/project","output":"live output"}}}));
        assert_eq!(message.detail, "live output");
        let message = tool_block(&json!({"tool":"bash", "state":{"status":"running","input":{"command":"build"}},
            "metadata":{"directShell":true,"cwd":"/project","output":"live part output"}}));
        assert_eq!(message.detail, "live part output");
        let message = tool_block(&json!({"tool":"bash", "state":{"status":"error","input":{"command":"build"},"error":"failed output"},
            "metadata":{"directShell":true,"cwd":"/project","exitCode":1,"output":"failed output"}}));
        assert_eq!(message.detail, "failed output");
        let message = tool_block(&json!({"tool":"bash", "metadata":{"directShell":true,"cwd":"/project"},
            "state":{"status":"error","input":{"command":"build"},"output":"\u{1b}[31mred\u{1b}[0m\r\nold\rnew","error":"Stopped"}}));
        assert_eq!(message.tool, "user_shell");
        assert_eq!(message.detail, "red\nnew\nStopped");
    }

    #[test]
    fn running_acp_terminal_exposes_bounded_output_in_chat() {
        let part = json!({"type":"tool", "tool":"bash", "state":{"status":"running", "input":{"command":"sleep 2"}},
            "metadata":{"terminalOutput":"building...\n"}});
        let message = tool_block(&part);
        assert!(message.detail.contains("building..."));
        assert!(message.title.contains("sleep 2"));
    }

    /// Canonical `info` envelopes: `message_info` parses the exact serde the
    /// server emits, so fixtures must carry every required field — a lean
    /// blob silently downgraded a message to a system row before this.
    fn canonical_user_info(overrides: Value) -> Value {
        let mut info = json!({
            "role": "user",
            "id": "msg-user",
            "sessionId": "ses_test",
            "time": { "created": 0 },
            "agent": "build",
            "model": { "providerId": "openai", "modelId": "gpt-5.6-sol" }
        });
        merge_info(&mut info, overrides);
        info
    }

    fn canonical_assistant_info(overrides: Value) -> Value {
        let mut info = json!({
            "role": "assistant",
            "id": "msg-assistant",
            "sessionId": "ses_test",
            "time": { "created": 0 },
            "parentId": "msg-user",
            "mode": "primary",
            "agent": "build",
            "path": { "cwd": "/tmp", "root": "/tmp" },
            "cost": 0.0,
            "tokens": { "input": 0, "output": 0, "reasoning": 0, "cache": { "read": 0, "write": 0 } },
            "modelId": "gpt-5.6-sol",
            "providerId": "openai"
        });
        merge_info(&mut info, overrides);
        info
    }

    fn merge_info(base: &mut Value, overrides: Value) {
        if let (Some(base), Some(overrides)) =
            (base.as_object_mut(), overrides.as_object())
        {
            for (key, value) in overrides {
                base.insert(key.clone(), value.clone());
            }
        }
    }

    #[test]
    fn context_usage_sums_normalized_token_buckets() {
        let usage = usage_from_step_finish(&json!({
            "tokens": {
                "total": 9_999,
                "input": 100,
                "output": 20,
                "reasoning": 80,
                "cache": { "read": 5, "write": 3 }
            },
            "cost": 0.0
        }))
        .unwrap();

        assert_eq!(usage.total, 208);
    }

    #[test]
    fn total_tokens_only_is_real_usage_without_double_counting() {
        let only_total =
            usage_from_step_finish(&json!({"tokens":{"totalTokens":4200}})).unwrap();
        assert_eq!(only_total.total, 4200);
        let buckets_and_total = usage_from_step_finish(
            &json!({"tokens":{"input":100,"output":25,"totalTokens":125}}),
        )
        .unwrap();
        assert_eq!(buckets_and_total.total, 125);
    }

    #[test]
    fn running_apply_patch_keeps_header_without_growing_detail() {
        let part = json!({
            "id": "prt-patch",
            "type": "tool",
            "tool": "apply_patch",
            "state": {
                "status": "running",
                "input": {
                    "patchText": "*** Begin Patch\n*** Update File: src/lib.rs\n@@\n-old\n+new\n*** End Patch\n"
                }
            }
        });
        let message = part_block(&part).expect("tool part");
        assert_eq!(message.tool, "apply_patch");
        assert_eq!(message.status, "running");
        assert!(message.title.contains("ApplyPatch"));
        assert!(message.detail.is_empty());
    }

    #[test]
    fn failed_edit_shows_error_instead_of_a_requested_diff() {
        let part = json!({
            "id": "prt-edit",
            "type": "tool",
            "tool": "edit",
            "state": {
                "status": "error",
                "input": { "filePath": "src/lib.rs", "oldString": "old", "newString": "new" },
                "error": "file changed after it was read"
            }
        });
        let message = part_block(&part).expect("tool part");
        assert_eq!(message.status, "error");
        assert!(message.detail.contains("file changed after it was read"));
        assert!(!message.detail.contains("neoismToolDetail"));
    }

    #[test]
    fn completed_apply_patch_embeds_edit_detail() {
        let part = json!({
            "id": "prt-patch",
            "type": "tool",
            "tool": "apply_patch",
            "state": {
                "status": "completed",
                "input": {
                    "patchText": "*** Begin Patch\n*** Update File: src/lib.rs\n@@\n-old\n+new\n*** End Patch\n"
                },
                "metadata": {}
            }
        });
        let message = part_block(&part).expect("tool part");
        assert_eq!(message.status, "completed");
        assert!(message.detail.contains("neoismToolDetail"));
        assert!(message.detail.contains("patchText"));
    }

    #[test]
    fn provider_models_map_to_sorted_picker_options_and_context_limits() {
        let providers = json!({
            "providers": [
                {
                    "id": "anthropic",
                    "name": "Anthropic",
                    "models": {
                        "claude": {
                            "name": "Claude",
                            "limit": { "context": 200000 }
                        }
                    }
                },
                {
                    "id": "openai",
                    "name": "OpenAI",
                    "models": {
                        "gpt-key": {
                            "id": "gpt-5",
                            "name": "GPT-5",
                            "limit": { "context": 128000 }
                        }
                    }
                }
            ]
        });

        let options = model_options_from_providers_json(&providers);

        assert_eq!(options.len(), 4);
        assert!(options[0].is_header);
        assert_eq!(options[0].title, "OpenAI");
        assert_eq!(options[1].title, "GPT-5");
        assert_eq!(options[1].description, "");
        assert_eq!(options[1].section, "OpenAI");
        assert_eq!(options[1].footer, "128k ctx");
        assert_eq!(options[1].value, "openai/gpt-5");
        assert!(options[2].is_header);
        assert_eq!(options[2].title, "Anthropic");
        assert_eq!(options[3].value, "anthropic/claude");
        assert_eq!(
            model_context_limit_from_providers_json(&providers, "anthropic/claude"),
            Some(200000)
        );
        assert_eq!(
            model_context_limit_from_providers_json(&providers, "missing/model"),
            None
        );
    }

    #[test]
    fn model_options_mark_opencode_free_models_first() {
        let providers = json!({
            "providers": [
                {
                    "id": "openai",
                    "name": "OpenAI",
                    "models": {
                        "gpt": {
                            "id": "gpt",
                            "name": "GPT",
                            "limit": { "context": 128000 }
                        }
                    }
                },
                {
                    "id": "opencode",
                    "name": "OpenCode Zen",
                    "models": {
                        "free": {
                            "id": "free",
                            "name": "Free Model",
                            "cost": { "input": 0, "output": 0 },
                            "limit": { "context": 200000 }
                        }
                    }
                }
            ]
        });

        let options = model_options_from_providers_json(&providers);

        assert!(options[0].is_header);
        assert_eq!(options[0].title, "OpenCode Zen");
        assert_eq!(options[1].value, "opencode/free");
        assert_eq!(options[1].footer, "Free");
        assert!(options[2].is_header);
        assert_eq!(options[2].title, "OpenAI");
        assert_eq!(options[3].value, "openai/gpt");
    }

    #[test]
    fn provider_default_resolves_non_opencode_model_first() {
        let configured = json!({
            "providers": [
                { "id": "opencode", "models": { "free": { "id": "free" } } },
                { "id": "openai", "models": { "gpt": { "id": "gpt" } } }
            ],
            "default": {
                "opencode": "free",
                "openai": "gpt-5.6-terra-pro"
            }
        });
        assert_eq!(
            default_model_from_providers_json(&configured).as_deref(),
            Some("openai/gpt-5.6-terra-pro")
        );
    }

    #[test]
    fn host_catalog_default_uses_hosts_connected_provider() {
        let host_catalog = json!({
            "all": [
                { "id": "openai", "models": {} },
                { "id": "xai", "models": {} },
                { "id": "opencode", "models": {} }
            ],
            "connected": ["xai"],
            "default": {
                "openai": "gpt-5.6-sol",
                "xai": "grok-code-fast-1",
                "opencode": "free"
            }
        });
        assert_eq!(
            default_model_from_providers_json(&host_catalog).as_deref(),
            Some("xai/grok-code-fast-1")
        );
    }

    #[test]
    fn model_options_accept_full_provider_catalog_shape() {
        let providers = json!({
            "all": [{
                "id": "openai",
                "name": "OpenAI",
                "models": {
                    "gpt": {
                        "id": "gpt-5.6-sol",
                        "name": "GPT-5.6 Sol",
                        "limit": { "context": 372000 }
                    }
                }
            }]
        });
        let options = model_options_from_providers_json(&providers);
        assert_eq!(options[1].value, "openai/gpt-5.6-sol");
        assert_eq!(
            model_context_limit_from_providers_json(&providers, "openai/gpt-5.6-sol"),
            Some(372000)
        );
    }

    #[test]
    fn config_json_uses_canonical_keys_and_session_migrations_remain() {
        let config = config_defaults_from_json(&json!({
            "defaultAgent": "build",
            "model": "openai/gpt-5",
            "variant": "high",
            "input-hints": false
        }));
        assert_eq!(config.agent.as_deref(), Some("build"));
        assert_eq!(config.model.as_deref(), Some("openai/gpt-5"));
        assert_eq!(config.thinking.as_deref(), Some("high"));
        assert_eq!(config.input_help_visible, Some(false));

        let session = session_state_from_json(&json!({
            "agent": "review",
            "parentID": "ses-parent",
            "directory": "/tmp/project",
            "model": {
                "provider_id": "openai",
                "model_id": "gpt-5",
                "variant": "xhigh"
            }
        }));
        assert_eq!(session.agent.as_deref(), Some("review"));
        assert_eq!(session.model.as_deref(), Some("openai/gpt-5"));
        assert_eq!(session.thinking.as_deref(), Some("xhigh"));
        assert_eq!(session.parent_id.as_deref(), Some("ses-parent"));
        assert_eq!(session.directory.as_deref(), Some("/tmp/project"));
    }

    #[test]
    fn session_metadata_restores_root_source_but_not_child_source() {
        use crate::panels::agent_pane::state::side_panel::ConversationSource;
        let root = serde_json::json!({"id":"root","externalAgent":{"provider":"claude","runtime":"acp"}});
        assert_eq!(
            session_state_from_json(&root).source,
            ConversationSource::ClaudeCode
        );
        let with_plan = serde_json::json!({"externalAgent":{"provider":"codex","planTodos":[{"status":"in_progress","content":"Review"}]}});
        assert_eq!(
            session_state_from_json(&with_plan)
                .plan_todos
                .as_ref()
                .unwrap()[0]
                .content,
            "Review"
        );
        assert_eq!(session_state_from_json(&root).plan_todos, None);
        let cleared =
            serde_json::json!({"externalAgent":{"provider":"codex","planTodos":[]}});
        assert_eq!(session_state_from_json(&cleared).plan_todos, Some(vec![]));
        let child = serde_json::json!({"id":"child","parentID":"root","externalAgent":{"provider":"claude"}});
        assert_eq!(
            session_state_from_json(&child).source,
            ConversationSource::Neoism
        );
    }

    #[test]
    fn imported_text_only_history_is_root_only_and_keeps_source_and_title() {
        use crate::panels::agent_pane::state::side_panel::ConversationSource;
        for (provider, expected) in [
            ("claude", ConversationSource::ClaudeCode),
            ("codex", ConversationSource::Codex),
            ("opencode", ConversationSource::OpenCode),
        ] {
            let root = json!({"id":"root", "title":"Provider's original title", "extra":{"externalAgent": {
                "provider":provider, "historyState":"text_only", "historyToolEvents":3, "historyIncompleteContent":true
            }}});
            let state = session_state_from_json(&root);
            assert_eq!(state.title.as_deref(), Some("Provider's original title"));
            assert_eq!(state.source, expected);
            let history = state.imported_history.unwrap();
            assert_eq!(history.tool_events, 3);
            assert!(history.incomplete_content);
            assert!(history.detail().contains("3 historical tool events"));
            let mut child = root.clone();
            child["parentID"] = json!("root");
            assert!(session_state_from_json(&child).imported_history.is_none());
            let mut new_chat = root.clone();
            new_chat["extra"]["externalAgent"]["historyState"] = json!("not_loaded");
            assert!(session_state_from_json(&new_chat)
                .imported_history
                .is_none());
            let mut neoism = root;
            neoism["extra"]["externalAgent"]["provider"] = json!("unknown");
            assert!(session_state_from_json(&neoism).imported_history.is_none());
        }
    }

    #[test]
    fn session_title_mapping_preserves_server_metadata() {
        assert_eq!(
            session_state_from_json(&json!({"title": "Server title"}))
                .title
                .as_deref(),
            Some("Server title")
        );
        assert_eq!(
            session_state_from_json(&json!({"title": ""}))
                .title
                .as_deref(),
            Some("")
        );
        assert_eq!(session_state_from_json(&json!({})).title, None);
    }

    #[test]
    fn model_json_helpers_normalize_defaults_and_variants() {
        assert_eq!(normalize_model_ref("default"), "");
        assert_eq!(normalize_model_ref("gpt-5"), "openai/gpt-5");
        assert_eq!(normalize_thinking("MAX"), "xhigh");
        assert_eq!(normalize_thinking("off"), "");

        assert_eq!(
            prompt_model_json("anthropic/claude", Some("xhigh")),
            Some(json!({
                "providerId": "anthropic",
                "modelId": "claude",
                "variant": "xhigh"
            }))
        );
        assert_eq!(
            session_model_json("gpt-5", Some("")),
            Some(json!({
                "providerId": "openai",
                "id": "gpt-5",
                "variant": null
            }))
        );
        let connected = prompt_model_json_with_connection(
            "openai/gpt-5",
            Some("high"),
            Some("conn_opaque_123"),
        )
        .unwrap();
        assert_eq!(connected["modelId"], "gpt-5");
        assert_eq!(connected["connectionId"], "conn_opaque_123");
        assert!(!connected.to_string().contains("Personal account"));
    }

    #[test]
    fn newest_first_message_response_is_rendered_chronologically() {
        let newest = json!({
            "info": canonical_assistant_info(json!({ "id": "msg-new" })),
            "parts": [{ "id": "prt-new", "type": "text", "text": "new reply" }]
        });
        let oldest = json!({
            "info": canonical_user_info(json!({ "id": "msg-old" })),
            "parts": [{ "id": "prt-old", "type": "text", "text": "old prompt" }]
        });

        let blocks = message_blocks_from_response(&[newest, oldest], true);

        assert_eq!(blocks.len(), 2);
        assert_eq!(blocks[0].kind, NeoismAgentMessageKind::User);
        assert_eq!(blocks[0].text, "old prompt");
        assert_eq!(blocks[1].kind, NeoismAgentMessageKind::Assistant);
        assert_eq!(blocks[1].text, "new reply");
    }

    #[test]
    fn external_answer_footer_uses_confirmed_model_or_omits_unknown_placeholder() {
        for (model_id, expected) in [
            ("opencode", "Opencode · 6.0s"),
            ("", "Opencode · 6.0s"),
            (
                "openrouter/openai/gpt-5.6-sol",
                "Opencode · GPT-5.6 Sol · 6.0s",
            ),
        ] {
            let info: MessageInfo = serde_json::from_value(canonical_assistant_info(json!({
                "agent":"opencode", "mode":"opencode", "providerId":"external", "modelId":model_id,
                "time":{"created":1000,"completed":7000}
            }))).unwrap();
            let MessageInfo::Assistant(assistant) = info else {
                panic!("assistant expected")
            };
            assert_eq!(
                assistant_response_footer(&assistant, None, None).as_deref(),
                Some(expected)
            );
        }
    }

    #[test]
    fn completed_answer_gets_agent_model_and_duration_footer() {
        let assistant = json!({
            "info": canonical_assistant_info(json!({
                "id": "msg-answer",
                "parentId": "msg-prompt",
                "time": { "created": 1_200, "streamed": 3_200, "completed": 219_000 },
                "tokens": { "input": 0, "output": 64, "reasoning": 0, "cache": { "read": 0, "write": 0 } }
            })),
            "parts": [
                { "id": "prt-first", "type": "text", "text": "working" },
                { "id": "prt-final", "type": "text", "text": "done" }
            ]
        });
        let user = json!({
            "info": canonical_user_info(json!({
                "id": "msg-prompt",
                "time": { "created": 1_000 }
            })),
            "parts": [{ "id": "prt-prompt", "type": "text", "text": "please fix it" }]
        });

        let blocks = message_blocks_from_response(&[assistant, user], true);

        assert_eq!(blocks[1].status, "");
        assert_eq!(
            blocks[2].status,
            "Build · GPT-5.6 Sol · 3m 38s · 32.0 tok/s"
        );
    }

    #[test]
    fn background_subagent_answer_duration_starts_at_human_request() {
        let final_answer = json!({
            "info": canonical_assistant_info(json!({
                "id": "msg-final",
                "parentId": "msg-runtime-completion",
                "time": { "created": 180_000, "completed": 194_769 }
            })),
            "parts": [{ "id": "prt-final", "type": "text", "text": "done" }]
        });
        let runtime_completion = json!({
            "info": canonical_user_info(json!({
                "id": "msg-runtime-completion",
                "system": SUBTASK_COMPLETION_SYSTEM_MARKER,
                "time": { "created": 171_000 }
            })),
            "parts": [{
                "id": "prt-runtime-completion",
                "type": "text",
                "text": "Subagent finished.\ntask_id: ses-child\nstatus: completed"
            }]
        });
        let task_launch = json!({
            "info": canonical_assistant_info(json!({
                "id": "msg-launch",
                "parentId": "msg-human",
                "finish": "tool-calls",
                "time": { "created": 1_100, "completed": 2_000 }
            })),
            "parts": [{
                "id": "prt-task",
                "type": "tool",
                "tool": "task",
                "state": {
                    "status": "completed",
                    "metadata": { "sessionId": "ses-child", "background": true },
                    "output": "task_id: ses-child\nstatus: running"
                }
            }]
        });
        let human = json!({
            "info": canonical_user_info(json!({
                "id": "msg-human",
                "time": { "created": 1_000 }
            })),
            "parts": [{ "id": "prt-human", "type": "text", "text": "inspect it" }]
        });

        let blocks = message_blocks_from_response(
            &[final_answer, runtime_completion, task_launch, human],
            true,
        );
        let answer = blocks
            .iter()
            .find(|block| block.text == "done")
            .expect("final answer");
        let task = blocks
            .iter()
            .find(|block| block.tool == "task")
            .expect("background task card");

        assert_eq!(answer.status, "Build · GPT-5.6 Sol · 3m 13s");
        assert_eq!(task.status, "running");
    }

    #[test]
    fn response_duration_and_model_labels_use_readable_units() {
        assert_eq!(display_response_duration(450), "450ms");
        assert_eq!(display_response_duration(12_350), "12.3s");
        assert_eq!(display_response_duration(3_660_000), "1h 1m");
        assert_eq!(display_model_name("openai/gpt-5.6-sol"), "GPT-5.6 Sol");
        assert_eq!(display_agent_name("code-review"), "Code Review");
    }

    #[test]
    fn intermediate_tool_call_message_does_not_get_a_response_footer() {
        let blocks = message_blocks(&json!({
            "info": canonical_assistant_info(json!({
                "id": "msg-tool-step",
                "finish": "tool-calls",
                "time": { "created": 1_000, "completed": 2_000 }
            })),
            "parts": [{ "id": "prt-progress", "type": "text", "text": "checking" }]
        }));

        assert_eq!(blocks.len(), 1);
        assert!(blocks[0].status.is_empty());
    }

    #[test]
    fn subtask_completion_notification_renders_as_a_hidden_system_notice() {
        let message = json!({
            "info": canonical_user_info(json!({
                "id": "msg-subtask-done",
                "system": SUBTASK_COMPLETION_SYSTEM_MARKER,
            })),
            "parts": [{
                "id": "prt-subtask-done",
                "type": "text",
                "text": "Subagent finished.\ntask_id: ses_child"
            }]
        });

        let blocks = message_blocks(&message);

        assert_eq!(blocks.len(), 1);
        assert_eq!(blocks[0].kind, NeoismAgentMessageKind::System);
        assert_eq!(blocks[0].title, "Subagent");
    }

    /// The live broadcast and the history reload must classify the
    /// subagent notice the SAME way. If live renders it as a user bubble
    /// (visible) and history as a System notice (hidden), the block flashes
    /// onto the screen and is torn away on the next refresh.
    #[test]
    fn subtask_completion_is_hidden_on_the_first_live_frame_too() {
        let text =
            "Subagent finished. task_id: ses_abc agent: @explore status: completed";

        // Worst case: the live part carries NEITHER the system marker nor a
        // message id (first delta of the stream).
        let bare = part_block(&json!({
            "id": "prt-live",
            "type": "text",
            "role": "user",
            "text": text,
        }))
        .expect("live part maps to a block");
        assert_eq!(bare.kind, NeoismAgentMessageKind::System);

        // With the id present it must classify identically.
        let tagged = part_block(&json!({
            "id": "prt-live",
            "type": "text",
            "messageID": "msg_subtask_completion_ses_abc",
            "role": "user",
            "text": text,
        }))
        .expect("live part maps to a block");

        let history = message_blocks(&json!({
            "info": canonical_user_info(json!({
                "id": "msg_subtask_completion_ses_abc",
                "system": SUBTASK_COMPLETION_SYSTEM_MARKER,
            })),
            "parts": [{"id": "prt-hist", "type": "text", "text": text}]
        }));

        assert_eq!(history.len(), 1);
        assert_eq!(tagged.kind, history[0].kind);
        assert_eq!(history[0].kind, NeoismAgentMessageKind::System);
    }

    /// A normal user prompt must NOT be swallowed by the text heuristic.
    #[test]
    fn ordinary_user_text_is_still_a_user_bubble() {
        let block = part_block(&json!({
            "id": "prt-user",
            "type": "text",
            "role": "user",
            "text": "Subagent finished? tell me about it",
        }))
        .expect("user part maps to a block");
        assert_eq!(block.kind, NeoismAgentMessageKind::User);
    }

    #[test]
    fn neo_peer_message_requires_runtime_attribution_live_and_saved() {
        let marker = "Agent runtime notification: inter-session message. Context only.";
        let text = json!({"sender_session_id":"ses_neo","sender_role":"neo","message":"From Neo"}).to_string();
        for (id, system, author, neo) in [
            ("msg_peer_note", marker, Some("Neo"), true),
            ("msg_peer_note", marker, None, false),
            ("msg_peer_note", "", Some("Neo"), false),
            ("msg_task", "", Some(neoism_agent_core::UserMessage::NEO_TASK_AUTHOR), true),
            ("msg_person", "", Some("Neo"), false),
        ] {
            let live = part_block(&json!({"id":"prt_note","messageID":id,"role":"user","type":"text","system":system,"author":author,"text":text})).unwrap();
            let saved = message_blocks(&json!({"info":canonical_user_info(json!({"id":id,"system":system,"author":author})),"parts":[{"id":"prt_note","type":"text","text":text}]}));
            for row in [&live, &saved[0]] {
                assert_eq!(row.tool == "neo_message", neo);
                if neo {
                    assert_eq!(row.kind, NeoismAgentMessageKind::System);
                    assert_eq!(row.author.as_deref(), Some("Neo"));
                    assert_eq!(row.text, if id == "msg_task" { text.as_str() } else { "From Neo" });
                } else if id == "msg_person" {
                    assert_eq!(row.kind, NeoismAgentMessageKind::User);
                }
            }
        }
    }

    #[test]
    fn peer_messages_are_internal_in_live_and_saved_history_not_user_bubbles() {
        let text = json!({"message":"The requested check passed.","sender_session_id":"ses_child","recipient_session_id":"ses_parent","wake":false}).to_string();
        for (id, system) in [
            ("msg_peer_stored", ""),
            ("msg_other", "Agent runtime notification: inter-session message. Context only."),
        ] {
            let live = part_block(&json!({"id":"prt_peer","messageID":id,"role":"user","type":"text","system":system,"text":text})).unwrap();
            let saved = message_blocks(&json!({"info":canonical_user_info(json!({"id":id,"system":system})),"parts":[{"id":"prt_peer","type":"text","text":text}]}));
            assert_eq!(live.kind, NeoismAgentMessageKind::System);
            assert_eq!(saved[0].kind, live.kind);
            assert_eq!(live.id, saved[0].id);
            assert_eq!(saved[0].title, "Agent message");
            assert_eq!(live.text, "The requested check passed.");
            assert_eq!(saved[0].text, live.text);
        }
        let human = part_block(&json!({"id":"prt_user","messageID":"msg_human","role":"user","type":"text","text":text})).unwrap();
        assert_eq!(human.kind, NeoismAgentMessageKind::User);
        assert_eq!(human.text, text);
    }

    #[test]
    fn background_completion_reserved_id_never_renders_as_a_user_message() {
        let message = json!({
            "info": canonical_user_info(json!({
                "id": "msg_background_completion_job_123"
            })),
            "parts": [{
                "id": "prt-background-done",
                "type": "text",
                "text": "Background shell task finished.\njob_id: job_123\nstatus: completed"
            }]
        });

        let blocks = message_blocks(&message);

        // Maps to the durable completion card under the live event's
        // identity — a history refresh replaces the client-injected copy
        // instead of wiping it (and never renders a fake user bubble).
        assert_eq!(blocks.len(), 1);
        assert_eq!(blocks[0].kind, NeoismAgentMessageKind::Tool);
        assert_eq!(blocks[0].tool, "background_task_result");
        assert_eq!(blocks[0].id, "background-task-job_123");
        assert_eq!(blocks[0].status, "completed");
        assert!(blocks[0].text.contains("job_id: job_123"));
        assert!(blocks[0].text.contains("background shell task finished"));
        assert!(blocks[0].detail.contains("Background shell task finished."));
    }

    #[test]
    fn live_background_completion_reserved_id_never_renders_as_a_user_message() {
        let block = part_block(&json!({
            "id": "prt-background-done",
            "messageID": "msg_background_completion_job_123",
            "type": "text",
            "role": "user",
            "text": "Background shell task finished.\njob_id: job_123\nstatus: completed"
        }))
        .expect("runtime completion block");

        assert_eq!(block.kind, NeoismAgentMessageKind::Tool);
        assert_eq!(block.tool, "background_task_result");
        assert_eq!(block.id, "background-task-job_123");
    }

    #[test]
    fn background_completion_card_falls_back_to_the_reserved_id_suffix() {
        // No job_id line in the text: the job id still recovers from the
        // reserved message id so the live/persisted identities stay equal.
        let message = json!({
            "info": canonical_user_info(json!({
                "id": "msg_background_completion_job_9"
            })),
            "parts": [{
                "id": "prt-background-done",
                "type": "text",
                "text": "Background shell task finished."
            }]
        });

        let blocks = message_blocks(&message);

        assert_eq!(blocks.len(), 1);
        assert_eq!(blocks[0].id, "background-task-job_9");
        assert_eq!(blocks[0].status, "completed");
    }

    #[test]
    fn markerless_subtask_completion_uses_reserved_message_identity() {
        let block = part_block(&json!({
            "id": "prt-subtask-done",
            "messageID": "msg_subtask_completion_ses_child",
            "type": "text",
            "role": "user",
            "text": "Subagent finished.\ntask_id: ses_child"
        }))
        .expect("runtime completion block");

        assert_eq!(block.kind, NeoismAgentMessageKind::System);
        assert_eq!(block.title, "Subagent");
        assert_eq!(block.id, "msg_subtask_completion_ses_child");
    }

    #[test]
    fn assistant_parts_keep_server_order_for_finish_refresh() {
        let message = json!({
            "info": { "id": "msg-tools", "role": "assistant" },
            "parts": [
                { "id": "text-before", "type": "text", "text": "before" },
                {
                    "id": "read-a",
                    "type": "tool",
                    "tool": "read",
                    "state": {
                        "status": "completed",
                        "input": { "path": "/repo/src/a.rs" },
                        "output": "a body"
                    }
                },
                {
                    "id": "grep-b",
                    "type": "tool",
                    "tool": "grep",
                    "state": {
                        "status": "completed",
                        "input": { "pattern": "Thing" },
                        "output": "b body"
                    }
                },
                {
                    "id": "list-c",
                    "type": "tool",
                    "tool": "list",
                    "state": {
                        "status": "completed",
                        "input": { "path": "/repo/src" },
                        "output": "c body"
                    }
                },
                { "id": "text-after", "type": "text", "text": "after" }
            ]
        });

        let blocks = message_blocks(&message);

        assert_eq!(blocks.len(), 5);
        assert_eq!(blocks[0].id, "text-before");
        assert_eq!(blocks[1].id, "read-a");
        assert_eq!(blocks[2].id, "grep-b");
        assert_eq!(blocks[3].id, "list-c");
        assert_eq!(blocks[4].id, "text-after");
    }

    #[test]
    fn slash_heavy_multiline_bash_command_stays_a_bounded_title_preview() {
        let command = concat!(
            "f=/tmp/neoism-donkey-116-lab/plugins/",
            "NeoismDonkeyDisconnectDupeIntegrationHarness/integration-result.txt\n",
            "if test -f \"$f\" && grep -q occupied-refusal \"$f\"; then cat \"$f\"; fi"
        );
        let state = json!({ "input": { "command": command } });

        let title = tool_title("bash", &state);

        assert_eq!(
            title,
            format!(
                "Bash({})",
                truncate_line(command, TOOL_TITLE_TARGET_MAX_CHARS)
            )
        );
        assert!(!title.contains('\n'));
        assert!(!title.starts_with("Bash(NeoismDonkeyDisconnectDupeIntegrationHarness/"));
    }

    #[test]
    fn read_file_lists_keep_full_paths_without_changing_other_tool_titles() {
        let state = json!({ "input": { "path": "/repo/src/panels/agent.rs" } });

        assert_eq!(tool_title("read", &state), "Read(/repo/src/panels/agent.rs)");
        assert_eq!(tool_title("write", &state), "Write(panels/agent.rs)");
    }

    #[test]
    fn assistant_reasoning_parts_render_before_final_text_on_refresh() {
        let message = json!({
            "info": canonical_assistant_info(json!({ "id": "msg-reasoning" })),
            "parts": [
                { "id": "text-final", "type": "text", "text": "final answer" },
                { "id": "reason-1", "type": "reasoning", "text": "thought one" },
                { "id": "reason-2", "type": "reasoning", "text": "thought two" }
            ]
        });

        let blocks = message_blocks(&message);

        assert_eq!(blocks.len(), 3);
        assert_eq!(blocks[0].id, "reason-1");
        assert_eq!(blocks[1].id, "reason-2");
        assert_eq!(blocks[2].id, "text-final");
    }

    #[test]
    fn assistant_reasoning_refresh_preserves_prior_tool_order() {
        let message = json!({
            "info": canonical_assistant_info(json!({ "id": "msg-reasoning-tools" })),
            "parts": [
                { "id": "text-final", "type": "text", "text": "final answer" },
                {
                    "id": "tool-1",
                    "type": "tool",
                    "tool": "bash",
                    "state": { "status": "completed", "input": "echo ok", "output": "ok" }
                },
                { "id": "reason-1", "type": "reasoning", "text": "post tool thought" }
            ]
        });

        let blocks = message_blocks(&message);

        assert_eq!(blocks.len(), 3);
        assert_eq!(blocks[0].id, "tool-1");
        assert_eq!(blocks[0].kind, NeoismAgentMessageKind::Tool);
        assert_eq!(blocks[1].id, "reason-1");
        assert_eq!(blocks[1].kind, NeoismAgentMessageKind::Reasoning);
        assert_eq!(blocks[2].id, "text-final");
        assert_eq!(blocks[2].kind, NeoismAgentMessageKind::Assistant);
    }

    #[test]
    fn compaction_start_marker_survives_live_mapping_and_history_reload() {
        let part = json!({
            "id": "start-part", "type": "compaction", "summary": false,
            "messageID": "start-message", "reason": "auto"
        });
        let live = part_block(&part).expect("start marker must be visible before summary exists");
        assert_eq!(live.id, "start-message");
        assert_eq!(live.kind, NeoismAgentMessageKind::Compaction);
        assert_eq!(live.tool, "compaction_boundary");
        assert!(live.text.is_empty());
        let history = message_blocks(&json!({
            "info": canonical_user_info(json!({"id": "start-message"})),
            "parts": [part]
        }));
        assert_eq!(history, vec![live]);
    }

    #[test]
    fn assistant_compaction_summary_renders_as_compaction_card() {
        let message = json!({
            "info": canonical_assistant_info(json!({ "id": "msg-summary" })),
            "parts": [
                {
                    "id": "prt-marker",
                    "type": "compaction",
                    "messageID": "msg-summary",
                    "summary": true,
                    "reason": "summary"
                },
                { "id": "prt-text", "type": "text", "text": "## Goal\n- Preserve state" }
            ]
        });

        let blocks = message_blocks(&message);

        assert_eq!(blocks.len(), 1);
        assert_eq!(blocks[0].id, "msg-summary");
        assert_eq!(blocks[0].kind, NeoismAgentMessageKind::Compaction);
        assert_eq!(blocks[0].text, "## Goal\n- Preserve state");
        assert_eq!(blocks[0].tool, "compaction_summary");
    }

    fn compaction_with_reasoning_fixture(overrides: Value) -> Value {
        json!({
            "info": canonical_assistant_info(overrides),
            "parts": [
                { "id": "prt-marker", "type": "compaction", "messageID": "msg-summary", "summary": true },
                {
                    "id": "reason-1", "type": "reasoning", "messageID": "msg-summary",
                    "text": "Identify the current goal",
                    "metadata": { "openai": { "itemId": "rs_1", "encryptedContent": "opaque-1" } }
                },
                {
                    "id": "reason-2", "type": "reasoning", "messageID": "msg-summary",
                    "text": "Preserve the remaining work"
                }
            ]
        })
    }

    fn assert_compaction_reasoning(blocks: &[NeoismAgentMessage]) {
        assert_eq!(blocks[0].id, "reason-1");
        assert_eq!(blocks[1].id, "reason-2");
        for block in &blocks[..2] {
            assert_eq!(block.kind, NeoismAgentMessageKind::Reasoning);
            assert_eq!(block.title, "Thinking");
            assert_eq!(block.tool, "compaction_reasoning");
        }
        assert_eq!(blocks[0].text, "Identify the current goal");
        assert_eq!(blocks[1].text, "Preserve the remaining work");
    }

    #[test]
    fn assistant_compaction_reasoning_only_ongoing_preserves_trace() {
        let message = compaction_with_reasoning_fixture(json!({ "id": "msg-summary" }));
        let blocks = message_blocks(&message);

        assert_eq!(blocks.len(), 3);
        assert_compaction_reasoning(&blocks);
        assert_eq!(blocks[2].id, "msg-summary");
        assert_eq!(blocks[2].kind, NeoismAgentMessageKind::Compaction);
        assert!(blocks[2].text.is_empty());
        // Snapshot mapping retains the live identities and bodies, adding only
        // a presentation tag so compaction reasoning never paints as a reply.
        for (block, part) in blocks[..2].iter().zip(&message["parts"].as_array().unwrap()[1..3]) {
            let mut expected = part_block(part).unwrap();
            expected.tool = "compaction_reasoning".into();
            assert_eq!(*block, expected);
        }
    }

    #[test]
    fn assistant_compaction_finished_summary_follows_reasoning() {
        let mut message = compaction_with_reasoning_fixture(json!({
            "id": "msg-summary", "time": { "created": 0, "completed": 1000 }
        }));
        let parts = message["parts"].as_array_mut().unwrap();
        // Text may be stored before reasoning; it still forms just one card
        // after the trace, without absorbing reasoning text.
        parts.insert(
            1,
            json!({ "id": "text-1", "type": "text", "text": "## Goal" }),
        );
        parts.push(json!({ "id": "text-2", "type": "text", "text": "- Preserve state" }));
        let blocks = message_blocks_from_response(&[message], true);

        assert_eq!(blocks.len(), 3);
        assert_compaction_reasoning(&blocks);
        assert_eq!(blocks[2].id, "msg-summary");
        assert_eq!(blocks[2].kind, NeoismAgentMessageKind::Compaction);
        assert_eq!(blocks[2].text, "## Goal\n- Preserve state");
    }

    #[test]
    fn assistant_compaction_failed_preserves_reasoning_before_error() {
        let message = compaction_with_reasoning_fixture(json!({
            "id": "msg-summary", "error": { "message": "compaction failed" }
        }));
        let blocks = message_blocks(&message);

        assert_eq!(blocks.len(), 3);
        assert_compaction_reasoning(&blocks);
        assert_eq!(blocks[2].kind, NeoismAgentMessageKind::System);
        assert_eq!(blocks[2].title, "Agent error");
        assert_eq!(blocks[2].text, "compaction failed");
    }

    #[test]
    fn assistant_compaction_does_not_invent_encrypted_reasoning_text() {
        let message = json!({
            "info": canonical_assistant_info(json!({ "id": "msg-summary" })),
            "parts": [
                { "id": "prt-marker", "type": "compaction", "summary": true },
                {
                    "id": "reason-encrypted", "type": "reasoning", "messageID": "msg-summary",
                    "metadata": { "openai": { "encryptedContent": "opaque-only" } }
                },
                { "id": "text-1", "type": "text", "text": "Summary only" }
            ]
        });
        let blocks = message_blocks(&message);

        assert_eq!(blocks.len(), 1);
        assert_eq!(blocks[0].id, "msg-summary");
        assert_eq!(blocks[0].kind, NeoismAgentMessageKind::Compaction);
        assert_eq!(blocks[0].text, "Summary only");
    }

    #[test]
    fn live_compaction_marker_and_summary_share_one_identity_and_kind() {
        let marker = part_block(&json!({
            "id": "prt-marker",
            "type": "compaction",
            "messageID": "msg-summary",
            "summary": true,
            "reason": "summary"
        }))
        .expect("compaction marker");
        let text = part_block(&json!({
            "id": "prt-text",
            "type": "text",
            "messageID": "msg-summary",
            "compactionSummary": true,
            "text": "streamed summary"
        }))
        .expect("compaction summary text");

        assert_eq!(marker.kind, NeoismAgentMessageKind::Compaction);
        assert_eq!(text.kind, NeoismAgentMessageKind::Compaction);
        assert_eq!(marker.id, "msg-summary");
        assert_eq!(text.id, marker.id);
        assert_eq!(text.text, "streamed summary");
    }

    #[test]
    fn failed_empty_compaction_renders_error_without_empty_card() {
        let message = json!({
            "info": canonical_assistant_info(json!({
                "id": "msg-summary",
                "error": { "message": "compaction failed" }
            })),
            "parts": [
                {
                    "id": "prt-marker",
                    "type": "compaction",
                    "messageID": "msg-summary",
                    "summary": true,
                    "reason": "summary"
                },
                { "id": "prt-text", "type": "text", "text": "" }
            ]
        });

        let blocks = message_blocks(&message);

        assert_eq!(blocks.len(), 1);
        assert_eq!(blocks[0].kind, NeoismAgentMessageKind::System);
        assert_eq!(blocks[0].title, "Agent error");
        assert_eq!(blocks[0].text, "compaction failed");
    }

    #[test]
    fn live_user_part_uses_parent_message_identity() {
        let message = part_block(&json!({
            "id": "part-user-1",
            "messageID": "msg-user-1",
            "type": "text",
            "role": "user",
            "text": "rare delayed echo"
        }))
        .expect("user part");

        assert_eq!(message.kind, NeoismAgentMessageKind::User);
        assert_eq!(message.id, "msg-user-1");
    }

    #[test]
    fn live_user_part_ignores_empty_parent_message_identity() {
        let message = part_block(&json!({
            "id": "part-user-1",
            "messageID": "",
            "type": "text",
            "role": "user",
            "text": "fallback identity"
        }))
        .expect("user part");

        assert_eq!(message.id, "part-user-1");
    }

    #[test]
    fn live_user_image_uses_parent_message_identity() {
        let message = part_block(&json!({
            "id": "part-image-1",
            "messageID": "msg-user-1",
            "type": "file",
            "role": "user",
            "mime": "image/png",
            "filename": "clipboard.png",
            "url": "data:image/png;base64,AA=="
        }))
        .expect("user image part");

        assert_eq!(message.kind, NeoismAgentMessageKind::User);
        assert_eq!(message.id, "msg-user-1");
        assert_eq!(message.images.len(), 1);
        assert_eq!(message.images[0].url.as_str(), "data:image/png;base64,AA==");
    }

    #[test]
    fn generated_image_is_an_assistant_attachment() {
        let message = part_block(&json!({
            "id": "part-image-2",
            "messageID": "msg-assistant-1",
            "type": "file",
            "mime": "image/png",
            "filename": "generated-image.png",
            "url": "/v2/artifacts/art_1/content"
        }))
        .expect("assistant image part");

        assert_eq!(message.kind, NeoismAgentMessageKind::Assistant);
        assert_eq!(message.id, "part-image-2");
        assert_eq!(message.images.len(), 1);
        assert_eq!(message.images[0].url.as_str(), "/v2/artifacts/art_1/content");
    }

    #[test]
    fn generated_video_keeps_its_artifact_url() {
        let message = part_block(&json!({
            "id": "part-video-1",
            "type": "file",
            "mime": "video/mp4",
            "filename": "generated-video.mp4",
            "url": "/v2/artifacts/art_2/content"
        }))
        .expect("video part");

        assert_eq!(message.kind, NeoismAgentMessageKind::System);
        assert!(message.text.contains("generated-video.mp4"));
        assert!(message.text.contains("/v2/artifacts/art_2/content"));
    }
}

pub fn part_block(part: &Value) -> Option<NeoismAgentMessage> {
    let id = part
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let kind = part.get("type").and_then(Value::as_str)?;
    let mut message = match kind {
        // Parts carry no role of their own; the agent-server tags the
        // user-prompt parts it broadcasts with `role: "user"` so
        // remote viewers render them as user bubbles, not assistant
        // text.
        "text" if part.get("role").and_then(Value::as_str) == Some("user") => {
            // A user-role part carrying a runtime-notification `system` marker
            // (stamped by the agent-server on background-job / subagent
            // completion prompts) is NOT a human turn — render it as a system
            // notice, not a user bubble, live. History reload does the same in
            // `message_blocks`.
            let system = part.get("system").and_then(Value::as_str).unwrap_or("");
            let message_id = part
                .get("messageID")
                .or_else(|| part.get("messageId"))
                .and_then(Value::as_str)
                .unwrap_or("");
            if let Some(text) = part.get("text").and_then(Value::as_str) {
                // Both completion cards return EARLY on purpose: the tail of
                // this function rewrites `message.id` to the parent message
                // id for any user-role text part, which would clobber the
                // card's durable identity and break the replace-in-place
                // contract with `message_blocks`.
                let fallback_id = if message_id.is_empty() {
                    id.as_str()
                } else {
                    message_id
                };
                if is_background_task_completion(system, message_id) {
                    // Same durable completion card as `message_blocks` — the
                    // live broadcast and the history reload must agree on the
                    // card's identity so refreshes replace instead of wipe.
                    return Some(background_completion_card(fallback_id, text));
                }
            }
            part.get("text").and_then(Value::as_str).map(|text| {
                if is_peer_message(system, message_id) {
                    peer_message_notice(text, message_id, system, part.get("author").and_then(Value::as_str))
                } else if part.get("author").and_then(Value::as_str) == Some(neoism_agent_core::UserMessage::NEO_TASK_AUTHOR) {
                    neo_notice(text)
                } else if is_subtask_completion_text(system, message_id, text) {
                    // Hidden system notice, same as `message_blocks`. It must
                    // be classified this way on the FIRST frame; anything
                    // visible here gets torn away by the next refresh.
                    agent_message_system("Subagent", text)
                } else {
                    agent_message_user(text)
                }
            })
        }
        "text"
            if part
                .get("compactionSummary")
                .and_then(Value::as_bool)
                .unwrap_or(false) =>
        {
            part.get("text")
                .and_then(Value::as_str)
                .map(|text| NeoismAgentMessage::compaction(text.to_string(), "summary"))
        }
        "text" => part
            .get("text")
            .and_then(Value::as_str)
            .map(agent_message_assistant),
        "reasoning" => part
            .get("text")
            .and_then(Value::as_str)
            .map(agent_message_reasoning),
        "compaction"
            if part
                .get("summary")
                .and_then(Value::as_bool)
                .unwrap_or(false) =>
        {
            Some(NeoismAgentMessage::compaction(
                String::new(),
                part.get("reason")
                    .and_then(Value::as_str)
                    .unwrap_or("summary"),
            ))
        }
        "compaction" => {
            let mut marker = NeoismAgentMessage::compaction(String::new(), "");
            marker.tool = "compaction_boundary".into();
            Some(marker)
        }
        "agent" => part.get("name").and_then(Value::as_str).map(|name| {
            agent_message_subtask(format!("Agent({name})"), format!("@{name}"))
        }),
        "subtask" => Some(subtask_block(part)),
        "tool" if part.get("tool").and_then(Value::as_str) == Some("goal_started") => {
            goal_started_block(part)
        }
        "tool" => Some(tool_block(part)),
        "file"
            if part
                .get("mime")
                .and_then(Value::as_str)
                .is_some_and(|mime| mime.starts_with("image/")) =>
        {
            image_from_part(part).map(|image| {
                let mut message =
                    if part.get("role").and_then(Value::as_str) == Some("user") {
                        if part.get("author").and_then(Value::as_str) == Some(neoism_agent_core::UserMessage::NEO_TASK_AUTHOR) {
                            neo_notice("")
                        } else {
                            agent_message_user("")
                        }
                    } else {
                        agent_message_assistant("")
                    };
                message.images.push(image);
                message
            })
        }
        "file" => {
            let url = part.get("url").and_then(Value::as_str)?;
            let filename = part
                .get("filename")
                .and_then(Value::as_str)
                .unwrap_or("Generated file");
            Some(agent_message_system("File", format!("{filename}\n{url}")))
        }
        "step-finish" => step_finish_block(part),
        _ => None,
    }?;
    if kind == "compaction"
        || part
            .get("compactionSummary")
            .and_then(Value::as_bool)
            .unwrap_or(false)
    {
        if let Some(message_id) = part
            .get("messageID")
            .or_else(|| part.get("messageId"))
            .or_else(|| part.get("message_id"))
            .and_then(Value::as_str)
        {
            message.id = message_id.to_string();
            return Some(message);
        }
    }
    // Shared-session author (wired): the agent-server stamps the true
    // sender's display name onto each broadcast user part under the key
    // `author`, next to `role: "user"` (see `session_prompt::append_prompt`),
    // so a remote peer's LIVE prompt renders THEIR presence orb + name. Absent
    // (older client, or the local sender's own optimistic echo) → `None` and
    // the local presence name is used as the fallback seed.
    if message.kind == NeoismAgentMessageKind::User {
        message.sender = sender_profile(part);
        message.author = part
            .get("author")
            .and_then(Value::as_str)
            .map(str::to_string);
        tracing::info!(
            target: "neoism::author",
            author = ?message.author,
            "live user part received (author=None means the SENDER's client didn't stamp it — usually an older build; a real name means it flowed through)"
        );
    }
    // History collapses a user turn into one row keyed by the parent message
    // id. The server broadcasts its text and image-file parts separately;
    // both must carry that same identity or the image becomes a duplicate
    // user card. Text also covers runtime/system notices injected as
    // user-role turns. Non-image file notices remain independent cards.
    let originated_as_user_part = part.get("role").and_then(Value::as_str)
        == Some("user")
        && (kind == "text" || message.kind == NeoismAgentMessageKind::User || message.tool == "neo_message");
    message.id = if originated_as_user_part {
        part.get("messageID")
            .or_else(|| part.get("messageId"))
            .or_else(|| part.get("message_id"))
            .and_then(Value::as_str)
            .filter(|message_id| !message_id.trim().is_empty())
            .unwrap_or(&id)
            .to_string()
    } else {
        id
    };
    Some(message)
}

fn goal_started_block(part: &Value) -> Option<NeoismAgentMessage> {
    let state = part.get("state")?;
    if state.get("status").and_then(Value::as_str) != Some("completed")
        || !(part.pointer("/metadata/transcriptOnly").and_then(Value::as_bool) == Some(true)
            || state.pointer("/metadata/transcriptOnly").and_then(Value::as_bool) == Some(true))
    {
        return None;
    }
    let mut notice = agent_message_system(
        "Goal Started",
        state.get("output").and_then(Value::as_str).unwrap_or_default(),
    );
    notice.tool = "goal_started".to_string();
    notice.status = "completed".to_string();
    Some(notice)
}

fn image_from_part(part: &Value) -> Option<NeoismAgentImage> {
    let url = part.get("url").and_then(Value::as_str)?.to_string();
    let mime = part.get("mime").and_then(Value::as_str)?.to_string();
    Some(NeoismAgentImage {
        filename: part
            .get("filename")
            .and_then(Value::as_str)
            .unwrap_or("image")
            .to_string(),
        url: url.into(),
        mime,
    })
}

fn subtask_block(part: &Value) -> NeoismAgentMessage {
    let agent = part.get("agent").and_then(Value::as_str).unwrap_or("agent");
    let description = part
        .get("description")
        .and_then(Value::as_str)
        .filter(|text| !text.trim().is_empty())
        .unwrap_or(agent);
    let prompt = part.get("prompt").and_then(Value::as_str).unwrap_or("");
    agent_message_subtask(
        format!("Task({description})"),
        format!("@{agent}\n{prompt}").trim().to_string(),
    )
}

fn tool_block(part: &Value) -> NeoismAgentMessage {
    let tool = part.get("tool").and_then(Value::as_str).unwrap_or("tool");
    let state = part.get("state").unwrap_or(&Value::Null);
    let shell = state.get("metadata").filter(|metadata| metadata.get("directShell").and_then(Value::as_bool) == Some(true))
        .or_else(|| part.get("metadata").filter(|metadata| metadata.get("directShell").and_then(Value::as_bool) == Some(true)));
    if let Some(shell) = shell.filter(|_| tool == "bash") {
        let status = state.get("status").and_then(Value::as_str).unwrap_or("pending");
        let command = shell.get("command").and_then(Value::as_str)
            .or_else(|| state.pointer("/input/command").and_then(Value::as_str)).unwrap_or("");
        let output = state.get("output").and_then(Value::as_str)
            .or_else(|| shell.get("output").and_then(Value::as_str)).unwrap_or("");
        let mut detail = output.to_owned();
        if let Some(error) = state.get("error").and_then(Value::as_str).filter(|error| !error.is_empty() && *error != output) {
            if !detail.is_empty() { detail.push('\n'); }
            detail.push_str(error);
        }
        let cwd = shell.get("cwd").and_then(Value::as_str).unwrap_or("");
        let exit = shell.get("exitCode").and_then(Value::as_i64);
        let label = exit.map(|code| format!("{cwd}  |  exit {code}"))
            .unwrap_or_else(|| format!("{cwd}  |  {status}"));
        let mut message = agent_message_tool(command, label, if exit.is_some_and(|code| code != 0) { "error" } else { status },
            "user_shell", NeoismAgentOutputKind::Text, "", Vec::new());
        message.detail = crate::editor::notebook::normalize_notebook_carriage_returns(
            &crate::editor::notebook::strip_ansi_escapes(&detail));
        return message;
    }
    let status = state
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or("pending");
    let display_status = task_runtime_status(tool, state).unwrap_or(status);
    if status == "pending" {
        let mut message = ordinary_tool_block(tool, state, part.get("metadata"));
        // Retain pending input verbatim for raw deltas and reconnect baselines.
        // Running/completed snapshots replace this with the semantic tool detail.
        message.detail = state.get("raw").and_then(Value::as_str).unwrap_or_default().to_owned();
        return message;
    }
    if tool == "compose" {
        // Do not serialize generic input/output first: composition values can be
        // enormous, and the bounded projection is the only visible detail.
        let (title, preview, detail) = composition::presentation(part);
        let mut message = agent_message_tool(
            title,
            preview,
            display_status,
            tool,
            NeoismAgentOutputKind::Text,
            "javascript",
            Vec::new(),
        );
        message.detail = detail;
        message.tool_batch_id = part
            .get("metadata")
            .and_then(|metadata| metadata.get("toolBatchID"))
            .and_then(Value::as_str)
            .filter(|id| !id.trim().is_empty())
            .map(str::to_owned);
        message.composition_children = composition::children(part);
        return message;
    }
    ordinary_tool_block(tool, state, part.get("metadata"))
}

/// Shared ordinary mapper for provider tools and UI-only audited compose calls.
fn ordinary_tool_block(tool: &str, state: &Value, metadata: Option<&Value>) -> NeoismAgentMessage {
    let status = state.get("status").and_then(Value::as_str).unwrap_or("pending");
    let display_status = task_runtime_status(tool, state).unwrap_or(status);
    let mut todos = if is_todo_tool(tool) {
        todos_from_state(state)
    } else {
        Vec::new()
    };
    let terminal_output = (status == "running")
        .then(|| {
            metadata
                .and_then(|metadata| metadata.get("terminalOutput"))
                .and_then(Value::as_str)
                .filter(|output| !output.is_empty())
        })
        .flatten();
    let raw_detail = if let Some(terminal_output) = terminal_output {
        terminal_output.to_owned()
    } else if tool == "task" {
        state
            .get("output")
            .and_then(Value::as_str)
            .filter(|output| !output.trim().is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| raw_tool_body(tool, display_status, state, &todos))
    } else {
        raw_tool_body(tool, display_status, state, &todos)
    };
    let output = unwrap_tool_output(&raw_detail);
    let preview = tool_body(tool, display_status, state, &todos);
    let explicit_todos = state.pointer("/metadata/todos").is_some_and(Value::is_array)
        || state.pointer("/input/todos").is_some_and(Value::is_array);
    let output_kind = if status != "error" && (!todos.is_empty() || (is_todo_tool(tool) && explicit_todos)) {
        NeoismAgentOutputKind::Todos
    } else {
        NeoismAgentOutputKind::Text
    };
    if output_kind == NeoismAgentOutputKind::Todos && output.content.is_empty() {
        todos = todos_from_state(state);
    }
    // Explicit identity/discovery/fallback branch: humanized labels have no
    // parentheses, and must never acquire a path from tool output.
    let mcp_title = mcp_tool_title(tool, state, metadata);
    let base_title = if let Some(title) = &mcp_title {
        title.clone()
    } else if tool == "task" {
        task_tool_title(state, metadata)
    } else {
        tool_title(tool, state)
    };
    let title = if let Some(path) = output.path.as_deref() {
        if mcp_title.is_some() || base_title.contains('(') {
            base_title.clone()
        } else {
            format!("{base_title}({})", short_path(path))
        }
    } else {
        base_title.clone()
    };
    let mut message = agent_message_tool(
        title,
        preview,
        display_status,
        tool,
        output_kind,
        output
            .lang
            .unwrap_or_else(|| infer_lang_from_title(&base_title)),
        todos,
    );
    message.detail = if status == "error" {
        output.content
    } else if is_unsettled_edit_tool(tool, display_status) {
        String::new()
    } else {
        edit_tool_detail(tool, state).unwrap_or(output.content)
    };
    message.line_offset = output.line_offset;
    if tool == "task" {
        message.agent_kind = Some(task_agent_kind(state, metadata));
    }
    message.mcp = mcp_tool_presentation(tool, state, metadata);
    // Only native provider batch provenance is authoritative. Broad external
    // message/turn IDs do not describe a model-response tool-call batch.
    message.tool_batch_id = metadata
        .and_then(|metadata| metadata.get("toolBatchID"))
        .and_then(Value::as_str)
        .filter(|id| !id.trim().is_empty())
        .map(str::to_owned);
    message
}

fn task_agent_kind(
    state: &Value,
    part_metadata: Option<&Value>,
) -> crate::panels::agent_pane::icon::AgentKind {
    use crate::panels::agent_pane::icon::AgentKind;
    for metadata in [state.get("metadata"), part_metadata].into_iter().flatten() {
        if let Some(provider) = metadata.get("provider") {
            return provider.as_str().and_then(AgentKind::from_external_agent)
                .unwrap_or(AgentKind::Neoism);
        }
        if let Some(agent) = metadata.get("agent") {
            return agent.as_str().and_then(AgentKind::from_canonical_agent)
                .unwrap_or(AgentKind::Neoism);
        }
    }
    state.pointer("/input/subagent_type").and_then(Value::as_str)
        .and_then(AgentKind::from_canonical_agent).unwrap_or(AgentKind::Neoism)
}

fn task_runtime_status<'a>(tool: &str, state: &'a Value) -> Option<&'a str> {
    if tool != "task" {
        return None;
    }
    state
        .get("metadata")
        .and_then(|metadata| metadata.get("status"))
        .and_then(Value::as_str)
        .or_else(|| {
            state
                .get("output")
                .and_then(Value::as_str)
                .and_then(task_status_from_output)
        })
}

fn task_status_from_output(output: &str) -> Option<&str> {
    output.lines().find_map(|line| {
        line.trim()
            .strip_prefix("status:")
            .map(str::trim)
            .filter(|status| !status.is_empty())
    })
}

fn step_finish_block(part: &Value) -> Option<NeoismAgentMessage> {
    let usage = usage_from_step_finish(part)?;
    let price = if usage.cost_micros > 0 {
        format!(" - {}", format_cost_micros(usage.cost_micros))
    } else {
        String::new()
    };
    let cache = usage.cache_read.saturating_add(usage.cache_write);
    let cache_suffix = if cache > 0 {
        format!(", {cache} cache")
    } else {
        String::new()
    };
    let mut message = agent_message_system(
        "Context",
        format!(
            "{} tokens ({} in, {} out, {} thinking{cache_suffix}){price}",
            usage.total, usage.input, usage.output, usage.reasoning
        ),
    );
    message.usage = Some(usage);
    Some(message)
}

fn usage_from_step_finish(part: &Value) -> Option<NeoismAgentUsage> {
    let tokens = part.get("tokens")?;
    let input = token_field(tokens, &["input"]);
    let output = token_field(tokens, &["output"]);
    let reasoning = token_field(tokens, &["reasoning"]);
    let cache = tokens.get("cache").unwrap_or(&Value::Null);
    let cache_read = token_field(cache, &["read"])
        .saturating_add(token_field(tokens, &["cacheRead", "cache_read"]));
    let cache_write = token_field(cache, &["write"])
        .saturating_add(token_field(tokens, &["cacheWrite", "cache_write"]));
    // The server normalizes these buckets (cache removed from input,
    // reasoning removed from output), so summing all five reconstructs the
    // full context usage.
    let total = input
        .saturating_add(output)
        .saturating_add(reasoning)
        .saturating_add(cache_read)
        .saturating_add(cache_write)
        .max(token_field(tokens, &["totalTokens", "total_tokens"]));
    let cost = part
        .get("cost")
        .and_then(Value::as_f64)
        .unwrap_or(0.0)
        .max(0.0);
    Some(NeoismAgentUsage {
        input,
        output,
        reasoning,
        cache_read,
        cache_write,
        total,
        cost_micros: (cost * 1_000_000.0).round().clamp(0.0, u64::MAX as f64) as u64,
        context_limit: {
            let limit = token_field(tokens, &["contextLimit", "context_limit"]);
            (limit > 0).then_some(limit)
        },
    })
}

fn token_field(value: &Value, keys: &[&str]) -> u64 {
    keys.iter()
        .find_map(|key| value.get(*key).and_then(Value::as_u64))
        .unwrap_or(0)
}

fn format_cost_micros(micros: u64) -> String {
    let dollars = micros as f64 / 1_000_000.0;
    if dollars < 0.01 {
        format!("${dollars:.6}")
    } else {
        format!("${dollars:.4}")
    }
}

const TOOL_TITLE_TARGET_MAX_CHARS: usize = 96;

fn task_tool_title(state: &Value, part_metadata: Option<&Value>) -> String {
    let input = state.get("input").unwrap_or(&Value::Null);
    let requested = input
        .get("task_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|id| !id.is_empty());
    let resolved = resolved_task_session_id(state, part_metadata);
    // Before resolution the input is provisional. A nonexistent requested ID
    // can fall back to a new child: authoritative metadata/output must win.
    let continuation =
        requested.is_some_and(|id| resolved.is_none_or(|child| child == id));
    let name = if continuation { "Follow-up" } else { "Task" };
    let agent = [state.get("metadata"), part_metadata]
        .into_iter()
        .flatten()
        .find_map(|metadata| metadata.get("agent").and_then(Value::as_str))
        .or_else(|| input.get("subagent_type").and_then(Value::as_str))
        .map(str::trim)
        .filter(|agent| !agent.is_empty());
    let description = input
        .get("description")
        .and_then(Value::as_str)
        .filter(|description| !description.trim().is_empty())
        .or_else(|| state.get("title").and_then(Value::as_str))
        .filter(|description| !description.trim().is_empty());
    let target = match (agent, description) {
        (Some(agent), Some(description)) => format!("@{agent} · {description}"),
        (Some(agent), None) => format!("@{agent}"),
        (None, Some(description)) => description.to_owned(),
        (None, None) => return name.to_owned(),
    };
    format!(
        "{name}({})",
        truncate_line(&target, TOOL_TITLE_TARGET_MAX_CHARS)
    )
}

// Identity fields only: never inspect arguments, prose, output, or executable code.
// Bound by Unicode scalar count, not bytes; neutralize whitespace/control spoofing.
fn mcp_identity(value: &str) -> Option<String> {
    let mut result = String::new();
    for (index, ch) in value.trim().chars().enumerate() {
        if index == TOOL_TITLE_TARGET_MAX_CHARS {
            result.push('…');
            break;
        }
        if ch.is_alphanumeric() || matches!(ch, '_' | '-' | '.') {
            result.push(ch);
        } else if ch.is_whitespace()
            || ch.is_control()
            || matches!(ch, '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}')
        {
            result.push('_');
        } else {
            return None;
        }
    }
    (!result.is_empty()).then_some(result)
}

fn mcp_bound_label(label: &str) -> String {
    let mut chars = label.chars();
    let mut bounded: String = chars.by_ref().take(TOOL_TITLE_TARGET_MAX_CHARS).collect();
    if chars.next().is_some() {
        bounded.push('…');
    }
    bounded
}

// Universal identifier humanization; no service/brand or semantic lookup table.
fn mcp_words(identity: &str) -> Vec<String> {
    let chars: Vec<char> = identity.chars().collect();
    let mut spaced = String::new();
    for (i, &ch) in chars.iter().enumerate() {
        if matches!(ch, '_' | '-' | '.') {
            spaced.push(' ');
        } else {
            if i > 0
                && ch.is_uppercase()
                && (chars[i - 1].is_lowercase()
                    || chars[i - 1].is_numeric()
                    || (chars[i - 1].is_uppercase()
                        && chars.get(i + 1).is_some_and(|next| next.is_lowercase())))
            {
                spaced.push(' ');
            }
            spaced.push(ch);
        }
    }
    spaced
        .split_whitespace()
        .map(|word| {
            let lower = word.to_lowercase();
            let mut chars = lower.chars();
            match chars.next() {
                Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
                None => String::new(),
            }
        })
        .collect()
}

fn mcp_label(client: &str, tool: &str) -> Option<String> {
    let service = mcp_words(client);
    let mut words = mcp_words(tool);
    if service.is_empty() || words.is_empty() {
        return None;
    }
    if words.len() >= service.len()
        && words
            .iter()
            .zip(&service)
            .all(|(word, prefix)| word.to_lowercase() == prefix.to_lowercase())
    {
        words.drain(..service.len());
    }
    Some(mcp_bound_label(
        &service
            .into_iter()
            .chain(words)
            .collect::<Vec<_>>()
            .join(" "),
    ))
}

fn mcp_runtime_identity(runtime: &str) -> Option<(String, String)> {
    let (client, tool) = runtime.strip_prefix("mcp__")?.split_once("__")?;
    Some((mcp_identity(client)?, mcp_identity(tool)?))
}

fn mcp_call_identity(target: &str) -> Option<(String, String)> {
    if target.starts_with("mcp__") {
        return mcp_runtime_identity(target);
    }
    let (client, tool) = target.split_once('.')?;
    Some((mcp_identity(client)?, mcp_identity(tool)?))
}

fn mcp_discovery_title(namespace: Option<&str>) -> String {
    namespace
        .and_then(mcp_identity)
        .map(|namespace| mcp_words(&namespace))
        .filter(|words| !words.is_empty())
        .map(|words| mcp_bound_label(&format!("Find {} Tools", words.join(" "))))
        .unwrap_or_else(|| "Find Tools".to_owned())
}

/// Server keys are routing identity, never the humanized/sanitized title.
fn mcp_server_key(value: &str) -> Option<&str> {
    (!value.is_empty() && value.len() <= 512 && value.trim() == value
        && !value.chars().any(|c| c.is_control() || matches!(c, '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}')))
        .then_some(value)
}

fn mcp_target_server(target: &str) -> Option<&str> {
    let (server, tool) = if let Some(runtime) = target.strip_prefix("mcp__") {
        runtime.split_once("__")?
    } else {
        target.split_once('.')?
    };
    mcp_server_key(tool)?;
    mcp_server_key(server)
}

pub(super) fn mcp_tool_presentation(
    tool: &str, state: &Value, metadata: Option<&Value>,
) -> Option<super::mcp_icon::McpToolPresentation> {
    use super::mcp_icon::McpToolPresentation;
    for mcp in [state.get("metadata").and_then(|m| m.get("mcp")),
        metadata.and_then(|m| m.get("toolResult")).and_then(|m| m.get("mcp"))].into_iter().flatten() {
        let server = mcp["client"].as_str().and_then(mcp_server_key)
            .or_else(|| mcp["runtimeId"].as_str().and_then(mcp_target_server));
        if let Some(server) = server {
            return Some(McpToolPresentation::new(Some(server.into()), &mcp["presentation"]));
        }
    }
    let input = &state["input"];
    if tool == "execute" {
        let server = match input["action"].as_str() {
            Some("call") => input["tool"].as_str().and_then(mcp_target_server),
            Some("search") => input["namespace"].as_str().and_then(mcp_server_key),
            _ => None,
        };
        return Some(McpToolPresentation::new(server.map(str::to_owned), &Value::Null));
    }
    tool.starts_with("mcp__").then(|| McpToolPresentation::new(
        mcp_target_server(tool).map(str::to_owned), &Value::Null))
}

fn mcp_tool_title(
    tool: &str,
    state: &Value,
    part_metadata: Option<&Value>,
) -> Option<String> {
    let error_mcp = part_metadata
        .and_then(|metadata| metadata.get("toolResult"))
        .and_then(|result| result.get("mcp"));
    for mcp in [
        state
            .get("metadata")
            .and_then(|metadata| metadata.get("mcp")),
        error_mcp,
    ]
    .into_iter()
    .flatten()
    {
        let identity = mcp
            .get("client")
            .and_then(Value::as_str)
            .and_then(mcp_identity)
            .zip(
                mcp.get("tool")
                    .and_then(Value::as_str)
                    .and_then(mcp_identity),
            );
        let title = identity
            .and_then(|(client, tool)| mcp_label(&client, &tool))
            .or_else(|| {
                mcp.get("runtimeId")
                    .and_then(Value::as_str)
                    .and_then(mcp_runtime_identity)
                    .and_then(|(client, tool)| mcp_label(&client, &tool))
            });
        if title.is_some() {
            return title;
        }
    }
    let input = state.get("input").unwrap_or(&Value::Null);
    if tool == "execute" {
        return Some(match input.get("action").and_then(Value::as_str) {
            Some("call") => input
                .get("tool")
                .and_then(Value::as_str)
                .and_then(mcp_call_identity)
                .and_then(|(client, tool)| mcp_label(&client, &tool))
                .unwrap_or_else(|| "Execute".to_owned()),
            Some("search") => {
                mcp_discovery_title(input.get("namespace").and_then(Value::as_str))
            }
            _ => "Execute".to_owned(),
        });
    }
    if tool.starts_with("mcp__") {
        return Some(
            mcp_runtime_identity(tool)
                .and_then(|(client, tool)| mcp_label(&client, &tool))
                .unwrap_or_else(|| "Execute".to_owned()),
        );
    }
    None
}

fn tool_title(tool: &str, state: &Value) -> String {
    if let Some(title) = mcp_tool_title(tool, state, None) {
        return title;
    }
    if tool == "task" {
        return task_tool_title(state, None);
    }
    let name = tool_name(tool);
    let input = state.get("input").unwrap_or(&Value::Null);
    let path = input
        .get("path")
        .or_else(|| input.get("filePath"))
        .or_else(|| input.get("file_path"))
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty());
    if let Some(path) = path {
        // Read activity is presented as a file-list accordion. Keep the full
        // identity so files with the same basename are not accidentally merged.
        if matches!(tool.to_ascii_lowercase().as_str(), "read" | "read_file" | "readfile" | "view" | "cat") {
            return format!("{name}({path})");
        }
        return format!(
            "{name}({})",
            truncate_line(&short_path(path), TOOL_TITLE_TARGET_MAX_CHARS)
        );
    }

    // A shell command is not a filesystem path. Passing it through
    // `short_path` made every slash a path separator and retained an enormous
    // tail after the final two slashes. Multiline commands could consequently
    // consume the four-row title cap and make the body look vertically cut
    // off. Keep the useful `Bash(command)` label, but normalize
    // it to a bounded single-line preview.
    let inline_target = input
        .get("command")
        .or_else(|| input.get("pattern"))
        .or_else(|| input.get("q"))
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty());
    inline_target
        .map(|target| {
            format!(
                "{name}({})",
                truncate_line(target, TOOL_TITLE_TARGET_MAX_CHARS)
            )
        })
        .unwrap_or(name)
}

fn tool_body(
    tool: &str,
    status: &str,
    state: &Value,
    todos: &[NeoismAgentTodo],
) -> String {
    if status == "completed" {
        if is_todo_tool(tool) {
            if todos.is_empty() {
                return "todos updated".to_string();
            }
            return todos
                .iter()
                .map(|todo| format!("{} {}", todo_marker(&todo.status), todo.content))
                .collect::<Vec<_>>()
                .join("\n");
        }
        let title = state
            .get("title")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        let output = state
            .get("output")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        if !title.is_empty() {
            return title.to_string();
        }
        return summarize_tool_output(tool, output);
    }
    if status == "error" {
        return state
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or("tool failed")
            .trim()
            .to_string();
    }
    state
        .get("input")
        .and_then(tool_input_summary)
        .or_else(|| {
            state
                .get("input")
                .and_then(|input| serde_json::to_string(input).ok())
                .map(|input| truncate_line(&input, 160))
        })
        .unwrap_or_default()
}

fn raw_tool_body(
    tool: &str,
    status: &str,
    state: &Value,
    todos: &[NeoismAgentTodo],
) -> String {
    if status == "completed" {
        if is_todo_tool(tool) {
            if todos.is_empty() {
                return "todos updated".to_string();
            }
            return todos
                .iter()
                .map(|todo| format!("{} {}", todo_marker(&todo.status), todo.content))
                .collect::<Vec<_>>()
                .join("\n");
        }
        let title = state
            .get("title")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        let output = state
            .get("output")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        if !title.is_empty() && !output.is_empty() {
            return format!("{title}\n{output}");
        }
        return if !title.is_empty() {
            title.to_string()
        } else {
            output.to_string()
        };
    }
    if status == "error" {
        return state
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or("tool failed")
            .trim()
            .to_string();
    }
    state
        .get("input")
        .and_then(|input| serde_json::to_string_pretty(input).ok())
        .unwrap_or_default()
}

fn summarize_tool_output(tool: &str, output: &str) -> String {
    if output.trim().is_empty() {
        return "completed".to_string();
    }
    let line_count = output.lines().count().max(1);
    let lower = tool.to_ascii_lowercase();
    if lower.contains("read") || lower.contains("grep") || lower.contains("glob") {
        return if line_count == 1 {
            "1 line".to_string()
        } else {
            format!("{line_count} lines")
        };
    }
    let first = output
        .lines()
        .find(|line| !line.trim().is_empty())
        .unwrap_or(output)
        .trim();
    if line_count > 1 {
        format!("{}  (+{} lines)", truncate_line(first, 120), line_count - 1)
    } else {
        truncate_line(first, 160)
    }
}

fn tool_input_summary(input: &Value) -> Option<String> {
    for key in [
        "command",
        "path",
        "filePath",
        "file_path",
        "pattern",
        "query",
        "q",
    ] {
        if let Some(value) = input.get(key).and_then(Value::as_str) {
            let value = value.trim();
            if !value.is_empty() {
                return Some(truncate_line(value, 160));
            }
        }
    }
    None
}

struct UnwrappedToolOutput {
    content: String,
    lang: Option<String>,
    path: Option<String>,
    line_offset: Option<usize>,
}

fn unwrap_tool_output(raw: &str) -> UnwrappedToolOutput {
    let path = extract_tag(raw, "path").map(str::to_string);
    let mut content = extract_tag(raw, "content")
        .map(str::to_string)
        .unwrap_or_else(|| raw.to_string());
    if path.is_some() && content == raw {
        content = strip_tag(&strip_tag(raw, "path"), "type");
    }
    content = content.trim_matches('\n').to_string();
    let mut first_line = None;
    content = content
        .lines()
        .map(|line| strip_line_prefix(line, &mut first_line))
        .collect::<Vec<_>>()
        .join("\n")
        .trim_matches('\n')
        .to_string();
    let lang = path.as_deref().and_then(lang_from_path);
    UnwrappedToolOutput {
        content,
        lang,
        path,
        line_offset: first_line.map(|line| line.saturating_sub(1)),
    }
}

fn extract_tag<'a>(raw: &'a str, tag: &str) -> Option<&'a str> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let start = raw.find(&open)? + open.len();
    let end = raw[start..].find(&close)? + start;
    Some(raw[start..end].trim())
}

fn strip_tag(raw: &str, tag: &str) -> String {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let Some(start) = raw.find(&open) else {
        return raw.to_string();
    };
    let Some(end) = raw[start + open.len()..].find(&close) else {
        return raw.to_string();
    };
    let end = start + open.len() + end + close.len();
    format!("{}{}", &raw[..start], &raw[end..])
}

fn strip_line_prefix(line: &str, first_line: &mut Option<usize>) -> String {
    let trimmed = line.trim_start();
    let Some(colon) = trimmed.find(':') else {
        return line.to_string();
    };
    let prefix = trimmed[..colon].trim_start_matches("Line").trim();
    if prefix.is_empty() || !prefix.chars().all(|ch| ch.is_ascii_digit()) {
        return line.to_string();
    }
    if first_line.is_none() {
        *first_line = prefix.parse::<usize>().ok();
    }
    trimmed[colon + 1..].trim_start().to_string()
}

fn todos_from_state(state: &Value) -> Vec<NeoismAgentTodo> {
    let todos = state
        .get("metadata")
        .and_then(|metadata| metadata.get("todos"))
        .and_then(Value::as_array)
        .or_else(|| {
            state
                .get("input")
                .and_then(|input| input.get("todos"))
                .and_then(Value::as_array)
        });
    todos
        .map(|todos| {
            todos
                .iter()
                .map(|todo| {
                    let status = todo
                        .get("status")
                        .and_then(Value::as_str)
                        .unwrap_or("pending")
                        .replace('-', "_");
                    let status = match status.as_str() {
                        "completed" => "completed",
                        "in_progress" | "active" => "in_progress",
                        _ => "pending",
                    };
                    NeoismAgentTodo {
                        status: status.to_string(),
                        content: todo
                            .get("content")
                            .and_then(Value::as_str)
                            .unwrap_or("(empty)")
                            .trim()
                            .to_string(),
                    }
                })
                .collect()
        })
        .unwrap_or_default()
}

fn todo_marker(status: &str) -> &'static str {
    match status {
        "completed" => "x",
        "in_progress" => ">",
        _ => " ",
    }
}

fn is_todo_tool(tool: &str) -> bool {
    matches!(
        tool.to_ascii_lowercase().as_str(),
        "todowrite" | "todo_write" | "todo"
    )
}

fn is_edit_tool(tool: &str) -> bool {
    let normalized = tool
        .chars()
        .filter(|ch| *ch != '_' && *ch != '-')
        .flat_map(char::to_lowercase)
        .collect::<String>();
    matches!(
        normalized.as_str(),
        "applypatch" | "patch" | "edit" | "write" | "multiedit"
    )
}

fn is_unsettled_edit_tool(tool: &str, status: &str) -> bool {
    let normalized = tool
        .chars()
        .filter(|ch| *ch != '_' && *ch != '-')
        .flat_map(char::to_lowercase)
        .collect::<String>();
    matches!(normalized.as_str(), "applypatch" | "patch")
        && matches!(
            status.trim().to_ascii_lowercase().as_str(),
            "pending" | "running" | "streaming"
        )
}

fn edit_tool_detail(tool: &str, state: &Value) -> Option<String> {
    if !is_edit_tool(tool) {
        return None;
    }
    let input = state.get("input").cloned().unwrap_or(Value::Null);
    let metadata = state.get("metadata").cloned().unwrap_or(Value::Null);
    if input.is_null() && metadata.is_null() {
        return None;
    }
    serde_json::to_string(&json!({
        "neoismToolDetail": "edit",
        "tool": tool,
        "input": input,
        "metadata": metadata,
    }))
    .ok()
}

fn tool_name(tool: &str) -> String {
    if tool.is_empty() {
        return "Tool".to_string();
    }
    if is_todo_tool(tool) {
        return "TodoWrite".to_string();
    }
    tool.split(['_', '-'])
        .filter(|part| !part.is_empty())
        .map(|part| {
            let mut chars = part.chars();
            match chars.next() {
                Some(first) => {
                    format!("{}{}", first.to_ascii_uppercase(), chars.as_str())
                }
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join("")
}

fn infer_lang_from_title(title: &str) -> String {
    let lower = title.to_ascii_lowercase();
    if lower.contains("bash")
        || lower.contains("shell")
        || lower.contains("command")
        || lower.contains("grep")
        || lower.contains("glob")
        || lower.contains("find")
    {
        return "shell".to_string();
    }
    if let Some(path) = title
        .split('(')
        .nth(1)
        .and_then(|rest| rest.split(')').next())
    {
        if let Some(lang) = lang_from_path(path) {
            return lang;
        }
    }
    String::new()
}

fn lang_from_path(path: &str) -> Option<String> {
    let ext = path.rsplit('.').next()?.to_ascii_lowercase();
    let lang = match ext.as_str() {
        "rs" => "rust",
        "ts" => "typescript",
        "tsx" => "tsx",
        "js" | "jsx" | "mjs" | "cjs" => "javascript",
        "py" => "python",
        "go" => "go",
        "lua" => "lua",
        "json" | "jsonc" => "json",
        "toml" => "toml",
        "sql" => "sql",
        "yaml" | "yml" => "yaml",
        "sh" | "bash" => "bash",
        "md" | "markdown" => "markdown",
        _ => return None,
    };
    Some(lang.to_string())
}

fn short_path(path: &str) -> String {
    let parts = path
        .split('/')
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>();
    if parts.len() <= 2 {
        path.to_string()
    } else {
        parts[parts.len() - 2..].join("/")
    }
}

fn truncate_line(value: &str, max_chars: usize) -> String {
    let value = value.replace(['\n', '\r'], " ");
    if value.chars().count() <= max_chars {
        return value;
    }
    let mut out = value.chars().take(max_chars).collect::<String>();
    out.push_str("...");
    out
}
