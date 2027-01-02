//! One Build per authenticated workspace socket. No daemon discovery, redirects,
//! local task fallback, or retries past the first possible write of a prompt.
use std::{net::{IpAddr, SocketAddr}, time::Duration};

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use futures::{SinkExt, StreamExt, stream};
use neoism_agent_core::{Id, PermissionRule};
use neoism_agent_service_api::server_registry::{ConfigGroup, config_directory};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::{net::TcpStream, time::timeout};
use tokio_rustls::{TlsConnector, client::TlsStream, rustls};
use tokio_tungstenite::{WebSocketStream, tungstenite::{Message, client::IntoClientRequest, protocol::WebSocketConfig}};

use crate::{session_messaging::desktop_neo_turn, state::AppState, tool::ToolExecutionResult, tool_runtime::ensure_tool_permission};

pub const PROTOCOL: &str = "neoism.device-build.v1";
const UNAVAILABLE: &str = "Paired workspace unavailable or not authorized";
const UNKNOWN: &str = "Delivery unknown; inspect the host chat before retrying";

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum Action {
    List {},
    Cabinet { target: String, #[serde(default)] offset: u32 },
    Start { target: String, prompt: String },
    Status { target: String, session_id: String },
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum Request {
    Cabinet { offset: u32 },
    Start { prompt: String },
    Status { session_id: String },
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "state", deny_unknown_fields)]
pub enum Reply {
    Cabinet { offices: Vec<Office>, next: Option<u32> },
    Accepted { session_id: String },
    Unconfirmed { session_id: String },
    Running,
    Idle,
    Failed,
    Unavailable,
}

// Remote titles are discovery metadata, not local session IDs or authority.
// The workspace comes from the authenticated socket, never from a chat label.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Office {
    pub session_id: String,
    pub governor: bool,
    pub profile: neoism_agent_service_api::Minister,
}

impl Office {
    pub fn valid(&self) -> bool { valid_session(&self.session_id) && self.profile.valid() }
}

pub fn valid_session(id: &str) -> bool {
    id.starts_with("ses_") && (5..=128).contains(&id.len())
        && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

pub fn valid_prompt(text: &str) -> bool {
    !text.trim().is_empty() && text.len() <= 16 * 1024 && !text.contains('\0')
}

#[derive(Deserialize)]
struct Saved {
    name: String,
    endpoint: String,
    token: String,
    workspace_root: Option<String>,
}

struct Device {
    target: String,
    name: String,
    workspace: String,
    addr: SocketAddr,
    ca: Vec<u8>,
    token: String,
}

fn paired(saved: Saved) -> Option<Device> {
    let workspace = saved.workspace_root?;
    let url = url::Url::parse(&saved.endpoint).ok()?;
    if url.scheme() != "wss" || url.path() != "/mobile-device/workspace" || url.query().is_some()
        || !url.username().is_empty() || url.password().is_some() || url.as_str() != saved.endpoint
        || workspace.is_empty() || workspace.chars().any(char::is_control)
        || saved.name.len() > 128 || saved.name.chars().any(char::is_control)
        || saved.token.len() != 47 || !saved.token.starts_with("ndm_") { return None; }
    let ip = match url.host()? {
        url::Host::Ipv4(v) if matches!(v.octets(), [100, 64..=127, _, _]) => IpAddr::V4(v),
        url::Host::Ipv6(v) if v.segments()[..3] == [0xfd7a, 0x115c, 0xa1e0] => IpAddr::V6(v),
        _ => return None,
    };
    let addr = SocketAddr::new(ip, url.port_or_known_default()?);
    let pin = url.fragment().filter(|v| !v.is_empty() && v.len() <= 1400)?;
    let ca = URL_SAFE_NO_PAD.decode(pin).ok()?;
    // Public selector, not a host ID or credential. A re-pair invalidates old handles.
    let digest = Sha256::new().chain_update(b"neoism/device-build/v1\0").chain_update(&saved.token)
        .chain_update(saved.endpoint).chain_update([0]).chain_update(&workspace).finalize();
    let target = format!("device_{}", URL_SAFE_NO_PAD.encode(&digest[..16]));
    Some(Device { target, name: saved.name, workspace, addr, ca, token: saved.token })
}

async fn devices() -> Result<Vec<Device>, &'static str> {
    tokio::task::spawn_blocking(|| {
        let root = config_directory();
        let config = std::fs::read(root.join("config.json")).ok()
            .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok());
        if !config.is_some_and(|c| c["agent"]["all-devices"] == true) { return Err("All Devices is off"); }
        let path = ConfigGroup::Devices.directory(&root).join("mobile-devices.json");
        let data = match std::fs::read(path) {
            Ok(data) => data,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(vec![]),
            Err(_) => return Err(UNAVAILABLE),
        };
        let saved: Vec<Saved> = serde_json::from_slice(&data).map_err(|_| UNAVAILABLE)?;
        let mut devices: Vec<_> = saved.into_iter().filter_map(paired).collect();
        let mut counts = std::collections::HashMap::new();
        for device in &devices { *counts.entry(device.addr).or_insert(0) += 1; }
        devices.retain(|d| counts[&d.addr] == 1);
        Ok(devices)
    }).await.map_err(|_| UNAVAILABLE)?
}

async fn resolve(target: &str) -> Result<Device, &'static str> {
    let mut matches = devices().await?.into_iter().filter(|d| d.target == target);
    match (matches.next(), matches.next()) {
        (Some(device), None) => Ok(device),
        _ => Err("Missing, unpaired or ambiguous device; list again. No local fallback."),
    }
}

type Socket = WebSocketStream<TlsStream<TcpStream>>;

async fn connect(d: &Device) -> Option<Socket> {
    let mut roots = rustls::RootCertStore::empty();
    roots.add(d.ca.clone().into()).ok()?;
    let config = rustls::ClientConfig::builder_with_provider(rustls::crypto::ring::default_provider().into())
        .with_safe_default_protocol_versions().ok()?.with_root_certificates(roots).with_no_client_auth();
    let tcp = TcpStream::connect(d.addr).await.ok()?;
    let tls = TlsConnector::from(std::sync::Arc::new(config)).connect(d.addr.ip().into(), tcp).await.ok()?;
    let mut request = format!("wss://{}/mobile-device/workspace", d.addr).into_client_request().ok()?;
    request.headers_mut().insert("authorization", format!("Bearer {}", d.token).parse().ok()?);
    request.headers_mut().insert("sec-websocket-protocol", PROTOCOL.parse().ok()?);
    let limits = WebSocketConfig { max_message_size: Some(32768), max_frame_size: Some(32768), ..Default::default() };
    let (mut socket, response) = tokio_tungstenite::client_async_with_config(request, tls, Some(limits)).await.ok()?;
    if response.headers().get("sec-websocket-protocol")? != PROTOCOL { return None; }
    let Message::Text(root) = socket.next().await?.ok()? else { return None };
    (root == d.workspace).then_some(socket)
}

async fn probe(d: &Device) -> Option<Socket> {
    timeout(Duration::from_secs(4), connect(d)).await.ok().flatten()
}

async fn exchange(socket: &mut Socket, request: &Request) -> Option<Reply> {
    socket.send(Message::Text(serde_json::to_string(request).ok()?)).await.ok()?;
    let Message::Text(text) = socket.next().await?.ok()? else { return None };
    serde_json::from_str(&text).ok()
}

pub(crate) async fn execute(state: &AppState, session: &Id, assistant: &Id, input: &Value, permissions: &[PermissionRule]) -> Result<ToolExecutionResult, String> {
    let action: Action = serde_json::from_value(input.clone()).map_err(|_| "Invalid device_build arguments")?;
    desktop_neo_turn(state, session, assistant).await?;
    let output = match action {
        Action::List {} => {
            ensure_tool_permission(permissions, "device_build", "list")?;
            let entries = stream::iter(devices().await?).map(|d| async move {
                let available = probe(&d).await.is_some();
                json!({"target": d.target, "name": d.name, "workspace": d.workspace, "available": available})
            }).buffered(4).collect::<Vec<_>>().await;
            json!({"devices": entries})
        }
        action => {
            let (target, request) = match action {
                Action::Cabinet { target, offset } => {
                    ensure_tool_permission(permissions, "session_message", "list")?;
                    if !state.inner.store.session_messaging_enabled(session.as_str()).await.unwrap_or(false) {
                        return Err("Cross-chat messaging is disabled".into());
                    }
                    (target, Request::Cabinet { offset })
                }
                Action::Start { target, prompt } if valid_prompt(&prompt) => (target, Request::Start { prompt }),
                Action::Status { target, session_id } if valid_session(&session_id) => (target, Request::Status { session_id }),
                _ => return Err("Invalid prompt or session ID".into()),
            };
            let device = resolve(&target).await?;
            ensure_tool_permission(permissions, "device_build", &target)?;
            let mut socket = match probe(&device).await {
                Some(socket) => socket,
                None => {
                    tokio::time::sleep(Duration::from_secs(2)).await;
                    probe(&resolve(&target).await?).await.ok_or(UNAVAILABLE)?
                }
            };
            desktop_neo_turn(state, session, assistant).await?;
            resolve(&target).await?;
            let error = if matches!(request, Request::Start { .. }) { UNKNOWN } else { UNAVAILABLE };
            let reply = timeout(Duration::from_secs(35), exchange(&mut socket, &request)).await.ok().flatten().ok_or(error)?;
            match (&request, &reply) {
                (Request::Cabinet { offset }, Reply::Cabinet { offices, next })
                    if offices.len() <= 12 && offices.iter().all(Office::valid)
                        && next.is_none_or(|n| n > *offset && n - *offset == offices.len() as u32) => {},
                (Request::Start { .. }, Reply::Accepted { session_id } | Reply::Unconfirmed { session_id }) if valid_session(session_id) => {},
                (Request::Status { .. }, Reply::Running | Reply::Idle | Reply::Failed) => {},
                (_, Reply::Unavailable) => return Err(UNAVAILABLE.into()),
                _ => return Err(error.into()),
            }
            json!({"target": target, "workspace": device.workspace, "host": reply})
        }
    };
    Ok(ToolExecutionResult { title: "Paired workspace Build".into(), output: output.to_string(), metadata: None })
}