//! Rank only the current authorized appointment metadata, never message history.
use neoism_agent_service_api::CabinetEntry;
use serde_json::{Value, json};

pub(super) fn page(items: Vec<CabinetEntry>, input: &Value, limit: usize, out: &mut Value, scope: &str) -> Result<(), String> {
    use sha2::{Digest, Sha256};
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
    let token = |item: &CabinetEntry| format!("{:x}", Sha256::digest(json!([scope,query,input["directory"],item.session_id]).to_string()));
    let start = match input.get("cabinet_after") {
        None => 0,
        Some(cursor) => matches.iter().position(|(_, item)| cursor == &token(item))
            .ok_or("Cabinet cursor expired; restart this search")? + 1,
    };
    let page: Vec<_> = matches.iter().skip(start).take(limit).map(|(_, item)| item).collect();
    if start + page.len() < matches.len() {
        out["cabinet_next"] = json!(page.last().map(|item| token(item)));
    }
    out["cabinet"] = json!(page);
    Ok(())
}
