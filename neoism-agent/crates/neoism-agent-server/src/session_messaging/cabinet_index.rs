//! Rank only the current authorized appointment metadata, never message history.
use super::{AppState, SessionInfo};
use neoism_agent_service_api::CabinetEntry;
use serde_json::{Value, json};

pub(super) fn page(items: Vec<CabinetEntry>, input: &Value, limit: usize, out: &mut Value) -> Result<(), String> {
    let query = match input.get("cabinet_query") {
        None => String::new(),
        Some(Value::String(s)) if s.len() <= 512 => s.trim().to_lowercase(),
        _ => return Err("cabinet_query must be at most 512 bytes".into()),
    };
    let terms = query.split(|c: char| !c.is_alphanumeric())
        .filter(|t| !matches!(*t, "" | "the" | "a" | "an" | "for" | "in" | "and" | "to" | "please" | "with"))
        .collect::<std::collections::BTreeSet<_>>();
    let mut matches = Vec::new();
    for item in items {
        let name = item.minister.name.to_lowercase();
        let role = item.minister.responsibility.to_lowercase();
        let project = item.directory.to_lowercase();
        let mut score = 0;
        if !query.is_empty() {
            if name == query { score += 1000; }
            if project == query { score += 500; }
            for term in &terms {
                let hit = |field: &str| field.split(|c: char| !c.is_alphanumeric())
                    .any(|word| word == *term || (term.len() >= 4 && word.starts_with(term)));
                if hit(&name) { score += 8; }
                if hit(&role) { score += 5; }
                if hit(&project) { score += 2; }
            }
            if score == 0 { continue; }
        }
        matches.push((score, item));
    }
    matches.sort_unstable_by(|(a,x),(b,y)| b.cmp(a).then_with(|| x.session_id.cmp(&y.session_id)));
    let start = match input.get("cabinet_after") {
        None => 0,
        Some(cursor) => matches.iter().position(|(_, item)| Some(item.session_id.as_str()) == cursor.as_str())
            .ok_or("Cabinet cursor expired; restart this search")? + 1,
    };
    let page: Vec<_> = matches.iter().skip(start).take(limit).map(|(_, item)| item).collect();
    if start + page.len() < matches.len() {
        out["cabinet_next"] = json!(page.last().map(|item| &item.session_id));
    }
    out["cabinet"] = json!(page);
    Ok(())
}

/// Existing authorization is mandatory before this additional scope check. A stale
/// Minister reference cannot silently turn into an ordinary Build delegation.
pub(super) async fn check_assignment(state: &AppState, neo: &SessionInfo, target: &SessionInfo, directory: Option<&Value>) -> Result<(), String> {
    let roster = state.inner.store.cabinet(Some(neo), Some(&target.directory)).await.map_err(|e| e.to_string())?;
    let appointed = roster.items.iter().any(|item| item.session_id == target.id.as_str());
    match directory {
        Some(Value::String(path)) if appointed && *path == target.directory => Ok(()),
        None if !appointed => Ok(()),
        _ => Err("Minister assignment requires a current appointment and its exact directory; refresh the Cabinet".into()),
    }
}