//! TLS listener for scoped phone sessions and explicitly granted full workspace sessions.

use super::{extract_bearer, socket::ServiceServerMessage};
use crate::agent::{self, mobile::MobileAgent};
use axum::{
    extract::{ws::{Message, WebSocket, WebSocketUpgrade}, ConnectInfo, DefaultBodyLimit, Path, State},
    http::{header, HeaderMap, StatusCode, Uri},
    response::{IntoResponse, Response},
    routing::{delete, get, post},
    Json, Router,
};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use hyper::server::conn::http1;
use hyper_util::{rt::TokioIo, service::TowerToHyperService};
use neoism_protocol::{agent::{AgentClientMessage, AgentServerMessage, MOBILE_CHAT_MAX_MESSAGE_BYTES}, workspace::WorkspaceServerMessage};
use neoism_protocol::files::FilesServerMessage;
use neoism_protocol::agent::{read_neo_avatar, config_neo_avatar, NeoAvatar, NeoProfileUpdate};
use parking_lot::Mutex;
use rand::{rngs::OsRng, RngCore};
use rustls::pki_types::{pem::PemObject, CertificateDer, PrivateKeyDer};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{fs, io, path::{Path as FsPath, PathBuf}};
use std::{collections::HashMap, net::{IpAddr, SocketAddr}, sync::Arc, time::{Duration, Instant}};
use subtle::ConstantTimeEq;
use tokio::{net::TcpListener, sync::{watch, Semaphore}, task::JoinHandle, time::timeout};
use url::Url;
use uuid::Uuid;

#[cfg(any(target_os = "macos", target_os = "linux", windows))]
mod provision;
mod quick;
mod scoped_files;
use scoped_files::FileScope;

const INVITE_TTL: Duration = Duration::from_secs(60);
const MAX_INVITES: usize = 16;
const MAX_DEVICES: usize = 64;
const MAX_PASSWORD_ATTEMPTS: u8 = 5;

type Digest32 = [u8; 32];

#[derive(Clone)]
struct MobileState {
    avatar_path: PathBuf,
    // Host-selected workspace, never a path supplied by a paired client.
    workspace_root: PathBuf,
    ca: Option<String>,
    origin: Url,
    name: String,
    operator_key: Digest32,
    agent_endpoint: String,
    credentials: Arc<Mutex<Credentials>>,
    sessions: Arc<Semaphore>,
}

#[cfg_attr(test, derive(Default))]
struct Credentials {
    invites: HashMap<Digest32, Invite>,
    devices: HashMap<Digest32, Device>,
    // Only isolated router tests run without backing storage.
    store: Option<RegistryStore>,
}

struct Invite {
    workspace: bool,
    expires: Instant,
    password: Digest32,
    remaining_attempts: u8,
    file_scope: Option<FileScope>,
}

struct Device {
    workspace: bool,
    info: DeviceInfo,
    file_scope: Option<FileScope>,
    // Dropping the sender terminates all active sessions for this device.
    // None while a failed durable revoke awaits retry. Keep its ID listable,
    // but neither existing nor new sessions may use this credential.
    alive: Option<watch::Sender<()>>,
}

#[derive(Clone, Deserialize, Serialize)]
struct DeviceInfo {
    device_id: Uuid,
    device_label: String,
}

// This is the entire on-disk schema. Invites, passwords, plaintext bearers,
// and session handles have no representation here.
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct StoredDevice {
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    workspace: bool,
    token_hash: Digest32,
    info: DeviceInfo,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    file_scope: Option<FileScope>,
}

struct AuthenticatedDevice {
    workspace: bool,
    label: String,
    alive: watch::Receiver<()>,
    file_scope: Option<FileScope>,
}

const REGISTRY_FILE: &str = "devices-v1.json";

struct RegistryStore {
    dir: PathBuf,
    // One live authoritative device map, even across multiple daemon processes.
    // Lock a stable sibling, not the inode replaced on each write.
    lock: fs::File,
}

impl Drop for RegistryStore {
    fn drop(&mut self) {
        let _ = self.lock.unlock();
    }
}

fn private_options() -> fs::OpenOptions {
    let mut opts = fs::OpenOptions::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    opts
}

fn check_private(path: &FsPath, directory: bool) -> anyhow::Result<()> {
    let metadata = fs::symlink_metadata(path)?;
    anyhow::ensure!(if directory { metadata.is_dir() } else { metadata.is_file() }, "unexpected mobile registry file type");
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        anyhow::ensure!(metadata.uid() == unsafe { libc::geteuid() } && metadata.mode() & 0o077 == 0,
            "mobile registry requires owner-only permissions");
    }
    #[cfg(windows)]
    anyhow::ensure!(crate::windows_acl::check_owner_only(path)?, "mobile registry requires owner-only permissions");
    Ok(())
}

impl RegistryStore {
    fn open(root: &FsPath) -> anyhow::Result<Self> {
        anyhow::ensure!(root.is_absolute(), "mobile registry requires an absolute user state directory");
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.recursive(true).create(root)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let meta = fs::symlink_metadata(root)?;
            anyhow::ensure!(meta.is_dir() && meta.uid() == unsafe { libc::geteuid() } && meta.mode() & 0o022 == 0,
                "mobile registry state root must be user-owned and not writable by others");
        }
        let dir = root.join("mobile-device");
        match builder.recursive(false).create(&dir) {
            Ok(()) => {
                #[cfg(unix)]
                fs::File::open(root)?.sync_all()?;
                #[cfg(windows)]
                crate::windows_acl::harden_owner_only(&dir)?;
            }
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => (),
            Err(err) => return Err(err.into()),
        }
        check_private(&dir, true)?;
        let lock_path = dir.join("registry.lock");
        let lock = private_options().read(true).write(true).create(true).truncate(false).open(&lock_path)?;
        #[cfg(windows)]
        crate::windows_acl::harden_owner_only(&lock_path)?;
        check_private(&lock_path, false)?;
        lock.try_lock().map_err(|e| anyhow::anyhow!("cannot lock mobile device registry: {e}"))?;
        Ok(Self { dir, lock })
    }

    fn load(&self) -> anyhow::Result<Vec<StoredDevice>> {
        let path = self.dir.join(REGISTRY_FILE);
        match fs::symlink_metadata(&path) {
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            result => { result?; }
        }
        check_private(&path, false)?;
        let file = private_options().read(true).open(path)?;
        // Allow up to MAX_DEVICES bounded UTF-8 scope paths, including JSON escapes.
        anyhow::ensure!(file.metadata()?.len() <= 2 * 1024 * 1024, "oversized mobile registry");
        let devices: Vec<StoredDevice> = serde_json::from_reader(file)?;
        anyhow::ensure!(devices.len() <= MAX_DEVICES, "too many stored mobile devices");
        Ok(devices)
    }

    fn replace(&self, devices: &[StoredDevice]) -> io::Result<()> {
        let tmp = self.dir.join(format!(".{}.tmp", Uuid::new_v4()));
        let file = private_options().write(true).create_new(true).open(&tmp)?;
        let result = (|| {
            #[cfg(windows)]
            crate::windows_acl::harden_owner_only(&tmp)?;
            serde_json::to_writer(&file, devices)?;
            file.sync_all()?;
            drop(file);
            fs::rename(&tmp, self.dir.join(REGISTRY_FILE))?;
            #[cfg(unix)]
            fs::File::open(&self.dir)?.sync_all()?;
            Ok(())
        })();
        if result.is_err() { let _ = fs::remove_file(tmp); }
        result
    }
}

fn write_error(err: io::Error) -> StatusCode {
    tracing::error!(%err, "could not commit mobile device registry");
    StatusCode::INTERNAL_SERVER_ERROR
}

fn digest(value: &str) -> Digest32 {
    Sha256::digest(value.as_bytes()).into()
}

fn password_digest(code: &str, password: &str) -> Digest32 {
    // The opaque code is a fresh 256-bit salt. Only digests are retained, in
    // memory; guessing with a live code is bounded separately under the lock.
    let mut hash = Sha256::new();
    hash.update(code.as_bytes());
    hash.update(password.as_bytes());
    hash.finalize().into()
}

fn secret(prefix: &str) -> String {
    let mut bytes = [0; 32];
    OsRng.fill_bytes(&mut bytes);
    format!("{prefix}{}", URL_SAFE_NO_PAD.encode(bytes))
}

impl Credentials {
    fn open_default() -> anyhow::Result<Self> {
        Self::open(&crate::persistence::resolve_state_dir(None))
    }

    fn open(root: &FsPath) -> anyhow::Result<Self> {
        let store = RegistryStore::open(root)?;
        let mut devices = HashMap::new();
        let mut ids = std::collections::HashSet::new();
        for StoredDevice { token_hash, info, file_scope, workspace } in store.load()? {
            anyhow::ensure!(ids.insert(info.device_id) && !devices.contains_key(&token_hash), "duplicate stored mobile device");
            // Never re-resolve a stored grant through potentially changed symlinks.
            anyhow::ensure!(file_scope.as_ref().is_none_or(FileScope::valid_stored), "invalid stored mobile file scope");
            anyhow::ensure!(!workspace || file_scope.is_some(), "missing workspace grant root");
            devices.insert(token_hash, Device { info, file_scope, workspace, alive: Some(watch::channel(()).0) });
        }
        Ok(Self { devices, invites: HashMap::new(), store: Some(store) })
    }

    fn persist_change(&self, add: Option<StoredDevice>) -> Result<(), StatusCode> {
        if let Some(store) = &self.store {
            let devices = self.devices.iter().filter(|(_, device)| device.alive.is_some())
                .map(|(hash, device)| StoredDevice { token_hash: *hash, info: device.info.clone(), file_scope: device.file_scope.clone(), workspace: device.workspace })
                .chain(add).collect::<Vec<_>>();
            store.replace(&devices).map_err(write_error)?;
        }
        Ok(())
    }

    #[cfg(test)]
    fn mint(&mut self, password: &str, now: Instant, file_scope: Option<FileScope>) -> Result<String, StatusCode> {
        self.mint_with_grant(password, now, file_scope, false)
    }

    fn mint_with_grant(&mut self, password: &str, now: Instant, file_scope: Option<FileScope>, workspace: bool) -> Result<String, StatusCode> {
        self.invites.retain(|_, invite| invite.expires > now);
        if self.invites.len() >= MAX_INVITES || self.devices.len() >= MAX_DEVICES {
            return Err(StatusCode::TOO_MANY_REQUESTS);
        }
        let code = secret("ndi_");
        self.invites.insert(digest(&code), Invite {
            workspace,
            expires: now + INVITE_TTL,
            password: password_digest(&code, password),
            remaining_attempts: MAX_PASSWORD_ATTEMPTS,
            file_scope,
        });
        Ok(code)
    }

    #[cfg(test)]
    fn claim(&mut self, code: &str, label: String, password: &str, now: Instant) -> Result<String, StatusCode> {
        self.redeem(code, label, password, now, false).map(|reply| reply.token)
    }

    fn redeem(&mut self, code: &str, label: String, password: &str, now: Instant, request_workspace: bool) -> Result<ClaimReply, StatusCode> {
        self.invites.retain(|_, invite| invite.expires > now);
        let key = digest(code);
        let invite = self.invites.get_mut(&key).ok_or(StatusCode::UNAUTHORIZED)?;
        if !bool::from(invite.password.ct_eq(&password_digest(code, password))) {
            invite.remaining_attempts -= 1;
            if invite.remaining_attempts == 0 {
                self.invites.remove(&key);
            }
            return Err(StatusCode::UNAUTHORIZED);
        }
        if self.devices.len() >= MAX_DEVICES {
            return Err(StatusCode::TOO_MANY_REQUESTS);
        }
        let token = secret("ndm_");
        let token_hash = digest(&token);
        let info = DeviceInfo { device_id: Uuid::new_v4(), device_label: label };
        let file_scope = invite.file_scope.clone();
        // The folder is a starting location, not a sandbox for the full host socket.
        let workspace = invite.workspace && request_workspace;
        let workspace_root = if workspace { file_scope.as_ref().map(|scope| scope.path().to_owned()) } else { None };
        self.persist_change(Some(StoredDevice { token_hash, info: info.clone(), file_scope: file_scope.clone(), workspace }))?;
        self.invites.remove(&key);
        let workspace_id = workspace.then_some(info.device_id);
        self.devices.insert(token_hash, Device { info, file_scope, workspace, alive: Some(watch::channel(()).0) });
        Ok(ClaimReply { token, workspace_root, workspace_id })
    }

    fn authenticate(&self, token: &str) -> Option<AuthenticatedDevice> {
        if !token.starts_with("ndm_") || token.len() != 47 {
            return None;
        }
        let device = self.devices.get(&digest(token))?;
        Some(AuthenticatedDevice {
            workspace: device.workspace,
            label: device.info.device_label.clone(),
            alive: device.alive.as_ref()?.subscribe(),
            file_scope: device.file_scope.clone(),
        })
    }

    fn revoke(&mut self, id: Uuid) -> Result<bool, StatusCode> {
        let Some((&hash, device)) = self.devices.iter_mut().find(|(_, d)| d.info.device_id == id) else {
            return Ok(false);
        };
        device.alive = None;
        crate::project_sync::revoked(&hash);
        self.persist_change(None)?;
        self.devices.remove(&hash);
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn(crate::office_sync::revoke(crate::office_sync::peer_digest(&hash)));
        }
        Ok(true)
    }
}

fn operator_allowed(state: &MobileState, peer: Option<ConnectInfo<SocketAddr>>, headers: &HeaderMap) -> bool {
    // No forwarded headers are trusted. Unix sockets lack ConnectInfo and
    // still require the dedicated operator key, as does genuine loopback TCP.
    peer.is_none_or(|ConnectInfo(addr)| addr.ip().is_loopback())
        && !headers.contains_key(header::ORIGIN)
        && extract_bearer(headers).is_some_and(|key| bool::from(state.operator_key.ct_eq(&digest(&key))))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MintBody { password: String }

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ClaimBody {
    code: String,
    device_label: String,
    #[serde(default)] password: String,
    #[serde(default)] workspace: bool,
}

#[derive(Serialize)]
struct InviteReply {
    invite: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    file_scope_granted: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    workspace_granted: Option<bool>,
}

#[derive(Serialize)]
struct ClaimReply {
    token: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    workspace_id: Option<Uuid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    workspace_root: Option<String>,
}

fn valid_password(password: &str) -> bool {
    !password.trim().is_empty() && password.len() <= 256 && !password.chars().any(char::is_control)
}

fn private_json(value: impl Serialize) -> Response {
    ([(header::CACHE_CONTROL, "no-store")], Json(value)).into_response()
}

async fn invite(State(state): State<MobileState>, peer: Option<ConnectInfo<SocketAddr>>, headers: HeaderMap, Json(body): Json<MintBody>) -> Result<Response, StatusCode> {
    if !operator_allowed(&state, peer, &headers) {
        return Err(StatusCode::FORBIDDEN);
    }
    if !valid_password(&body.password) {
        return Err(StatusCode::BAD_REQUEST);
    }
    mint_invite(&state, &body.password, None, false).await
}

async fn mint_invite(state: &MobileState, password: &str, file_scope: Option<FileScope>, workspace: bool) -> Result<Response, StatusCode> {
    let root = state.workspace_root.clone();
    let file_scope = Some(tokio::task::spawn_blocking(move || {
        file_scope.or_else(|| FileScope::workspace_default(&root))
    }).await.map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
        .ok_or(StatusCode::SERVICE_UNAVAILABLE)?);
    let file_scope_granted = file_scope.as_ref().map(|_| true);
    let code = state.credentials.lock().mint_with_grant(password, Instant::now(), file_scope, workspace)?;
    let mut uri = Url::parse("neoism://device").expect("static invite URI");
    uri.query_pairs_mut()
        .append_pair("origin", state.origin.as_str().trim_end_matches('/'))
        .append_pair("code", &code)
        .append_pair("name", &state.name);
    if let Some(ca) = &state.ca { uri.query_pairs_mut().append_pair("ca", ca); }
    if password.is_empty() { uri.query_pairs_mut().append_pair("v", "2"); }
    Ok(private_json(InviteReply { invite: uri.into(), file_scope_granted, workspace_granted: workspace.then_some(true) }))
}

async fn claim(State(state): State<MobileState>, uri: Uri, Json(body): Json<ClaimBody>) -> Result<Response, StatusCode> {
    let label = body.device_label.trim();
    if uri.query().is_some() || (!body.password.is_empty() && !valid_password(&body.password)) || label.is_empty() || label.len() > 128 || label.chars().any(char::is_control) {
        return Err(StatusCode::BAD_REQUEST);
    }
    let reply = state.credentials.lock().redeem(&body.code, label.into(), &body.password, Instant::now(), body.workspace)?;
    Ok(private_json(reply))
}

async fn devices(State(state): State<MobileState>, peer: Option<ConnectInfo<SocketAddr>>, headers: HeaderMap) -> Result<Response, StatusCode> {
    if !operator_allowed(&state, peer, &headers) {
        return Err(StatusCode::FORBIDDEN);
    }
    Ok(private_json(state.credentials.lock().devices.values().map(|d| d.info.clone()).collect::<Vec<_>>()))
}

async fn revoke(State(state): State<MobileState>, peer: Option<ConnectInfo<SocketAddr>>, headers: HeaderMap, Path(id): Path<Uuid>) -> StatusCode {
    if !operator_allowed(&state, peer, &headers) {
        return StatusCode::FORBIDDEN;
    }
    match state.credentials.lock().revoke(id) {
        Ok(true) => StatusCode::NO_CONTENT,
        Ok(false) => StatusCode::NOT_FOUND,
        Err(status) => status,
    }
}

async fn upgrade(State(state): State<MobileState>, uri: Uri, headers: HeaderMap, ws: WebSocketUpgrade) -> Result<Response, StatusCode> {
    if uri.query().is_some() {
        return Err(StatusCode::BAD_REQUEST);
    }
    let token = extract_bearer(&headers).ok_or(StatusCode::UNAUTHORIZED)?;
    let AuthenticatedDevice { label, mut alive, file_scope, .. } = state.credentials.lock().authenticate(&token)
        .filter(|device| !device.workspace)
        .ok_or(StatusCode::UNAUTHORIZED)?;
    let personal_grant = Some(format!("{:x}", Sha256::digest(token.as_bytes())));
    let permit = state.sessions.clone().try_acquire_owned().map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    // Unified pairing policy: old scope-less credentials inherit this host's
    // workspace read-only. Keep explicit grants unchanged, including wider roots.
    // Resolve only after authentication and off the async executor. This is a
    // session policy, not a destructive rewrite of the backward-compatible store.
    let root = state.workspace_root.clone();
    let file_scope = tokio::task::spawn_blocking(move || {
        file_scope.or_else(|| FileScope::workspace_default(&root))
    }).await.map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    Ok(ws.max_frame_size(MOBILE_CHAT_MAX_MESSAGE_BYTES).max_message_size(MOBILE_CHAT_MAX_MESSAGE_BYTES).on_upgrade(move |mut socket| async move {
        let _permit = permit;
        let session_alive = alive.clone();
        tokio::select! {
            biased;
            _ = alive.changed() => tracing::debug!("mobile chat ended: credential invalidated"),
            _ = session(&mut socket, state.agent_endpoint, label, file_scope, state.avatar_path, session_alive, personal_grant) => return,
        }
        // The session is cancelled before notifying the peer. Don't rely on
        // TCP teardown for notification or let a stalled peer retain a slot.
        let _ = timeout(Duration::from_millis(500), socket.send(Message::Close(None))).await;
    }))
}

/// The scoped session never dispatches through the general services router.
#[derive(Deserialize)]
enum Input {
    Workspace { #[serde(default)] request_id: u64, message: WorkspaceInput },
    Agent { request_id: u64, message: AgentClientMessage },
    MobilePrompt { request_id: u64, message: AgentClientMessage },
    // Paired chat grants presentation edits only, not arbitrary host configuration.
    NeoProfile { request_id: u64, message: NeoProfileUpdate },
    // Ignore workspace_root entirely; only the credential can select the root.
    Files { request_id: u64, message: scoped_files::Request },
}

#[derive(Deserialize)]
enum WorkspaceInput {
    // Ignore legacy client identity/token fields; the upgrade is authoritative.
    Hello {
        #[serde(default)] neo_appearance: bool,
        #[serde(default)] neo_profile: bool,
        #[serde(default)] mobile_prompt: bool,
    },
    Ping { nonce: String },
}

async fn send(socket: &mut WebSocket, reply: ServiceServerMessage) -> bool {
    let Ok(text) = serde_json::to_string(&reply) else {
        tracing::warn!("mobile chat ended: serialization failed");
        return false;
    };
    let bytes = text.len();
    match timeout(Duration::from_secs(10), socket.send(Message::Text(text))).await {
        Ok(Ok(())) => true,
        Ok(Err(_)) => { tracing::debug!(bytes, "mobile chat ended: write failed"); false }
        Err(_) => { tracing::warn!(bytes, "mobile chat ended: write timeout"); false }
    }
}

fn workspace_reply(request_id: u64, message: WorkspaceServerMessage) -> ServiceServerMessage {
    ServiceServerMessage::WorkspaceReply { request_id, message }
}

fn agent_reply(request_id: u64, message: AgentServerMessage) -> ServiceServerMessage {
    ServiceServerMessage::AgentReply { request_id, message }
}

fn files_reply(request_id: u64, message: FilesServerMessage) -> ServiceServerMessage {
    ServiceServerMessage::FilesReply { request_id, message }
}

async fn hello(socket: &mut WebSocket) -> Option<(u64, bool, bool, bool)> {
    while let Some(Ok(frame)) = socket.recv().await {
        match frame {
            Message::Ping(_) | Message::Pong(_) => continue,
            Message::Text(text) => match serde_json::from_str(&text).ok()? {
                Input::Workspace { request_id, message: WorkspaceInput::Hello { neo_appearance, neo_profile, mobile_prompt } } =>
                    return Some((request_id, neo_appearance, neo_profile, mobile_prompt)),
                _ => return None,
            },
            _ => return None,
        }
    }
    None
}

async fn session(socket: &mut WebSocket, endpoint: String, label: String, file_scope: Option<FileScope>, avatar_path: PathBuf, alive: watch::Receiver<()>, personal_grant: Option<String>) {
    let Ok(Some((request_id, neo_appearance, neo_profile, mobile_prompt))) = timeout(Duration::from_secs(5), hello(socket)).await else { return; };
    if !send(socket, workspace_reply(request_id, WorkspaceServerMessage::HelloAck {
        accepted: true, reason: Some("mobile device bearer".into()), peer_identity: None,
        connected_host_id: Some(crate::workspace::machine_host_id()), workspace_lifecycle: false,
        server_version: Some(env!("CARGO_PKG_VERSION").into()),
    })).await { return; }
    if mobile_prompt && !send(socket, agent_reply(request_id, AgentServerMessage::MobilePromptReady)).await { return; }
    if let Some(scope) = &file_scope {
        if !send(socket, files_reply(0, scope.locations())).await { return; }
    }
    let (tx, mut rx) = agent::reply_queue::channel();
    let mut agent = MobileAgent::new(endpoint, label, tx);
    if let Some(grant) = personal_grant { agent.allow_personal_handoff(grant); }
    let mut avatar_tick = tokio::time::interval(Duration::from_secs(2));
    avatar_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    // The profile subscription supersedes the legacy read-only appearance stream.
    let profile = neo_profile.then(|| Uuid::new_v4().to_string());
    let mut previous = None;
    // Keep one read in flight across select turns. A slow filesystem or a busy
    // blocking pool must not stop the session from answering heartbeats.
    let mut refresh = None;
    loop {
        let reply = tokio::select! {
            _ = avatar_tick.tick(), if (neo_appearance || neo_profile) && refresh.is_none() => {
                refresh = Some(Box::pin(host_avatar(&avatar_path, previous.is_none())));
                continue;
            }
            current = async { refresh.as_mut().unwrap().await }, if refresh.is_some() => {
                refresh = None;
                if previous.as_ref() == Some(&current) { continue; }
                previous = Some(current.clone());
                if let Some(session) = &profile {
                    profile_reply(session, 0, current, None)
                } else {
                    let Ok(avatar) = current else { continue; };
                    agent_reply(0, AgentServerMessage::NeoAppearance(avatar))
                }
            }
            event = rx.recv() => match event {
                Some(message) => agent_reply(0, message),
                None => { tracing::warn!("mobile chat ended: reply queue closed"); return; }
            },
            result = agent.reap(), if agent.has_jobs() => match result {
                Some((request_id, message)) => agent_reply(request_id, message),
                None => continue,
            },
            // Publish the socket's initial snapshot before processing pipelined edits.
            frame = socket.recv(), if !neo_profile || previous.is_some() => match frame {
                Some(Ok(Message::Text(text))) => match serde_json::from_str(&text) {
                    Ok(Input::Workspace { request_id, message: WorkspaceInput::Ping { nonce } }) =>
                        workspace_reply(request_id, WorkspaceServerMessage::Pong { nonce }),
                    Ok(Input::NeoProfile { request_id, message }) => {
                        if let Some(session) = &profile {
                            // Never publish a pre-edit snapshot after the edit response.
                            refresh = None;
                            let result = if message.session != *session || request_id == 0 {
                                Err("Invalid Neo profile session or request ID")
                            } else {
                                update_avatar(avatar_path.clone(), alive.clone(), message).await
                            };
                            // On conflict return the host's current value, never the client's guess.
                            let error = result.as_ref().err().copied();
                            let current = match result {
                                Ok(avatar) => Ok(avatar),
                                Err(_) => read_avatar(&avatar_path).await,
                            };
                            previous = Some(current.clone());
                            profile_reply(session, request_id, current, error)
                        } else {
                            agent_reply(request_id, AgentServerMessage::Error { message: "Neo profile not negotiated".into() })
                        }
                    }
                    Ok(Input::MobilePrompt { request_id, message }) if mobile_prompt => {
                        match agent.mobile_prompt(request_id, message) {
                            Some(reply) => agent_reply(request_id, reply),
                            None => continue,
                        }
                    }
                    Ok(Input::MobilePrompt { request_id, .. }) => agent_reply(request_id,
                        AgentServerMessage::Error { message: "Mobile prompts not negotiated".into() }),
                    Ok(Input::Agent { request_id, message }) => match agent.admit(message) {
                        Ok(()) => continue,
                        Err(message) => agent_reply(request_id, AgentServerMessage::Error { message: message.into() }),
                    },
                    Ok(Input::Files { request_id, message }) => match &file_scope {
                        Some(scope) => files_reply(request_id, scoped_files::dispatch(scope.clone(), message).await),
                        None => workspace_reply(0, WorkspaceServerMessage::Error { message: "Not allowed on mobile chat".into() }),
                    },
                    _ => workspace_reply(0, WorkspaceServerMessage::Error { message: "Not allowed on mobile chat".into() }),
                },
                Some(Ok(Message::Ping(_) | Message::Pong(_))) => continue,
                other => {
                    let reason = match other {
                        Some(Ok(Message::Close(_))) => "peer-close",
                        Some(Err(_)) => "read-error",
                        None => "eof",
                        _ => "unsupported-frame",
                    };
                    tracing::debug!(reason, "mobile chat ended");
                    return;
                }
            },
        };
        if !send(socket, reply).await { return; }
    }
}

type AvatarResult = Result<NeoAvatar, &'static str>;

async fn read_avatar(path: &FsPath) -> AvatarResult {
    host_avatar(path, false).await
}

async fn host_avatar(path: &FsPath, initial: bool) -> AvatarResult {
    let path = path.to_owned();
    tokio::task::spawn_blocking(move || if initial {
        config_neo_avatar(&path, &neoism_agent_service_api::server_registry::state_directory(), None)
    } else { read_neo_avatar(&path) }).await.unwrap_or(Err("Cannot read Neo profile"))
}

async fn update_avatar(path: PathBuf, alive: watch::Receiver<()>, message: NeoProfileUpdate) -> AvatarResult {
    tokio::task::spawn_blocking(move || {
        // Dropping the socket future cannot cancel queued blocking work.
        alive.has_changed().map_err(|_| "Mobile device revoked")?;
        config_neo_avatar(&path, &neoism_agent_service_api::server_registry::state_directory(), Some((&message.expected, message.change)))
    }).await.unwrap_or(Err("Cannot update Neo profile"))
}

fn profile_reply(session: &str, request_id: u64, current: AvatarResult, error: Option<&str>) -> ServiceServerMessage {
    let error = current.as_ref().err().copied().or(error).map(str::to_owned);
    agent_reply(request_id, AgentServerMessage::NeoProfile {
        session: session.to_owned(), avatar: current.unwrap_or_default(), request_id, error,
    })
}

fn operator_router(state: MobileState) -> Router {
    Router::new().route("/mobile-device/invite", post(invite))
        .route("/mobile-device/devices", get(devices))
        .route("/mobile-device/devices/:id", delete(revoke))
        .layer(DefaultBodyLimit::max(4096)).with_state(state)
}

fn workspace_router(state: MobileState, host: super::AppState) -> Router {
    Router::new().route("/mobile-device/workspace", get(workspace_upgrade)).with_state((state, host))
}

async fn workspace_upgrade(
    State((state, host)): State<(MobileState, super::AppState)>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    uri: Uri,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Result<Response, StatusCode> {
    if uri.query().is_some() { return Err(StatusCode::BAD_REQUEST); }
    if headers.get_all("sec-websocket-protocol").iter().any(|h| h.as_bytes().split(|b| *b == b',')
        .any(|p| p.trim_ascii().starts_with(b"neoism.office-sync."))) {
        return office_upgrade::replication(state, peer.ip(), headers, ws, true).await;
    }
    let token = extract_bearer(&headers).ok_or(StatusCode::UNAUTHORIZED)?;
    let AuthenticatedDevice { mut alive, file_scope, label, .. } = state.credentials.lock().authenticate(&token)
        .filter(|device| device.workspace)
        .ok_or(StatusCode::UNAUTHORIZED)?;
    let permit = state.sessions.try_acquire_owned().map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    if headers.get("sec-websocket-protocol").is_some_and(|v| v.as_bytes().starts_with(b"neoism.project-sync.")) {
        use crate::project_sync;
        if headers["sec-websocket-protocol"] != project_sync::PROTOCOL || !project_sync::ready() {
            return Err(StatusCode::FORBIDDEN);
        }
        let scope = file_scope.ok_or(StatusCode::FORBIDDEN)?;
        let peer_id = project_sync::peer_id(&token);
        return Ok(ws.protocols([project_sync::PROTOCOL]).max_message_size(project_sync::MAX_FRAME)
            .max_frame_size(project_sync::MAX_FRAME).on_upgrade(move |socket| async move {
                let _permit = permit;
                let run = async move {
                    let root = scope.path().to_owned();
                    if tokio::task::spawn_blocking(move || scope.validate()).await.ok().flatten().is_some_and(|s| s.path() == root) {
                        project_sync::serve(socket, root, peer_id).await;
                    }
                };
                tokio::select! {
                    biased;
                    _ = alive.changed() => {},
                    _ = timeout(project_sync::SESSION_TIMEOUT, run) => {},
                }
            }));
    }
    let protocol = neoism_agent_server::device_build::PROTOCOL;
    if headers.get("sec-websocket-protocol").is_some_and(|v| v == protocol) {
        let scope = file_scope.ok_or(StatusCode::FORBIDDEN)?;
        let peer_id = format!("{:x}", Sha256::digest(format!("device-build-v1:{token}")));
        return Ok(ws.protocols([protocol]).max_message_size(128 * 1024).max_frame_size(128 * 1024)
            .on_upgrade(move |socket| async move {
                let _permit = permit;
                let run = async move {
                    let root = scope.path().to_owned();
                    if !tokio::task::spawn_blocking(move || scope.validate()).await.ok().flatten().is_some_and(|s| s.path() == root) { return; }
                    agent::device_build::serve(socket, state.agent_endpoint, root, label, peer_id).await;
                };
                tokio::select! {
                    biased;
                    _ = alive.changed() => {},
                    _ = timeout(Duration::from_secs(35), run) => {},
                }
            }));
    }
    Ok(ws.max_frame_size(64 * 1024 * 1024).on_upgrade(move |socket| async move {
        let _permit = permit;
        let output = host.sessions.subscribe();
        // A full grant has normal host permissions. Never fall back to Hello auth.
        tokio::select! {
            biased;
            _ = alive.changed() => {},
            _ = super::socket::handle_socket(
                socket, host.sessions, output, None, Some("valid workspace device token"),
                file_scope.map(|s| PathBuf::from(s.path())),
                Some(peer.ip().to_string()), host.workspaces, host.pairing_tokens,
                host.crdt, host.lsp_runtime,
            ) => {},
        }
    }))
}

#[path = "../office_sync/upgrade.rs"]
pub(crate) mod office_upgrade;

fn phone_router(state: MobileState) -> Router {
    office_upgrade::register(&state);
    Router::new().route("/mobile-device/claim", post(claim))
        .route("/mobile-device/session", get(office_upgrade::dispatch))
        .layer(DefaultBodyLimit::max(4096)).with_state(state)
}

fn https_origin(input: &str) -> anyhow::Result<Url> {
    let origin = Url::parse(input)?;
    anyhow::ensure!(origin.scheme() == "https" && origin.host().is_some() && origin.username().is_empty()
        && origin.password().is_none() && origin.path() == "/" && origin.query().is_none()
        && origin.fragment().is_none(), "NEOISM_MOBILE_ORIGIN must be an HTTPS origin");
    Ok(origin)
}

fn private_bind(ip: IpAddr) -> bool {
    ip.is_loopback() || match ip {
        IpAddr::V4(ip) => {
            let [first, second, ..] = ip.octets();
            first == 100 && (64..=127).contains(&second)
        }
        IpAddr::V6(ip) => ip.segments()[..3] == [0xfd7a, 0x115c, 0xa1e0],
    }
}

pub(crate) struct Listener(JoinHandle<()>);

impl Drop for Listener {
    fn drop(&mut self) { self.0.abort(); }
}

pub(crate) async fn start(host: super::AppState) -> anyhow::Result<Option<(Router, Listener)>> {
    let Some(bind) = std::env::var_os("NEOISM_MOBILE_LISTEN") else {
        #[cfg(any(target_os = "macos", target_os = "linux", windows))]
        return quick::automatic(host).map(Some);
        #[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
        return Ok(None);
    };
    let addr: SocketAddr = bind.to_str().ok_or_else(|| anyhow::anyhow!("invalid mobile listen address"))?.parse()?;
    anyhow::ensure!(private_bind(addr.ip()) && addr.port() != 0, "mobile listener requires an explicit Tailscale or loopback address and port");
    let origin = https_origin(&std::env::var("NEOISM_MOBILE_ORIGIN")?)?;
    let operator_key = std::env::var("NEOISM_MOBILE_OPERATOR_KEY")?;
    anyhow::ensure!(URL_SAFE_NO_PAD.decode(&operator_key).is_ok_and(|bytes| bytes.len() == 32),
        "NEOISM_MOBILE_OPERATOR_KEY must be 32 random bytes, base64url without padding");
    let cert = std::env::var_os("NEOISM_MOBILE_TLS_CERT").ok_or_else(|| anyhow::anyhow!("missing NEOISM_MOBILE_TLS_CERT"))?;
    let key = std::env::var_os("NEOISM_MOBILE_TLS_KEY").ok_or_else(|| anyhow::anyhow!("missing NEOISM_MOBILE_TLS_KEY"))?;
    let (state, listener) = listen(host, addr, origin, digest(&operator_key), cert.as_ref(), key.as_ref(), std::env::var_os("NEOISM_MOBILE_TLS_CA").as_deref().map(std::path::Path::new), false).await?;
    Ok(Some((operator_router(state.clone()).merge(quick::configured(state)?), listener)))
}

fn tls_acceptor(cert: &std::path::Path, key: &std::path::Path) -> anyhow::Result<tokio_rustls::TlsAcceptor> {
    let certs = CertificateDer::pem_file_iter(cert)?
        .collect::<Result<Vec<_>, _>>()?;
    let key = PrivateKeyDer::from_pem_file(key)?;
    let mut tls = rustls::ServerConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
        .with_safe_default_protocol_versions()?.with_no_client_auth().with_single_cert(certs, key)?;
    tls.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(tokio_rustls::TlsAcceptor::from(Arc::new(tls)))
}

fn automatic_state_dir(root: &FsPath, endpoint: &str) -> PathBuf {
    // Preserve the shipped registry for the default local Agent. Additional
    // Agent hosts must not contend for its lifetime registry lock.
    if endpoint == "http://127.0.0.1:4096" {
        root.to_path_buf()
    } else {
        root.join("mobile-hosts").join(URL_SAFE_NO_PAD.encode(digest(endpoint)))
    }
}

async fn automatic_listener(mut addr: SocketAddr, mut origin: Url, root: &FsPath) -> anyhow::Result<(TcpListener, Url, Credentials)> {
    let credentials = Credentials::open(root)?;
    let port_file = root.join("mobile-device/listen-port");
    match fs::symlink_metadata(&port_file) {
        Ok(_) => {
            check_private(&port_file, false)?;
            if let Ok(port) = fs::read_to_string(&port_file)?.trim().parse::<u16>() {
                if port != 0 { addr.set_port(port); }
            }
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => (),
        Err(error) => return Err(error.into()),
    }
    let listener = match TcpListener::bind(addr).await {
        Ok(listener) => listener,
        Err(error) if error.kind() == io::ErrorKind::AddrInUse => {
            // Let the OS reserve a free port atomically, on the same private IP.
            addr.set_port(0);
            TcpListener::bind(addr).await?
        }
        Err(error) => return Err(error.into()),
    };
    let port = listener.local_addr()?.port();
    origin.set_port(Some(port)).map_err(|_| anyhow::anyhow!("invalid mobile origin"))?;
    use std::io::Write;
    let tmp = port_file.with_file_name(format!(".{}.port", Uuid::new_v4()));
    let result = (|| -> anyhow::Result<()> {
        let mut file = private_options().write(true).create_new(true).open(&tmp)?;
        #[cfg(windows)]
        crate::windows_acl::harden_owner_only(&tmp)?;
        writeln!(file, "{port}")?;
        file.sync_all()?;
        drop(file);
        fs::rename(&tmp, &port_file)?;
        Ok(())
    })();
    if result.is_err() { let _ = fs::remove_file(tmp); }
    result?;
    Ok((listener, origin, credentials))
}

async fn listen(host: super::AppState, addr: SocketAddr, origin: Url, operator_key: Digest32, cert: &std::path::Path, key: &std::path::Path, ca: Option<&std::path::Path>, automatic: bool) -> anyhow::Result<(MobileState, Listener)> {
    let endpoint = agent::configured_agent_server();
    anyhow::ensure!(agent::mobile::local_endpoint(&endpoint), "mobile chat requires the local Agent endpoint");
    let ca = ca.map(|path| -> anyhow::Result<_> {
        let cert = CertificateDer::from_pem_file(path)?;
        let encoded = URL_SAFE_NO_PAD.encode(cert.as_ref());
        anyhow::ensure!(encoded.len() <= 1400, "mobile pairing CA is too large for a QR code");
        Ok(encoded)
    }).transpose()?;
    let acceptor = Arc::new(parking_lot::RwLock::new(tls_acceptor(cert, key)?));
    let (listener, origin, credentials) = if automatic {
        let root = automatic_state_dir(&crate::persistence::resolve_state_dir(None), &endpoint);
        automatic_listener(addr, origin, &root).await?
    } else {
        (TcpListener::bind(addr).await?, origin, Credentials::open_default()?)
    };
    let addr = listener.local_addr()?;
    let state = MobileState {
        avatar_path: neoism_agent_service_api::server_registry::config_directory().join("config.json"),
        workspace_root: crate::files::workspace_root(),
        ca,
        origin, name: gethostname::gethostname().to_string_lossy().into_owned(),
        operator_key, agent_endpoint: endpoint,
        credentials: Arc::new(Mutex::new(credentials)), sessions: Arc::new(Semaphore::new(32)),
    };
    let app = phone_router(state.clone()).merge(workspace_router(state.clone(), host));
    let connections = Arc::new(Semaphore::new(64));
    tracing::info!(%addr, "mobile device HTTPS listener ready");
    let task = tokio::spawn(async move {
        #[cfg(any(target_os = "macos", target_os = "linux", windows))]
        let _renewal = automatic.then(|| {
            let acceptor = acceptor.clone();
            Listener(tokio::spawn(async move {
                loop {
                    tokio::time::sleep(Duration::from_secs(24 * 60 * 60)).await;
                    let renewal: anyhow::Result<_> = async {
                        let cfg = provision::provision().await?;
                        anyhow::ensure!(cfg.addr.ip() == addr.ip(), "Tailscale node address changed");
                        tls_acceptor(&cfg.cert, &cfg.key)
                    }.await;
                    match renewal {
                        Ok(next) => *acceptor.write() = next,
                        Err(error) => tracing::warn!(%error, "could not refresh phone listener certificate"),
                    }
                }
            }))
        });
        loop {
            let (stream, peer) = match listener.accept().await {
                Ok(peer) => peer,
                Err(_) => { tokio::time::sleep(Duration::from_millis(250)).await; continue; }
            };
            let Ok(permit) = connections.clone().try_acquire_owned() else { continue; };
            let acceptor = acceptor.read().clone();
            let app = app.clone();
            tokio::spawn(async move {
                let _permit = permit;
                serve_phone(stream, peer, acceptor, app).await;
            });
        }
    });
    Ok((state, Listener(task)))
}

async fn serve_phone(stream: tokio::net::TcpStream, peer: SocketAddr, acceptor: tokio_rustls::TlsAcceptor, app: Router) {
    let service = TowerToHyperService::new(app.layer(axum::Extension(ConnectInfo(peer))));
    let _ = stream.set_nodelay(true);
    let Ok(Ok(stream)) = timeout(Duration::from_secs(5), acceptor.accept(stream)).await else { return; };
    let mut http = http1::Builder::new();
    // Disabling keep-alive makes Hyper overwrite the WebSocket's Connection: Upgrade.
    let connection = http.timer(hyper_util::rt::TokioTimer::new())
        .header_read_timeout(Duration::from_secs(5))
        .serve_connection(TokioIo::new(stream), service).with_upgrades();
    let _ = timeout(Duration::from_secs(10), connection).await;
}

#[cfg(test)]
mod open_sync;

#[cfg(test)]
mod idle_profile;

#[cfg(test)]
mod image_transport;

#[cfg(test)]
mod tests {
    use super::*;
    use futures::{SinkExt, StreamExt};
    use serde_json::{json, Value};
    use tokio_tungstenite::{connect_async, tungstenite::{client::IntoClientRequest, Error, Message as Frame}};

    #[tokio::test]
    async fn automatic_hosts_share_no_port_or_registry_and_restore_pairing() {
        let root = tempfile::tempdir().unwrap();
        let occupied = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = occupied.local_addr().unwrap();
        let origin = https_origin(&format!("https://{addr}")).unwrap();
        let mut hosts: Vec<(SocketAddr, TcpListener, Credentials, String)> = Vec::new();
        // All hosts ask for the same occupied port, as happens with Tailscale
        // Serve/Funnel or another daemon. They must remain live concurrently.
        for i in 0..8 {
            let host_root = automatic_state_dir(root.path(), &format!("http://127.0.0.1:{}", 4096 + i));
            let (listener, origin, mut credentials) = automatic_listener(addr, origin.clone(), &host_root).await.unwrap();
            let actual = listener.local_addr().unwrap();
            assert_ne!(actual.port(), addr.port());
            assert_eq!(origin.port(), Some(actual.port()));
            assert!(hosts.iter().all(|(a, _, _, _)| a != &actual));
            let now = Instant::now();
            let code = credentials.mint("", now, None).unwrap();
            let token = credentials.claim(&code, "phone".into(), "", now).unwrap();
            hosts.push((actual, listener, credentials, token));
        }
        let (actual, listener, credentials, token) = hosts.remove(0);
        drop(listener);
        drop(credentials);
        let host_root = automatic_state_dir(root.path(), "http://127.0.0.1:4096");
        let (listener, restored_origin, credentials) = automatic_listener(addr, origin.clone(), &host_root).await.unwrap();
        assert_eq!(listener.local_addr().unwrap(), actual);
        assert_eq!(restored_origin.port(), Some(actual.port()));
        assert!(credentials.authenticate(&token).is_some());
        assert!(hosts.iter().all(|(_, _, credentials, _)| credentials.authenticate(&token).is_none()));
        drop(credentials);
        // If the saved port is taken while stopped, keep the device identity
        // and advertise the replacement port rather than failing to pair.
        let (_replacement, updated_origin, credentials) = automatic_listener(addr, origin, &host_root).await.unwrap();
        assert_ne!(updated_origin.port(), restored_origin.port());
        assert!(credentials.authenticate(&token).is_some());
    }

    pub(super) fn isolated_host(root: &std::path::Path) -> crate::server::AppState {
        use crate::server::{AppState, AuthService, CrdtSyncHub, PairedHostStore, PairingTokenStore, SessionRegistry, WorkspaceManager};
        AppState {
            // Keep the hardened auth directory out of the selected workspace's ancestor chain.
            auth: AuthService::bootstrap(&root.join("auth")).unwrap(),
            sessions: SessionRegistry::shared(),
            workspaces: WorkspaceManager::bootstrap_isolated(root.into()),
            pairing_tokens: PairingTokenStore::in_memory(),
            crdt: CrdtSyncHub::default(),
            lsp_runtime: neoism_agent_server::language_server::LspRuntime::new(
                neoism_agent_neoism_adapter::neoism_services(),
            ),
            paired_hosts: PairedHostStore::in_memory(),
        }
    }

    pub(super) fn state() -> MobileState {
        MobileState {
            avatar_path: PathBuf::new(),
            workspace_root: std::env::current_dir().unwrap(),
            ca: None,
            origin: https_origin("https://desk.example.ts.net:8443").unwrap(),
            name: "My desktop".into(), operator_key: digest("operator-test-key"),
            agent_endpoint: "http://127.0.0.1:1".into(),
            credentials: Default::default(), sessions: Arc::new(Semaphore::new(2)),
        }
    }

    pub(super) async fn serve(app: Router) -> (SocketAddr, JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        (listener.local_addr().unwrap(), tokio::spawn(async move {
            axum::serve(listener, app.into_make_service_with_connect_info::<SocketAddr>()).await.unwrap();
        }))
    }

    #[test]
    fn mobile_registry_restores_devices_not_invites_and_revoke_survives_restart() {
        let root = tempfile::tempdir().unwrap();
        let now = Instant::now();
        let password = "private pairing phrase";
        let mut registry = Credentials::open(root.path()).unwrap();
        assert!(Credentials::open(root.path()).is_err(), "two listeners must not overwrite each other's snapshots");
        let code = registry.mint(password, now, None).unwrap();
        let pending = registry.mint(password, now, None).unwrap();
        let token = registry.claim(&code, "phone".into(), password, now).unwrap();
        let id = registry.devices[&digest(&token)].info.device_id;
        let dir = root.path().join("mobile-device");
        let path = dir.join(REGISTRY_FILE);
        let contents = fs::read_to_string(&path).unwrap();
        let records: Vec<StoredDevice> = serde_json::from_str(&contents).unwrap();
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].token_hash, digest(&token));
        for secret in [&token[..], &code, &pending, password] {
            assert!(!contents.contains(secret));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(fs::metadata(&dir).unwrap().permissions().mode() & 0o777, 0o700);
            assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        }
        drop(registry);

        let mut restored = Credentials::open(root.path()).unwrap();
        assert_eq!(restored.claim(&pending, "other".into(), password, now), Err(StatusCode::UNAUTHORIZED));
        let AuthenticatedDevice { label, alive: session, file_scope, workspace } = restored.authenticate(&token).unwrap();
        assert!(!workspace);
        assert_eq!(label, "phone");
        assert!(file_scope.is_none());
        assert_eq!(restored.revoke(id), Ok(true));
        assert!(session.has_changed().is_err(), "revoke must close restored sessions");
        drop(restored);

        let mut reopened = Credentials::open(root.path()).unwrap();
        assert!(reopened.authenticate(&token).is_none());
        assert_eq!(reopened.revoke(id), Ok(false));
    }

    #[test]
    fn scoped_credential_survives_restart_and_revocation() {
        let root = tempfile::tempdir().unwrap();
        let shared = root.path().join("shared");
        fs::create_dir(&shared).unwrap();
        let scope = FileScope::Directory { path: shared.to_str().unwrap().into() }.validate().unwrap();
        let mut registry = Credentials::open(root.path()).unwrap();
        let now = Instant::now();
        let legacy_code = registry.mint("", now, None).unwrap();
        let legacy_token = registry.claim(&legacy_code, "legacy".into(), "", now).unwrap();
        let scoped_code = registry.mint("", now, Some(scope.clone())).unwrap();
        let scoped_token = registry.claim(&scoped_code, "scoped".into(), "", now).unwrap();
        let id = registry.devices[&digest(&scoped_token)].info.device_id;
        drop(registry);

        // A temporarily missing root must not retarget the grant or break
        // loading other paired devices.
        fs::remove_dir(&shared).unwrap();
        let mut registry = Credentials::open(root.path()).unwrap();
        assert!(registry.authenticate(&legacy_token).unwrap().file_scope.is_none());
        let scoped = registry.authenticate(&scoped_token).unwrap();
        assert_eq!(scoped.file_scope, Some(scope));
        assert_eq!(registry.revoke(id), Ok(true));
        assert!(scoped.alive.has_changed().is_err());
        drop(registry);
        let registry = Credentials::open(root.path()).unwrap();
        assert!(registry.authenticate(&scoped_token).is_none());
        assert!(registry.authenticate(&legacy_token).is_some());
    }

    #[test]
    fn mobile_registry_rejects_corruption_without_resetting_devices() {
        let root = tempfile::tempdir().unwrap();
        let mut registry = Credentials::open(root.path()).unwrap();
        let now = Instant::now();
        let code = registry.mint("password", now, None).unwrap();
        registry.claim(&code, "phone".into(), "password", now).unwrap();
        drop(registry);
        let path = root.path().join("mobile-device").join(REGISTRY_FILE);
        fs::write(&path, b"truncated").unwrap();
        assert!(Credentials::open(root.path()).is_err());
        assert_eq!(fs::read(path).unwrap(), b"truncated");
    }

    #[test]
    fn mobile_registry_failed_rename_denies_access_and_allows_retry() {
        let root = tempfile::tempdir().unwrap();
        let mut registry = Credentials::open(root.path()).unwrap();
        let now = Instant::now();
        let code = registry.mint("password", now, None).unwrap();
        let path = root.path().join("mobile-device").join(REGISTRY_FILE);
        fs::create_dir(&path).unwrap(); // an atomic file replacement cannot replace a directory
        assert_eq!(registry.claim(&code, "phone".into(), "password", now), Err(StatusCode::INTERNAL_SERVER_ERROR));
        assert!(registry.devices.is_empty());
        fs::remove_dir(&path).unwrap();
        let token = registry.claim(&code, "phone".into(), "password", now).unwrap();
        let id = registry.devices[&digest(&token)].info.device_id;
        let session = registry.authenticate(&token).unwrap().alive;
        let backup = path.with_extension("bak");
        fs::rename(&path, &backup).unwrap();
        fs::create_dir(&path).unwrap();
        assert_eq!(registry.revoke(id), Err(StatusCode::INTERNAL_SERVER_ERROR));
        assert!(registry.authenticate(&token).is_none());
        assert!(session.has_changed().is_err());
        fs::remove_dir(&path).unwrap();
        fs::rename(backup, path).unwrap();
        assert_eq!(registry.revoke(id), Ok(true));
        drop(registry);
        assert!(Credentials::open(root.path()).unwrap().authenticate(&token).is_none());
    }

    #[tokio::test]
    async fn mobile_idle_heartbeat_and_control_round_trips() {
        let dir = tempfile::tempdir().unwrap();
        let mut state = state();
        state.workspace_root = dir.path().to_owned();
        state.avatar_path = dir.path().join("profile.json");
        let now = Instant::now();
        let code = state.credentials.lock().mint("test", now, None).unwrap();
        let token = state.credentials.lock().claim(&code, "fixture".into(), "test", now).unwrap();
        let (addr, task) = serve(phone_router(state)).await;
        let mut request = format!("ws://{addr}/mobile-device/session").into_client_request().unwrap();
        request.headers_mut().insert("Authorization", format!("Bearer {token}").parse().unwrap());
        let (mut socket, _) = connect_async(request).await.unwrap();
        let workspace = |message: Value| Frame::Text(json!({"Workspace":{"request_id":0,"message":message}}).to_string());
        socket.send(workspace(json!({"Hello":{"client_name":"neoism-rune","neo_profile":true,"neo_appearance":true,"mobile_prompt":true}}))).await.unwrap();
        for i in 0..4u64 {
            let nonce = format!("rune-{i}");
            let payload = i.to_be_bytes().to_vec();
            socket.send(workspace(json!({"Ping":{"nonce":nonce}}))).await.unwrap();
            socket.send(Frame::Ping(payload.clone())).await.unwrap();
            timeout(Duration::from_secs(3), async {
                let (mut control, mut app) = (false, false);
                while !control || !app {
                    match socket.next().await.unwrap().unwrap() {
                        Frame::Pong(bytes) => control |= bytes == payload,
                        Frame::Text(text) => {
                            let reply: Value = serde_json::from_str(&text).unwrap();
                            app |= reply["WorkspaceReply"]["message"]["Pong"]["nonce"] == nonce;
                        }
                        _ => panic!("unexpected mobile frame"),
                    }
                }
            }).await.expect("both pongs must arrive without another request");
        }
        task.abort();
    }

    #[tokio::test]
    async fn mobile_router_and_websocket_authorization() {
        // Exercise the exact two routers locally without requiring a test PKI.
        let state = state();
        let (operator, operator_task) = serve(operator_router(state.clone())).await;
        let (phone, phone_task) = serve(phone_router(state.clone())).await;
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let op = |path: &str| format!("http://{operator}/mobile-device/{path}");
        let remote = |path: &str| format!("http://{phone}/{path}");
        let password = json!({"password":"secret phrase"});
        assert_eq!(http.post(op("invite")).json(&password).send().await.unwrap().status(), 403);
        for path in ["mobile-device/invite", "agent", "pair", "session", "files"] {
            assert_eq!(http.post(remote(path)).json(&password).send().await.unwrap().status(), 404);
        }
        assert_eq!(http.post(op("claim")).json(&password).send().await.unwrap().status(), 404);
        let minted = http.post(op("invite")).bearer_auth("operator-test-key").json(&password).send().await.unwrap();
        assert_eq!(minted.headers()[header::CACHE_CONTROL], "no-store");
        let link = Url::parse(minted.json::<Value>().await.unwrap()["invite"].as_str().unwrap()).unwrap();
        let params: HashMap<_, _> = link.query_pairs().into_owned().collect();
        assert_eq!(link.scheme(), "neoism");
        assert_eq!(link.host_str(), Some("device"));
        assert_eq!(params.len(), 3);
        assert_eq!(params["origin"], "https://desk.example.ts.net:8443");
        assert_eq!(params["name"], "My desktop");
        let claim_url = remote("mobile-device/claim");
        let wrong = json!({"code":params["code"],"device_label":"phone","password":"wrong"});
        assert_eq!(http.post(&claim_url).json(&wrong).send().await.unwrap().status(), 401);
        let right = json!({"code":params["code"],"device_label":"phone","password":"secret phrase"});
        let claimed = http.post(&claim_url).json(&right).send().await.unwrap();
        assert_eq!(claimed.headers()[header::CACHE_CONTROL], "no-store");
        let token = claimed.json::<Value>().await.unwrap()["token"].as_str().unwrap().to_owned();
        assert_eq!(http.post(&claim_url).json(&right).send().await.unwrap().status(), 401);
        let ws = format!("ws://{phone}/mobile-device/session");
        let request = |bearer: &str| {
            let mut req = ws.as_str().into_client_request().unwrap();
            req.headers_mut().insert("Authorization", format!("Bearer {bearer}").parse().unwrap());
            req
        };
        for result in [connect_async(ws.as_str()).await, connect_async(request("operator-test-key")).await] {
            assert!(matches!(result, Err(Error::Http(response)) if response.status() == 401));
        }
        assert!(matches!(connect_async(format!("{ws}?token={token}")).await, Err(Error::Http(response)) if response.status() == 400));
        let (mut socket, _) = connect_async(request(&token)).await.unwrap();
        let send = |json: Value| Frame::Text(json.to_string().into());
        socket.send(send(json!({"Workspace":{"request_id":1,"message":{"Hello":{"token":null,"client_name":"rune"}}}}))).await.unwrap();
        let hello: Value = serde_json::from_str(socket.next().await.unwrap().unwrap().to_text().unwrap()).unwrap();
        assert_eq!(hello["WorkspaceReply"]["message"]["HelloAck"]["accepted"], true);
        assert_eq!(hello["WorkspaceReply"]["message"]["HelloAck"]["workspace_lifecycle"], false);
        let locations: Value = serde_json::from_str(socket.next().await.unwrap().unwrap().to_text().unwrap()).unwrap();
        assert!(locations["FilesReply"]["message"]["BrowserLocations"].is_object());
        for denied in [
            json!({"Pty":{"request_id":2,"message":"ListSessions"}}),
            json!({"Workspace":{"request_id":2,"message":{"CreateWorkspace":{}}}}),
            json!({"Agent":{"request_id":2,"message":{"ConnectDisconnect":{"provider_id":"a"}}}}),
            json!({"Agent":{"request_id":2,"message":{"DeleteThread":{"session_id":"ses_a"}}}}),
            json!({"Agent":{"request_id":2,"message":{"GetHistory":{"session_id":"../admin"}}}}),
            json!({"Agent":{"request_id":2,"message":{"GetChatImage":{"session_id":"../admin","source":"private.png"}}}}),
        ] {
            socket.send(send(denied)).await.unwrap();
            let reply: Value = serde_json::from_str(socket.next().await.unwrap().unwrap().to_text().unwrap()).unwrap();
            assert!(reply["AgentReply"]["message"]["Error"].is_object() || reply["WorkspaceReply"]["message"]["Error"].is_object());
        }
        socket.send(send(json!({"Agent":{"request_id":3,"message":"Ping"}}))).await.unwrap();
        let pong: Value = serde_json::from_str(socket.next().await.unwrap().unwrap().to_text().unwrap()).unwrap();
        assert_eq!(pong["AgentReply"]["message"], "Pong");
        assert_eq!(http.get(op("devices")).bearer_auth(&token).send().await.unwrap().status(), 403);
        let list: Value = http.get(op("devices")).bearer_auth("operator-test-key").send().await.unwrap().json().await.unwrap();
        let id = list[0]["device_id"].as_str().unwrap();
        assert_eq!(http.delete(op(&format!("devices/{id}"))).bearer_auth("operator-test-key").send().await.unwrap().status(), 204);
        let closed = timeout(Duration::from_secs(2), socket.next()).await.unwrap();
        assert!(matches!(closed, None | Some(Err(_)) | Some(Ok(Frame::Close(_)))));
        assert!(matches!(connect_async(request(&token)).await, Err(Error::Http(response)) if response.status() == 401));
        operator_task.abort();
        phone_task.abort();
    }

    #[tokio::test]
    async fn mobile_neo_profile_is_socket_bound_and_presentation_only() {
        type Socket = tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;
        async fn recv(socket: &mut Socket) -> Value {
            let frame = timeout(Duration::from_secs(6), socket.next()).await.unwrap().unwrap().unwrap();
            serde_json::from_str(frame.to_text().unwrap()).unwrap()
        }
        async fn open(addr: SocketAddr, token: &str, hello: Value) -> Socket {
            let mut request = format!("ws://{addr}/mobile-device/session").into_client_request().unwrap();
            request.headers_mut().insert("Authorization", format!("Bearer {token}").parse().unwrap());
            let (mut socket, _) = connect_async(request).await.unwrap();
            socket.send(Frame::Text(json!({"Workspace":{"message":{"Hello":hello}}}).to_string().into())).await.unwrap();
            assert_eq!(recv(&mut socket).await["WorkspaceReply"]["message"]["HelloAck"]["accepted"], true);
            assert!(recv(&mut socket).await["FilesReply"]["message"]["BrowserLocations"].is_object());
            socket
        }
        async fn profile(socket: &mut Socket, id: u64) -> Value {
            let reply = recv(socket).await;
            assert_eq!(reply["AgentReply"]["request_id"], id);
            let profile = &reply["AgentReply"]["message"]["NeoProfile"];
            assert_eq!(profile["request_id"], id);
            profile.clone()
        }
        let frame = |v: Value| Frame::Text(v.to_string().into());
        let update = |id: u64, snapshot: &Value, change: Value| frame(json!({"NeoProfile":{"request_id":id,
            "message":{"session":snapshot["session"],"expected":snapshot["avatar"],"change":change}}}));
        let dir = tempfile::tempdir().unwrap();
        let mut state = state();
        state.sessions = Arc::new(Semaphore::new(3));
        state.workspace_root = dir.path().to_owned();
        let path = dir.path().join("neo-avatar.json");
        state.avatar_path = path.clone();
        let now = Instant::now();
        let code = state.credentials.lock().mint("secret phrase", now, None).unwrap();
        let token = state.credentials.lock().claim(&code, "phone".into(), "secret phrase", now).unwrap();
        let (addr, task) = serve(phone_router(state.clone())).await;
        let mut editor = open(addr, &token, json!({"neo_profile":true})).await;
        let initial = profile(&mut editor, 0).await;
        let starter = fs::read(&path).unwrap();
        assert_eq!(serde_json::from_slice::<Value>(&starter).unwrap(), initial["avatar"]);
        assert_eq!(initial["avatar"]["name"], "Neo");
        Uuid::parse_str(initial["session"].as_str().unwrap()).unwrap();

        let mut legacy = open(addr, &token, json!({"neo_appearance":true})).await;
        assert_eq!(recv(&mut legacy).await["AgentReply"]["message"]["NeoAppearance"], initial["avatar"]);
        legacy.send(update(1, &initial, json!({"Name":"Denied"}))).await.unwrap();
        assert!(recv(&mut legacy).await["AgentReply"]["message"]["Error"].is_object());
        legacy.close(None).await.unwrap();
        drop(legacy);
        for denied in [
            json!({"Files":{"request_id":2,"message":{"WriteFile":{"path":"neo-avatar.json","bytes":[0]}}}}),
            json!({"Workspace":{"request_id":2,"message":{"CreateWorkspace":{}}}}),
            json!({"Agent":{"request_id":2,"message":{"ConnectDisconnect":{"provider_id":"a"}}}}),
            json!({"NeoProfile":{"request_id":2,"message":{"session":initial["session"],"expected":initial["avatar"],
                "change":{"Name":"Denied"},"path":"agent.json"}}}),
        ] {
            let files = denied.get("Files").is_some();
            editor.send(frame(denied)).await.unwrap();
            let reply = recv(&mut editor).await;
            if files {
                assert!(reply["FilesReply"]["message"]["Error"].is_object());
            } else {
                assert!(reply["WorkspaceReply"]["message"]["Error"].is_object() || reply["AgentReply"]["message"]["Error"].is_object(), "{reply}");
            }
        }
        let mut peer = open(addr, &token, json!({"neo_profile":true})).await;
        let other = profile(&mut peer, 0).await;
        assert_ne!(initial["session"], other["session"]);
        editor.send(update(3, &other, json!({"Name":"Denied"}))).await.unwrap();
        assert!(profile(&mut editor, 3).await["error"].is_string());
        editor.send(update(4, &initial, json!({"Look":{"color":99}}))).await.unwrap();
        assert!(profile(&mut editor, 4).await["error"].is_string());
        assert_eq!(fs::read(&path).unwrap(), starter);

        editor.send(update(5, &initial, json!({"Name":"Pip"}))).await.unwrap();
        let renamed = profile(&mut editor, 5).await;
        assert!(renamed["error"].is_null());
        assert_eq!(renamed["avatar"]["name"], "Pip");
        let tick = profile(&mut peer, 0).await;
        assert_eq!(tick["session"], other["session"]);
        assert_eq!(tick["avatar"], renamed["avatar"]);
        peer.send(update(6, &other, json!({"Name":"Stale"}))).await.unwrap();
        let conflict = profile(&mut peer, 6).await;
        assert!(conflict["error"].is_string());
        assert_eq!(conflict["avatar"], renamed["avatar"]);
        peer.send(update(7, &tick, json!({"Look":{"shape":3}}))).await.unwrap();
        let changed = profile(&mut peer, 7).await;
        assert!(changed["error"].is_null());
        assert_eq!(changed["avatar"]["shape"], 3);
        assert_eq!(changed["avatar"]["name"], "Pip");
        assert_eq!(serde_json::to_value(read_avatar(&path).await.unwrap()).unwrap(), changed["avatar"]);

        let id = state.credentials.lock().devices[&digest(&token)].info.device_id;
        let alive = state.credentials.lock().authenticate(&token).unwrap().alive;
        assert_eq!(state.credentials.lock().revoke(id), Ok(true));
        let closed = timeout(Duration::from_secs(2), peer.next()).await.unwrap();
        assert!(matches!(closed, None | Some(Err(_)) | Some(Ok(Frame::Close(_)))));
        // Even a previously queued worker must check the grant before touching disk.
        let queued = NeoProfileUpdate {
            session: other["session"].as_str().unwrap().into(),
            expected: serde_json::from_value(changed["avatar"].clone()).unwrap(),
            change: neoism_protocol::agent::NeoProfileChange::Name("Revoked".into()),
        };
        assert!(update_avatar(path.clone(), alive, queued).await.is_err());
        assert_eq!(read_avatar(&path).await.unwrap().name, "Pip");
        task.abort();
    }

    #[tokio::test]
    async fn paired_mobile_prompt_reaches_authenticated_embedded_agent() {
        // Exercise the signed system-workflow path even on a clean test machine.
        // Isolate both the signer and the verifier from the developer's daemon.
        let dir = tempfile::tempdir().unwrap();
        if std::env::var_os("NEOISM_TEST_PAIRED_SIGNER").is_none() {
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .arg("paired_mobile_prompt_reaches_authenticated_embedded_agent").arg("--nocapture")
                .env_clear()
                // Winsock needs SystemRoot to load its service providers.
                .envs(std::env::var_os("SystemRoot").filter(|_| cfg!(windows)).map(|root| ("SystemRoot", root)))
                .env("NEOISM_TEST_PAIRED_SIGNER", "1")
                .env("XDG_RUNTIME_DIR", dir.path()).env("HOME", dir.path())
                .env("NEOISM_AGENT_STATE_DIR", dir.path()).status().unwrap();
            assert!(status.success());
            return;
        }
        crate::daemon_token::ensure_managed_token(true);
        fs::write(dir.path().join("agent.json"), r#"{"model":"neoism/stub"}"#).unwrap();
        let services = neoism_agent_server::standard_services().with_config(Arc::new(
            neoism_agent_service_api::StandardConfigSourceService::new(dir.path()),
        ));
        let db = neoism_agent_server::AppState::open_database_with_services(dir.path().join("agent.db"), services).await.unwrap();
        let (statuses, mut observed) = tokio::sync::mpsc::unbounded_channel();
        let (reads, mut cabinet_reads) = tokio::sync::mpsc::unbounded_channel();
        let router = neoism_agent_server::app(db).layer(axum::middleware::from_fn(
            move |req: axum::extract::Request, next: axum::middleware::Next| {
                if req.uri().path() == "/cabinet" && req.method() == axum::http::Method::GET {
                    reads.send(req.headers()[header::AUTHORIZATION].clone()).unwrap();
                }
                let statuses = statuses.clone();
                async move {
                    let mobile = req.uri().path().ends_with("/mobile-prompt");
                    let response = next.run(req).await;
                    if mobile { statuses.send(response.status()).unwrap(); }
                    response
                }
            }));
        let (upstream, upstream_task) = serve(router).await;
        let _publication = crate::local_service::Publication::publish("agent", upstream).unwrap();
        let mut state = state();
        state.agent_endpoint = format!("http://{upstream}");
        assert_eq!(crate::agent::configured_agent_server(), state.agent_endpoint);
        let now = Instant::now();
        let code = state.credentials.lock().mint("secret phrase", now, None).unwrap();
        let token = state.credentials.lock().claim(&code, "Test phone".into(), "secret phrase", now).unwrap();
        let folder = dir.path().join("selected");
        fs::create_dir(&folder).unwrap();
        let scope = FileScope::Directory { path: folder.to_str().unwrap().into() }.validate().unwrap();
        let invite = state.credentials.lock().mint_with_grant("", now, Some(scope), true).unwrap();
        let full = state.credentials.lock().redeem(&invite, "Desktop".into(), "", now, true).unwrap().token;
        let (phone, phone_task) = serve(phone_router(state.clone()).merge(workspace_router(state, isolated_host(dir.path())))).await;
        let mut request = format!("ws://{phone}/mobile-device/session").into_client_request().unwrap();
        request.headers_mut().insert("Authorization", format!("Bearer {token}").parse().unwrap());
        let (mut socket, _) = connect_async(request).await.unwrap();
        let frame = |v: Value| Frame::Text(v.to_string().into());
        let id = "msg_rune_1797719605091000000_1234567890abcdef1234567890abcdef";
        timeout(Duration::from_secs(20), async {
            socket.send(frame(json!({"Workspace":{"request_id":1,"message":{"Hello":{"mobile_prompt":true}}}}))).await.unwrap();
            let mut session = String::new();
            for i in 2..=3 {
                socket.send(frame(json!({"Agent":{"request_id":i,"message":{"OpenNeo":{"request_id":i}}}}))).await.unwrap();
                loop {
                    let reply = socket.next().await.unwrap().unwrap();
                    let value: Value = serde_json::from_str(reply.to_text().unwrap()).unwrap();
                    if let Some(opened) = value["AgentReply"]["message"].get("NeoOpened") {
                        let sid = opened["session_id"].as_str().unwrap();
                        if i == 2 { session = sid.into(); } else { assert_eq!(sid, session); }
                        break;
                    }
                }
            }
            let mut jpeg = Vec::new();
            image_rs::codecs::jpeg::JpegEncoder::new(&mut jpeg)
                .encode_image(&image_rs::RgbImage::new(1280, 960)).unwrap();
            let photo = json!([{"kind":"image/jpeg","path":"phone.jpg","bytes":jpeg}]);
            let empty = json!([]);
            for (i, id, text, attachments, expected) in [
                (4,id,"hello",&empty,StatusCode::OK),
                (5,id,"hello",&empty,StatusCode::OK),
                (6,id,"different",&empty,StatusCode::CONFLICT),
                (7,"msg_photo","",&photo,StatusCode::OK),
                (8,"msg_photo","",&photo,StatusCode::OK),
                (9,"msg_photo","different",&photo,StatusCode::CONFLICT),
                (10,"msg_caption","[image1] describe",&photo,StatusCode::OK),
            ] {
                socket.send(frame(json!({"MobilePrompt":{"request_id":i,"message":{"SubmitPrompt":{
                    "session_id":session,"message_id":id,"text":text,"mode":"neo","attachments":attachments,"delivery":"steer"
                }}}}))).await.unwrap();
                let reply = socket.next().await.unwrap().unwrap();
                let value: Value = serde_json::from_str(reply.to_text().unwrap()).unwrap();
                let receipt = &value["AgentReply"]["message"]["MobilePromptReceipt"];
                assert_eq!(receipt["message_id"], id);
                assert_eq!(receipt["session_id"], session);
                assert_eq!(observed.try_recv().unwrap(), expected, "{receipt}");
                assert_eq!(receipt["accepted"], expected == StatusCode::OK);
                assert_eq!(receipt["retryable"], false);
            }
            let mut request = format!("ws://{phone}/mobile-device/workspace").into_client_request().unwrap();
            request.headers_mut().insert("Authorization", format!("Bearer {full}").parse().unwrap());
            let (mut desktop, _) = connect_async(request).await.unwrap();
            desktop.send(frame(json!({"Workspace":{"request_id":1,"message":{"Hello":{}}}}))).await.unwrap();
            for (peer, denial) in [(&mut socket, "Error"), (&mut desktop, "CabinetError")] {
                peer.send(frame(json!({"Agent":{"request_id":11,"message":{"SetCabinetEnabled":{"enabled":false}}}}))).await.unwrap();
                peer.send(frame(json!({"Agent":{"request_id":12,"message":{"ListSessionProjects":{"catalog_identity":"test","generation":1}}}}))).await.unwrap();
                let (mut denied, mut listed) = (false, false);
                while !denied || !listed {
                    let reply = peer.next().await.unwrap().unwrap();
                    let value: Value = serde_json::from_slice(&reply.into_data()).unwrap();
                    let message = &value["AgentReply"]["message"];
                    if let Some(catalog) = message.get("Cabinet") {
                        assert_eq!(catalog["enabled"], true);
                        listed = true;
                    } else if message.get(denial).is_some() {
                        denied = true;
                    }
                }
                // Replay the actual read capability only on this isolated loopback server.
                let rejected = reqwest::Client::builder().no_proxy().build().unwrap()
                    .post(format!("http://{upstream}/cabinet"))
                    .header(header::AUTHORIZATION, cabinet_reads.recv().await.unwrap())
                    .json(&json!({"enabled":false})).send().await.unwrap();
                assert_eq!(rejected.status(), StatusCode::FORBIDDEN);
            }
        }).await.unwrap();
        phone_task.abort();
        upstream_task.abort();
    }

    #[tokio::test]
    async fn paired_neo_resolves_only_root_chat_over_authenticated_socket() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("agent.json"), r#"{"model":"neoism/stub"}"#).unwrap();
        let services = neoism_agent_server::standard_services().with_config(Arc::new(
            neoism_agent_service_api::StandardConfigSourceService::new(dir.path()),
        ));
        let db = neoism_agent_server::AppState::open_database_with_services(dir.path().join("agent.db"), services).await.unwrap();
        let (upstream, upstream_task) = serve(neoism_agent_server::app(db)).await;
        let mut state = state();
        let path = dir.path().join("neo-avatar.json");
        fs::write(&path, r#"{"name":"Pip","shape":6,"color":5,"private":"omit"}"#).unwrap();
        state.avatar_path = path.clone();
        state.agent_endpoint = format!("http://{upstream}");
        let now = Instant::now();
        let code = state.credentials.lock().mint("secret phrase", now, None).unwrap();
        let token = state.credentials.lock().claim(&code, "My iPhone".into(), "secret phrase", now).unwrap();
        let (phone, phone_task) = serve(phone_router(state)).await;
        let ws = format!("ws://{phone}/mobile-device/session");
        assert!(matches!(connect_async(ws.as_str()).await, Err(Error::Http(response)) if response.status() == 401));
        let mut request = ws.into_client_request().unwrap();
        request.headers_mut().insert("Authorization", format!("Bearer {token}").parse().unwrap());
        let (mut socket, _) = connect_async(request).await.unwrap();
        socket.send(Frame::Text(json!({"Workspace":{"request_id":1,"message":{"Hello":{"neo_appearance":true}}}}).to_string().into())).await.unwrap();
        let _ = socket.next().await.unwrap().unwrap();
        let _ = socket.next().await.unwrap().unwrap(); // read-only locations
        let reply = timeout(Duration::from_secs(5), socket.next()).await.unwrap().unwrap().unwrap();
        let reply: Value = serde_json::from_str(reply.to_text().unwrap()).unwrap();
        let avatar = &reply["AgentReply"]["message"]["NeoAppearance"];
        assert_eq!(avatar["name"], "Pip");
        assert_eq!(avatar["shape"], 6);
        assert_eq!(avatar["color"], 5);
        assert!(avatar.get("private").is_none());
        fs::write(&path, r#"{"name":"Sky","shape":1,"color":3}"#).unwrap();
        let reply = timeout(Duration::from_secs(5), socket.next()).await.unwrap().unwrap().unwrap();
        let reply: Value = serde_json::from_str(reply.to_text().unwrap()).unwrap();
        assert_eq!(reply["AgentReply"]["message"]["NeoAppearance"]["name"], "Sky");
        let desktop: Value = reqwest::Client::new().post(format!("http://{upstream}/v2/neo/session"))
            .send().await.unwrap().error_for_status().unwrap().json().await.unwrap();
        let expected = desktop["id"].as_str().unwrap();
        for i in 1..=2 {
            let msg = json!({"Agent":{"request_id":2,"message":{"OpenNeo":{"request_id":i}}}});
            socket.send(Frame::Text(msg.to_string().into())).await.unwrap();
            let reply = timeout(Duration::from_secs(5), socket.next()).await.unwrap().unwrap().unwrap();
            let reply: Value = serde_json::from_str(reply.to_text().unwrap()).unwrap();
            assert_eq!(reply["AgentReply"]["message"], json!({"NeoOpened":{"request_id":i,"session_id":expected}}));
        }
        let send = |message: Value| Frame::Text(json!({"Agent":{"request_id":3,"message":message}}).to_string().into());
        socket.send(send(json!({"SwitchThread":{"session_id":expected}}))).await.unwrap();
        timeout(Duration::from_secs(20), async {
            let mut sent = false;
            let mut streamed = false;
            loop {
                let frame = socket.next().await.unwrap().unwrap();
                let reply: Value = serde_json::from_str(frame.to_text().unwrap()).unwrap();
                let msg = &reply["AgentReply"]["message"];
                assert!(msg.get("Error").is_none(), "{msg}");
                if !sent && msg.get("ProviderState").is_some() {
                    sent = true;
                    assert_eq!(msg["ProviderState"]["agent"], "neo");
                    socket.send(send(json!({"SubmitPrompt":{"session_id":expected,"message_id":"mobile-neo-test",
                        "text":"Hello from mobile", "attachments":[], "mode":"neo", "delivery":"steer"}}))).await.unwrap();
                }
                if msg.get("ContentDelta").is_some() { streamed = true; }
                if streamed && msg.get("SessionIdle").is_some() {
                    socket.send(send(json!({"GetHistory":{"session_id":expected}}))).await.unwrap();
                }
                if let Some(history) = msg["HistoryChunk"]["messages"].as_array() {
                    assert!(history.iter().any(|m| m["text"] == "Hello from mobile"));
                    assert!(history.iter().any(|m| m["role"] == "Assistant" && m["text"].as_str().is_some_and(|s| !s.is_empty())));
                    break;
                }
            }
        }).await.expect("Neo should stream and restore the paired conversation");
        phone_task.abort();
        upstream_task.abort();
    }

    #[tokio::test]
    async fn mobile_chat_image_reads_session_workspace_over_authenticated_socket() {
        use image_rs::ImageEncoder;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("workspace");
        fs::create_dir_all(root.join("evidence/latest-walkthrough")).unwrap();
        let path = root.join("evidence/latest-walkthrough/town view.png");
        let mut png = Vec::new();
        image_rs::codecs::png::PngEncoder::new(&mut png).write_image(&[1, 2, 3, 255], 1, 1, image_rs::ExtendedColorType::Rgba8).unwrap();
        fs::write(&path, &png).unwrap();
        fs::write(dir.path().join("outside.png"), &png).unwrap();
        let shared = dir.path().join("assistant temp.png");
        let attached = dir.path().join("attachment.png");
        fs::write(&shared, &png).unwrap();
        fs::write(&attached, &png).unwrap();
        fs::write(dir.path().join("unrelated.png"), &png).unwrap();
        fs::write(root.join("unrelated.png"), &png).unwrap();
        #[cfg(unix)] {
            std::os::unix::fs::symlink(&shared, root.join("shared-link.png")).unwrap();
            std::os::unix::fs::symlink(dir.path().join("unrelated.png"), root.join("unrelated-link.png")).unwrap();
        }
        let shared_url = url::Url::from_file_path(&shared).unwrap().to_string();
        let attached_url = url::Url::from_file_path(&attached).unwrap().to_string();
        let history = json!([
            {"info":{"id":"msg_assistant","role":"assistant"},"parts":[
                {"id":"part_text","type":"text","text":format!("![shared]({shared_url})\n![workspace](evidence/latest-walkthrough/town%20view.png)")},
                {"id":"part_file","type":"file","mime":"image/png","filename":"attachment.png","url":attached_url}
            ]},
            {"info":{"id":"msg_user","role":"user"},"parts":[
                {"id":"part_user","type":"text","text":"![not shared](../outside.png)"}
            ]}
        ]);
        let directory = root.to_string_lossy().into_owned();
        let other_directory = directory.clone();
        let (upstream, upstream_task) = serve(Router::new()
            .route("/v2/health", get(|| async { Json(json!({"healthy":true,"version":"test","providerCredentialStore":"test"})) }))
            .route("/v2/sessions/test-session/messages", get(move || { let history = history.clone(); async move { Json(history) } }))
            .route("/v2/sessions/other-session", get(move || { let directory = other_directory.clone(); async move { Json(json!({"id":"other-session","directory":directory})) } }))
            .route("/v2/sessions/other-session/messages", get(|| async { Json(json!([])) }))
            .route("/v2/sessions/test-session", get(move || { let directory = directory.clone(); async move { Json(json!({"id":"test-session","directory":directory})) } }))).await;
        let mut state = state();
        state.agent_endpoint = format!("http://{upstream}");
        let now = Instant::now();
        let code = state.credentials.lock().mint("secret phrase", now, None).unwrap();
        let token = state.credentials.lock().claim(&code, "My iPhone".into(), "secret phrase", now).unwrap();
        let (phone, phone_task) = serve(phone_router(state)).await;
        let ws = format!("ws://{phone}/mobile-device/session");
        assert!(matches!(connect_async(ws.as_str()).await, Err(Error::Http(response)) if response.status() == 401));
        let mut request = ws.into_client_request().unwrap();
        request.headers_mut().insert("Authorization", format!("Bearer {token}").parse().unwrap());
        let (mut socket, _) = connect_async(request).await.unwrap();
        socket.send(Frame::Text(json!({"Workspace":{"request_id":1,"message":{"Hello":{}}}}).to_string().into())).await.unwrap();
        let _ = socket.next().await.unwrap().unwrap();
        let _ = socket.next().await.unwrap().unwrap(); // read-only workspace locations
        for (source, allowed) in [
            ("evidence/latest-walkthrough/town%20view.png".to_owned(), true),
            (path.to_string_lossy().into_owned(), true),
            (shared.to_string_lossy().into_owned(), true),
            (shared_url, true),
            (attached.to_string_lossy().into_owned(), true),
            ("../unrelated.png".to_owned(), false),
            ("unrelated.png".to_owned(), false),
            #[cfg(unix)]
            ("shared-link.png".to_owned(), true),
            #[cfg(unix)]
            ("unrelated-link.png".to_owned(), false),
            ("../outside.png".to_owned(), false),
            ("https://example.com/image.png".to_owned(), false),
        ] {
            socket.send(Frame::Text(json!({"Agent":{"request_id":2,"message":{"GetChatImage":{"session_id":"test-session","source":source}}}}).to_string().into())).await.unwrap();
            let reply = timeout(Duration::from_secs(5), socket.next()).await.unwrap().unwrap().unwrap();
            let reply: Value = serde_json::from_str(reply.to_text().unwrap()).unwrap();
            let image = &reply["AgentReply"]["message"]["ChatImage"];
            assert_eq!(image["source"], source);
            assert_eq!(image["bytes"], json!(if allowed { png.clone() } else { Vec::new() }), "{source}");
        }
        socket.send(Frame::Text(json!({"Agent":{"request_id":2,"message":{"GetChatImage":{"session_id":"test-session","source":shared,"accept_base64":true}}}}).to_string().into())).await.unwrap();
        let reply = timeout(Duration::from_secs(5), socket.next()).await.unwrap().unwrap().unwrap();
        let reply: Value = serde_json::from_str(reply.to_text().unwrap()).unwrap();
        assert_eq!(reply["AgentReply"]["message"]["ChatImageBase64"]["data"], base64::engine::general_purpose::STANDARD.encode(&png));
        let mut seed = 17u32;
        let pixels: Vec<u8> = (0..960 * 540 * 3).map(|_| {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            (seed >> 24) as u8
        }).collect();
        let mut large = Vec::new();
        image_rs::codecs::png::PngEncoder::new(&mut large).write_image(&pixels, 960, 540, image_rs::ExtendedColorType::Rgb8).unwrap();
        fs::write(&shared, &large).unwrap();
        socket.send(Frame::Text(json!({"Agent":{"request_id":3,"message":{"GetChatImage":{"session_id":"test-session","source":shared,"accept_base64":true,"preview_first":true}}}}).to_string().into())).await.unwrap();
        for preview in [true, false] {
            let reply = timeout(Duration::from_secs(5), socket.next()).await.unwrap().unwrap().unwrap();
            let reply: Value = serde_json::from_str(reply.to_text().unwrap()).unwrap();
            let image = &reply["AgentReply"]["message"]["ChatImageBase64"];
            assert_eq!(image["preview"], preview);
            let bytes = base64::engine::general_purpose::STANDARD.decode(image["data"].as_str().unwrap()).unwrap();
            if preview {
                eprintln!("chat preview {} bytes, original {} bytes", bytes.len(), large.len());
                assert!(bytes.len() < large.len() / 2);
                assert_eq!(image_rs::load_from_memory(&bytes).unwrap().width(), 480);
            } else { assert_eq!(bytes, large); }
        }
        socket.send(Frame::Text(json!({"Agent":{"request_id":2,"message":{"GetChatImage":{"session_id":"other-session","source":shared,"accept_base64":true}}}}).to_string().into())).await.unwrap();
        let reply = timeout(Duration::from_secs(5), socket.next()).await.unwrap().unwrap().unwrap();
        let reply: Value = serde_json::from_str(reply.to_text().unwrap()).unwrap();
        assert_eq!(reply["AgentReply"]["message"]["ChatImage"]["bytes"], json!([]));
        socket.send(Frame::Text(json!({"Files":{"request_id":3,"message":{"ReadFile":{"path":path}}}}).to_string().into())).await.unwrap();
        let denied = socket.next().await.unwrap().unwrap();
        let denied: Value = serde_json::from_str(denied.to_text().unwrap()).unwrap();
        assert!(denied["FilesReply"]["message"]["Error"].is_object());
        phone_task.abort();
        upstream_task.abort();
    }

    #[tokio::test]
    async fn mobile_prompt_negotiates_and_correlates_only_validated_submissions() {
        type Socket = tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;
        async fn recv(socket: &mut Socket) -> Value {
            let frame = timeout(Duration::from_secs(6), socket.next()).await.unwrap().unwrap().unwrap();
            serde_json::from_str(frame.to_text().unwrap()).unwrap()
        }
        let (posted, mut calls) = tokio::sync::mpsc::unbounded_channel();
        let unexpected = posted.clone();
        let (upstream, upstream_task) = serve(Router::new()
            .route("/v2/health", get(|| async { Json(json!({"healthy":true,"version":"test","providerCredentialStore":"test"})) }))
            .route("/v2/providers/configured", get(|| async { Json(json!({"providers":[{"id":"test","models":{"model":{"variants":{"high":{}}}}}]})) }))
            .route("/v2/providers/test/connections", get(|| async { Json(json!([{"providerId":"test","connectionId":"account"}])) }))
            .route("/v2/sessions/chat/mobile-prompt", post(move |Json(body): Json<Value>| async move {
                let id = body["messageId"].clone();
                posted.send(body).unwrap();
                let status = match id.as_str().unwrap() {
                    "legacy" => StatusCode::NOT_FOUND,
                    "busy" => StatusCode::TOO_MANY_REQUESTS,
                    "offline" => StatusCode::SERVICE_UNAVAILABLE,
                    "invalid" => StatusCode::BAD_REQUEST,
                    "empty" => StatusCode::NO_CONTENT,
                    "wrong" => return (StatusCode::OK, Json(json!({"acceptedMessageId":"WRONG"}))),
                    _ => StatusCode::ACCEPTED,
                };
                (status, Json(json!({"acceptedMessageId":id})))
            }))
            .fallback(move || async move { unexpected.send(json!("unexpected route")).unwrap(); StatusCode::NOT_FOUND })
        ).await;
        let mut state = state();
        state.agent_endpoint = format!("http://{upstream}");
        let now = Instant::now();
        let code = state.credentials.lock().mint("secret phrase", now, None).unwrap();
        let token = state.credentials.lock().claim(&code, "My phone".into(), "secret phrase", now).unwrap();
        let (phone, phone_task) = serve(phone_router(state)).await;
        let frame = |value: Value| Frame::Text(value.to_string().into());
        let prompt = |id: &str| json!({"MobilePrompt":{"request_id":27,"message":{"SubmitPrompt":{
            "session_id":"chat","message_id":id,"text":"hello","author":"spoof","mode":"override","delivery":"queue",
            "model":"test/model","thinking":"high","connection_id":"account"
        }}}});
        for enabled in [false, true] {
            let mut request = format!("ws://{phone}/mobile-device/session").into_client_request().unwrap();
            request.headers_mut().insert("Authorization", format!("Bearer {token}").parse().unwrap());
            let (mut socket, _) = connect_async(request).await.unwrap();
            let hello = if enabled { json!({"mobile_prompt":true}) } else { json!({}) };
            socket.send(frame(json!({"Workspace":{"request_id":9,"message":{"Hello":hello}}}))).await.unwrap();
            assert_eq!(recv(&mut socket).await["WorkspaceReply"]["message"]["HelloAck"]["accepted"], true);
            if enabled {
                assert_eq!(recv(&mut socket).await["AgentReply"], json!({"request_id":9,"message":"MobilePromptReady"}));
            }
            assert!(recv(&mut socket).await["FilesReply"].is_object());
            let denied = if enabled { json!({"MobilePrompt":{"request_id":27,"message":"Ping"}}) } else { prompt("denied") };
            socket.send(frame(denied)).await.unwrap();
            let reply = recv(&mut socket).await;
            assert_eq!(reply["AgentReply"]["request_id"], 27);
            assert!(reply["AgentReply"]["message"]["Error"].is_object());
            if !enabled { continue; }
            for (key, value) in [
                ("text", json!("  /goal change")), ("text", json!("!shell")),
                ("attachments", json!([{"kind":"image/png","path":"/private"}])),
                ("model", json!("test/unknown")), ("thinking", json!("bad")), ("connection_id", json!("other")),
            ] {
                let mut bad = prompt("bad");
                bad["MobilePrompt"]["message"]["SubmitPrompt"][key] = value;
                socket.send(frame(bad)).await.unwrap();
                let reply = recv(&mut socket).await;
                let receipt = &reply["AgentReply"]["message"]["MobilePromptReceipt"];
                assert_eq!(receipt["message_id"], "bad", "{reply}");
                assert_eq!(receipt["accepted"], false);
                assert_eq!(receipt["retryable"], false);
            }
            assert!(calls.try_recv().is_err());
            for (id, accepted, retryable) in [
                ("ok", true, false), ("wrong", false, true), ("empty", false, true),
                ("busy", false, true), ("offline", false, true), ("invalid", false, false), ("legacy", false, false),
            ] {
                socket.send(frame(prompt(id))).await.unwrap();
                let reply = recv(&mut socket).await;
                assert_eq!(reply["AgentReply"]["request_id"], 27, "{reply}");
                let receipt = &reply["AgentReply"]["message"]["MobilePromptReceipt"];
                assert_eq!(receipt["session_id"], "chat", "{reply}");
                assert_eq!(receipt["message_id"], id);
                assert_eq!(receipt["accepted"], accepted);
                assert_eq!(receipt["retryable"], retryable);
                assert_eq!(receipt["error"].is_string(), !accepted);
                assert_eq!(calls.try_recv().unwrap(), json!({
                    "messageId":id,"author":"My phone","delivery":"queue","parts":[{"type":"text","text":"hello"}],
                    "model":{"providerId":"test","modelId":"model","connectionId":"account","variant":"high"}
                }));
            }
            socket.send(frame(json!({"Agent":{"request_id":28,"message":"Ping"}}))).await.unwrap();
            assert_eq!(recv(&mut socket).await["AgentReply"]["message"], "Pong");
            assert!(calls.try_recv().is_err());
        }
        phone_task.abort();
        upstream_task.abort();
    }

    #[tokio::test]
    async fn mobile_websocket_forwards_only_inline_photos_to_mock_agent() {
        use base64::engine::general_purpose::STANDARD;
        use image_rs::ImageEncoder;
        use rand::{rngs::StdRng, SeedableRng};

        let (posted, mut received) = tokio::sync::mpsc::unbounded_channel();
        let (upstream, upstream_task) = serve(Router::new().route("/v2/health", get(|| async {
            Json(json!({"healthy":true,"version":"test","providerCredentialStore":"test"}))
        })).route(
            "/v2/sessions/test-session/prompt",
            post(move |Json(body): Json<Value>| async move {
                posted.send(body).unwrap();
                StatusCode::NO_CONTENT
            }),
        )).await;
        let mut state = state();
        state.agent_endpoint = format!("http://{upstream}");
        let now = Instant::now();
        let code = state.credentials.lock().mint("secret phrase", now, None).unwrap();
        let token = state.credentials.lock().claim(&code, "My iPhone".into(), "secret phrase", now).unwrap();
        let (phone, phone_task) = serve(phone_router(state)).await;
        let mut request = format!("ws://{phone}/mobile-device/session").into_client_request().unwrap();
        request.headers_mut().insert("Authorization", format!("Bearer {token}").parse().unwrap());
        let (mut socket, _) = connect_async(request).await.unwrap();
        socket.send(Frame::Text(json!({"Workspace":{"request_id":1,"message":{"Hello":{}}}}).to_string().into())).await.unwrap();
        let hello = timeout(Duration::from_secs(5), socket.next()).await.unwrap().unwrap().unwrap();
        assert!(hello.to_text().unwrap().contains("HelloAck"));
        let _ = socket.next().await.unwrap().unwrap(); // read-only workspace locations

        // A valid PNG whose JSON byte array exceeds the original 1 MiB socket cap.
        let mut pixels = vec![0u8; 512 * 256 * 4];
        StdRng::seed_from_u64(0).fill_bytes(&mut pixels);
        let mut photo = Vec::new();
        image_rs::codecs::png::PngEncoder::new(&mut photo)
            .write_image(&pixels, 512, 256, image_rs::ExtendedColorType::Rgba8).unwrap();
        let inline = |mime, name| json!({"kind":mime,"path":name,"bytes":photo});
        let prompt = |text, attachments: Vec<Value>| json!({"Agent":{"request_id":2,"message":{"SubmitPrompt":{
            "session_id":"test-session","message_id":"msg-photo","text":text,"attachments":attachments,
            "author":"spoofed","mode":"override","delivery":"steer"
        }}}}).to_string();
        for invalid in [
            prompt("Describe this", vec![json!({"kind":"image/png","path":"/host/private.png"})]),
            prompt("Describe this", vec![inline("image/png", "../private.png")]),
            prompt("Describe this", vec![inline("image/png", "file:///host/private.png")]),
            prompt("Describe this", vec![inline("application/pdf", "photo.pdf")]),
            prompt("Describe this", vec![inline("image/jpeg", "photo.jpg")]),
            prompt("Describe this", vec![json!({"kind":"image/png","path":"photo.png","bytes":[1, 2, 3]})]),
            prompt("Describe this", vec![json!({"kind":"image/png","bytes":vec![0u8; neoism_protocol::agent::MOBILE_PHOTO_MAX_BYTES + 1]})]),
            prompt("/goal attempt", vec![inline("image/png", "photo.png")]),
        ] {
            socket.send(Frame::Text(invalid.into())).await.unwrap();
            let reply = timeout(Duration::from_secs(5), socket.next()).await.unwrap().unwrap().unwrap();
            let reply: Value = serde_json::from_str(reply.to_text().unwrap()).unwrap();
            assert_eq!(reply["AgentReply"]["request_id"], 2);
            assert!(reply["AgentReply"]["message"]["Error"].is_object());
        }

        let good = prompt("Describe this", vec![inline("image/png", "photo.png")]);
        assert!(good.len() > 1024 * 1024);
        socket.send(Frame::Text(good.into())).await.unwrap();
        let body = timeout(Duration::from_secs(5), received.recv()).await.unwrap().unwrap();
        assert_eq!(body["messageId"], "msg-photo");
        assert_eq!(body["author"], "My iPhone");
        assert!(body.get("agent").is_none());
        assert_eq!(body["parts"], json!([
            {"type":"text","text":"Describe this"},
            {"type":"file","mime":"image/png","filename":"photo.png","url":format!("data:image/png;base64,{}", STANDARD.encode(&photo))},
        ]));
        assert!(received.try_recv().is_err());
        phone_task.abort();
        upstream_task.abort();
    }
}