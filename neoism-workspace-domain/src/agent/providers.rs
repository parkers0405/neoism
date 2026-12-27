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
