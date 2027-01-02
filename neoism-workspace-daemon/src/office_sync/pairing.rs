use super::*;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use neoism_agent_service_api::server_registry::{ConfigGroup, config_directory};
use serde::Deserialize;
use std::{io::Read, net::{IpAddr, SocketAddr}};
use tokio::net::TcpStream;
use tokio_tungstenite::{WebSocketStream, tungstenite::{client::IntoClientRequest, protocol::WebSocketConfig}};

pub(super) fn read(path: &Path, max: u64) -> Option<String> {
    let meta = path.symlink_metadata().ok()?;
    if !meta.is_file() || meta.len() > max { return None; }
    let mut opts = std::fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::custom_flags(&mut opts, libc::O_NOFOLLOW | libc::O_NONBLOCK);
    let mut text = String::new();
    opts.open(path).ok()?.take(max + 1).read_to_string(&mut text).ok()?;
    (text.len() <= max as usize).then_some(text)
}

pub(crate) fn policy() -> Policy {
    if !cfg!(any(target_os = "macos", target_os = "linux", windows)) { return Policy::default(); }
    let root = config_directory();
    // Enrollment (.pending) protects against a downgrade, not against sync.
    // Only a restore already in progress may veto an otherwise enabled policy.
    if !matches!(root.join("all-devices.restoring").symlink_metadata(), Err(e) if e.kind() == std::io::ErrorKind::NotFound) {
        return Policy::default();
    }
    read(&root.join("config.json"), 4 << 20)
        .and_then(|text| neoism_protocol::jsonc_edit::parse_config(&text).ok())
        .map(|cfg| Policy::from_config(&cfg)).unwrap_or_default()
}

pub(crate) fn enabled() -> bool {
    let choices = policy();
    [Feature::History, Feature::Cabinet, Feature::Preferences].into_iter().any(|f| choices.allows(f))
}

#[derive(Deserialize)]
struct Saved {
    endpoint: String,
    token: String,
    workspace_root: Option<String>,
}

pub(super) struct Device {
    pub id: String,
    pub peer: String,
    pub addr: SocketAddr,
    pub grant: Option<String>,
    pin: Vec<u8>,
    token: String,
}

impl Saved {
    fn device(self) -> Option<Device> {
        let url = url::Url::parse(&self.endpoint).ok()?;
        // Older saved workspace links have a root, but no workspace_id. The
        // listener checks this binding against the actual live credential.
        let grant = match (url.path(), self.workspace_root) {
            ("/mobile-device/session", None) => None,
            ("/mobile-device/workspace", Some(root)) if (1..=4096).contains(&root.len()) =>
                Some(format!("{:x}", Sha256::digest(root.as_bytes()))),
            _ => return None,
        };
        if url.scheme() != "wss"
            || url.as_str() != self.endpoint || url.query().is_some() || !url.username().is_empty()
            || url.password().is_some() || self.token.len() != 47 || !self.token.starts_with("ndm_") { return None; }
        let ip = match url.host()? {
            url::Host::Ipv4(v) if matches!(v.octets(), [100, 64..=127, _, _]) => IpAddr::V4(v),
            url::Host::Ipv6(v) if v.segments()[..3] == [0xfd7a, 0x115c, 0xa1e0] => IpAddr::V6(v),
            _ => return None,
        };
        let addr = SocketAddr::new(ip, url.port_or_known_default()?);
        let pin = URL_SAFE_NO_PAD.decode(url.fragment().filter(|s| !s.is_empty() && s.len() <= 1400)?).ok()?;
        let peer = peer(&self.token);
        let id = format!("{:x}", Sha256::new().chain_update(&peer).chain_update(self.endpoint)
            .chain_update(grant.as_deref().unwrap_or_default()).finalize());
        Some(Device { id, peer, addr, grant, pin, token: self.token })
    }
}

pub(super) fn devices() -> BTreeMap<String, Device> {
    if !enabled() {
        crate::sync_progress::REPLICAS.clear();
        return BTreeMap::new();
    }
    let path = ConfigGroup::Devices.directory(&config_directory()).join("mobile-devices.json");
    let Some(saved) = read(&path, 4 << 20).and_then(|s| serde_json::from_str::<Vec<Saved>>(&s).ok()) else { return BTreeMap::new() };
    let mut devices: Vec<_> = saved.into_iter().filter_map(Saved::device).collect();
    if devices.len() > 64 { return BTreeMap::new(); }
    // Repeated saves of the same link must not start a second stream. Prefer
    // the workspace transport; never try a personal token as a fallback.
    devices.sort_by(|a, b| a.id.cmp(&b.id));
    devices.dedup_by(|a, b| a.id == b.id);
    let workspaces: BTreeSet<_> = devices.iter().filter(|d| d.grant.is_some()).map(|d| d.addr).collect();
    devices.retain(|d| d.grant.is_some() || !workspaces.contains(&d.addr));
    let mut addresses = BTreeMap::new();
    let mut peers = BTreeMap::new();
    for d in &devices {
        *addresses.entry((d.addr, d.grant.clone())).or_insert(0) += 1;
        *peers.entry(d.peer.clone()).or_insert(0) += 1;
    }
    devices.into_iter().filter(|d| addresses[&(d.addr, d.grant.clone())] == 1 && peers[&d.peer] == 1)
        .map(|d| (d.id.clone(), d)).collect()
}

pub(super) type Socket = WebSocketStream<tokio_rustls::client::TlsStream<TcpStream>>;
impl Device {
    // None means an explicit 401 from the pinned server, never a network error.
    pub async fn connect(&self) -> Result<Option<(Socket, bool)>> {
        let mut roots = rustls::RootCertStore::empty();
        roots.add(self.pin.clone().into())?;
        let config = rustls::ClientConfig::builder_with_provider(rustls::crypto::ring::default_provider().into())
            .with_safe_default_protocol_versions()?.with_root_certificates(roots).with_no_client_auth();
        let tcp = TcpStream::connect(self.addr).await?;
        let tls = tokio_rustls::TlsConnector::from(std::sync::Arc::new(config)).connect(self.addr.ip().into(), tcp).await?;
        let (path, protocol) = if self.grant.is_some() {
            ("workspace", WORKSPACE_PROTOCOL)
        } else {
            ("session", PROTOCOL)
        };
        let mut request = format!("wss://{}/mobile-device/{path}", self.addr).into_client_request()?;
        request.headers_mut().insert("authorization", format!("Bearer {}", self.token).parse()?);
        request.headers_mut().insert("sec-websocket-protocol", protocol.parse()?);
        if self.grant.is_none() { request.headers_mut().insert(VERSION, "2".parse()?); }
        let limits = WebSocketConfig { max_message_size: Some(LIMIT), max_frame_size: Some(LIMIT), ..Default::default() };
        let (socket, response) = match tokio_tungstenite::client_async_with_config(request, tls, Some(limits)).await {
            Err(tokio_tungstenite::tungstenite::Error::Http(r)) if r.status().as_u16() == 401 => return Ok(None),
            other => other?,
        };
        ensure!(response.headers().get("sec-websocket-protocol").is_some_and(|v| v == protocol));
        Ok(Some((socket, self.grant.is_some() || response.headers().get(VERSION).is_some_and(|v| v == "2"))))
    }
}