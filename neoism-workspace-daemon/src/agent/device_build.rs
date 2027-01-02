//! Narrow workspace subprotocol. The authenticated grant supplies the only
//! directory; the peer cannot select tools, model, caller, or permissions.
use axum::extract::ws::{Message, WebSocket};
use neoism_agent_server::device_build::{Envelope, Office, Reply, Request};
use serde_json::json;

use super::{http_get_json, local_bind_target, reply_queue, AgentInner, AgentSession};

pub(crate) async fn serve(mut socket: WebSocket, endpoint: String, root: String, label: String, peer: String) {
    if local_bind_target(&endpoint).is_none() || socket.send(Message::Text(root.clone())).await.is_err() {
        return;
    }
    let Some(Ok(Message::Text(text))) = socket.recv().await else {
        return;
    };
    let Ok(request) = serde_json::from_str::<Request>(&text) else {
        return;
    };
    let (tx, _rx) = reply_queue::channel();
    let agent = AgentSession::with_endpoint(None, String::new(), tx, endpoint.clone());
    agent.authorize_as_peer(true, None);
    let reply = dispatch(
        &agent.inner,
        &endpoint,
        Envelope {
            root,
            peer,
            label,
            request,
        },
    )
    .await
    .unwrap_or(Reply::Unavailable);
    let _ = socket.send(Message::Text(json!(reply).to_string())).await;
}

async fn dispatch(inner: &AgentInner, endpoint: &str, env: Envelope) -> Option<Reply> {
    let root = &env.root;
    match env.request {
        Request::Cabinet { offset } => {
            // Use the same read-only paired projection as Rune. An appointment
            // does not allow the peer to edit, execute or impersonate its chat.
            if !inner.permits_cabinet(false) {
                return None;
            }
            let catalog: neoism_protocol::agent::CabinetCatalog =
                serde_json::from_value(http_get_json(inner, "/cabinet").await.ok()?).ok()?;
            if !catalog.enabled {
                return None;
            }
            let mut entries = catalog
                .governors
                .into_iter()
                .map(|e| (true, e))
                .chain(catalog.items.into_iter().map(|e| (false, e)))
                .filter(|(_, e)| &e.directory == root)
                .map(|(governor, e)| Office {
                    session_id: e.session_id,
                    governor,
                    profile: e.minister,
                })
                .filter(Office::valid)
                .collect::<Vec<_>>();
            entries.sort_unstable_by(|a, b| a.session_id.cmp(&b.session_id));
            let mut page = entries.into_iter().skip(offset as usize);
            let offices = page.by_ref().take(12).collect::<Vec<_>>();
            let next = page.next().and_then(|_| offset.checked_add(12));
            Some(Reply::Cabinet { offices, next })
        }
        _ => {
            let (host, port) = local_bind_target(endpoint)?;
            let addr = std::net::SocketAddr::new(host.parse().ok()?, port);
            let http = reqwest::Client::builder()
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .timeout(std::time::Duration::from_secs(28))
                .build()
                .ok()?;
            let auth = crate::server::mint_system_agent_credential().ok()?;
            let response = http
                .post(format!("http://{addr}/v2/device-jobs"))
                .bearer_auth(auth)
                .json(&env)
                .send()
                .await
                .ok()?;
            if !response.status().is_success() || response.content_length()? > 32768 {
                return None;
            }
            response.json().await.ok()
        }
    }
}
