/// Engine formatting returns one `{ language, path, edits }` group per
/// adapter, not a flat TextEdit list. Select one provider, never double-apply.
pub fn formatting_text_edits(groups: &[serde_json::Value]) -> Vec<serde_json::Value> {
    groups
        .iter()
        .find_map(|group| {
            group
                .get("edits")
                .and_then(|v| v.as_array())
                .filter(|edits| !edits.is_empty())
        })
        .cloned()
        .unwrap_or_default()
}