//! Narrow workspace subprotocol. The authenticated grant supplies the only
//! directory; the peer cannot select tools, model, caller, or permissions.
use axum::extract::ws::{Message, WebSocket};
use neoism_agent_server::device_build::{Office, Reply, Request, valid_prompt, valid_session};
use serde_json::{Value, json};

use super::{AgentInner, AgentSession, http_get_json, http_post_json, local_bind_target, percent_encode, reply_queue};

pub(crate) async fn serve(mut socket: WebSocket, endpoint: String, root: String, label: String) {
    if local_bind_target(&endpoint).is_none() || socket.send(Message::Text(root.clone())).await.is_err() { return; }
    let Some(Ok(Message::Text(text))) = socket.recv().await else { return };
    let Ok(request) = serde_json::from_str::<Request>(&text) else { return };
    let (tx, _rx) = reply_queue::channel();
    let agent = AgentSession::with_endpoint(None, String::new(), tx, endpoint);
    agent.authorize_as_peer(true, None);
    let reply = dispatch(&agent.inner, &root, &label, request).await.unwrap_or(Reply::Unavailable);
    let _ = socket.send(Message::Text(json!(reply).to_string())).await;
}

fn in_scope(session: &Value, root: &str) -> bool {
    session["directory"] == root && session["agent"] == "build" && session["parentId"].is_null()
}

async fn dispatch(inner: &AgentInner, root: &str, label: &str, request: Request) -> Option<Reply> {
    match request {
        Request::Cabinet { offset } => {
            // Use the same read-only paired projection as Rune. An appointment
            // does not allow the peer to edit, execute or impersonate its chat.
            if !inner.permits_cabinet(false) { return None; }
            let catalog: neoism_protocol::agent::CabinetCatalog = serde_json::from_value(
                http_get_json(inner, "/cabinet").await.ok()?).ok()?;
            if !catalog.enabled { return None; }
            let mut entries = catalog.governors.into_iter().map(|e| (true, e))
                .chain(catalog.items.into_iter().map(|e| (false, e)))
                .filter(|(_, e)| e.directory == root)
                .map(|(governor, e)| Office { session_id: e.session_id, governor, profile: e.minister })
                .filter(Office::valid).collect::<Vec<_>>();
            entries.sort_unstable_by(|a, b| a.session_id.cmp(&b.session_id));
            let mut page = entries.into_iter().skip(offset as usize);
            let offices = page.by_ref().take(12).collect::<Vec<_>>();
            let next = page.next().and_then(|_| offset.checked_add(12));
            Some(Reply::Cabinet { offices, next })
        }
        Request::Start { prompt } if valid_prompt(&prompt) => {
            let path = format!("/v2/sessions?directory={}", percent_encode(root));
            let session = http_post_json(inner, &path, &json!({"agent":"build", "title":"Build from paired Neo"})).await.ok()?;
            let session_id = session["id"].as_str()?.to_owned();
            if !valid_session(&session_id) || !in_scope(&session, root) { return None; }
            let body = json!({
                "agent":"build", "author":label, "delivery":"queue",
                "messageId":format!("msg_device_{session_id}"),
                "parts":[{"type":"text", "text":prompt}]
            });
            let path = format!("/v2/sessions/{session_id}/prompt");
            Some(if http_post_json(inner, &path, &body).await.is_ok() {
                Reply::Accepted { session_id }
            } else {
                Reply::Unconfirmed { session_id }
            })
        }
        Request::Status { session_id } if valid_session(&session_id) => {
            let path = format!("/v2/sessions/{session_id}");
            let session = http_get_json(inner, &path).await.ok()?;
            if !in_scope(&session, root) || session["id"] != session_id { return None; }
            let messages = http_get_json(inner, &format!("{path}/messages?order=asc&limit=1&slim=true")).await.ok()?;
            if messages["items"][0]["info"]["id"] != format!("msg_device_{session_id}") { return None; }
            // Do not forward model text, tool results, provider errors or the status map.
            let statuses = http_get_json(inner, "/v2/sessions/status").await.ok()?;
            match statuses.as_object()?.get(&session_id).map(|s| s["type"].as_str()) {
                Some(Some("created" | "active" | "running" | "busy" | "retry")) => Some(Reply::Running),
                Some(Some("error" | "failed")) => Some(Reply::Failed),
                None | Some(Some("idle")) => Some(Reply::Idle),
                _ => None,
            }
        }
        _ => None,
    }
}