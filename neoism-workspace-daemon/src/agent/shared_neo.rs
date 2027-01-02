//! The authenticated personal socket resolves only its own host. Never forward
//! a client's token or follow a redirect to another machine on its behalf.

use super::{http, AgentInner, AgentServerMessage as Reply};
use serde_json::{json, Value};
use std::{sync::Arc, time::Duration};

pub(super) fn pending(request_id: u64) -> Reply {
    Reply::NeoResolved { request_id, status: "pending".into(), session_id: None }
}

fn session(id: &str) -> bool {
    id.starts_with("ses_") && (5..=128).contains(&id.len())
        && id.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

pub(super) async fn resolve(inner: Arc<AgentInner>, request_id: u64, expected: Option<String>) {
    // Old agents don't support a read-only probe. In particular, never fall
    // back to OpenNeo, even if the owner timed out during confirmation.
    let result = tokio::time::timeout(Duration::from_secs(30), async {
        if expected.as_deref().is_some_and(|s| !s.is_empty() && !session(s)) { return None; }
        let response = http::post_json_response(&inner, "/v2/neo/resolve", &json!({"expected":expected})).await.ok()?;
        if !response.status().is_success() { return None; }
        let body = response.json::<Value>().await.ok()?;
        let status = body["status"].as_str()?;
        let session_id = match (expected.as_deref(), status, body.get("session_id")?) {
            (None, "empty", Value::Null) => None,
            (None, "existing" | "primary" | "moved", Value::String(id)) if session(id) => Some(id.clone()),
            (Some(pin), "moved", Value::String(id)) if session(id) && pin == id => Some(id.clone()),
            (Some(pin), "ready", Value::String(id)) if session(id) && (pin.is_empty() || pin == id) => Some(id.clone()),
            _ => return None,
        };
        Some(Reply::NeoResolved { request_id, status: status.into(), session_id })
    }).await;
    let _ = inner.tx.send(result.ok().flatten().unwrap_or_else(|| pending(request_id)));
}

pub(super) async fn handoff(inner: Arc<AgentInner>, request_id: u64, id: String, op: String, source: String, grant: String) {
    let result = tokio::time::timeout(Duration::from_secs(25), async {
        if !session(&id) || source.len() > 160 || !matches!(op.as_str(), "history" | "pull" | "relay" | "replicate" | "saved" | "checkpoint" | "release") { return None; }
        let data = json!({"expected":id,"handoff":{"op":op,"source":source,"grant":grant}});
        let body = http::http_post_json(&inner, "/v2/neo/resolve", &data).await.ok()?;
        let status = body["status"].as_str()?;
        match (op.as_str(), status) {
            ("history" | "checkpoint", "checkpoint") | ("saved", "copied") if body["session_id"] == id => {
                let snapshot = body.get("snapshot")?.clone();
                Some(Reply::NeoCheckpoint { request_id, snapshot })
            }
            ("pull" | "relay" | "replicate", "ready") | ("replicate", "copied") | ("release", "released") if body["session_id"] == id =>
                Some(Reply::NeoResolved { request_id, status: status.into(), session_id: Some(id) }),
            ("release", "superseded") | (_, "busy") => Some(Reply::NeoResolved { request_id, status: status.into(), session_id: None }),
            _ => None,
        }
    }).await;
    let _ = inner.tx.send(result.ok().flatten().unwrap_or_else(|| pending(request_id)));
}