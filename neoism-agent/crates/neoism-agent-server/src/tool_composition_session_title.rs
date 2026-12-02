//! Fixed, local-only composition provider. Never dispatches an ordinary tool.
use neoism_agent_composition::ToolDescriptor;
use neoism_agent_core::{PermissionAction, PermissionRule, SessionInfo};
use serde_json::{json, Value};
use std::sync::LazyLock;

const NAME: &str = "read_session_title";
pub(super) const PATH: &str = "neoism.read_session_title";
const TARGET: &str = "owned_session";
const MAX_TITLE_BYTES: usize = 1024;

pub(super) static INPUT_SCHEMA: LazyLock<Value> = LazyLock::new(|| json!({
    "type": "object", "properties": {}, "additionalProperties": false
}));

pub(super) fn descriptor() -> ToolDescriptor {
    ToolDescriptor {
        path: PATH.into(),
        description: "In backgroundSession only, read the owning session's title (at most 1024 UTF-8 bytes). Takes an empty object; requires the exact read_session_title / owned_session grant.".into(),
        signature: format!("{PATH}(input: {{}}): Promise<{{ title: string; output: string; metadata: null; isError: boolean }}>"),
    }
}

pub(super) fn explicitly_allowed(rules: &[PermissionRule]) -> bool {
    let rule = crate::permission::evaluate(NAME, TARGET, rules);
    rule.permission == NAME && rule.pattern == TARGET && rule.action == PermissionAction::Allow
}

pub(super) fn validate_input(input: &Value) -> Result<(), String> {
    if input.as_object().is_some_and(|object| object.is_empty()) {
        Ok(())
    } else {
        Err("read_session_title requires an empty object".into())
    }
}

/// Takes the same session row that passed current authority validation. No
/// selectable session, arbitrary field, file path, hook, or plugin is involved.
pub(super) fn output(session: &SessionInfo) -> Value {
    let end = session.title.floor_char_boundary(MAX_TITLE_BYTES);
    json!({"title": "Session title", "output": &session.title[..end], "metadata": null, "isError": false})
}