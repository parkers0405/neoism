use super::*;

// Daemon settings are already merged by the agent's config source.
pub(super) fn apply_preferences(_: &AgentInner, _: &Option<String>, _: &mut Value) {}

pub(crate) async fn handle_set_input_help_visible(inner: Arc<AgentInner>, visible: bool) {
    if let Err(error) =
        neoism_backend::config::write_setting("agent.input-hints", Value::Bool(visible))
    {
        emit_error(
            &inner.tx,
            format!("failed to persist agent input hints: {error}"),
        );
    }
}

pub(crate) async fn handle_set_sidebar_visible(inner: Arc<AgentInner>, visible: bool) {
    if let Err(error) =
        neoism_backend::config::write_setting("agent.sidebar", Value::Bool(visible))
    {
        emit_error(
            &inner.tx,
            format!("failed to persist agent sidebar preference: {error}"),
        );
    }
}

pub(crate) async fn handle_persist_config_choice(
    inner: Arc<AgentInner>,
    directory: Option<String>,
    model: Option<String>,
    thinking: Option<String>,
) {
    let path = match directory {
        Some(dir) => format!("/v2/config?directory={}", percent_encode(&dir)),
        None => "/v2/config".to_string(),
    };
    let Ok(current) = http_get_json(&inner, &path).await else {
        return;
    };
    for (key, value) in [("agent.model", model), ("agent.variant", thinking)] {
        let Some(value) = value.filter(|value| !value.trim().is_empty()) else {
            continue;
        };
        let already_set = match key {
            "agent.model" => current
                .get("model")
                .and_then(Value::as_str)
                .is_some_and(|value| !value.trim().is_empty()),
            _ => current
                .get("variant")
                .and_then(Value::as_str)
                .is_some_and(|value| !value.trim().is_empty()),
        };
        if already_set {
            continue;
        }
        if let Err(error) =
            neoism_backend::config::write_setting_if_absent(key, Value::String(value))
        {
            emit_error(
                &inner.tx,
                format!("failed to persist first-run agent preference {key}: {error}"),
            );
        }
    }
}