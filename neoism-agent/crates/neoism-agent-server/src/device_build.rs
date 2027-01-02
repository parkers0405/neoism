//! Durable host-owned Build. Only receipt queries retry after a possible write.
use std::{
    net::{IpAddr, SocketAddr},
    time::Duration,
};

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use futures::{stream, SinkExt, StreamExt};
use neoism_agent_core::{Id, PermissionRule};
use neoism_agent_service_api::server_registry::{config_directory, ConfigGroup};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tokio::{net::TcpStream, time::timeout};
use tokio_rustls::{client::TlsStream, rustls, TlsConnector};
use tokio_tungstenite::{
    tungstenite::{client::IntoClientRequest, protocol::WebSocketConfig, Message},
    WebSocketStream,
};

use crate::{
    session_messaging::desktop_neo_turn, state::AppState, tool::ToolExecutionResult,
    tool_runtime::ensure_tool_permission,
};

pub const PROTOCOL: &str = "neoism.device-build.v1";
const UNAVAILABLE: &str = "Paired workspace unavailable or not authorized";
mod host;
mod route;
pub(crate) use host::handle;
pub use route::capabilities;
pub(crate) use route::{delegate, resume};

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum Action {
    List {},
    Cabinet {
        target: String,
        #[serde(default)]
        offset: u32,
    },
    Start {
        target: String,
        prompt: String,
        directory: Option<String>,
    },
    Receipt {
        target: String,
        request_id: String,
    },
    Status {
        target: String,
        session_id: String,
    },
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum Request {
    Capabilities {},
    Submit {
        request_id: String,
        prompt: String,
        expected: Capability,
    },
    Receipt {
        request_id: String,
    },
    Cabinet {
        offset: u32,
    },
    Start {
        prompt: String,
    },
    Status {
        session_id: String,
    },
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "state", deny_unknown_fields)]
pub enum Reply {
    Capabilities { capability: Capability },
    Receipt { receipt: Receipt },
    Cabinet { offices: Vec<Office>, next: Option<u32> },
    Accepted { session_id: String },
    Unconfirmed { session_id: String },
    Running,
    Idle,
    Failed,
    Unavailable,
}

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Capability {
    pub enabled: bool,
    pub desktop: bool,
    pub platform: String,
    pub provider: String,
    pub model: String,
    pub variant: Option<String>,
    pub tools: Vec<String>,
    pub git_key: String,
    pub branch: String,
}

#[derive(Serialize)]
pub struct Discovery {
    pub available: bool,
    pub target: String,
    pub name: String,
    pub workspace: String,
    pub capability: Option<Capability>,
}

#[derive(Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Pending,
    Running,
    Completed,
    Failed,
    Interrupted,
}

impl Outcome {
    pub(crate) fn terminal(self) -> bool {
        !matches!(self, Self::Pending | Self::Running)
    }
}

// Never deserialize host transcript, error text or tool output as a result.
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Receipt {
    pub request_id: String,
    pub session_id: String,
    pub fingerprint: String,
    pub outcome: Outcome,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Envelope {
    pub root: String,
    pub peer: String,
    pub label: String,
    pub request: Request,
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Dispatch {
    pub id: String,
    pub input_hash: String,
    pub owner: String,
    pub target: String,
    pub fingerprint: String,
    pub receipt: Option<Receipt>,
}

fn hash(bytes: impl AsRef<[u8]>) -> String {
    format!("{:x}", Sha256::digest(bytes))
}
fn fingerprint(id: &str, prompt: &str, cap: &Capability) -> String {
    hash(json!([id, prompt, cap]).to_string())
}
fn valid_hash(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
}
fn safe(s: &str) -> bool {
    let lower = s.to_ascii_lowercase();
    ![
        "ndm_",
        "neoism-daemon-v1.",
        "authorization:",
        "bearer ",
        "-----begin ",
        "sk-proj-",
        "ghp_",
        "github_pat_",
        "api_key=",
        "api-key:",
        "password=",
        "access_token=",
        ".neoism/",
        "file://",
    ]
    .iter()
    .any(|x| lower.contains(x))
        && !s.split_whitespace().any(|v| {
            v.split_once("://")
                .is_some_and(|(_, s)| s.split('/').next().is_some_and(|s| s.contains('@')))
        })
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
    pub fn valid(&self) -> bool {
        valid_session(&self.session_id) && self.profile.valid()
    }
}

pub fn valid_session(id: &str) -> bool {
    id.starts_with("ses_")
        && (5..=128).contains(&id.len())
        && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

pub fn valid_prompt(text: &str) -> bool {
    !text.trim().is_empty()
        && text.len() <= 16 * 1024
        && !text.contains('\0')
        && safe(text)
        && crate::neo::visible(text) == text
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
    if url.scheme() != "wss"
        || url.path() != "/mobile-device/workspace"
        || url.query().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.as_str() != saved.endpoint
        || workspace.is_empty()
        || workspace.chars().any(char::is_control)
        || saved.name.len() > 128
        || saved.name.chars().any(char::is_control)
        || saved.token.len() != 47
        || !saved.token.starts_with("ndm_")
    {
        return None;
    }
    let ip = match url.host()? {
        url::Host::Ipv4(v) if matches!(v.octets(), [100, 64..=127, _, _]) => IpAddr::V4(v),
        url::Host::Ipv6(v) if v.segments()[..3] == [0xfd7a, 0x115c, 0xa1e0] => IpAddr::V6(v),
        _ => return None,
    };
    let addr = SocketAddr::new(ip, url.port_or_known_default()?);
    let pin = url.fragment().filter(|v| !v.is_empty() && v.len() <= 1400)?;
    let ca = URL_SAFE_NO_PAD.decode(pin).ok()?;
    // Public selector, not a host ID or credential. A re-pair invalidates old handles.
    let digest = Sha256::new()
        .chain_update(b"neoism/device-build/v1\0")
        .chain_update(&saved.token)
        .chain_update(saved.endpoint)
        .chain_update([0])
        .chain_update(&workspace)
        .finalize();
    let target = format!("device_{}", URL_SAFE_NO_PAD.encode(&digest[..16]));
    Some(Device {
        target,
        name: saved.name,
        workspace,
        addr,
        ca,
        token: saved.token,
    })
}

async fn devices() -> Result<Vec<Device>, &'static str> {
    tokio::task::spawn_blocking(|| {
        let root = config_directory();
        let config = std::fs::read(root.join("config.json"))
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok());
        if !config.is_some_and(|c| c["agent"]["all-devices"] == true) {
            return Err("All Devices is off");
        }
        let path = ConfigGroup::Devices.directory(&root).join("mobile-devices.json");
        let data = match std::fs::read(path) {
            Ok(data) => data,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(vec![]),
            Err(_) => return Err(UNAVAILABLE),
        };
        let saved: Vec<Saved> = serde_json::from_slice(&data).map_err(|_| UNAVAILABLE)?;
        let mut devices: Vec<_> = saved.into_iter().filter_map(paired).collect();
        let mut counts = std::collections::HashMap::new();
        for device in &devices {
            *counts.entry(device.addr).or_insert(0) += 1;
        }
        devices.retain(|d| counts[&d.addr] == 1);
        Ok(devices)
    })
    .await
    .map_err(|_| UNAVAILABLE)?
}

async fn enabled() -> bool {
    tokio::task::spawn_blocking(|| {
        std::fs::read(config_directory().join("config.json"))
            .ok()
            .and_then(|data| serde_json::from_slice::<Value>(&data).ok())
            .is_some_and(|c| c["agent"]["all-devices"] == true)
    })
    .await
    .unwrap_or(false)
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
        .with_safe_default_protocol_versions()
        .ok()?
        .with_root_certificates(roots)
        .with_no_client_auth();
    let tcp = TcpStream::connect(d.addr).await.ok()?;
    let tls = TlsConnector::from(std::sync::Arc::new(config))
        .connect(d.addr.ip().into(), tcp)
        .await
        .ok()?;
    let mut request = format!("wss://{}/mobile-device/workspace", d.addr)
        .into_client_request()
        .ok()?;
    request
        .headers_mut()
        .insert("authorization", format!("Bearer {}", d.token).parse().ok()?);
    request
        .headers_mut()
        .insert("sec-websocket-protocol", PROTOCOL.parse().ok()?);
    let limits = WebSocketConfig {
        max_message_size: Some(32768),
        max_frame_size: Some(32768),
        ..Default::default()
    };
    let (mut socket, response) = tokio_tungstenite::client_async_with_config(request, tls, Some(limits))
        .await
        .ok()?;
    if response.headers().get("sec-websocket-protocol")? != PROTOCOL {
        return None;
    }
    let Message::Text(root) = socket.next().await?.ok()? else {
        return None;
    };
    (root == d.workspace).then_some(socket)
}

async fn probe(d: &Device) -> Option<Socket> {
    timeout(Duration::from_secs(4), connect(d)).await.ok().flatten()
}

async fn exchange(socket: &mut Socket, request: &Request) -> Option<Reply> {
    socket
        .send(Message::Text(serde_json::to_string(request).ok()?))
        .await
        .ok()?;
    let Message::Text(text) = socket.next().await?.ok()? else {
        return None;
    };
    serde_json::from_str(&text).ok()
}

pub(crate) async fn execute(
    state: &AppState,
    session: &Id,
    assistant: &Id,
    call: &str,
    input: &Value,
    permissions: &[PermissionRule],
) -> Result<ToolExecutionResult, String> {
    let action: Action = serde_json::from_value(input.clone()).map_err(|_| "Invalid device_build arguments")?;
    desktop_neo_turn(state, session, assistant).await?;
    let output = match action {
        Action::List {} => {
            ensure_tool_permission(permissions, "device_build", "list")?;
            let entries = route::discover(
                devices()
                    .await?
                    .into_iter()
                    .filter(|d| ensure_tool_permission(permissions, "device_build", &d.target).is_ok())
                    .collect(),
            )
            .await;
            json!({"devices": entries})
        }
        Action::Start {
            target,
            prompt,
            directory,
        } => {
            return route::start(
                state,
                session,
                assistant,
                call,
                permissions,
                Some(target),
                directory,
                prompt,
                None,
            )
            .await
        }
        Action::Receipt { target, request_id } => {
            ensure_tool_permission(permissions, "device_build", &target)?;
            resolve(&target).await?;
            let job = state
                .inner
                .store
                .device_dispatch(session.as_str(), &request_id)
                .await
                .map_err(|_| UNAVAILABLE)?
                .filter(|j| j.target == target)
                .ok_or(UNAVAILABLE)?;
            return Ok(route::output(&route::refresh(state, job).await));
        }
        action => {
            let (target, request) = match action {
                Action::Cabinet { target, offset } => {
                    ensure_tool_permission(permissions, "session_message", "list")?;
                    if !state
                        .inner
                        .store
                        .session_messaging_enabled(session.as_str())
                        .await
                        .unwrap_or(false)
                    {
                        return Err("Cross-chat messaging is disabled".into());
                    }
                    (target, Request::Cabinet { offset })
                }
                Action::Status { target, session_id } if valid_session(&session_id) => {
                    (target, Request::Status { session_id })
                }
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
            let error = UNAVAILABLE;
            let reply = timeout(Duration::from_secs(35), exchange(&mut socket, &request))
                .await
                .ok()
                .flatten()
                .ok_or(error)?;
            match (&request, &reply) {
                (Request::Cabinet { offset }, Reply::Cabinet { offices, next })
                    if offices.len() <= 12
                        && offices.iter().all(Office::valid)
                        && next.is_none_or(|n| n > *offset && n - *offset == offices.len() as u32) => {}
                (Request::Start { .. }, Reply::Accepted { session_id } | Reply::Unconfirmed { session_id })
                    if valid_session(session_id) => {}
                (Request::Status { .. }, Reply::Running | Reply::Idle | Reply::Failed) => {}
                (_, Reply::Unavailable) => return Err(UNAVAILABLE.into()),
                _ => return Err(error.into()),
            }
            json!({"target": target, "workspace": device.workspace, "host": reply})
        }
    };
    Ok(ToolExecutionResult {
        title: "Paired workspace Build".into(),
        output: output.to_string(),
        metadata: None,
    })
}
