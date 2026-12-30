use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use url::Url;
use uuid::Uuid;

/// Same OS-user registry directory used by neoism_backend::config. Kept here
/// so the local Agent GUI can use it without depending on the renderer/backend.
pub fn config_directory() -> PathBuf {
    if let Some(path) = std::env::var_os("NEOISM_CONFIG_HOME").filter(|p| !p.is_empty()) {
        return path.into();
    }
    let home = dirs::home_dir().expect("Neoism needs a user profile or NEOISM_CONFIG_HOME");
    #[cfg(target_os = "windows")]
    {
        let legacy = home.join("AppData/Local/neoism");
        let current = dirs::data_local_dir().map(|p| p.join("neoism")).unwrap_or_else(|| legacy.clone());
        if !current.join("config.json").exists() && legacy.join("config.json").is_file() { legacy } else { current }
    }
    #[cfg(target_os = "macos")]
    {
        home.join(".config").join("neoism")
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .unwrap_or_else(|| home.join(".config"))
            .join("neoism")
    }
}

/// Explicit config homes (including hosted credentials and tests) must never
/// import or expose the signed-in user's devices or server credentials.
pub fn state_for(root: &Path) -> PathBuf {
    if root != config_directory() { return root.join("state"); }
    if let Some(path) = std::env::var_os("NEOISM_STATE_HOME").map(PathBuf::from).filter(|p| p.is_absolute()) {
        return path;
    }
    if cfg!(windows) || std::env::var_os("NEOISM_CONFIG_HOME").is_some_and(|p| !p.is_empty()) {
        return root.join("state");
    }
    std::env::var_os("XDG_STATE_HOME").map(PathBuf::from).filter(|p| p.is_absolute())
        .or_else(|| dirs::home_dir().map(|h| h.join(".local/state")))
        .expect("Neoism needs a user profile or NEOISM_STATE_HOME").join("neoism")
}

const REGISTRY_FILE: &str = "servers.json";
const CREDENTIALS_FILE: &str = "server-credentials.json";

pub fn state_directory() -> PathBuf {
    state_for(&config_directory())
}

pub(crate) fn agent_storage() -> PathBuf {
    let state = state_directory();
    // Existing managed worktrees record absolute paths; do not relocate them.
    if std::env::var_os("NEOISM_CONFIG_HOME").is_none() && std::env::var_os("NEOISM_STATE_HOME").is_none() {
        let legacy = std::env::var_os("XDG_STATE_HOME").map(PathBuf::from).filter(|p| p.is_absolute())
            .or_else(|| dirs::home_dir().map(|p| p.join(".local/state")))
            .map(|p| p.join("neoism-agent"));
        if let Some(old) = legacy.filter(|p| p.join("workspaces.json").is_file() || p.join("auth.json").is_file()) {
            return old;
        }
    }
    state.join("agent")
}

pub(crate) fn provider_auth_path() -> PathBuf {
    std::env::var_os("NEOISM_AGENT_AUTH_PATH").filter(|s| !s.is_empty()).map(PathBuf::from)
        .unwrap_or_else(|| agent_storage().join("auth.json"))
}

pub(crate) fn mcp_auth_path() -> PathBuf {
    std::env::var_os("NEOISM_AGENT_MCP_AUTH_PATH").filter(|s| !s.is_empty()).map(PathBuf::from)
        .unwrap_or_else(|| std::env::var_os("NEOISM_AGENT_STATE_DIR").filter(|s| !s.is_empty())
            .map(PathBuf::from).unwrap_or_else(state_directory).join("mcp-auth.json"))
}

pub fn cache_directory() -> PathBuf {
    if let Some(dir) = std::env::var_os("NEOISM_AGENT_CACHE_DIR").filter(|s| !s.is_empty()) {
        return dir.into();
    }
    if cfg!(windows) || std::env::var_os("NEOISM_CONFIG_HOME").is_some_and(|p| !p.is_empty()) {
        return config_directory().join("cache");
    }
    std::env::var_os("XDG_CACHE_HOME").map(PathBuf::from).filter(|p| p.is_absolute())
        .or_else(|| dirs::home_dir().map(|h| h.join(".cache")))
        .unwrap_or_else(std::env::temp_dir).join("neoism")
}

pub fn registry_directory() -> PathBuf {
    ConfigGroup::Servers.directory(&config_directory())
}

pub enum ConfigGroup {
    Devices,
    Servers,
    State,
}

impl ConfigGroup {
    pub fn directory(self, root: &Path) -> PathBuf {
        let (folder, names): (_, &[&str]) = match self {
            Self::Devices => ("devices", &["mobile-devices.json", "paired-sender-ids", "sender-orb-seed", "phone-sender.json"]),
            Self::Servers => ("servers", &["servers.lock", "systems.lock", REGISTRY_FILE, CREDENTIALS_FILE, "systems.json"]),
            Self::State => ("state", &["neo-avatar.lock", "reply-tasks-v1.json"]),
        };
        let state = state_for(root);
        let dest = if folder == "state" { state } else { state.join(folder) };
        for source in [root.join(folder), root.to_owned()] {
            if source == dest { continue; }
            if let Err(error) = migrate_group(&source, &dest, names) {
                eprintln!("Cannot migrate Neoism {folder} from {}: {error}", source.display());
                if !names.iter().any(|name| dest.join(name).exists()) && names.iter().any(|name| source.join(name).exists()) {
                    return source;
                }
            }
        }
        dest
    }
}

// Link before unlinking so concurrent launches cannot replace a newer file,
// and open locks and private credential permissions retain their original inode.
fn migrate_group(root: &Path, dest: &Path, names: &[&str]) -> io::Result<()> {
    if !root.is_dir() || root == dest { return Ok(()); }
    if root.is_symlink() && root != config_directory() {
        return Err(io::Error::other("refusing to migrate a linked directory"));
    }
    match fs::symlink_metadata(dest) {
        Ok(meta) if !meta.is_dir() => return Err(io::Error::other("expected a config subdirectory")),
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    let mut linked = Vec::new();
    for name in names {
        let old = root.join(name);
        match fs::symlink_metadata(&old) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e),
            Ok(meta) if !meta.is_file() => return Err(io::Error::other(format!("unexpected file type: {name}"))),
            Ok(_) => {}
        }
        fs::create_dir_all(dest)?;
        if !fs::symlink_metadata(dest)?.is_dir() {
            return Err(io::Error::other("expected a config subdirectory"));
        }
        match stage_file(&old, &dest.join(name)) {
            Ok(()) => linked.push(old),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) if e.kind() == io::ErrorKind::NotFound && !old.try_exists()? => continue,
            Err(e) => return Err(e),
        }
    }
    for old in linked {
        if let Err(e) = fs::remove_file(&old) {
            eprintln!("Could not remove legacy file {}: {e}", old.display());
        }
    }
    Ok(())
}

// Volumes and filesystems without hard links need a private, atomic copy.
fn stage_file(old: &Path, new: &Path) -> io::Result<()> {
    match fs::hard_link(old, new) {
        Err(e) if matches!(e.kind(), io::ErrorKind::CrossesDevices | io::ErrorKind::Unsupported | io::ErrorKind::PermissionDenied) => {}
        result => return result,
    }
    let mut source = fs::File::open(old)?;
    if old.extension().is_some_and(|ext| ext == "lock") {
        source.try_lock().map_err(io::Error::other)?;
    }
    let mut temp = tempfile::NamedTempFile::new_in(new.parent().unwrap())?;
    io::copy(&mut source, &mut temp)?;
    temp.as_file().sync_all()?;
    temp.persist_noclobber(new).map_err(|e| e.error)?;
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedServer {
    pub id: String,
    pub name: String,
    pub endpoint: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub agent_api: bool,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub directory: String,
    /// Present only for servers this machine hosts (Create & join). Records
    /// everything needed to relaunch the daemon if it died with a previous
    /// app session. Optional + `serde(default)` so pre-existing servers.json
    /// files (which never had this field) still deserialize.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hosted: Option<HostedServerSpec>,
}

/// Relaunch recipe for a locally-hosted daemon: the exact `--state-dir`,
/// `--workspace`, port, and auth mode `create_and_join_local_server` spawned it
/// with, so a later dial that finds the daemon dead can rehost it identically.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostedServerSpec {
    pub state_dir: PathBuf,
    pub workspace_dir: PathBuf,
    pub port: u16,
    #[serde(default)]
    pub require_auth: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct RegistryFile {
    #[serde(default)]
    servers: Vec<SavedServer>,
    #[serde(default)]
    window_profiles: HashMap<String, WindowProfile>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct WindowProfile {
    #[serde(default)]
    pub servers: HashMap<String, ServerWorkspaceSubscription>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerWorkspaceSubscription {
    #[serde(default)]
    pub subscribed_workspace_ids: Vec<String>,
    #[serde(default)]
    pub last_active_workspace_id: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct CredentialsFile {
    #[serde(default)]
    tokens: HashMap<String, String>,
}

/// The only representation exposed to browser operators. No hosted filesystem
/// paths, window profiles or credentials cross this boundary.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ServerEntry {
    pub id: String,
    pub name: String,
    pub endpoint: String,
    #[serde(default)]
    pub agent_api: bool,
    #[serde(default)]
    pub directory: String,
}
impl From<&SavedServer> for ServerEntry {
    fn from(s: &SavedServer) -> Self {
        Self {
            id: s.id.clone(),
            name: s.name.clone(),
            endpoint: s.endpoint.clone(),
            agent_api: s.agent_api,
            directory: s.directory.clone(),
        }
    }
}

#[derive(Debug)]
pub enum RegistryError {
    Conflict,
    Invalid(String),
    Io(io::Error),
}

/// Explicit unlocking also releases locks inherited by a concurrently forked
/// subprocess before it reaches exec. Closing only the parent's descriptor can
/// otherwise leave a completed mutation spuriously busy.
struct RegistryLock(fs::File);
impl Drop for RegistryLock {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

#[derive(Debug)]
pub struct ServerRegistry {
    directory: PathBuf,
    data: RegistryFile,
    credentials: CredentialsFile,
}

impl ServerRegistry {
    pub fn load(directory: PathBuf) -> io::Result<Self> {
        let mut registry = Self {
            directory,
            data: RegistryFile::default(),
            credentials: CredentialsFile::default(),
        };
        registry.reload()?;
        Ok(registry)
    }

    /// Every writer (desktop and daemon) locks the same stable file and reloads
    /// before mutation. Lock contention is explicit, never an unbounded UI wait.
    fn lock_and_reload(&mut self) -> io::Result<RegistryLock> {
        fs::create_dir_all(&self.directory)?;
        let lock = fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(self.directory.join("servers.lock"))?;
        lock.try_lock().map_err(|error| {
            io::Error::other(format!("server registry busy: {error}"))
        })?;
        let lock = RegistryLock(lock);
        let data = read_json(&self.directory.join(REGISTRY_FILE))?.unwrap_or_default();
        let credentials =
            read_json(&self.directory.join(CREDENTIALS_FILE))?.unwrap_or_default();
        self.data = data;
        self.credentials = credentials;
        Ok(lock)
    }

    pub fn reload(&mut self) -> io::Result<()> {
        let _lock = self.lock_and_reload()?;
        Ok(())
    }

    pub fn servers(&self) -> &[SavedServer] {
        &self.data.servers
    }

    pub fn server(&self, id: &str) -> Option<&SavedServer> {
        self.data.servers.iter().find(|server| server.id == id)
    }

    pub fn token(&self, id: &str) -> Option<&str> {
        self.credentials.tokens.get(id).map(String::as_str)
    }

    pub fn workspace_subscription(
        &self,
        profile_id: &str,
        server_id: &str,
    ) -> ServerWorkspaceSubscription {
        self.data
            .window_profiles
            .get(profile_id)
            .and_then(|profile| profile.servers.get(server_id))
            .cloned()
            .unwrap_or_default()
    }

    pub fn set_workspace_subscription(
        &mut self,
        profile_id: &str,
        server_id: &str,
        subscription: ServerWorkspaceSubscription,
    ) -> Result<(), String> {
        let _lock = self.lock_and_reload().map_err(|e| e.to_string())?;
        self.data
            .window_profiles
            .entry(profile_id.to_string())
            .or_default()
            .servers
            .insert(server_id.to_string(), subscription);
        self.persist().map_err(|error| error.to_string())
    }

    /// Reconcile a persisted subscription with a server's authoritative
    /// workspace tree. Deleted workspace ids are removed from BOTH memory and
    /// disk, so they cannot be resurrected on the next app start or server
    /// reconnect.
    pub fn prune_workspace_subscription<'a>(
        &mut self,
        profile_id: &str,
        server_id: &str,
        live_workspace_ids: impl IntoIterator<Item = &'a str>,
    ) -> Result<ServerWorkspaceSubscription, String> {
        let _lock = self.lock_and_reload().map_err(|e| e.to_string())?;
        let live: std::collections::HashSet<&str> =
            live_workspace_ids.into_iter().collect();
        let mut subscription = self.workspace_subscription(profile_id, server_id);
        let before = subscription.clone();
        subscription
            .subscribed_workspace_ids
            .retain(|workspace_id| live.contains(workspace_id.as_str()));
        if subscription
            .last_active_workspace_id
            .as_ref()
            .is_some_and(|workspace_id| !live.contains(workspace_id.as_str()))
        {
            subscription.last_active_workspace_id = None;
        }
        if subscription != before {
            self.data
                .window_profiles
                .entry(profile_id.to_string())
                .or_default()
                .servers
                .insert(server_id.to_string(), subscription.clone());
            self.persist().map_err(|e| e.to_string())?;
        }
        Ok(subscription)
    }

    /// Stop restoring `workspace_id` for this window/server profile.
    /// Explicitly closing a joined workspace calls this before returning
    /// home; otherwise every later daemon tree snapshot re-adopts it.
    pub fn remove_workspace_subscription(
        &mut self,
        profile_id: &str,
        server_id: &str,
        workspace_id: &str,
    ) -> Result<(), String> {
        let _lock = self.lock_and_reload().map_err(|e| e.to_string())?;
        let Some(subscription) = self
            .data
            .window_profiles
            .get_mut(profile_id)
            .and_then(|profile| profile.servers.get_mut(server_id))
        else {
            return Ok(());
        };
        let previous_len = subscription.subscribed_workspace_ids.len();
        subscription
            .subscribed_workspace_ids
            .retain(|id| id != workspace_id);
        let removed_last_active =
            subscription.last_active_workspace_id.as_deref() == Some(workspace_id);
        if removed_last_active {
            subscription.last_active_workspace_id =
                subscription.subscribed_workspace_ids.last().cloned();
        }
        if previous_len != subscription.subscribed_workspace_ids.len()
            || removed_last_active
        {
            self.persist().map_err(|error| error.to_string())?;
        }
        Ok(())
    }

    pub fn add(
        &mut self,
        address: &str,
        name: Option<&str>,
        token: Option<&str>,
    ) -> Result<SavedServer, String> {
        self.add_inner(address, name, token, None)
    }

    /// Like [`add`], but records the relaunch spec for a server this machine
    /// hosts so a future dial can rehost the daemon if it died.
    pub fn add_hosted(
        &mut self,
        address: &str,
        name: Option<&str>,
        token: Option<&str>,
        spec: HostedServerSpec,
    ) -> Result<SavedServer, String> {
        self.add_inner(address, name, token, Some(spec))
    }

    fn add_inner(
        &mut self,
        address: &str,
        name: Option<&str>,
        token: Option<&str>,
        hosted: Option<HostedServerSpec>,
    ) -> Result<SavedServer, String> {
        let _lock = self.lock_and_reload().map_err(|e| e.to_string())?;
        let (address, inline_name) = match address.split_once('|') {
            Some((address, name)) => (address.trim(), non_empty(Some(name))),
            None => (address, None),
        };
        let name = non_empty(name).or(inline_name);
        let endpoint = normalize_server_address(address)?;
        if self
            .data
            .servers
            .iter()
            .any(|server| server.endpoint == endpoint)
        {
            return Err("that server is already saved".into());
        }

        let server = SavedServer {
            id: Uuid::new_v4().to_string(),
            name: normalized_name(name, &endpoint),
            endpoint,
            agent_api: false,
            directory: String::new(),
            hosted,
        };
        self.data.servers.push(server.clone());
        if let Some(token) = non_empty(token) {
            self.credentials
                .tokens
                .insert(server.id.clone(), token.to_string());
        }
        self.persist().map_err(|error| error.to_string())?;
        Ok(server)
    }

    /// The relaunch recipe for a hosted server, if `id` is one we host.
    pub fn hosted_spec(&self, id: &str) -> Option<HostedServerSpec> {
        self.server(id).and_then(|server| server.hosted.clone())
    }

    pub fn remove(&mut self, id: &str) -> io::Result<bool> {
        let _lock = self.lock_and_reload()?;
        let previous_len = self.data.servers.len();
        self.data.servers.retain(|server| server.id != id);
        self.credentials.tokens.remove(id);
        let removed = previous_len != self.data.servers.len();
        if removed {
            self.persist()?;
        }
        Ok(removed)
    }

    pub fn update(
        &mut self,
        id: &str,
        address: &str,
        name: Option<&str>,
        token: Option<&str>,
    ) -> Result<SavedServer, String> {
        let _lock = self.lock_and_reload().map_err(|e| e.to_string())?;
        let endpoint = if self.server(id).is_some_and(|s| s.agent_api) {
            normalize_agent_address(address)?
        } else {
            normalize_server_address(address)?
        };
        if self
            .data
            .servers
            .iter()
            .any(|server| server.id != id && server.endpoint == endpoint)
        {
            return Err("that server is already saved".into());
        }
        let server = self
            .data
            .servers
            .iter_mut()
            .find(|server| server.id == id)
            .ok_or_else(|| format!("unknown saved server `{id}`"))?;
        server.endpoint = endpoint.clone();
        server.name = normalized_name(name, &endpoint);
        let updated = server.clone();
        match non_empty(token) {
            Some(token) => {
                self.credentials
                    .tokens
                    .insert(id.to_string(), token.to_string());
            }
            None => {
                self.credentials.tokens.remove(id);
            }
        }
        self.persist().map_err(|error| error.to_string())?;
        Ok(updated)
    }

    pub fn entries(&self) -> Vec<ServerEntry> {
        self.data.servers.iter().map(ServerEntry::from).collect()
    }

    /// Row-level compare-and-swap after reload: a stale browser cannot overwrite
    /// a desktop edit. Name-only edits retain native credentials and relaunch data.
    pub fn save_entry(
        &mut self,
        mut entry: ServerEntry,
        expected: Option<ServerEntry>,
    ) -> Result<ServerEntry, RegistryError> {
        let _lock = self.lock_and_reload().map_err(RegistryError::Io)?;
        if entry.id == "local" || Uuid::parse_str(&entry.id).is_err() {
            return Err(RegistryError::Invalid("invalid server id".into()));
        }
        let previous = self.server(&entry.id).cloned();
        if previous.as_ref().map(ServerEntry::from) != expected {
            return Err(RegistryError::Conflict);
        }
        entry.endpoint = if entry.agent_api {
            normalize_agent_address(&entry.endpoint)
        } else {
            normalize_server_address(&entry.endpoint)
        }
        .map_err(RegistryError::Invalid)?;
        entry.name = normalized_name(Some(&entry.name), &entry.endpoint);
        if !entry.agent_api {
            entry.directory.clear();
        }
        if self
            .data
            .servers
            .iter()
            .any(|s| s.id != entry.id && s.endpoint == entry.endpoint)
        {
            return Err(RegistryError::Invalid(
                "that server is already saved".into(),
            ));
        }
        let changed = previous.as_ref().is_some_and(|p| {
            p.endpoint != entry.endpoint || p.agent_api != entry.agent_api
        });
        if changed {
            self.credentials.tokens.remove(&entry.id);
        }
        let saved = SavedServer {
            id: entry.id.clone(),
            name: entry.name.clone(),
            endpoint: entry.endpoint.clone(),
            agent_api: entry.agent_api,
            directory: entry.directory.clone(),
            hosted: if changed {
                None
            } else {
                previous.and_then(|p| p.hosted)
            },
        };
        self.data.servers.retain(|s| s.id != entry.id);
        self.data.servers.push(saved);
        self.persist().map_err(RegistryError::Io)?;
        Ok(entry)
    }

    pub fn remove_entry(&mut self, expected: ServerEntry) -> Result<(), RegistryError> {
        let _lock = self.lock_and_reload().map_err(RegistryError::Io)?;
        if self.server(&expected.id).map(ServerEntry::from).as_ref() != Some(&expected) {
            return Err(RegistryError::Conflict);
        }
        self.data.servers.retain(|s| s.id != expected.id);
        self.credentials.tokens.remove(&expected.id);
        for profile in self.data.window_profiles.values_mut() {
            profile.servers.remove(&expected.id);
        }
        self.persist().map_err(RegistryError::Io)
    }

    fn persist(&self) -> io::Result<()> {
        fs::create_dir_all(&self.directory)?;
        // Remove/rebind secrets before publishing an endpoint change. A crash
        // between files must never leave an old password on a new destination.
        self.persist_credentials()?;
        write_json_atomic(&self.directory.join(REGISTRY_FILE), &self.data, false)
    }

    fn persist_credentials(&self) -> io::Result<()> {
        fs::create_dir_all(&self.directory)?;
        write_json_atomic(
            &self.directory.join(CREDENTIALS_FILE),
            &self.credentials,
            true,
        )
    }
}

pub fn normalize_agent_address(address: &str) -> Result<String, String> {
    let url = Url::parse(address.trim()).map_err(|e| e.to_string())?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(
            "use an HTTP(S) Agent address without URL credentials, query or fragment"
                .into(),
        );
    }
    Ok(url.to_string().trim_end_matches('/').to_string())
}

pub fn normalize_server_address(address: &str) -> Result<String, String> {
    let address = address.trim();
    let mut url = Url::parse(address)
        .map_err(|error| format!("invalid server address: {error}"))?;
    let websocket_scheme = match url.scheme() {
        "http" => Some("ws"),
        "https" => Some("wss"),
        "ws" | "wss" => None,
        scheme => return Err(format!("unsupported server scheme `{scheme}`")),
    };
    if let Some(scheme) = websocket_scheme {
        url.set_scheme(scheme)
            .map_err(|_| "could not convert server address to WebSocket".to_string())?;
    }
    if url
        .query_pairs()
        .any(|(key, _)| key == "token" || key == "auth_token")
    {
        return Err(
            "put the access token in the token field, not in the server address".into(),
        );
    }
    if !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(
            "put credentials in the credential field, not in the server address".into(),
        );
    }
    if url.host_str().is_none() {
        return Err("server address must include a host".into());
    }
    match url.path() {
        "" | "/" => url.set_path("/session"),
        "/session" => {}
        path if path.ends_with("/session") => {}
        path => {
            return Err(format!(
                "unsupported daemon path `{path}`; expected `/session`"
            ))
        }
    }
    Ok(url.to_string().trim_end_matches('/').to_string())
}

fn normalized_name(name: Option<&str>, endpoint: &str) -> String {
    if let Some(name) = non_empty(name) {
        return name.to_string();
    }
    Url::parse(endpoint)
        .ok()
        .and_then(|url| url.host_str().map(str::to_string))
        .unwrap_or_else(|| endpoint.to_string())
}

fn non_empty(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|value| !value.is_empty())
}

fn read_json<T: for<'de> Deserialize<'de>>(path: &Path) -> io::Result<Option<T>> {
    match fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map(Some)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn write_json_atomic<T: Serialize>(
    path: &Path,
    value: &T,
    secret: bool,
) -> io::Result<()> {
    use std::io::Write;
    let temporary = path.with_extension(format!("{}.tmp", Uuid::new_v4()));
    let bytes = serde_json::to_vec_pretty(value)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    if secret {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let result = (|| {
        let mut file = options.open(&temporary)?;
        file.write_all(&bytes)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temporary, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_migration_preserves_locks_and_leaves_custom_files_alone() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let lock = fs::File::create(root.join("servers.lock")).unwrap();
        lock.try_lock().unwrap();
        for name in ["config.json", "mcp.json", "custom.json", REGISTRY_FILE, CREDENTIALS_FILE] {
            fs::write(root.join(name), name).unwrap();
        }
        for _ in 0..2 {
            let servers = ConfigGroup::Servers.directory(root);
            assert_eq!(servers, root.join("state/servers"));
            let contender = fs::File::options().write(true).open(servers.join("servers.lock")).unwrap();
            assert!(matches!(contender.try_lock(), Err(fs::TryLockError::WouldBlock)));
            for name in [REGISTRY_FILE, CREDENTIALS_FILE] {
                assert!(!root.join(name).exists());
                assert_eq!(fs::read_to_string(servers.join(name)).unwrap(), name);
            }
        }
        assert!(!root.join("servers.lock").exists());
        for name in ["config.json", "mcp.json", "custom.json"] {
            assert!(root.join(name).is_file());
        }
    }

    #[test]
    fn separate_profile_migrates_grouped_files_without_clobbering_newer_state() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("work profile");
        let old = root.join("servers");
        let new = root.join("state/servers");
        fs::create_dir_all(&old).unwrap();
        fs::create_dir_all(&new).unwrap();
        fs::write(old.join(REGISTRY_FILE), "old").unwrap();
        fs::write(new.join(REGISTRY_FILE), "current").unwrap();
        fs::write(old.join("systems.json"), "systems").unwrap();
        assert_eq!(ConfigGroup::Servers.directory(&root), new);
        assert_eq!(fs::read_to_string(new.join(REGISTRY_FILE)).unwrap(), "current");
        assert_eq!(fs::read_to_string(old.join(REGISTRY_FILE)).unwrap(), "old");
        assert_eq!(fs::read_to_string(new.join("systems.json")).unwrap(), "systems");
        assert!(!old.join("systems.json").exists());
    }

    #[test]
    fn concurrent_launches_preserve_device_and_avatar_state() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let files = [("state/devices", "paired-sender-ids"), ("state/devices", "sender-orb-seed"),
                     ("state", "neo-avatar.lock"), ("state", "reply-tasks-v1.json")];
        for (_, name) in files {
            fs::write(root.join(name), name).unwrap();
        }
        std::thread::scope(|scope| {
            for _ in 0..4 {
                scope.spawn(|| {
                    assert_eq!(ConfigGroup::Devices.directory(root), root.join("state/devices"));
                    assert_eq!(ConfigGroup::State.directory(root), root.join("state"));
                });
            }
        });
        for (folder, name) in files {
            assert!(!root.join(name).exists());
            assert_eq!(fs::read_to_string(root.join(folder).join(name)).unwrap(), name);
        }
    }

    fn test_dir() -> PathBuf {
        std::env::temp_dir().join(format!("neoism-server-registry-{}", Uuid::new_v4()))
    }

    #[test]
    fn stale_writers_merge_other_rows_and_preserve_native_credentials_and_profiles() {
        let directory = test_dir();
        let mut desktop = ServerRegistry::load(directory.clone()).unwrap();
        let mut web = ServerRegistry::load(directory.clone()).unwrap();
        let first = desktop
            .add(
                "wss://first.example/session",
                Some("First"),
                Some("native-secret"),
            )
            .unwrap();
        desktop
            .set_workspace_subscription(
                "window",
                &first.id,
                ServerWorkspaceSubscription {
                    subscribed_workspace_ids: vec!["work".into()],
                    last_active_workspace_id: Some("work".into()),
                },
            )
            .unwrap();
        let second = web
            .add("wss://second.example/session", Some("Second"), None)
            .unwrap();
        desktop
            .update(
                &first.id,
                &first.endpoint,
                Some("Renamed"),
                Some("native-secret"),
            )
            .unwrap();
        web.reload().unwrap();
        assert_eq!(web.servers().len(), 2);
        assert!(web.server(&second.id).is_some());
        assert_eq!(web.token(&first.id), Some("native-secret"));
        assert_eq!(
            web.workspace_subscription("window", &first.id)
                .last_active_workspace_id
                .as_deref(),
            Some("work")
        );
        let before = ServerEntry::from(web.server(&first.id).unwrap());
        let mut after = before.clone();
        after.name = "Web name".into();
        web.save_entry(after.clone(), Some(before.clone())).unwrap();
        assert_eq!(web.token(&first.id), Some("native-secret"));
        let stale_write = desktop.save_entry(before.clone(), Some(before));
        assert!(
            matches!(stale_write, Err(RegistryError::Conflict)),
            "unexpected stale-write result: {stale_write:?}"
        );
        let json = serde_json::to_string(&web.entries()).unwrap();
        assert!(!json.contains("native-secret"));
        assert!(!json.contains("window"));
        web.remove_entry(after).unwrap();
        desktop.reload().unwrap();
        assert!(desktop.server(&first.id).is_none());
        assert!(desktop.token(&first.id).is_none());
        let _ = fs::remove_dir_all(directory);
    }

    #[test]
    fn completed_mutation_unlocks_even_with_an_inherited_descriptor() {
        let directory = test_dir();
        let mut registry = ServerRegistry::load(directory.clone()).unwrap();
        let lock = registry.lock_and_reload().unwrap();
        // A duplicate shares the same open-file description, as fork does.
        let inherited = lock.0.try_clone().unwrap();
        drop(lock);
        let mut other = ServerRegistry::load(directory.clone()).unwrap();
        other
            .add("wss://after.example/session", None, None)
            .unwrap();
        drop(inherited);
        let _ = fs::remove_dir_all(directory);
    }

    #[test]
    fn lock_contention_is_explicit_and_endpoint_change_drops_credentials() {
        let directory = test_dir();
        let mut desktop = ServerRegistry::load(directory.clone()).unwrap();
        let saved = desktop
            .add("wss://first.example/session", None, Some("secret"))
            .unwrap();
        let mut web = ServerRegistry::load(directory.clone()).unwrap();
        let lock = desktop.lock_and_reload().unwrap();
        assert!(web.add("wss://second.example/session", None, None).is_err());
        drop(lock);
        let before = ServerEntry::from(&saved);
        let mut after = before.clone();
        after.endpoint = "wss://replacement.example/session".into();
        web.save_entry(after, Some(before)).unwrap();
        assert!(web.token(&saved.id).is_none());
        let _ = fs::remove_dir_all(directory);
    }

    #[test]
    fn normalizes_http_addresses_for_the_session_socket() {
        assert_eq!(
            normalize_server_address("https://neoism.example.com").unwrap(),
            "wss://neoism.example.com/session"
        );
        assert_eq!(
            normalize_server_address("ws://127.0.0.1:7878/").unwrap(),
            "ws://127.0.0.1:7878/session"
        );
    }

    #[test]
    fn rejects_credentials_in_addresses() {
        assert!(normalize_server_address(
            "wss://neoism.example.com/session?token=secret"
        )
        .unwrap_err()
        .contains("token field"));
    }

    #[test]
    fn credentials_are_stored_outside_the_registry() {
        let directory = test_dir();
        let mut registry = ServerRegistry::load(directory.clone()).unwrap();
        let server = registry
            .add(
                "https://neoism.example.com",
                Some("Home"),
                Some("secret-token"),
            )
            .unwrap();

        let public = fs::read_to_string(directory.join(REGISTRY_FILE)).unwrap();
        let secret = fs::read_to_string(directory.join(CREDENTIALS_FILE)).unwrap();
        assert!(!public.contains("secret-token"));
        assert!(secret.contains("secret-token"));

        let loaded = ServerRegistry::load(directory.clone()).unwrap();
        assert_eq!(loaded.server(&server.id).unwrap().name, "Home");
        assert_eq!(loaded.token(&server.id), Some("secret-token"));
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn legacy_servers_json_without_hosted_field_still_loads() {
        let directory = test_dir();
        fs::create_dir_all(&directory).unwrap();
        // A servers.json written before the `hosted` field existed.
        fs::write(
            directory.join(REGISTRY_FILE),
            r#"{"servers":[{"id":"abc","name":"Home","endpoint":"ws://127.0.0.1:7878/session"}]}"#,
        )
        .unwrap();
        let registry = ServerRegistry::load(directory.clone()).unwrap();
        let server = registry.server("abc").unwrap();
        assert_eq!(server.name, "Home");
        assert!(server.hosted.is_none());
        assert!(registry.hosted_spec("abc").is_none());
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn add_hosted_persists_and_exposes_the_relaunch_spec() {
        let directory = test_dir();
        let mut registry = ServerRegistry::load(directory.clone()).unwrap();
        let spec = HostedServerSpec {
            state_dir: PathBuf::from("/state/9877"),
            workspace_dir: PathBuf::from("/work/repo"),
            port: 9877,
            require_auth: true,
        };
        let server = registry
            .add_hosted(
                "ws://127.0.0.1:9877/session",
                Some("Repo"),
                None,
                spec.clone(),
            )
            .unwrap();
        let loaded = ServerRegistry::load(directory.clone()).unwrap();
        assert_eq!(loaded.hosted_spec(&server.id), Some(spec));
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn workspace_subscriptions_are_scoped_by_window_profile_and_server() {
        let directory = test_dir();
        let mut registry = ServerRegistry::load(directory.clone()).unwrap();
        registry
            .set_workspace_subscription(
                "window-a",
                "local",
                ServerWorkspaceSubscription {
                    subscribed_workspace_ids: vec!["notes".into()],
                    last_active_workspace_id: Some("notes".into()),
                },
            )
            .unwrap();
        registry
            .set_workspace_subscription(
                "window-a",
                "work",
                ServerWorkspaceSubscription {
                    subscribed_workspace_ids: vec!["neoism".into(), "website".into()],
                    last_active_workspace_id: Some("neoism".into()),
                },
            )
            .unwrap();
        registry
            .set_workspace_subscription(
                "window-b",
                "work",
                ServerWorkspaceSubscription {
                    subscribed_workspace_ids: vec!["website".into()],
                    last_active_workspace_id: Some("website".into()),
                },
            )
            .unwrap();

        let loaded = ServerRegistry::load(directory.clone()).unwrap();
        assert_eq!(
            loaded
                .workspace_subscription("window-a", "local")
                .subscribed_workspace_ids,
            vec!["notes"]
        );
        assert_eq!(
            loaded
                .workspace_subscription("window-a", "work")
                .subscribed_workspace_ids,
            vec!["neoism", "website"]
        );
        assert_eq!(
            loaded
                .workspace_subscription("window-b", "work")
                .last_active_workspace_id
                .as_deref(),
            Some("website")
        );
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn closing_joined_workspace_persists_unsubscription() {
        let directory = test_dir();
        let mut registry = ServerRegistry::load(directory.clone()).unwrap();
        registry
            .set_workspace_subscription(
                "window-a",
                "work",
                ServerWorkspaceSubscription {
                    subscribed_workspace_ids: vec!["neoism".into(), "website".into()],
                    last_active_workspace_id: Some("neoism".into()),
                },
            )
            .unwrap();

        registry
            .remove_workspace_subscription("window-a", "work", "neoism")
            .unwrap();

        let loaded = ServerRegistry::load(directory.clone()).unwrap();
        let subscription = loaded.workspace_subscription("window-a", "work");
        assert_eq!(subscription.subscribed_workspace_ids, vec!["website"]);
        assert_eq!(
            subscription.last_active_workspace_id.as_deref(),
            Some("website")
        );
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn stale_workspace_subscriptions_are_pruned_persistently() {
        let directory = test_dir();
        let mut registry = ServerRegistry::load(directory.clone()).unwrap();
        registry
            .set_workspace_subscription(
                "window-a",
                "work",
                ServerWorkspaceSubscription {
                    subscribed_workspace_ids: vec!["live".into(), "deleted".into()],
                    last_active_workspace_id: Some("deleted".into()),
                },
            )
            .unwrap();

        let reconciled = registry
            .prune_workspace_subscription("window-a", "work", ["live"])
            .unwrap();
        assert_eq!(reconciled.subscribed_workspace_ids, vec!["live"]);
        assert_eq!(reconciled.last_active_workspace_id, None);

        let loaded = ServerRegistry::load(directory.clone()).unwrap();
        assert_eq!(
            loaded.workspace_subscription("window-a", "work"),
            reconciled
        );
        fs::remove_dir_all(directory).unwrap();
    }
}
