use serde_json::Value;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SubagentTaskStatus {
    pub session_id: String,
    pub status: String,
    pub started_at: Option<u64>,
    pub title: Option<String>,
    pub agent: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SubagentPartActivity {
    pub status: String,
    pub current_tool: Option<String>,
    pub started_at: Option<u64>,
}

/// Queue snapshots include compact control entries in count/preview. Accept the
/// optional pending bit as a fallback for snapshots without a visible entry.
pub fn queue_snapshot_fields(queue: &Value) -> (usize, Option<String>) {
    let pending = queue.get("compactionQueued").and_then(Value::as_bool) == Some(true);
    let count = queue.get("count").and_then(Value::as_u64).unwrap_or(0) as usize;
    let preview = queue
        .get("preview")
        .and_then(Value::as_str)
        .map(str::to_string)
        .or_else(|| pending.then(|| "Compaction queued".to_string()));
    (count.max(usize::from(pending)), preview)
}

pub fn task_status_from_parent_part(part: &Value) -> Option<SubagentTaskStatus> {
    if part.get("type").and_then(Value::as_str) != Some("tool")
        || part.get("tool").and_then(Value::as_str) != Some("task")
    {
        return None;
    }
    let state = part.get("state").unwrap_or(&Value::Null);
    let metadata = part
        .get("metadata")
        .or_else(|| state.get("metadata"))
        .unwrap_or(&Value::Null);
    let output = state.get("output").and_then(Value::as_str).unwrap_or("");
    let session_id = metadata
        .get("sessionId")
        .or_else(|| metadata.get("sessionID"))
        .and_then(Value::as_str)
        .map(str::to_string)
        .or_else(|| task_id_from_output(output))?;
    let background = metadata
        .get("background")
        .and_then(Value::as_bool)
        .or_else(|| {
            state
                .get("input")
                .and_then(|input| input.get("background"))
                .and_then(Value::as_bool)
        })
        .unwrap_or(false);
    let runtime_status = metadata
        .get("status")
        .and_then(Value::as_str)
        .or_else(|| task_status_from_output(output));
    // A background task tool completes as soon as it has LAUNCHED the child;
    // that does not mean the child completed. Its metadata/output lifecycle
    // remains authoritative until child session.status/subtask.completed
    // reports the real terminal transition. Foreground tasks are different:
    // their tool call stays open for the child's lifetime, so a terminal tool
    // state is authoritative and may override stale runtime metadata.
    let tool_state_status = state
        .get("status")
        .and_then(Value::as_str)
        .map(normalize_subagent_status);
    let status = match (background, runtime_status, tool_state_status) {
        (true, Some(status), _) => status.to_string(),
        (_, _, Some(status @ ("completed" | "error"))) => status.to_string(),
        (_, Some(status), _) => status.to_string(),
        _ => "active".to_string(),
    };
    Some(SubagentTaskStatus {
        session_id,
        status: normalize_subagent_status(&status).to_string(),
        started_at: state
            .get("time")
            .and_then(|time| time.get("start"))
            .and_then(Value::as_u64),
        title: state
            .get("title")
            .and_then(Value::as_str)
            .map(str::to_string),
        agent: metadata
            .get("agent")
            .and_then(Value::as_str)
            .map(str::to_string),
    })
}

pub fn subagent_activity_from_part(part: &Value) -> Option<SubagentPartActivity> {
    let kind = part.get("type").and_then(Value::as_str).unwrap_or_default();
    match kind {
        "tool" => {
            let state = part.get("state").unwrap_or(&Value::Null);
            let status = state
                .get("status")
                .and_then(Value::as_str)
                .map(normalize_subagent_status)
                .unwrap_or("active");
            let tool = part.get("tool").and_then(Value::as_str).unwrap_or("tool");
            let title = state
                .get("title")
                .and_then(Value::as_str)
                .filter(|title| !title.trim().is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| tool.to_string());
            Some(SubagentPartActivity {
                status: status.to_string(),
                current_tool: Some(title),
                started_at: state
                    .get("time")
                    .and_then(|time| time.get("start"))
                    .and_then(Value::as_u64),
            })
        }
        "reasoning" => Some(SubagentPartActivity {
            status: "active".to_string(),
            current_tool: Some("thinking".to_string()),
            started_at: part
                .get("time")
                .and_then(|time| time.get("start"))
                .and_then(Value::as_u64),
        }),
        "text" => Some(SubagentPartActivity {
            status: "active".to_string(),
            current_tool: Some("responding".to_string()),
            started_at: part
                .get("time")
                .and_then(|time| time.get("start"))
                .and_then(Value::as_u64),
        }),
        _ => None,
    }
}

pub fn normalize_subagent_status(status: &str) -> &str {
    match status {
        "completed" | "idle" => "completed",
        "error" | "stopped" => "error",
        "blocked" | "retry" => "blocked",
        "running" | "pending" | "busy" | "active" => "active",
        _ => "active",
    }
}

pub fn task_id_from_output(output: &str) -> Option<String> {
    output.lines().find_map(|line| {
        line.trim()
            .strip_prefix("task_id:")
            .and_then(|rest| rest.split_whitespace().next())
            .map(str::to_string)
    })
}

pub fn task_status_from_output(output: &str) -> Option<&str> {
    output.lines().find_map(|line| {
        line.trim()
            .strip_prefix("status:")
            .map(str::trim)
            .filter(|status| !status.is_empty())
    })
}

pub fn event_part_id(properties: &Value) -> Option<&str> {
    properties
        .get("partID")
        .or_else(|| properties.get("partId"))
        .or_else(|| properties.get("part_id"))
        .and_then(Value::as_str)
}

pub fn event_message_id(properties: &Value) -> Option<&str> {
    properties
        .get("messageID")
        .or_else(|| properties.get("messageId"))
        .or_else(|| properties.get("message_id"))
        .and_then(Value::as_str)
}

pub fn event_part_kind(properties: &Value) -> Option<&str> {
    properties
        .get("partType")
        .or_else(|| properties.get("partKind"))
        .or_else(|| properties.get("kind"))
        .or_else(|| properties.get("type"))
        .and_then(Value::as_str)
}