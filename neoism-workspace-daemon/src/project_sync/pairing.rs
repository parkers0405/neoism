//! Read the desktop address book, never an endpoint supplied by a sync request.
use super::{BTreeMap, Result, Sha256, Digest, Deserialize, ensure};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use neoism_agent_service_api::server_registry::{ConfigGroup, config_directory};
use std::net::{IpAddr, SocketAddr};
use tokio::net::TcpStream;
use tokio_tungstenite::{WebSocketStream, tungstenite::{client::IntoClientRequest, protocol::WebSocketConfig}};
use super::transport::{MAX_FRAME, PROTOCOL};

#[derive(Deserialize)]
struct Saved {
    endpoint: String,
    token: String,
    workspace_root: Option<String>,
}

pub(super) struct Device {
    addr: SocketAddr,
    ca: Vec<u8>,
    token: String,
    pub id: String,
    pub grant: String,
    pub pair: String,
}

impl Saved {
    fn device(self) -> Option<Device> {
        let root = self.workspace_root.filter(|v| !v.is_empty() && v.len() <= 4096)?;
        let url = url::Url::parse(&self.endpoint).ok()?;
        if url.as_str() != self.endpoint || url.scheme() != "wss" || url.path() != "/mobile-device/workspace"
            || url.query().is_some() || !url.username().is_empty() || url.password().is_some()
            || self.token.len() != 47 || !self.token.starts_with("ndm_") { return None; }
        let ip = match url.host()? {
            url::Host::Ipv4(v) if matches!(v.octets(), [100, 64..=127, _, _]) => IpAddr::V4(v),
            url::Host::Ipv6(v) if v.segments()[..3] == [0xfd7a, 0x115c, 0xa1e0] => IpAddr::V6(v),
            _ => return None,
        };
        let addr = SocketAddr::new(ip, url.port_or_known_default()?);
        let ca = URL_SAFE_NO_PAD.decode(url.fragment().filter(|s| !s.is_empty() && s.len() <= 1400)?).ok()?;
        let grant = format!("{:x}", Sha256::digest(root.as_bytes()));
        let id = format!("{:x}", Sha256::new().chain_update(super::peer_id(&self.token))
            .chain_update(&self.endpoint).chain_update(&grant).finalize());
        let pair = super::peer_id(&self.token);
        Some(Device { addr, ca, token: self.token, id, grant, pair })
    }
}

pub(super) fn enabled() -> bool {
    super::read_file(config_directory().join("config.json"), 4 << 20)
        .and_then(|data| serde_json::from_str::<serde_json::Value>(&data).ok())
        .is_some_and(|cfg| cfg["agent"]["all-devices"] == true && cfg["agent"]["sync-matching-projects"] == true)
}

pub(super) async fn devices() -> Option<BTreeMap<String, Device>> {
    // Receiving hosts need consent, not a reciprocal outbound pairing.
    tokio::task::spawn_blocking(|| enabled().then(|| saved_devices().unwrap_or_default())).await.ok().flatten()
}

fn saved_devices() -> Option<BTreeMap<String, Device>> {
        let root = config_directory();
        let path = ConfigGroup::Devices.directory(&root).join("mobile-devices.json");
        let saved: Vec<Saved> = serde_json::from_str(&super::read_file(path, 4 << 20)?).ok()?;
        let all: Vec<_> = saved.into_iter().filter_map(Saved::device).collect();
        if all.len() > 128 { return None; }
        let mut addresses = BTreeMap::new();
        let mut identities = BTreeMap::new();
        for d in &all {
            *addresses.entry(d.addr).or_insert(0) += 1;
            *identities.entry(super::peer_id(&d.token)).or_insert(0) += 1;
        }
        Some(all.into_iter().filter(|d| addresses[&d.addr] == 1 && identities[&super::peer_id(&d.token)] == 1)
            .map(|d| (d.id.clone(), d)).collect())
}

pub(super) type Socket = WebSocketStream<tokio_rustls::client::TlsStream<TcpStream>>;

impl Device {
    pub async fn connect(&self) -> Result<Socket> {
        let mut roots = rustls::RootCertStore::empty();
        roots.add(self.ca.clone().into())?;
        let config = rustls::ClientConfig::builder_with_provider(rustls::crypto::ring::default_provider().into())
            .with_safe_default_protocol_versions()?.with_root_certificates(roots).with_no_client_auth();
        let tcp = TcpStream::connect(self.addr).await?;
        let tls = tokio_rustls::TlsConnector::from(std::sync::Arc::new(config)).connect(self.addr.ip().into(), tcp).await?;
        let mut request = format!("wss://{}/mobile-device/workspace", self.addr).into_client_request()?;
        request.headers_mut().insert("authorization", format!("Bearer {}", self.token).parse()?);
        request.headers_mut().insert("sec-websocket-protocol", PROTOCOL.parse()?);
        let limits = WebSocketConfig { max_message_size: Some(MAX_FRAME), max_frame_size: Some(MAX_FRAME), ..Default::default() };
        let (socket, response) = tokio_tungstenite::client_async_with_config(request, tls, Some(limits)).await?;
        ensure!(response.headers().get("sec-websocket-protocol").is_some_and(|v| v == PROTOCOL));
        Ok(socket)
    }
}