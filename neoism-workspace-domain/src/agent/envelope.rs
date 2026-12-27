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
