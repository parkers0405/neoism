use std::collections::HashMap;

use neoism_agent_core::ToolListItem;
use serde_json::Value;

pub(crate) fn tool_allowed_for_session(tool: &str, session: &neoism_agent_core::SessionInfo) -> bool {
    if let Some(tools) = session.extra.get("deviceBuildTools") {
        return matches!(tool, "read"|"glob"|"grep"|"edit"|"write"|"apply_patch")
            && tools.as_array().is_some_and(|items|items.iter().any(|name|name==tool));
    }
    if session.is_neo() {
        // Root sessions delegate to an explicit workspace, not a nested child.
        tool != "task"
    } else {
        !matches!(tool, "neo_task" | "device_build")
    }
}

pub(crate) fn provider_tool_map(tools: &[ToolListItem]) -> HashMap<String, ToolListItem> {
    tools
        .iter()
        .cloned()
        .map(|tool| (tool.id.clone(), tool))
        .collect()
}

pub(crate) fn normalize_provider_tool_name(
    name: &str,
    _input: &Value,
    available: &HashMap<String, ToolListItem>,
) -> Option<String> {
    available.contains_key(name).then(|| name.to_string())
}

pub(crate) fn tool_allowed_for_model(
    tool_id: &str,
    model_id: &str,
    batch_tool: Option<bool>,
) -> bool {
    if use_apply_patch_for_model(model_id, batch_tool) {
        !matches!(tool_id, "edit" | "write")
    } else {
        tool_id != "apply_patch"
    }
}

pub(crate) fn use_apply_patch_for_model(
    model_id: &str,
    batch_tool: Option<bool>,
) -> bool {
    let model_id = model_id.to_ascii_lowercase();
    batch_tool.unwrap_or(true) && is_openai_patch_model(&model_id)
}

fn is_openai_patch_model(model_id: &str) -> bool {
    if model_id.contains("oss") || model_id.contains("gpt-4") {
        return false;
    }
    if model_id == "stub" {
        return false;
    }
    model_id.split('/').any(|part| {
        part.starts_with("gpt-5") || part.starts_with("gpt-6") || part.contains("codex")
    })
}
