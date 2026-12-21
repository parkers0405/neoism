//! Workspace daemon client. One background thread owns the WebSocket: it parses every frame there
//! and hands typed events to the UI thread through an inbox, so daemon traffic (megabyte history
//! pages included) never runs on the frame path.

use neoism_protocol::agent::{AgentClientMessage, AgentServerMessage};
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::io::ErrorKind;
use std::net::TcpStream;
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, Sender, TryRecvError, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};
use tungstenite::{Message, WebSocket};

/// Wire families the daemon multiplexes over one socket.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Family {
    MobilePrompt,
    NeoProfile,
    Workspace,
    Agent,
    Pty,
    Files,
    Search,
    Editor,
    Git,
    Config,
    Database,
    /// Shared documents and presence. Never scoped to a workspace root.
    Crdt,
}

impl Family {
    fn name(self) -> &'static str {
        match self {
            Family::NeoProfile => "NeoProfile",
            Family::MobilePrompt => "MobilePrompt",
            Family::Workspace => "Workspace",
            Family::Agent => "Agent",
            Family::Pty => "Pty",
            Family::Files => "Files",
            Family::Search => "Search",
            Family::Editor => "Editor",
            Family::Git => "Git",
            Family::Config => "Config",
            Family::Database => "Database",
            Family::Crdt => "Crdt",
        }
    }
}

#[derive(Debug)]
pub enum Inbound {
    LocalNeo(neoism_protocol::agent::NeoAvatar),
    Connecting,
    /// The handshake completed. `again`: this thread had a connection before, so everything
    /// the old socket was following (streams, requests in flight) has to be asked for again.
    Connected { again: bool },
    Disconnected(String),
    /// The machine slept and woke, and the connection it had before is still answering.
    Woke,
    /// The replacement paired socket answered a post-handshake probe.
    PairedRecovered,
    Agent(Box<AgentServerMessage>),
    Editor(Box<neoism_protocol::editor::EditorServerMessage>),
    Database { request_id: u64, message: Result<Box<neoism_protocol::database::DatabaseReply>, String> },
    /// A shared-document or presence message (`request_id` 0 for broadcasts).
    Crdt { request_id: u64, message: Box<neoism_protocol::crdt::CrdtServerMessage> },
    /// Everything else stays untyped until a view needs it.
    Reply { family: String, request_id: u64, message: Value },
}

pub type Inbox = Arc<Mutex<VecDeque<Inbound>>>;

/// A request: its family, message, and the workspace it is scoped to (if any).
enum Outbound {
    Prompt(u64, Family, Target, Box<AgentClientMessage>),
    Request(u64, Family, Value, Option<String>),
    Close(u64, String, Sender<()>),
}

type LocalAuth = Arc<Mutex<Option<(url::Url, String)>>>;

/// Cheap, cloneable sender the UI keeps in its state.
#[derive(Clone)]
pub struct Daemon {
    pub(crate) link_number: u32,
    outbound: Sender<Outbound>,
    sequence: Arc<std::sync::atomic::AtomicU64>,
    /// Where the thread dials next (`retarget`); `None` is the published local daemon.
    target: Arc<Mutex<Option<Target>>>,
    local_auth: LocalAuth,
    _lifetime: Arc<()>,
}

impl Daemon {
    #[cfg(test)]
    pub(crate) fn capture_requests() -> (Self, impl Fn() -> Vec<(Family, Value)>) {
        let (daemon, requests) = Self::capture_numbered_requests();
        (daemon, move || requests().into_iter().map(|(_, family, value)| (family, value)).collect())
    }

    #[cfg(test)]
    pub(crate) fn capture_numbered_requests() -> (Self, impl Fn() -> Vec<(u64, Family, Value)>) {
        let (outbound, requests) = channel();
        let daemon = Self { link_number: 0, outbound, sequence: Arc::new(1.into()), target: Default::default(), local_auth: Default::default(), _lifetime: Arc::new(()) };
        (daemon, move || requests.try_iter().filter_map(|message| match message {
            Outbound::Request(id, family, value, _) => Some((id, family, value)),
            Outbound::Prompt(id, family, _, prompt) => Some((id, family, serde_json::to_value(prompt).unwrap())),
            Outbound::Close(..) => None,
        }).collect())
    }

    /// Snapshot the same destination this workspace's WebSocket uses; discovery does disk I/O
    /// and must be resolved by the HTTP worker, not by the UI callback.
    pub(crate) fn http_target(&self) -> Option<Target> { self.target.lock().unwrap().clone() }

    /// Start a connection to the local daemon. `wake` asks the UI thread to drain `inbox`.
    pub fn start(wake: impl Fn() + Send + Sync + 'static) -> (Daemon, Inbox) { Daemon::start_to(None, wake) }

    /// Start a connection thread to `target` (`None`: the published local daemon). Each
    /// workspace owns one, so a window can hold workspaces on several servers at once.
    pub fn start_to(target: Option<Target>, wake: impl Fn() + Send + Sync + 'static) -> (Daemon, Inbox) {
        let inbox: Inbox = Arc::new(Mutex::new(VecDeque::new()));
        let (outbound, rx) = channel();
        let thread_inbox = inbox.clone();
        let lifetime = Arc::new(());
        let alive = Arc::downgrade(&lifetime);
        let target = Arc::new(Mutex::new(target));
        let dial = target.clone();
        let local_auth = LocalAuth::default();
        let connected_auth = local_auth.clone();
        static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(1);
        let link_number = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        std::thread::Builder::new()
            .name("neoism-daemon".into())
            .spawn(move || run(rx, thread_inbox, wake, dial, alive, link_number, connected_auth))
            .expect("spawn daemon thread");
        (Daemon { link_number, outbound, sequence: Arc::new(std::sync::atomic::AtomicU64::new(1)), target, local_auth, _lifetime: lifetime }, inbox)
    }

    /// The server moved (an SSH tunnel dialed again lands on another local port): the next
    /// connection attempt goes to `target`.
    pub fn retarget(&self, target: Target) {
        *self.target.lock().unwrap() = Some(target);
        *self.local_auth.lock().unwrap() = None;
    }

    pub(crate) fn neo_endpoint(&self, target: Option<&Target>) -> Result<(url::Url, Option<String>), String> {
        let route = root_agent_http_endpoint(target)?;
        if target.is_some() || std::env::var_os("NEOISM_GPUIX_DAEMON_URL").is_some() || route.1.is_some() {
            return Ok(route);
        }
        // Temporary discovery files can disappear while the authenticated socket
        // stays open. Reuse only its own bearer, never across endpoints.
        let auth = self.local_auth.lock().unwrap();
        let (_, bearer) = auth.as_ref().filter(|(origin, _)| origin == &route.0)
            .ok_or("The local daemon credential is unavailable. Reconnect before opening Neo.")?;
        Ok((route.0, Some(bearer.clone())))
    }

    pub fn send(&self, family: Family, message: Value) {
        self.request(family, message, None);
    }

    /// A request for one workspace (`Files`, `Search`, `Git`, `Editor`, `Database`).
    pub fn send_scoped(&self, family: Family, message: Value, workspace_root: &str) {
        self.request(family, message, Some(workspace_root.to_owned()));
    }

    pub fn request(&self, family: Family, message: Value, scope: Option<String>) -> u64 {
        let id = self.sequence.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let _ = self.outbound.send(Outbound::Request(id, family, message, scope));
        id
    }

    /// Flush earlier terminal closes, release this socket's workspace claim, then disconnect.
    pub fn close(&self, workspace: &str) -> Receiver<()> {
        let (done, rx) = channel();
        let id = self.sequence.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let _ = self.outbound.send(Outbound::Close(id, workspace.to_owned(), done));
        rx
    }

    pub fn agent(&self, message: &AgentClientMessage) {
        if let Ok(value) = serde_json::to_value(message) {
            self.send(Family::Agent, value);
        }
    }

    pub(crate) fn paired_prompt(&self, family: Family, target: Target, prompt: AgentClientMessage) {
        let id = self.sequence.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let _ = self.outbound.send(Outbound::Prompt(id, family, target, Box::new(prompt)));
    }
}

struct Endpoint {
    url: String,
    bearer: Option<String>,
    /// Sent in `Hello` (a hosted server's pairing password).
    pairing_token: Option<String>,
}

/// A daemon other than the published local one: a saved or hosted server, a Fast Server
/// invite, or a system reached over SSH (`ServerSelection`). `auth_token` rides the URL's
/// `token` query (`authToken`); `pairing_token` goes in `Hello` (`pairingToken`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Target {
    pub url: String,
    pub auth_token: Option<String>,
    pub pairing_token: Option<String>,
}

fn with_token(base: &str, token: Option<&str>) -> String {
    match token.filter(|t| !t.is_empty()) {
        Some(token) => {
            let sep = if base.contains('?') { '&' } else { '?' };
            format!("{base}{sep}token={token}")
        }
        None => base.to_owned(),
    }
}

fn endpoint_for(target: &Target) -> Endpoint {
    let device_session = crate::device_pair::is_session(&target.url);
    Endpoint {
        url: if device_session { target.url.clone() } else { with_token(&target.url, target.auth_token.as_deref()) },
        bearer: if device_session { target.auth_token.clone() } else { None },
        pairing_token: target.pairing_token.clone(),
    }
}

/// Dial `target` and complete the handshake, then hang up (`prepareServerConnection`'s probe):
/// a host that can't be reached or refuses the credentials leaves the current connection as is.
pub fn probe(target: &Target, timeout: Duration) -> Result<(), String> {
    let endpoint = endpoint_for(target);
    let mut socket = connect(&endpoint)?;
    let hello = json!({"Workspace": {"request_id": 0, "message": {"Hello": {"token": endpoint.pairing_token, "client_name": "neoism-rune"}}}});
    socket.send(Message::text(hello.to_string())).map_err(|e| format!("Server handshake failed: {e}"))?;
    let deadline = Instant::now() + timeout;
    loop {
        if Instant::now() >= deadline { return Err("The selected server did not complete its handshake".into()); }
        match socket.read() {
            Ok(Message::Text(text)) => {
                let value: Value = serde_json::from_str(text.as_str()).unwrap_or(Value::Null);
                let Some((_, body)) = value.as_object().and_then(|o| o.iter().next()) else { continue };
                let message = body.get("message").unwrap_or(body);
                if message.get("HelloAck").is_some() { let _ = socket.close(None); return Ok(()); }
                if let Some(error) = message.get("Error") {
                    return Err(error["message"].as_str().or_else(|| error.as_str()).unwrap_or("The server rejected the connection").to_owned());
                }
            }
            Ok(Message::Close(frame)) => {
                let reason = frame.map(|f| f.reason.to_string()).filter(|r| !r.is_empty());
                return Err(reason.unwrap_or_else(|| "The server rejected the connection".into()));
            }
            Ok(_) => {}
            Err(tungstenite::Error::Io(e)) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted) => {}
            Err(e) => return Err(format!("Server disconnected: {e}")),
        }
    }
}

/// Where the local daemon publishes its endpoint and token: the one path the daemon, the agent
/// and every client agree on (`daemon_credential::canonical_daemon_token_path`), which differs
/// per system.
fn token_file() -> PathBuf { neoism_agent_service_api::daemon_credential::canonical_daemon_token_path() }
fn endpoint_file() -> PathBuf { token_file().with_file_name("daemon-endpoint.json") }

/// Never send a local control credential to a workspace/SSH target or an arbitrary URL override.
pub(crate) fn quick_invite_target() -> Result<(url::Url, String), String> {
    let published = std::fs::read(endpoint_file()).ok().and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok());
    let addr = published.as_ref().and_then(|v| v["address"].as_str()).and_then(|s| s.parse::<std::net::SocketAddr>().ok());
    let endpoint = quick_invite_endpoint(addr, std::env::var("NEOISM_GPUIX_DAEMON_URL").ok().as_deref())?;
    // Match daemon_token::ensure_daemon_token: an explicitly provisioned daemon may have no token file.
    // Neither a workspace URL's query token nor a hosted server's pairing credential is a source here.
    let token = quick_invite_token(std::env::var("NEOISM_DAEMON_TOKEN").ok(), &token_file())
        .ok_or("Missing local daemon token. Restart the local Neoism daemon and try again.")?;
    Ok((endpoint, token))
}

fn quick_invite_token(provisioned: Option<String>, path: &std::path::Path) -> Option<String> {
    provisioned.filter(|s| !s.trim().is_empty()).or_else(|| {
        std::fs::read_to_string(path).ok().map(|s| s.trim().to_owned()).filter(|s| !s.is_empty())
    })
}

#[test]
fn quick_invite_uses_provisioned_token_or_existing_canonical_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("daemon-token");
    assert_eq!(quick_invite_token(None, &path), None);
    assert_eq!(quick_invite_token(Some("env".into()), &path).as_deref(), Some("env"));
    std::fs::write(&path, "file\n").unwrap();
    assert_eq!(quick_invite_token(None, &path).as_deref(), Some("file"));
    assert_eq!(quick_invite_token(Some("env".into()), &path).as_deref(), Some("env"));
}

fn quick_invite_endpoint(addr: Option<std::net::SocketAddr>, active: Option<&str>) -> Result<url::Url, String> {
    let addr = addr.filter(|a| a.ip().is_loopback()).ok_or("Connect to the local Neoism daemon on loopback before pairing.")?;
    let published = url::Url::parse(&format!("ws://{addr}/session")).map_err(|_| "Invalid local daemon address")?;
    if let Some(active) = active && !url::Url::parse(active).is_ok_and(|url| url.origin() == published.origin()
        && url.path() == published.path() && url.username().is_empty() && url.password().is_none()) {
        return Err("Open a workspace on the published local daemon, not a remote server or proxy, before pairing.".into());
    }
    url::Url::parse(&format!("http://{addr}/mobile-device/quick-invite")).map_err(|_| "Invalid local daemon address".into())
}

#[test]
fn quick_invite_uses_only_published_numeric_loopback_not_override_credentials() {
    let local = Some("127.0.0.1:3210".parse().unwrap());
    let url = quick_invite_endpoint(local, Some("ws://127.0.0.1:3210/session?token=not-the-key#ignore")).unwrap();
    assert_eq!(url.as_str(), "http://127.0.0.1:3210/mobile-device/quick-invite");
    assert!(quick_invite_endpoint(Some("[::1]:3210".parse().unwrap()), None).is_ok());
    assert!(quick_invite_endpoint(Some("192.0.2.1:3210".parse().unwrap()), None).is_err());
    for other in ["ws://127.0.0.1:3211/session", "ws://127.0.0.1:3210/proxy/session", "ws://localhost:3210/session", "ws://alice@127.0.0.1:3210/session", "ws://host.invalid/session"] {
        assert!(quick_invite_endpoint(local, Some(other)).is_err());
    }
}

/// The daemon address without credentials (`publicEndpoint`), for the Servers list.
pub fn public_endpoint() -> Option<String> {
    if let Ok(url) = std::env::var("NEOISM_GPUIX_DAEMON_URL") {
        return Some(url.split(['?', '#']).next().unwrap_or(&url).to_owned());
    }
    let published = std::fs::read_to_string(endpoint_file()).ok()?;
    let record: Value = serde_json::from_str(&published).ok()?;
    Some(format!("ws://{}/session", record["address"].as_str()?))
}

/// The window's server, else the same discovery as the GPUiX client: an explicit URL, else
/// the published local daemon.
fn discover(target: Option<&Target>) -> Result<Endpoint, String> {
    if let Some(target) = target { return Ok(endpoint_for(target)); }
    let token = std::env::var("NEOISM_DAEMON_TOKEN").ok().or_else(|| {
        std::fs::read_to_string(token_file()).ok().map(|t| t.trim().to_owned())
    });
    let base = if let Ok(url) = std::env::var("NEOISM_GPUIX_DAEMON_URL") {
        url
    } else {
        let published = std::fs::read_to_string(endpoint_file())
            .map_err(|_| "No local daemon is running (no daemon-endpoint.json)".to_owned())?;
        let record: Value = serde_json::from_str(&published).map_err(|e| e.to_string())?;
        let address = record["address"].as_str().ok_or("Published daemon has no address")?;
        format!("ws://{address}/session")
    };
    Ok(Endpoint { url: with_token(&base, token.as_deref()), bearer: None, pairing_token: None })
}

/// The workspace-scoped Agent proxy used by the desktop SDK. The daemon, not the caller,
/// resolves the workspace root and attaches the upstream credential and directory header.
pub(crate) fn agent_http_endpoint(target: Option<&Target>, workspace: &str) -> Result<(url::Url, Option<String>), String> {
    scoped_agent_http_endpoint(target, Some(workspace))
}

/// Root operator proxy. Never fall back to a workspace capability for Neo.
pub(crate) fn root_agent_http_endpoint(target: Option<&Target>) -> Result<(url::Url, Option<String>), String> {
    scoped_agent_http_endpoint(target, None)
}

fn scoped_agent_http_endpoint(target: Option<&Target>, workspace: Option<&str>) -> Result<(url::Url, Option<String>), String> {
    agent_route(discover(target)?, workspace)
}

fn agent_route(endpoint: Endpoint, workspace: Option<&str>) -> Result<(url::Url, Option<String>), String> {
    let mut url = url::Url::parse(&endpoint.url).map_err(|_| "Invalid daemon address")?;
    let scheme = match url.scheme() { "ws" => "http", "wss" => "https", _ => return Err("Unsupported daemon address".into()) };
    url.set_scheme(scheme).map_err(|_| "Invalid daemon address")?;
    let token = endpoint.pairing_token.filter(|s| !s.is_empty()).or_else(|| {
        url.query_pairs().find(|(key, value)| key == "token" && !value.is_empty()).map(|(_, token)| token.into_owned())
    });
    url.set_query(None);
    url.set_fragment(None);
    let base = url.path().trim_end_matches('/');
    let base = base.strip_suffix("/session").unwrap_or(base).to_owned();
    url.set_path(&base);
    match workspace {
        Some(workspace) => { url.path_segments_mut().map_err(|_| "Invalid daemon address")?.pop_if_empty().extend(["agent", "workspaces", workspace]); }
        None => { url.path_segments_mut().map_err(|_| "Invalid daemon address")?.pop_if_empty().extend(["agent", "system"]); }
    }
    Ok((url, token))
}

type Socket = WebSocket<tungstenite::stream::MaybeTlsStream<TcpStream>>;

/// `ws://` locally and over SSH tunnels; `wss://` for Fast Server invites (rustls, web roots).
fn connect(endpoint: &Endpoint) -> Result<Socket, String> {
    let mut parsed = url::Url::parse(&endpoint.url).map_err(|_| "Invalid server address".to_owned())?;
    let connector = if crate::device_pair::is_session(&endpoint.url) && let Some(ca) = parsed.fragment() {
        let mut roots = rustls::RootCertStore::empty();
        roots.add(crate::device_pair::decode_ca(ca)?.into()).map_err(|_| "Invalid device certificate")?;
        let config = rustls::ClientConfig::builder_with_provider(std::sync::Arc::new(rustls::crypto::ring::default_provider()))
            .with_safe_default_protocol_versions().map_err(|_| "Could not initialize device TLS")?
            .with_root_certificates(roots).with_no_client_auth();
        parsed.set_fragment(None);
        Some(tungstenite::Connector::Rustls(std::sync::Arc::new(config)))
    } else { None };
    let secure = match parsed.scheme() { "ws" => false, "wss" => true, _ => return Err("Server addresses start with ws:// or wss://".into()) };
    let host = parsed.host_str().ok_or("Server address has no host")?.trim_matches(['[', ']']).to_owned();
    let port = parsed.port().unwrap_or(if secure { 443 } else { 80 });
    use std::net::ToSocketAddrs;
    let addrs: Vec<_> = (host.as_str(), port).to_socket_addrs().map_err(|e| format!("Daemon connection failed: {e}"))?.collect();
    let stream = addrs.iter().find_map(|a| TcpStream::connect_timeout(a, Duration::from_secs(8)).ok())
        .ok_or_else(|| format!("Daemon connection failed: could not reach {host}:{port}"))?;
    stream.set_nodelay(true).ok();
    stream.set_write_timeout(Some(Duration::from_secs(2))).ok();
    // The handshake gets its own deadline; the session then polls on a short read timeout.
    stream.set_read_timeout(Some(Duration::from_secs(10))).ok();
    let mut config = tungstenite::protocol::WebSocketConfig::default();
    config.max_message_size = Some(64 << 20);
    config.max_frame_size = Some(64 << 20);
    use tungstenite::client::IntoClientRequest;
    let mut request = parsed.as_str().into_client_request().map_err(|_| "Invalid server address".to_owned())?;
    if let Some(bearer) = &endpoint.bearer {
        let mut value = format!("Bearer {bearer}").parse::<tungstenite::http::HeaderValue>().map_err(|_| "Invalid device credential".to_owned())?;
        value.set_sensitive(true);
        request.headers_mut().insert(tungstenite::http::header::AUTHORIZATION, value);
    }
    let (socket, _) = tungstenite::client_tls_with_config(request, stream, Some(config), connector)
        .map_err(|e| format!("Daemon handshake failed: {e}"))?;
    match socket.get_ref() {
        tungstenite::stream::MaybeTlsStream::Plain(s) => { s.set_read_timeout(Some(Duration::from_millis(8))).ok(); }
        tungstenite::stream::MaybeTlsStream::Rustls(s) => { s.get_ref().set_read_timeout(Some(Duration::from_millis(8))).ok(); }
        _ => {}
    }
    Ok(socket)
}

/// Whether the connection still answers, and whether the machine slept.
///
/// A socket to another machine does not notice that machine going away, or this one sleeping
/// through its end of the conversation: reads go quiet and writes are accepted into a buffer
/// nothing drains. So a quiet connection is asked (`Workspace::Ping`), and one that does not
/// answer is dialed again. A lid that closed and opened shows as the wall clock leaving this
/// thread behind: the connection is asked at once, on a short deadline, instead of waiting
/// out the quiet.
struct Liveness {
    heard: Instant,
    /// The ping in flight: its nonce and when it stops being worth waiting for.
    asked: Option<(u64, Instant)>,
    confirming: bool,
    /// The ping in flight was sent because the machine woke.
    waking: bool,
    wall: SystemTime,
    nonce: u64,
}

#[derive(Debug, PartialEq)]
enum Beat { Quiet, Ping(u64), Dead }

impl Liveness {
    /// Nothing heard for this long: ask.
    const QUIET: Duration = Duration::from_secs(10);
    /// How long an answer may take over a slow link.
    const ANSWER: Duration = Duration::from_secs(8);
    /// The wall clock moved this far between two turns of the loop: the machine slept.
    const SLEPT: Duration = Duration::from_secs(5);
    /// How long an answer may take after waking. A local daemon answers in a millisecond; a
    /// link that is still coming back is dialed again, which waits for it just the same.
    const WAKE_ANSWER: Duration = Duration::from_secs(4);

    fn new(now: Instant, wall: SystemTime) -> Self { Liveness { heard: now, asked: None, confirming: false, waking: false, wall, nonce: 0 } }

    fn tick(&mut self, now: Instant, wall: SystemTime) -> Beat {
        let gap = wall.duration_since(self.wall).unwrap_or_default();
        self.wall = wall;
        if gap >= Self::SLEPT {
            self.nonce += 1;
            self.waking = true;
            self.confirming = false;
            self.asked = Some((self.nonce, now + Self::WAKE_ANSWER));
            return Beat::Ping(self.nonce);
        }
        match self.asked {
            // The network or daemon can still be resuming. Confirm once on the
            // same socket; either reply proves this generation is alive.
            Some((nonce, deadline)) if now >= deadline && !self.confirming => {
                self.confirming = true;
                self.asked = Some((nonce, now + Self::WAKE_ANSWER));
                Beat::Ping(nonce)
            }
            Some((_, deadline)) if now >= deadline => Beat::Dead,
            Some(_) => Beat::Quiet,
            None if now.saturating_duration_since(self.heard) >= Self::QUIET => {
                self.nonce += 1;
                self.asked = Some((self.nonce, now + Self::ANSWER));
                Beat::Ping(self.nonce)
            }
            None => Beat::Quiet,
        }
    }

    /// Anything arrived: the connection is not quiet.
    fn heard(&mut self, now: Instant) { self.heard = now; }

    // The paired host sends chat events and pongs over the same ordered socket. A
    // delayed pong must not tear down a flowing stream. After sleep, buffered events
    // aren't proof of life: still require the matching wake nonce.
    fn paired_event(&mut self, now: Instant) {
        self.heard(now);
        if !self.waking {
            self.asked = None;
            self.confirming = false;
        }
    }

    /// The answer to ping `nonce`. Returns whether it was asked because the machine woke.
    fn answered(&mut self, nonce: u64, now: Instant) -> bool {
        self.heard = now;
        if self.asked.is_none_or(|(asked, _)| asked != nonce) { return false; }
        self.asked = None;
        self.confirming = false;
        std::mem::take(&mut self.waking)
    }
}

/// What a window says while its local daemon is coming up (the status line shows it).
pub const STARTING: &str = "Starting the workspace daemon";

/// How long a daemon that accepted the socket may take to acknowledge `Hello`.
const HANDSHAKE: Duration = Duration::from_secs(30);

fn pong_nonce(event: &Inbound) -> Option<u64> {
    let Inbound::Reply { family, message, .. } = event else { return None };
    if family != "Workspace" { return None; }
    message.get("Pong")?.get("nonce")?.as_str()?.strip_prefix("rune-")?.parse().ok()
}

fn push(inbox: &Inbox, wake: &dyn Fn(), event: Inbound) {
    if matches!(event, Inbound::Connected { .. } | Inbound::Disconnected(_) | Inbound::Woke) && std::env::var_os("NEOISM_RUNE_TRACE_DAEMON").is_some() {
        eprintln!("[daemon] link {event:?}");
    }
    let mut queue = inbox.lock().unwrap();
    // A suspended UI can fall thousands of tokens behind. Fold only adjacent
    // appends to the very same part, never across a snapshot or status change.
    use AgentServerMessage::ContentDelta;
    if let (Some(Inbound::Agent(last)), Inbound::Agent(next)) = (queue.back_mut(), &event)
        && let ContentDelta { session_id, message_id, parent_message_id, kind, text } = last.as_mut()
        && let ContentDelta { session_id: s, message_id: m, parent_message_id: p, kind: k, text: suffix } = next.as_ref()
        && session_id == s && message_id == m && parent_message_id == p && kind == k && text.len() < 64 * 1024
    {
        text.push_str(suffix);
        return; // The queued event already requested a wake.
    }
    queue.push_back(event);
    drop(queue);
    wake();
}

// Only fixed labels, process-local counters and flags. Never format an Inbound,
// destination, WebSocket close frame or error into the device console.
pub(crate) fn pair_trace(link: u32, fields: std::fmt::Arguments<'_>) {
    static START: std::sync::LazyLock<Instant> = std::sync::LazyLock::new(Instant::now);
    #[cfg(target_os = "ios")]
    {
        use objc2_foundation::NSString;
        unsafe extern "C" { fn NSLog(format: *const NSString, ...); }
        let line = NSString::from_str(&format!("[pair-link] ms={} link={link} {fields}", START.elapsed().as_millis()));
        // The constant format is independent of the log contents.
        unsafe { NSLog(&*NSString::from_str("%@"), &*line as *const NSString); }
    }
    #[cfg(not(target_os = "ios"))]
    if std::env::var_os("NEOISM_PAIR_TRACE").is_some() {
        eprintln!("[pair-link] ms={} link={link} {fields}", START.elapsed().as_millis());
    }
}

fn run(rx: Receiver<Outbound>, inbox: Inbox, wake: impl Fn(), target: Arc<Mutex<Option<Target>>>, alive: std::sync::Weak<()>, link: u32, local_auth: LocalAuth) {
    let mut connected_before = false;
    while alive.strong_count() > 0 {
        push(&inbox, &wake, Inbound::Connecting);
        let target = target.lock().unwrap().clone();
        let paired = target.as_ref().is_some_and(|t| crate::device_pair::is_session(&t.url));
        let trace = |kind: &'static str| if paired { pair_trace(link, format_args!("wire={kind}")); };
        trace("dial");
        let mut candidate = None;
        let result = discover(target.as_ref()).and_then(|endpoint| {
            let socket = connect(&endpoint)?;
            let pairing = endpoint.pairing_token.clone();
            if target.is_none() && std::env::var_os("NEOISM_GPUIX_DAEMON_URL").is_none()
                && let Ok((url, Some(token))) = agent_route(endpoint, None)
                && url.host_str().is_some_and(|h| h.trim_matches(['[', ']']).parse::<std::net::IpAddr>().is_ok_and(|ip| ip.is_loopback()))
            { candidate = Some((url, token)); }
            Ok::<_, String>((socket, pairing))
        });
        let (mut socket, pairing_token) = match result {
            Ok(connected) => connected,
            Err(error) => {
                if alive.strong_count() == 0 { return; }
                // Nothing answered locally: bring up this installation's own daemon, then
                // keep looking for the endpoint it publishes.
                let error = match target.as_ref() {
                    // Started, or still coming up: say that, not that nothing answered.
                    None => match crate::startup::ensure_local_daemon() {
                        // A daemon named explicitly is never started here: its own error stands.
                        Ok(()) if std::env::var_os("NEOISM_GPUIX_DAEMON_URL").is_some() || std::env::var_os("NEOISM_RUNE_NO_DAEMON").is_some() => error,
                        Ok(()) => STARTING.to_owned(),
                        Err(why) => why,
                    },
                    Some(_) => error,
                };
                trace("dial-failed");
                push(&inbox, &wake, Inbound::Disconnected(error));
                std::thread::sleep(Duration::from_secs(2));
                continue;
            }
        };
        let mut hello = json!({"Workspace": {"request_id": 0, "message": {"Hello": {"token": pairing_token, "client_name": "neoism-rune"}}}});
        if paired {
            hello["Workspace"]["message"]["Hello"]["neo_appearance"] = true.into();
            hello["Workspace"]["message"]["Hello"]["neo_profile"] = true.into();
            hello["Workspace"]["message"]["Hello"]["mobile_prompt"] = true.into();
        }
        if socket.send(Message::text(hello.to_string())).is_err() {
            trace("hello-write");
            continue;
        }
        let mut live = Liveness::new(Instant::now(), SystemTime::now());
        // Until the daemon acknowledges the handshake nothing is asked of it: one still
        // starting (minutes, on a first Windows run) answers when it is ready, or not at all.
        let greeted = Instant::now();
        let mut acknowledged = false;
        let mut recovery_probe = None;
        let mut profile_session = None;
        let mut mobile_prompt = false;
        let mut next_avatar = Instant::now();
        let mut last_avatar = None;
        let mut events = 0u32;
        let mut pongs = 0u32;
        let reason = 'session: loop {
            // Don't spend queued requests on an unaccepted socket. Bound each
            // batch so queued writes cannot starve HelloAck or heartbeat replies.
            if !acknowledged && alive.strong_count() == 0 { return; }
            let write_budget = if acknowledged { 16 } else { 0 };
            for _ in 0..write_budget {
                match rx.try_recv() {
                    Ok(Outbound::Close(id, workspace, done)) => {
                        *local_auth.lock().unwrap() = None;
                        close_socket(&mut socket, id, &workspace);
                        let _ = done.send(());
                        return;
                    }
                    Ok(Outbound::Prompt(request_id, family, destination, message)) => {
                        if target.as_ref() != Some(&destination) || alive.strong_count() == 0
                            || (family == Family::MobilePrompt && !mobile_prompt) { continue; }
                        // Avoid a Value per attachment byte (and a second copy) on the UI thread.
                        #[derive(serde::Serialize)]
                        struct Envelope { request_id: u64, message: Box<AgentClientMessage> }
                        let frame = std::collections::BTreeMap::from([(family.name(), Envelope { request_id, message })]);
                        let Ok(frame) = serde_json::to_string(&frame) else { continue };
                        if let Err(e) = socket.send(Message::text(frame)) { break 'session format!("Daemon write failed: {e}"); }
                    }
                    Ok(Outbound::Request(request_id, family, message, workspace_root)) => {
                        // The request queue survives reconnects; profile edits must not.
                        if family == Family::NeoProfile && (profile_session.is_none() || message["session"].as_str() != profile_session.as_deref()) { continue; }
                        let mut envelope = json!({"request_id": request_id, "message": message});
                        if let Some(root) = workspace_root { envelope["workspace_root"] = json!(root); }
                        let frame = json!({ family.name(): envelope });
                        if let Err(e) = socket.send(Message::text(frame.to_string())) {
                            break 'session format!("Daemon write failed: {e}");
                        }
                    }
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => return,
                }
            }
            match socket.read() {
                Ok(Message::Text(text)) => {
                    live.heard(Instant::now());
                    if let Some(event) = parse(text.as_str()) {
                        if paired && acknowledged && matches!(&event, Inbound::Agent(_)) {
                            events = events.saturating_add(1);
                            live.paired_event(Instant::now());
                        }
                        if matches!(&event, Inbound::Agent(m) if matches!(m.as_ref(), AgentServerMessage::MobilePromptReady)) {
                            mobile_prompt = true;
                        }
                        if let Inbound::Agent(message) = &event && let AgentServerMessage::NeoProfile { session, request_id: 0, .. } = message.as_ref() {
                            profile_session = Some(session.clone());
                        }
                        // A ping's answer is this thread's business: the window is told only
                        // when it means the machine woke with its connection intact.
                        if let Some(nonce) = pong_nonce(&event) {
                            pongs = pongs.saturating_add(1);
                            if nonce == 0 && matches!(recovery_probe, Some((_, true))) {
                                recovery_probe = None;
                                trace("recovered");
                                push(&inbox, &wake, Inbound::PairedRecovered);
                                continue;
                            }
                            if live.answered(nonce, Instant::now()) { push(&inbox, &wake, Inbound::Woke); }
                            continue;
                        }
                        if let Inbound::Reply { family, message, .. } = &event && family == "Workspace" && let Some(ack) = message.get("HelloAck") {
                            // A refused handshake (a token read while the daemon was replacing
                            // it) is not a connection: the daemon hangs up, and the next
                            // attempt reads the credentials again.
                            if ack["accepted"].as_bool() == Some(false) {
                                break 'session ack["reason"].as_str().map_or_else(|| "The daemon refused the connection".to_owned(), |why| format!("The daemon refused the connection: {why}"));
                            }
                            trace(if acknowledged { "duplicate-ack" } else { "ack" });
                            if paired && acknowledged { continue; }
                            // Resubscribe immediately, but don't advertise recovery on
                            // sockets that only survive the Hello and initial replay.
                            if paired && connected_before {
                                recovery_probe = Some((Instant::now() + Duration::from_secs(1), false));
                            }
                            acknowledged = true;
                            if candidate.is_some() { *local_auth.lock().unwrap() = candidate.take(); }
                            if target.is_none() { crate::startup::daemon_answered(); }
                            live = Liveness::new(Instant::now(), SystemTime::now());
                            push(&inbox, &wake, Inbound::Connected { again: std::mem::replace(&mut connected_before, true) });
                        }
                        push(&inbox, &wake, event);
                    }
                }
                Ok(Message::Close(_)) => break 'session "Daemon closed the connection".into(),
                Ok(_) => live.heard(Instant::now()),
                Err(tungstenite::Error::Io(e)) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted) => {}
                Err(e) => break 'session format!("Daemon disconnected: {e}"),
            }
            if !acknowledged {
                if greeted.elapsed() >= HANDSHAKE { break 'session "The daemon did not complete its handshake".into(); }
                continue;
            }
            if target.is_none() && !cfg!(target_os = "ios") && Instant::now() >= next_avatar {
                next_avatar = Instant::now() + Duration::from_secs(2);
                if let Ok(avatar) = neoism_protocol::agent::read_neo_avatar(&crate::config::dir().join("neo-avatar.json"))
                    && last_avatar.as_ref() != Some(&avatar) {
                    last_avatar = Some(avatar.clone());
                    push(&inbox, &wake, Inbound::LocalNeo(avatar));
                }
            }
            // Ordinary liveness nonces start at one. This independent round trip
            // must not settle a wake probe or extend a silent peer's deadline.
            if recovery_probe.is_some_and(|(at, _)| Instant::now() >= at) {
                let ping = json!({"Workspace":{"request_id":0,"message":{"Ping":{"nonce":"rune-0"}}}});
                if let Err(e) = socket.send(Message::text(ping.to_string())) { break 'session format!("Daemon write failed: {e}"); }
                recovery_probe = Some((Instant::now() + Liveness::ANSWER, true));
            }
            match live.tick(Instant::now(), SystemTime::now()) {
                Beat::Quiet => {}
                Beat::Ping(nonce) => {
                    let ping = json!({"Workspace": {"request_id": 0, "message": {"Ping": {"nonce": format!("rune-{nonce}")}}}});
                    if let Err(e) = socket.send(Message::text(ping.to_string())) { break 'session format!("Daemon write failed: {e}"); }
                }
                Beat::Dead => break 'session "Daemon stopped answering".into(),
            }
        };
        if paired {
            let end = match reason.as_str() {
                "Daemon closed the connection" => "peer-close",
                "Daemon stopped answering" if live.waking => "wake-timeout",
                "Daemon stopped answering" => "quiet-timeout",
                "The daemon did not complete its handshake" => "hello-timeout",
                s if s.starts_with("Daemon write failed") => "write",
                s if s.starts_with("Daemon disconnected") => "read",
                _ => "refused",
            };
            pair_trace(link, format_args!("wire={end} age_ms={} quiet_ms={} events={events} pongs={pongs}", greeted.elapsed().as_millis(), live.heard.elapsed().as_millis()));
        }
        *local_auth.lock().unwrap() = None;
        push(&inbox, &wake, Inbound::Disconnected(reason));
        std::thread::sleep(Duration::from_millis(500));
    }
}

/// A reply is the barrier: dropping the socket before it can lose the close request.
fn close_socket(socket: &mut Socket, id: u64, workspace: &str) {
    let frame = json!({"Workspace":{"request_id":id,"message":{"CloseWindowWorkspace":{"workspace_id":workspace}}}});
    if socket.send(Message::text(frame.to_string())).is_err() { return; }
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        match socket.read() {
            Ok(Message::Text(text)) => {
                if matches!(parse(text.as_str()), Some(Inbound::Reply { request_id, family, .. }) if request_id == id && family == "Workspace") { break; }
            }
            Err(tungstenite::Error::Io(e)) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted) => {}
            Ok(Message::Close(_)) | Err(_) => break,
            _ => {}
        }
    }
    let _ = socket.close(None);
}

/// `{"AgentReply": {"request_id": n, "message": {...}}}` and its siblings.
fn parse(text: &str) -> Option<Inbound> {
    // Decode image replies on the socket thread, without building or cloning
    // a Value tree for every byte sent by older hosts.
    if text.starts_with("{\"AgentReply\"") && text[..text.floor_char_boundary(128)].contains("\"ChatImage") {
        #[derive(serde::Deserialize)]
        enum Envelope { AgentReply { message: AgentServerMessage } }
        if let Ok(Envelope::AgentReply { message }) = serde_json::from_str(text) {
            return agent_event(message);
        }
    }
    let value: Value = serde_json::from_str(text).ok()?;
    let (tag, body) = value.as_object()?.iter().next()?;
    if std::env::var_os("NEOISM_RUNE_TRACE_DAEMON").is_some() {
        let inner = body.get("message").and_then(|m| m.as_object()).and_then(|m| m.keys().next().cloned()).unwrap_or_default();
        eprintln!("[daemon] {tag} {inner} {}", text.len());
        if std::env::var_os("NEOISM_RUNE_TRACE_BODIES").is_some() && text.len() < 4000 { eprintln!("[body] {text}"); }
    }
    // PTY output and lifecycle arrive unsolicited, without a reply envelope.
    if matches!(tag.as_str(), "PtyCreated" | "PtyOutput" | "PtyClosed" | "SessionCwd" | "SessionProgram" | "TerminalDirectoryChanged" | "TerminalDirectoryChangeFailed") {
        return Some(Inbound::Reply { family: "Pty".into(), request_id: 0, message: json!({ tag.clone(): body.clone() }) });
    }
    let family = tag.strip_suffix("Reply").unwrap_or(tag).to_owned();
    let request_id = body["request_id"].as_u64().unwrap_or(0);
    let message = body.get("message").cloned().unwrap_or_else(|| json!({ tag.clone(): body.clone() }));
    if family == "Database" {
        return Some(Inbound::Database { request_id, message: serde_json::from_value(message).map(Box::new).map_err(|e| e.to_string()) });
    }
    if family == "Crdt" {
        if let Ok(typed) = serde_json::from_value(message.clone()) { return Some(Inbound::Crdt { request_id, message: Box::new(typed) }); }
    }
    if family == "Editor" {
        if let Ok(typed) = serde_json::from_value(message.clone()) { return Some(Inbound::Editor(Box::new(typed))); }
    }
    if family == "Agent" {
        if let Ok(typed) = serde_json::from_value::<AgentServerMessage>(message.clone()) {
            return agent_event(typed);
        }
    }
    Some(Inbound::Reply { family, request_id, message })
}

fn agent_event(message: AgentServerMessage) -> Option<Inbound> {
    use base64::{Engine, engine::general_purpose::STANDARD};
    let message = match message {
        AgentServerMessage::ChatImageBase64 { session_id, source, data, preview } => {
            AgentServerMessage::ChatImage { session_id, source, bytes: STANDARD.decode(data).ok()?, preview }
        }
        other => other,
    };
    Some(Inbound::Agent(Box::new(message)))
}

#[test]
fn queued_appends_collapse_without_crossing_a_snapshot() {
    let inbox = Inbox::default();
    let delta = |text: &str| Inbound::Agent(Box::new(AgentServerMessage::ContentDelta {
        session_id: "personal".into(), message_id: "reply".into(), parent_message_id: None,
        kind: neoism_protocol::agent::ContentKind::Text, text: text.into(),
    }));
    for _ in 0..2000 { push(&inbox, &|| {}, delta("ab")); }
    push(&inbox, &|| {}, Inbound::Agent(Box::new(AgentServerMessage::HistoryChunk {
        session_id: "personal".into(), messages: vec![], next_cursor: None,
    })));
    push(&inbox, &|| {}, delta("live"));
    let queue = inbox.lock().unwrap();
    assert_eq!(queue.len(), 3);
    for (i, expected) in [(0, "ab".repeat(2000)), (2, "live".to_owned())] {
        let Inbound::Agent(msg) = &queue[i] else { panic!() };
        let AgentServerMessage::ContentDelta { text, .. } = msg.as_ref() else { panic!() };
        assert_eq!(*text, expected);
    }
}

#[test]
fn remote_chat_image_formats() {
    for message in [
        json!({"ChatImage":{"session_id":"s","source":"a.png","bytes":[0,255,1]}}),
        json!({"ChatImageBase64":{"session_id":"s","source":"a.png","data":"AP8B"}}),
    ] {
        let text = json!({"AgentReply":{"request_id":1,"message":message}}).to_string();
        let Some(Inbound::Agent(event)) = parse(&text) else { panic!() };
        assert_eq!(*event, AgentServerMessage::ChatImage { session_id:"s".into(), source:"a.png".into(), bytes:vec![0,255,1], preview:false });
    }
}

#[cfg(test)]
mod cleanup_tests {
    use super::*;

    #[test]
    #[cfg(unix)]
    fn neo_uses_authenticated_local_link_if_runtime_token_disappears() {
        // Isolate discovery from both the user's daemon and concurrent tests.
        if std::env::var_os("RUNE_TEST_NEO_PRIVATE_RUNTIME").is_none() {
            let tmp = tempfile::tempdir().unwrap();
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "daemon::cleanup_tests::neo_uses_authenticated_local_link_if_runtime_token_disappears"])
                .env_clear().env("HOME",tmp.path()).env("XDG_RUNTIME_DIR",tmp.path())
                .env("RUNE_TEST_NEO_PRIVATE_RUNTIME", tmp.path()).env("NEOISM_RUNE_NO_DAEMON", "1")
                .status().unwrap();
            assert!(status.success());
            return;
        }
        let root = PathBuf::from(std::env::var_os("RUNE_TEST_NEO_PRIVATE_RUNTIME").unwrap());
        assert_eq!(token_file(), root.join("neoism/daemon-token"));
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        std::fs::create_dir(token_file().parent().unwrap()).unwrap();
        let publish = |addr| std::fs::write(endpoint_file(), json!({"address":addr}).to_string()).unwrap();
        publish(address);
        std::fs::write(token_file(),"fixture\n").unwrap();
        let (d, inbox) = Daemon::start(|| {});
        let mut socket = tungstenite::accept(listener.accept().unwrap().0).unwrap();
        socket.read().unwrap();
        socket.send(Message::text(r#"{"WorkspaceReply":{"request_id":0,"message":{"HelloAck":{"accepted":true}}}}"#)).unwrap();
        let wait = |connected| {
            let start = Instant::now();
            while !inbox.lock().unwrap().iter().any(|e| match e {
                Inbound::Connected {..} => connected, Inbound::Disconnected(_) => !connected, _ => false,
            }) {
                assert!(start.elapsed() < Duration::from_secs(3));
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        wait(true);
        std::fs::remove_file(token_file()).unwrap();
        assert!(root_agent_http_endpoint(None).unwrap().1.is_none());
        let (url, bearer) = d.neo_endpoint(None).unwrap();
        assert_eq!(url.path(), "/agent/system");
        assert!(bearer.as_deref() == Some("fixture"));
        assert!(!token_file().exists());
        std::fs::write(token_file(), "replacement").unwrap();
        assert!(d.neo_endpoint(None).unwrap().1.as_deref() == Some("replacement"));
        std::fs::remove_file(token_file()).unwrap();
        publish("127.0.0.1:1".parse().unwrap());
        assert!(d.neo_endpoint(None).is_err());
        publish(address);
        socket.close(None).unwrap();
        wait(false);
        assert!(d.neo_endpoint(None).is_err());
    }

    #[test]
    fn closing_a_join_flushes_terminal_close_and_waits_for_workspace_reply() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("ws://{}/session", listener.local_addr().unwrap());
        let server = std::thread::spawn(move || {
            let (tcp, _) = listener.accept().unwrap();
            tcp.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            let mut socket = tungstenite::accept(tcp).unwrap();
            socket.read().unwrap(); // Hello
            socket.send(Message::text(r#"{"WorkspaceReply":{"request_id":0,"message":{"HelloAck":{}}}}"#)).unwrap();
            let terminal: Value = serde_json::from_str(socket.read().unwrap().to_text().unwrap()).unwrap();
            assert!(terminal["Pty"]["message"].get("ClosePty").is_some());
            let close: Value = serde_json::from_str(socket.read().unwrap().to_text().unwrap()).unwrap();
            assert_eq!(close["Workspace"]["message"]["CloseWindowWorkspace"]["workspace_id"], "joined");
            let id = close["Workspace"]["request_id"].as_u64().unwrap();
            socket.send(Message::text(json!({"WorkspaceReply":{"request_id":id,"message":{"HostWorkspaceTree":{}}}}).to_string())).unwrap();
            assert!(matches!(socket.read(), Ok(Message::Close(_))));
        });
        let (daemon, inbox) = Daemon::start_to(Some(Target { url, ..Default::default() }), || {});
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if inbox.lock().unwrap().iter().any(|e| matches!(e, Inbound::Connected { .. })) { break; }
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(5));
        }
        daemon.send(Family::Pty, json!({"ClosePty":{"session_id":"owned-shell"}}));
        let done = daemon.close("joined");
        drop(daemon);
        done.recv_timeout(Duration::from_secs(3)).unwrap();
        server.join().unwrap();
    }

    /// A daemon that hangs up (it restarted, the queue to this window overflowed while the
    /// machine slept) is dialed again, and the window is told the socket is a new one.
    #[test]
    fn a_dropped_connection_comes_back_marked_as_a_new_socket() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("ws://{}/session", listener.local_addr().unwrap());
        let server = std::thread::spawn(move || {
            for round in 0..2 {
                let (tcp, _) = listener.accept().unwrap();
                tcp.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
                let mut socket = tungstenite::accept(tcp).unwrap();
                socket.read().unwrap(); // Hello
                socket.send(Message::text(r#"{"WorkspaceReply":{"request_id":0,"message":{"HelloAck":{}}}}"#)).unwrap();
                if round == 0 { drop(socket); continue; }
                // A request made while there was no connection is sent on the new one.
                let queued: Value = serde_json::from_str(socket.read().unwrap().to_text().unwrap()).unwrap();
                assert!(queued["Agent"]["message"].get("ResumeStream").is_some());
            }
        });
        let (daemon, inbox) = Daemon::start_to(Some(Target { url, ..Default::default() }), || {});
        let wait = |want: bool| {
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                let found = { let mut inbox = inbox.lock().unwrap(); let at = inbox.iter().position(|e| matches!(e, Inbound::Connected { again } if *again == want)); at.map(|at| inbox.drain(..=at).count()) };
                if found.is_some() { break; }
                assert!(Instant::now() < deadline, "no Connected {{ again: {want} }}");
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        wait(false);
        daemon.send(Family::Agent, json!({"ResumeStream":{"session_id":"s"}}));
        wait(true);
        server.join().unwrap();
    }

    #[test]
    #[ignore = "wall-clock loopback exercise; requires OpenSSL 3+"]
    fn paired_tls_cycles() {
        use base64::{Engine, engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD}};
        let output = std::process::Command::new("openssl").args([
            "req", "-x509", "-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:P-256", "-nodes",
            "-keyout", "-", "-subj", "/CN=localhost", "-addext", "subjectAltName=IP:127.0.0.1",
            "-addext", "basicConstraints=critical,CA:FALSE",
        ]).output().unwrap();
        assert!(output.status.success());
        let pem = String::from_utf8(output.stdout).unwrap();
        let der = |kind| {
            let body = pem.split_once(&format!("-----BEGIN {kind}-----")).unwrap().1;
            STANDARD.decode(body.split("-----").next().unwrap().split_whitespace().collect::<String>()).unwrap()
        };
        let cert = der("CERTIFICATE");
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let target = Target {
            url: format!("wss://{}/mobile-device/session#{}", listener.local_addr().unwrap(), URL_SAFE_NO_PAD.encode(&cert)),
            auth_token: Some("fixture".into()), ..Default::default()
        };
        let config = rustls::ServerConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
            .with_safe_default_protocol_versions().unwrap().with_no_client_auth()
            .with_single_cert(vec![cert.into()], rustls::pki_types::PrivatePkcs8KeyDer::from(der("PRIVATE KEY")).into()).unwrap();
        let config = Arc::new(config);
        let start = Instant::now();
        let server = std::thread::spawn(move || {
            for pass in 0..2 {
                let (tcp, _) = listener.accept().unwrap();
                tcp.set_read_timeout(Some(Duration::from_secs(14))).unwrap();
                let tls = rustls::StreamOwned::new(rustls::ServerConnection::new(config.clone()).unwrap(), tcp);
                let mut ws = tungstenite::accept(tls).unwrap();
                assert!(ws.read().unwrap().to_text().unwrap().contains("mobile_prompt"));
                ws.send(Message::text(r#"{"WorkspaceReply":{"request_id":0,"message":{"HelloAck":{"accepted":true}}}}"#)).unwrap();
                for _ in 0..if pass == 0 { 3 } else { 1 } {
                    for _ in 0..40 {
                        ws.send(Message::text(r#"{"AgentReply":{"request_id":0,"message":{"CatalogActivity":{"session_id":"active","activity":"running","neo_completed":false}}}}"#)).unwrap();
                        std::thread::sleep(Duration::from_millis(200));
                    }
                    let ping: Value = serde_json::from_str(ws.read().unwrap().to_text().unwrap()).unwrap();
                    let nonce = ping["Workspace"]["message"]["Ping"]["nonce"].as_str().unwrap();
                    eprintln!("{:?} pong", start.elapsed());
                    ws.send(Message::text(json!({"WorkspaceReply":{"request_id":0,"message":{"Pong":{"nonce":nonce}}}}).to_string())).unwrap();
                }
                if pass == 1 {
                    ws.send(Message::text(r#"{"AgentReply":{"request_id":0,"message":{"SessionIdle":{"session_id":"active"}}}}"#)).unwrap();
                }
                eprintln!("{:?} peer close", start.elapsed());
                ws.close(None).unwrap();
            }
        });
        let (_daemon, inbox) = Daemon::start_to(Some(target), || {});
        let (mut connects, mut closes, mut running, mut idle) = (0, 0, 0, 0);
        while closes < 2 {
            assert!(start.elapsed() < Duration::from_secs(90));
            for event in inbox.lock().unwrap().drain(..) {
                match event {
                    Inbound::Connected { .. } => { connects += 1; eprintln!("{:?} connected", start.elapsed()); }
                    Inbound::Disconnected(_) => {
                        closes += 1;
                        eprintln!("{:?} disconnected running={running} idle={idle}", start.elapsed());
                        assert_eq!(running, if closes == 1 { 120 } else { 160 });
                    }
                    Inbound::Agent(m) => match *m {
                        AgentServerMessage::CatalogActivity { .. } => running += 1,
                        AgentServerMessage::SessionIdle { .. } => idle += 1,
                        _ => {}
                    },
                    _ => {}
                }
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        server.join().unwrap();
        assert_eq!((connects, idle), (2, 1));
    }

    #[test]
    fn paired_socket_checks_destination_and_forwards_correlated_receipt() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let target = Target { url: format!("ws://{}/session", listener.local_addr().unwrap()), ..Default::default() };
        let server = std::thread::spawn(move || {
            let (tcp, _) = listener.accept().unwrap();
            tcp.set_read_timeout(Some(Duration::from_secs(4))).unwrap();
            let mut socket = tungstenite::accept(tcp).unwrap();
            socket.read().unwrap();
            socket.send(Message::text(r#"{"WorkspaceReply":{"request_id":0,"message":{"HelloAck":{}}}}"#)).unwrap();
            socket.send(Message::text(r#"{"AgentReply":{"request_id":0,"message":"MobilePromptReady"}}"#)).unwrap();
            let wire: Value = serde_json::from_str(socket.read().unwrap().to_text().unwrap()).unwrap();
            let prompt = &wire["MobilePrompt"]["message"]["SubmitPrompt"];
            assert_eq!(prompt["message_id"], "right-host");
            assert_eq!(prompt["session_id"], "personal");
            socket.send(Message::text(json!({"AgentReply":{"request_id":wire["MobilePrompt"]["request_id"],"message":{
                "MobilePromptReceipt":{"session_id":"personal","message_id":"right-host","accepted":true,"retryable":false,"error":null}
            }}}).to_string())).unwrap();
        });
        let (daemon, inbox) = Daemon::start_to(Some(target.clone()), || {});
        let wait = |predicate: fn(&AgentServerMessage) -> bool| {
            let deadline = Instant::now() + Duration::from_secs(5);
            while !inbox.lock().unwrap().iter().any(|e| matches!(e, Inbound::Agent(m) if predicate(m))) {
                assert!(Instant::now() < deadline);
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        wait(|m| matches!(m, AgentServerMessage::MobilePromptReady));
        for (id, destination) in [("wrong-host", Target::default()), ("right-host", target)] {
            let request = serde_json::from_value(json!({"SubmitPrompt":{"session_id":"personal","message_id":id,"text":"test","attachments":[],"delivery":"steer"}})).unwrap();
            daemon.paired_prompt(Family::MobilePrompt, destination, request);
        }
        wait(|m| matches!(m, AgentServerMessage::MobilePromptReceipt { accepted: true, message_id, .. } if message_id == "right-host"));
        server.join().unwrap();
    }

    #[test]
    fn queued_request_survives_a_refused_handshake() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("ws://{}/session", listener.local_addr().unwrap());
        let (daemon, _inbox) = Daemon::start_to(Some(Target { url, ..Default::default() }), || {});
        daemon.send(Family::Agent, json!({"ResumeStream":{"session_id":"s"}}));
        for accepted in [false, true] {
            let (tcp, _) = listener.accept().unwrap();
            tcp.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
            let mut socket = tungstenite::accept(tcp).unwrap();
            socket.read().unwrap(); // Hello
            let ack = json!({"WorkspaceReply":{"request_id":0,"message":{"HelloAck":{"accepted":accepted}}}});
            socket.send(Message::text(ack.to_string())).unwrap();
            if accepted {
                let queued: Value = serde_json::from_str(socket.read().unwrap().to_text().unwrap()).unwrap();
                assert_eq!(queued["Agent"]["message"]["ResumeStream"]["session_id"], "s");
            } else {
                assert!(!matches!(socket.read(), Ok(Message::Text(_))));
            }
        }
    }

    #[test]
    fn a_quiet_connection_is_asked_and_one_that_does_not_answer_is_dead() {
        let start = Instant::now();
        let wall = SystemTime::now();
        let at = |seconds: f32| start + Duration::from_secs_f32(seconds);
        let mut live = Liveness::new(start, wall);
        // The loop turns every few milliseconds; here every 100 ms, up to `until` seconds.
        // Returns what the turns said besides `Quiet`.
        let mut turned = 0u32;
        let mut run = |live: &mut Liveness, until: f32| {
            let mut said = Vec::new();
            while (turned as f32) / 10.0 < until {
                turned += 1;
                let passed = Duration::from_millis(u64::from(turned) * 100);
                match live.tick(start + passed, wall + passed) { Beat::Quiet => {} beat => said.push((turned, beat)) }
            }
            said
        };
        // Traffic keeps it from being asked at all.
        assert_eq!(run(&mut live, 8.0), []);
        live.heard(at(8.0));
        assert_eq!(run(&mut live, 17.9), []);
        // Ten quiet seconds: asked once, then waited for.
        assert_eq!(run(&mut live, 20.0), [(180, Beat::Ping(1))]);
        // Whatever else arrives meanwhile is not the answer: only the answer is.
        live.heard(at(21.0));
        assert_eq!(run(&mut live, 25.0), []);
        assert!(!live.answered(1, at(25.0)), "answered, and not because of a wake");
        // The next one is never answered: one confirmation, then dead.
        assert_eq!(run(&mut live, 42.9), [(350, Beat::Ping(2))]);
        assert_eq!(run(&mut live, 43.0), [(430, Beat::Ping(2))]);
        assert_eq!(run(&mut live, 47.0), [(470, Beat::Dead)]);
    }

    #[test]
    fn paired_foreground_traffic_during_delayed_pong_keeps_the_connection() {
        let start = Instant::now();
        let wall = SystemTime::now();
        let mut live = Liveness::new(start, wall);
        let mut pings = Vec::new();
        for sec in 1..=45 {
            let elapsed = Duration::from_secs(sec);
            let now = start + elapsed;
            if (11..=23).contains(&sec) {
                live.paired_event(now);
            }
            match live.tick(now, wall + elapsed) {
                Beat::Quiet => {}
                Beat::Ping(n) => pings.push((sec,n)),
                Beat::Dead => {
                    assert_eq!(sec,45,"redial while active or before the silent peer's deadlines");
                    assert_eq!(pings, [(10,1),(33,2),(41,2)]);
                    return;
                }
            }
        }
        panic!("the silent host never went offline");
    }

    #[test]
    fn paired_wake_still_requires_a_current_pong() {
        let start = Instant::now();
        let wall = SystemTime::now();
        let mut live = Liveness::new(start, wall);
        let resumed = wall + Duration::from_secs(60);
        assert_eq!(live.tick(start, resumed), Beat::Ping(1));
        for sec in 1..=8 {
            let elapsed = Duration::from_secs(sec);
            live.paired_event(start + elapsed);
            let expected = match sec { 4 => Beat::Ping(1), 8 => Beat::Dead, _ => Beat::Quiet };
            assert_eq!(live.tick(start + elapsed, resumed + elapsed), expected);
        }
    }

    #[test]
    fn waking_from_sleep_asks_at_once_and_says_so_when_answered() {
        let start = Instant::now();
        let wall = SystemTime::now();
        let mut live = Liveness::new(start, wall);
        assert_eq!(live.tick(start + Duration::from_millis(8), wall + Duration::from_millis(8)), Beat::Quiet);
        // The lid closes for an hour: the wall clock moves, this thread's clock barely does.
        let woke = start + Duration::from_millis(16);
        let wall = wall + Duration::from_secs(3600);
        assert_eq!(live.tick(woke, wall), Beat::Ping(1));
        // What was buffered before the sleep arrives first and proves nothing.
        live.paired_event(woke);
        assert_eq!(live.tick(woke + Duration::from_secs(1), wall + Duration::from_secs(1)), Beat::Quiet);
        assert!(live.answered(1, woke + Duration::from_secs(1)), "the window is told it woke");
        assert!(!live.answered(1, woke + Duration::from_secs(1)), "once");
        // A slow resume can answer after the first deadline without losing the socket.
        let mut live = Liveness::new(start, wall);
        assert_eq!(live.tick(woke, wall + Duration::from_secs(60)), Beat::Ping(1));
        assert_eq!(live.tick(woke + Duration::from_secs(3), wall + Duration::from_secs(63)), Beat::Quiet);
        assert_eq!(live.tick(woke + Liveness::WAKE_ANSWER, wall + Duration::from_secs(64)), Beat::Ping(1));
        assert!(live.answered(1, woke + Duration::from_secs(5)));
        assert!(!live.answered(1, woke + Duration::from_secs(6)));
    }

    #[test]
    fn a_pong_is_recognised_by_its_nonce() {
        let pong = parse(r#"{"WorkspaceReply":{"request_id":0,"message":{"Pong":{"nonce":"rune-7"}}}}"#).unwrap();
        assert_eq!(pong_nonce(&pong), Some(7));
        let other = parse(r#"{"WorkspaceReply":{"request_id":0,"message":{"HelloAck":{}}}}"#).unwrap();
        assert_eq!(pong_nonce(&other), None);
    }
}
