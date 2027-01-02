//! Pairing state, device persistence, and connection flow.

mod view;
mod linked;
mod incoming;
#[cfg(test)]
#[path = "pairing_tests.rs"]
mod tests;

pub(crate) use view::device_trigger;
pub(super) use view::{device_picker, pairing_view};

use super::navigation::close_history;
use crate::app::Sidebar;
use crate::app::{App, Connection};
use crate::device_pair::ChatProfile;
use neoism_protocol::all_devices::{Feature, Policy};

#[derive(Default)]
pub(crate) struct Pairing {
    pub(crate) enabled: bool,
    pub(crate) policy: Policy,
    pub(crate) all: bool,
    pub(crate) background: bool,
    #[cfg(target_os = "ios")]
    pub(crate) activation: usize,
    pub(crate) catalogs: Vec<crate::workspace::State>,
    pub(crate) project: Option<String>,
    pub(crate) conflicts: crate::agent::device_conflicts::Conflicts,
    pub(crate) leader: Option<crate::agent::neo::Owner>,
    pub(crate) resolution: Option<crate::agent::neo::Resolution>,
    pub(crate) leader_loaded: bool,
    pub(crate) continuity: crate::agent::neo::Continuity,
    pub(crate) journal: crate::agent::neo::Journal,
    pub(crate) copies: crate::agent::replicas::Copies,
    pub(crate) compute: crate::agent::compute::Compute,
    pub(super) local_name: Option<String>,
    pub(super) gate: bool,
    pub(super) adding: bool,
    pub(super) return_settings: Option<Box<crate::settings::Settings>>,
    pub(super) instance: bool,
    instance_name: rune::TextEdit,
    probe: Option<crate::device_pair::Reply<Device>>,
    pub(crate) devices: bool,
    device_keyboard: bool,
    device_focus: usize,
    device_follow: crate::ui::follow::Follow,
    pub(crate) forgetting: Option<String>,
    invite: rune::TextEdit,
    password: rune::TextEdit,
    pending: Option<Device>,
    claim: Option<PendingClaim>,
    saved: Vec<Device>,
    incoming: incoming::Links,
}

#[derive(Clone, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
struct Device {
    name: String,
    // Display reference for this direction only, never a host identity.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    workspace_id: Option<String>,
    endpoint: String,
    token: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    workspace_root: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    profile: Option<ChatProfile>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    neo_look: Option<crate::ui::neo::Look>,
}

#[derive(serde::Deserialize)]
struct ClaimReply { token: String, workspace_root: Option<String>, workspace_id: Option<String> }

struct PendingClaim { reply: crate::device_pair::Reply<ClaimReply>, name: String, endpoint: String, profile: Option<ChatProfile> }

fn is_instance(endpoint: &str) -> bool {
    endpoint.starts_with("https://") || endpoint.starts_with("http://")
}

impl App {
    pub(crate) fn toggle_all_devices(&mut self) {
        self.save_device_choice("agent.all-devices", !self.mobile_pairing.enabled);
    }

    pub(crate) fn save_device_choice(&mut self, path: &str, enabled: bool) {
        if self.unsync.is_some() {
            self.modal = Some(crate::ui::modal::Modal::notice("Unsync in progress", "Wait for the restore to finish before changing device settings."));
            return;
        }
        if let Err(error) = crate::config::update_at(&crate::config::dir(), &[(path, enabled.into())]) {
            self.modal = Some(crate::ui::modal::Modal::notice("Could not save All Devices", &error.to_string()));
            return;
        }
        self.configure_devices(&crate::config::read());
    }

    pub(crate) fn configure_devices(&mut self, config: &serde_json::Value) -> bool {
        let policy = Policy::from_config(config);
        let enabled = policy.enabled;
        let old = &self.mobile_pairing.policy;
        if *old == policy { return false; }
        let changed = |feature| old.selected(feature) != policy.selected(feature)
            || old.project_keys().chain(policy.project_keys()).any(|repo|
                old.project_selected(feature, repo) != policy.project_selected(feature, repo));
        let compute = changed(Feature::Compute);
        let history = changed(Feature::History) || changed(Feature::Cabinet);
        self.mobile_pairing.policy = policy;
        if compute { self.reset_compute_choices(); }
        if history { self.mobile_pairing.copies = Default::default(); }
        if enabled == self.mobile_pairing.enabled { return true; }
        self.mobile_pairing.enabled = enabled;
        self.filter_devices(enabled);
        true
    }

    fn filter_devices(&mut self, all: bool) {
        self.mobile_pairing.conflicts = Default::default();
        self.mobile_pairing.copies = Default::default();
        self.mobile_pairing.compute = Default::default();
        self.mobile_pairing.resolution = None;
        self.mobile_pairing.devices = false;
        self.mobile_pairing.project = None;
        self.mobile_pairing.all = all && self.mobile_pairing.enabled;
        self.conv_selected = 0;
        self.close_project_menu();
        if self.mobile_pairing.all { self.sync_device_catalogs(true); }
        else { self.mobile_pairing.catalogs.clear(); }
    }

    pub(crate) fn device_name(&self, current: Option<&crate::servers::Selection>) -> Option<&str> {
        let Some(current) = current else { return self.mobile_pairing.local_name.as_deref() };
        self.mobile_pairing.saved.iter().find(|d| current.endpoint == d.endpoint
            && current.auth_token.as_deref() == Some(&d.token)).map(|d| d.name.as_str())
    }

    pub(crate) fn saved_selections(&self) -> impl Iterator<Item = crate::servers::Selection> + '_ {
        self.mobile_pairing.saved.iter().map(Device::selection)
    }

    pub(crate) fn agent_instance(&self) -> bool {
        self.server.link.current.as_ref().is_some_and(|s| is_instance(&s.endpoint))
    }

    /// The selected host's palette is scoped to its credential, not the sender's identity.
    fn paired_device_index(&self) -> Option<usize> {
        let current = self.server.link.current.as_ref()?;
        if !crate::device_pair::is_session(&current.endpoint) { return None; }
        self.mobile_pairing.saved.iter().position(|device| {
            device.endpoint == current.endpoint && current.auth_token.as_deref() == Some(device.token.as_str())
        })
    }

    pub(crate) fn paired_chat_profile(&self) -> Option<&ChatProfile> {
        self.mobile_pairing.saved[self.paired_device_index()?].profile.as_ref()
    }

}

impl Device {
    fn selection(&self) -> crate::servers::Selection {
        let instance = is_instance(&self.endpoint);
        let device = instance || crate::device_pair::is_session(&self.endpoint);
        crate::servers::Selection { id: format!("mobile:{}", self.endpoint), name: self.name.clone(), endpoint: self.endpoint.clone(),
            paired_workspace: if instance { Some("/workspace".into()) } else { self.workspace_root.clone() },
            pairing_token: (!device).then(|| self.token.clone()), auth_token: Some(self.token.clone()), temporary: true, ..Default::default() }
    }
}

pub(crate) fn accept_scanned_invite(app: &mut App, value: &str) {
    if app.mobile_pairing.instance { return; }
    if !(app.mobile_pairing.gate || app.mobile_pairing.adding) || app.mobile_pairing.pending.is_some() || app.mobile_pairing.claim.is_some() { return; }
    let device = crate::device_pair::parse(value);
    if device.is_err() && normalize_invite(value, "").is_err() {
        app.modal = Some(crate::ui::modal::Modal::notice("Invalid pairing QR code", "Scan the code shown by Open on phone in desktop Neoism."));
        return;
    }
    app.mobile_pairing.password = Default::default();
    app.mobile_pairing.invite.replace_text(value.trim());
    app.mobile_pairing.invite.focused = false;
    if device.is_ok_and(|invite| invite.scan_only) { pair_device(app); }
}

fn devices_path() -> std::path::PathBuf { crate::config::devices_dir(&crate::config::dir()).join("mobile-devices.json") }

fn save_devices_at(devices: &[Device], path: &std::path::Path) -> std::io::Result<()> {
    let dir = path.parent().expect("mobile config directory");
    std::fs::create_dir_all(dir)?;
    // NamedTempFile creates a private file (0600 on Unix); never write invite credentials to the desktop config.
    let mut file = tempfile::NamedTempFile::new_in(dir)?;
    serde_json::to_writer(&mut file, devices)?;
    file.as_file().sync_all()?;
    file.persist(path).map_err(|error| error.error)?;
    Ok(())
}

pub(crate) fn restore_device(app: &mut App) {
    if std::env::var_os("NEOISM_RUNE_OFFLINE").is_some() { return; }
    restore_devices_at(app, &devices_path());
}

fn restore_devices_at(app: &mut App, path: &std::path::Path) {
    app.mobile_pairing.gate = app.mobile_pairing.local_name.is_none();
    app.mobile_pairing.saved = std::fs::read(path).ok()
        .and_then(|contents| serde_json::from_slice(&contents).ok()).unwrap_or_default();
    let mut seen = std::collections::HashSet::new();
    app.mobile_pairing.saved.retain(|d| seen.insert((d.endpoint.clone(), d.token.clone())));
    for device in &mut app.mobile_pairing.saved {
        if device.workspace_root.is_some() || crate::device_pair::is_session(&device.endpoint) {
            device.name = crate::device_pair::display_name(&device.name);
        }
    }
    // On desktop the saved list is an address book, not a list of systems to reopen.
    if app.mobile_pairing.local_name.is_some() {
        select_local_device(app);
    } else if let Some(device) = app.mobile_pairing.saved.first().cloned() {
        app.mobile_pairing.gate = false;
        select_device(app, device);
    }
}

// Only explicit picker selections open tabs, not startup or fallback after forgetting a device.
fn picker_opens_tab(app: &App) -> bool {
    !cfg!(target_os = "ios") && app.mobile_pairing.devices && app.chat_chrome.workspace_tabs
}

fn select_local_device(app: &mut App) {
    let new_tab = picker_opens_tab(app);
    if app.mobile_pairing.devices && app.mobile_pairing.all { app.filter_devices(false); }
    if new_tab {
        app.mobile_pairing.devices = false;
        app.new_workspace_from_strip();
        return;
    }
    let Some(index) = app.workspaces.iter().position(|entry| entry.server.is_none()) else { return };
    app.mobile_pairing.devices = false;
    let history_open = app.sidebar == Some(Sidebar::Conversations);
    app.select_workspace(index);
    if history_open { app.sidebar = Some(Sidebar::Conversations); }
    if app.workspace_active != index || app.daemon.is_some() || std::env::var_os("NEOISM_RUNE_OFFLINE").is_some() { return; }
    if let Some(wake) = app.waker.clone() {
        let (daemon, inbox) = crate::daemon::Daemon::start(move || wake());
        app.daemon = Some(daemon);
        app.inbox = Some(inbox);
    }
}

pub(crate) fn device_opening(selection: crate::servers::Selection) -> crate::workspace::Opening {
    let target = crate::daemon::Target { url: selection.endpoint.clone(), auth_token: selection.auth_token.clone(), pairing_token: selection.pairing_token.clone() };
    let mut link = crate::servers::flow::Link::default();
    link.current = Some(selection.clone());
    if selection.paired_workspace.is_none() { link.adopt = Some(crate::servers::flow::Adopt::Resolve); }
    let cwd = selection.paired_workspace.unwrap_or_else(|| "~".into());
    crate::workspace::Opening { id: crate::workspace::new_id(), title: selection.name, cwd, target: Some(target), link }
}

fn select_device(app: &mut App, device: Device) {
    app.mobile_pairing.return_settings = None;
    let new_tab = picker_opens_tab(app);
    if app.mobile_pairing.devices && app.mobile_pairing.all { app.filter_devices(false); }
    app.mobile_pairing.devices = false;
    app.mobile_pairing.adding = false;
    let history_open = app.sidebar == Some(Sidebar::Conversations);
    let selection = device.selection();
    let replaced = is_instance(&device.endpoint) && app.mobile_pairing.saved.iter().any(|old| old.endpoint == device.endpoint && old != &device);
    if !new_tab && !replaced && let Some(index) = app.workspaces.iter().position(|entry| entry.server.as_deref() == Some(&selection.id)) {
        app.select_workspace(index);
    } else {
        app.open_workspace(device_opening(selection.clone()));
        if replaced { drop_parked(app, &selection.id); }
    }
    if history_open { app.sidebar = Some(Sidebar::Conversations); }
    if app.paired_chat_device() {
        let outbox = crate::config::state_tree("mobile-outbox");
        app.mobile_outbox.bind(&device.endpoint, &device.token, outbox.parent().unwrap());
    }
    remember_device(app, device);
}

fn ask_forget(app: &mut App, endpoint: &str) {
    use crate::ui::modal::{Action, Button, Modal};
    let Some(device) = app.mobile_pairing.saved.iter().find(|d| d.endpoint == endpoint) else { return };
    app.mobile_pairing.forgetting = Some(endpoint.to_owned());
    app.mobile_pairing.devices = false;
    let body = if device.workspace_root.is_some() {
        format!("Forget the outgoing link to {}? This does not revoke the grant on the host or remove incoming links.", device.name)
    } else {
        format!("Remove {} from this device? Its chats stay on the host. You can reconnect later.", device.name)
    };
    app.modal = Some(Modal { title: "Forget system?".into(), body,
        buttons: vec![Button { label: "Cancel".into(), key: "Esc".into(), action: Action::Close },
            Button { label: "Forget system".into(), key: String::new(), action: Action::ForgetDevice }], selected: 0 });
}

pub(crate) fn forget_device(app: &mut App) { forget_at(app, &devices_path()); }

fn forget_at(app: &mut App, path: &std::path::Path) {
    let Some(endpoint) = app.mobile_pairing.forgetting.take() else { return };
    let mut remaining = app.mobile_pairing.saved.clone();
    remaining.retain(|d| d.endpoint != endpoint);
    if let Err(error) = save_devices_at(&remaining, path) {
        app.modal = Some(crate::ui::modal::Modal::notice("Could not forget system", &error.to_string()));
        return;
    }
    for old in app.mobile_pairing.saved.iter().filter(|d| d.endpoint == endpoint) {
        crate::agent::delivery::forget(&old.endpoint, &old.token, path.parent().unwrap());
    }
    app.mobile_pairing.saved = remaining;
    let id = format!("mobile:{endpoint}");
    if app.workspaces[app.workspace_active].server.as_deref() == Some(&id) {
        if let Some(next) = app.mobile_pairing.saved.first().cloned() {
            select_device(app, next);
        } else if let Some(local) = app.workspaces.iter().position(|w| w.server.is_none()) {
            app.select_workspace(local);
            close_history(app);
            if app.mobile_pairing.local_name.is_some() { select_local_device(app); }
            else { app.mobile_pairing.gate = true; }
        }
    }
    drop_parked(app, &id);
    if app.mobile_pairing.all { app.sync_device_catalogs(false); }
}

// Drop parked sockets and reconnect targets, not the remote workspace.
fn drop_parked(app: &mut App, id: &str) {
    for i in (0..app.workspaces.len()).rev() {
        if i != app.workspace_active && app.workspaces[i].server.as_deref() == Some(id) {
            app.workspaces.remove(i);
            if i < app.workspace_active { app.workspace_active -= 1; }
        }
    }
}

fn remember_device(app: &mut App, device: Device) {
    if let Err(error) = remember_device_at(&mut app.mobile_pairing.saved, device, &devices_path()) {
        app.modal = Some(crate::ui::modal::Modal::notice("Could not remember device", &error.to_string()));
    }
    if app.mobile_pairing.all { app.sync_device_catalogs(false); }
}

fn remember_device_at(saved: &mut Vec<Device>, device: Device, path: &std::path::Path) -> std::io::Result<()> {
    if saved.first() == Some(&device) { return Ok(()); }
    let mut updated = saved.clone();
    // A workspace claim does not supersede a separate personal authorization.
    updated.retain(|entry| entry.endpoint != device.endpoint);
    updated.insert(0, device);
    save_devices_at(&updated, path)?;
    *saved = updated;
    Ok(())
}

pub(super) fn change_form(app: &mut App, instance: bool) {
    let state = &mut app.mobile_pairing;
    if state.pending.is_some() || state.claim.is_some() { return; }
    state.devices = false;
    state.instance = instance;
    state.probe = None;
    state.invite = Default::default();
    state.password = Default::default();
    state.instance_name = Default::default();
}

pub(super) fn back(app: &mut App) {
    change_form(app, false);
    if app.mobile_pairing.pending.is_none() && app.mobile_pairing.claim.is_none() {
        app.mobile_pairing.adding = false;
        if let Some(settings) = app.mobile_pairing.return_settings.take() {
            app.settings = Some(*settings);
        }
    }
}

// Matches the standalone Docker entrypoint. Run off the UI thread.
fn instance_credential(password: &str) -> String {
    use ring::pbkdf2;
    let mut key = [0u8; 32];
    pbkdf2::derive(pbkdf2::PBKDF2_HMAC_SHA256, std::num::NonZeroU32::new(600_000).unwrap(), b"Neoism01", password.as_bytes(), &mut key);
    key.iter().map(|b| format!("{b:02X}")).collect()
}

fn parse_instance(input: &str, password: &str, name: &str) -> Result<Device, &'static str> {
    let name = name.trim();
    if name.is_empty() { return Err("Enter an instance name."); }
    let input = input.trim();
    let url = url::Url::parse(input).map_err(|_| "Enter the instance URL, including https://.")?;
    let loopback = match url.host() {
        Some(url::Host::Domain(host)) => host == "localhost",
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        None => return Err("Enter an instance hostname."),
    };
    if url.scheme() != "https" && !(url.scheme() == "http" && loopback) {
        return Err("Use HTTPS. HTTP is only allowed for localhost or a loopback address.");
    }
    if !url.username().is_empty() || url.password().is_some() || url.query().is_some() || url.fragment().is_some()
        || input.chars().any(char::is_control) {
        return Err("Remove credentials, query parameters and fragments from the URL.");
    }
    if password.trim().is_empty() { return Err("Enter the instance password."); }
    Ok(Device { name: name.into(), workspace_id: None, endpoint: url.as_str().trim_end_matches('/').into(), token: String::new(),
        workspace_root: None, profile: None, neo_look: None })
}

fn pair_device(app: &mut App) {
    if app.server.progress().is_some() || app.mobile_pairing.pending.is_some() || app.mobile_pairing.claim.is_some() { return; }
    if app.mobile_pairing.instance {
        let state = &mut app.mobile_pairing;
        if state.probe.is_some() { return; }
        match parse_instance(&state.invite.text, &state.password.text, &state.instance_name.text) {
            Ok(mut device) => {
                let password = state.password.text.clone();
                let reply: crate::device_pair::Reply<Device> = Default::default();
                state.probe = Some(reply.clone());
                state.invite.focused = false;
                state.password.focused = false;
                state.instance_name.focused = false;
                let wake = app.waker.clone();
                std::thread::spawn(move || {
                    device.token = instance_credential(&password);
                    let result = tokio::runtime::Builder::new_current_thread().enable_all().build()
                        .map_err(|_| "Could not start connection".to_owned())
                        .and_then(|rt| rt.block_on(crate::daemon::probe_instance(&device.endpoint, &device.token)));
                    *reply.lock().unwrap() = Some(result.map(|_| device));
                    if let Some(wake) = wake { wake(); }
                });
            }
            Err(error) => app.modal = Some(crate::ui::modal::Modal::notice("Could not connect to instance", error)),
        }
        return;
    }
    if crate::device_pair::is_device_link(&app.mobile_pairing.invite.text) {
        match crate::device_pair::parse(&app.mobile_pairing.invite.text) {
            Ok(invite) if invite.scan_only || !app.mobile_pairing.password.text.is_empty() => {
                let mut claim = invite.origin.clone();
                claim.set_path("/mobile-device/claim");
                let body = claim_body(&invite, &app.mobile_pairing.password.text, !cfg!(target_os = "ios"));
                let mut socket = invite.origin;
                if socket.set_scheme("wss").is_err() { return; }
                socket.set_path(crate::device_pair::SESSION);
                socket.set_fragment(invite.ca.as_deref());
                let reply = crate::device_pair::request(claim, body, None, invite.ca, app.waker.clone());
                app.mobile_pairing.invite.focused = false;
                app.mobile_pairing.password = Default::default();
                app.mobile_pairing.claim = Some(PendingClaim { reply, name: invite.name, endpoint: socket.to_string(), profile: invite.profile });
            }
            Ok(_) => {},
            Err(error) => app.modal = Some(crate::ui::modal::Modal::notice("Could not pair device", &error)),
        }
        return;
    }
    match parse_invite(&app.mobile_pairing.invite.text, &app.mobile_pairing.password.text) {
        Ok(device) => {
            let selection = device.selection();
            if app.mobile_pairing.saved.iter().any(|saved| saved.endpoint == device.endpoint && saved.token == device.token) {
                select_device(app, device);
                return;
            }
            app.mobile_pairing.invite.focused = false;
            app.mobile_pairing.password.focused = false;
            if app.server.link.current.as_ref().is_some_and(|current| current.id == selection.id) {
                app.modal = Some(crate::ui::modal::Modal::notice("Device already paired", "Use a fresh QR from the desktop if the host stopped sharing."));
                return;
            }
            app.mobile_pairing.pending = Some(device);
            app.connect_server(selection);
        }
        Err(error) => app.modal = Some(crate::ui::modal::Modal::notice("Could not pair device", &error)),
    }
}

fn claim_body(invite: &crate::device_pair::Invite, password: &str, desktop: bool) -> serde_json::Value {
    let mut body = serde_json::json!({ "code": invite.code, "device_label": "Neoism Mobile" });
    if desktop && invite.scan_only {
        body["device_label"] = match std::env::consts::OS {
            "macos" => "Neoism Desktop (macOS)", "windows" => "Neoism Desktop (Windows)",
            "linux" => "Neoism Desktop (Linux)", _ => "Neoism Desktop",
        }.into();
        body["workspace"] = true.into();
    }
    if !invite.scan_only { body["password"] = password.into(); }
    body
}

fn normalize_invite(input: &str, password: &str) -> Result<crate::fast_servers::FastJoin, String> {
    let input = input.trim();
    if input.len() > 8192 { return Err("Pairing link is too long.".into()); }
    let invite = url::Url::parse(input).ok().filter(|url| url.scheme() == "neoism" && url.host_str() == Some("join"))
        .and_then(|url| url.query_pairs().find(|(key, _)| key == "invite").map(|(_, value)| value.into_owned())).unwrap_or_else(|| input.to_owned());
    crate::fast_servers::normalize_fast_join(invite, (!password.is_empty()).then(|| password.to_owned()))
}

fn parse_invite(input: &str, password: &str) -> Result<Device, String> {
    let join = normalize_invite(input, password)?;
    Ok(Device { name: join.name, workspace_id: None, endpoint: join.endpoint, token: join.token.ok_or("Enter the host password or use the desktop pairing QR.")?, profile: None, workspace_root: None, neo_look: None })
}

pub(crate) fn poll_pairing(app: &mut App) -> bool {
    if let Some(result) = app.mobile_pairing.probe.as_ref().and_then(|reply| reply.lock().unwrap().take()) {
        app.mobile_pairing.probe = None;
        match result {
            Ok(device) => {
                app.mobile_pairing.gate = false;
                app.mobile_pairing.return_settings = None;
                back(app);
                select_device(app, device);
            }
            Err(error) => app.modal = Some(crate::ui::modal::Modal::notice("Could not connect to instance", &error)),
        }
        return true;
    }
    if let Some(result) = app.mobile_pairing.claim.as_ref().and_then(|claim| claim.reply.lock().unwrap().take()) {
        let claim = app.mobile_pairing.claim.take().unwrap();
        match result {
            Ok(reply) if !reply.token.is_empty() => {
                let workspace_root = reply.workspace_root;
                if workspace_root.as_ref().is_some_and(|root| cfg!(target_os = "ios") || !crate::startup::absolute(root))
                    || (reply.workspace_id.is_some() && workspace_root.is_none()) {
                    app.modal = Some(crate::ui::modal::Modal::notice("Could not pair device", "Unsupported workspace grant."));
                    return true;
                }
                let endpoint = if workspace_root.is_some() {
                    claim.endpoint.replacen(crate::device_pair::SESSION, crate::device_pair::WORKSPACE, 1)
                } else { claim.endpoint };
                let device = Device { name: claim.name, workspace_id: reply.workspace_id, endpoint, token: reply.token, profile: claim.profile, workspace_root, neo_look: None };
                let selection = device.selection();
                app.mobile_pairing.pending = Some(device);
                app.connect_server(selection);
            }
            Ok(_) => app.modal = Some(crate::ui::modal::Modal::notice("Could not pair device", "The host returned no device credential.")),
            Err(error) => app.modal = Some(crate::ui::modal::Modal::notice("Could not pair device", &error)),
        }
        return true;
    }
    let Some(device) = &app.mobile_pairing.pending else { return false };
    if app.server.progress().is_some() { return false; }
    let current = app.server.link.current.as_ref().is_some_and(|current| {
        current.id == device.selection().id && current.auth_token.as_deref() == Some(device.token.as_str())
    });
    if current && (!app.workspace_ready || !matches!(app.connection, Connection::Connected)) { return false; }
    let device = app.mobile_pairing.pending.take().unwrap();
    if current {
        app.mobile_pairing.gate = false;
        app.mobile_pairing.return_settings = None;
        back(app);
        remember_device(app, device);
    }
    true
}

pub(crate) fn pairing_wordmark(app: &App) -> Option<String> {
    (app.settings.is_none() && (app.mobile_pairing.gate || app.mobile_pairing.adding))
        .then(|| crate::wordmark::host_key("pairing", app.active_tab().id))
}

const DEVICE_HEIGHT: f32 = 44.0;
const DEVICE_LIST: &str = "device-options";
const PAIR_ROW: &str = "mobile-pair-another";

impl Pairing {
    fn pair_index(&self) -> usize { self.saved.len() + usize::from(self.local_name.is_some()) + usize::from(self.enabled) }

    #[cfg(test)]
    pub(super) fn fixture_computers(&mut self) {
        self.saved = (1..=10).map(|i| parse_instance(&format!("https://computer{i}.invalid"), "test", &format!("Studio {i}")).unwrap()).collect();
    }

    pub(crate) fn device_keyboard_active(&self) -> bool { self.devices && self.device_keyboard }

    pub(crate) fn device_clip(&self) -> &'static str {
        if self.device_focus == self.pair_index() { PAIR_ROW } else { DEVICE_LIST }
    }
}

impl App {
    pub(crate) fn device_cursor(&self) -> Option<[f32; 4]> {
        let state = &self.mobile_pairing;
        let [x, y, ..] = *self.rects.get(state.device_clip())?;
        let offset = if state.device_focus == state.pair_index() { 0.0 }
            else { state.device_focus as f32 * DEVICE_HEIGHT - state.device_follow.scroll.get().0 };
        Some([x + 1.0, y + offset + (DEVICE_HEIGHT - 18.0) / 2.0, 8.0, 18.0])
    }

    pub(crate) fn follow_device(&mut self, tx: &mut rune::Tx) {
        let state = &mut self.mobile_pairing;
        if state.devices && state.device_focus < state.pair_index() {
            state.device_follow.apply_span(DEVICE_LIST, state.device_focus as f32 * DEVICE_HEIGHT, DEVICE_HEIGHT, 0.0, tx);
        }
    }
}

fn pair_another(app: &mut App) {
    app.mobile_pairing.return_settings = app.settings.take().map(Box::new);
    change_form(app, false);
    app.mobile_pairing.adding = true;
}

// Preserved text fields receive keys before window dispatch, including Escape.
pub(crate) fn device_key(app: &mut App, event: &rune::KeyEvent) -> bool {
    use rune::Key;
    if app.modal.is_some() || app.picker.is_some() { return false; }
    let state = &mut app.mobile_pairing;
    if !state.devices || event.mods.alt || event.mods.logo || event.mods.cmd { return false; }
    let last = state.pair_index();
    let text = match &event.key { Key::Text(t) => t.as_str(), _ => "" };
    state.device_focus = match (&event.key, text, event.mods.ctrl) {
        (Key::Up, _, false) | (_, "k", false) | (_, "p", true) => state.device_focus.saturating_sub(1),
        (Key::Down | Key::Tab, _, false) | (_, "j", false) | (_, "n", true) => (state.device_focus + 1).min(last),
        (Key::Home, _, false) => 0,
        (Key::End, _, false) | (_, "G", false) => last,
        (Key::Escape, _, false) => { state.devices = false; return true; }
        (Key::Enter, _, false) => {
            if state.device_focus == last { pair_another(app); return true; }
            if state.enabled && state.device_focus == 0 { app.filter_devices(true); return true; }
            let i = state.device_focus - usize::from(state.enabled);
            if i == 0 && state.local_name.is_some() { select_local_device(app); }
            else if let Some(device) = state.saved.get(i - usize::from(state.local_name.is_some())).cloned() {
                select_device(app, device);
            }
            return true;
        }
        _ => return !event.mods.ctrl,
    };
    state.device_keyboard = true;
    state.device_follow.request();
    true
}

pub(crate) fn open_systems(app: &mut App, keyboard: bool) {
    app.close_project_menu();
    app.mobile_pairing.devices = !app.mobile_pairing.devices;
    if !app.mobile_pairing.devices { return; }
    // The current device seeds navigation even when the pointer opened the list.
    // Only keyboard navigation borrows the cursor; leave the underlying zone alone.
    let state = &mut app.mobile_pairing;
    state.device_keyboard = keyboard;
    state.device_focus = app.server.link.current.as_ref().and_then(|current| {
        state.saved.iter().position(|d| d.endpoint == current.endpoint)
    }).map_or(0, |i| i + usize::from(state.local_name.is_some()));
    if state.all { state.device_focus = 0; } else { state.device_focus += usize::from(state.enabled); }
    state.device_follow = Default::default();
    state.device_follow.request();
}

/// Offline, two hosts with colliding session ids. Only the first pair shares a remote.
pub(super) fn history_scene(app: &mut App) {
    if std::env::var_os("NEOISM_RUNE_OFFLINE").is_none() { return; }
    app.mobile_pairing.local_name = Some("Laptop".into());
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_millis() as u64;
    let device = parse_instance("https://studio.invalid", "preview", "Studio").unwrap();
    app.mobile_pairing.saved.push(device.clone());
    let local = app.workspace_active;
    for (remote, host) in [(false, "Laptop"), (true, "Studio")] {
        if remote { app.open_workspace(device_opening(device.selection())); }
        app.conv_all = true;
        app.connection = Connection::Connected;
        app.workspace_ready = true;
        for (id, folder, key, age, title) in [
            ("unknown", "/src/notes", None, 120, if remote { "Collect design feedback" } else { "Sketch the launch plan" }),
            ("different", "/src/tools", Some(if remote { "b" } else { "c" }), 45, if remote { "Review build scripts" } else { "Check release tooling" }),
            ("same", if remote { "/work/site" } else { "/src/site" }, Some("a"), 4, if remote { "Review homepage typography" } else { "Polish the mobile navigation" }),
        ] {
            app.cwd = folder.into();
            app.load_fixture(id, title, &serde_json::json!([{"id":"reply", "kind":"Assistant", "role":"Assistant", "text":format!("Opened on {host}: {folder}")}]).to_string());
            let row = app.threads.last_mut().unwrap();
            row.git_repo_key = key.map(|digit| format!("git:v1:{}", digit.repeat(64)));
            row.updated_at = now.saturating_sub((age + u64::from(remote)) * 60_000);
            row.pinned = remote && id == "same";
            app.tabs[app.active].draft = rune::TextEdit::new(format!("Unsent on {host}"));
        }
        if remote { app.finished.insert("same".into()); }
    }
    app.select_workspace(local);
    super::open_history(app);
}

pub(super) fn conflict_scene(app: &mut App) {
    if std::env::var_os("NEOISM_RUNE_OFFLINE").is_none() { return; }
    history_scene(app);
    app.apply_agent(neoism_protocol::agent::AgentServerMessage::ProjectSyncStatus {
        directory: app.cwd.clone(), git_repo_key: app.threads.last().unwrap().git_repo_key.clone().unwrap(),
        enabled: true, state: "conflict".into(), branch: Some("main".into()),
        detail: Some("Both devices edited src/header.css. Compare the two versions before resolving the conflict.".into()),
    });
}

/// Two personal peers plus a workspace grant. Identical session ids, office
/// titles and checkout basenames across hosts are intentional.
pub(super) fn compute_scene(app: &mut App, mode: &'static str) {
    if std::env::var_os("NEOISM_RUNE_OFFLINE").is_none() { return; }
    let personal = matches!(mode, "relay" | "epoch" | "saved");
    cabinet_scene(app, if personal { mode } else { "local" });
    app.select_workspace(if matches!(mode, "continued" | "phone" | "relay" | "epoch") { 1 } else { 0 });
    if mode != "saved" { super::close_history(app); }
    if personal && mode != "saved" {
        if let Some(i) = app.tabs.iter().position(|t| matches!(&t.kind, crate::tabs::TabKind::Agent { session: Some(s) } if s == "ses_2")) {
            app.select_tab(app.tabs[i].id);
        }
    } else if mode != "continued" && mode != "saved" {
        app.open_chat_with_draft(None);
        app.conv_all = false;
        app.tabs[app.active].draft.replace_text("Check the navigation on narrow screens.");
    }
    app.init_compute_preview(mode);
    if mode == "long" {
        app.ty.size = 22.0;
        for device in &mut app.mobile_pairing.saved {
            if device.name == "Studio" { device.name = "Design Studio MacBook Pro Upstairs".into(); }
        }
    }
}

pub(super) fn cabinet_scene(app: &mut App, mode: &'static str) {
    use neoism_protocol::agent::{AgentServerMessage, CabinetCatalog, CabinetEntry, Minister};
    if std::env::var_os("NEOISM_RUNE_OFFLINE").is_none() { return; }
    app.mobile_pairing.local_name = Some("Laptop".into());
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_millis() as u64;
    for (i, name) in ["Laptop", "Studio", "Mini", "Build"].iter().enumerate() {
        if i > 0 {
            let path = if i == 3 { crate::device_pair::WORKSPACE } else { crate::device_pair::SESSION };
            let device = Device { name: name.to_string(), workspace_id: None, endpoint: format!("wss://{}.invalid{path}", name.to_lowercase()),
                token: format!("preview-{i}"), workspace_root: (i == 3).then(|| "/src/site".into()), profile: None, neo_look: None };
            app.open_workspace(device_opening(device.selection()));
            app.mobile_pairing.saved.push(device);
        }
        app.connection = Connection::Connected;
        app.workspace_ready = true;
        app.conv_all = true;
        app.cwd = format!("/{name}/site");
        let handoff = matches!(mode, "moved" | "lost" | "ineligible" | "busy" | "restore");
        let personal = if (handoff && i >= 1) || (matches!(mode, "relay" | "epoch") && i == 0) { "ses_2".into() }
            else if i == 3 { "ses_0".to_owned() } else if mode == "ambiguous" { "ses_1".to_owned() } else { format!("ses_{}", i + 1) };
        app.neo.preview_resolution = match (mode, i) {
            ("relay" | "epoch" | "saved", 0) => Some(mode),
            ("moved" | "busy", 1) => Some("moved"),
            ("lost" | "moved", 2) | (_, 3) => Some("primary"),
            ("busy", 2) => Some("busy"),
            _ => None,
        };
        app.load_fixture(&personal, "Neo", &serde_json::json!([{"id":"leader", "kind":"Assistant", "role":"Assistant", "text":format!("Personal history on {name}")}]).to_string());
        app.threads.last_mut().unwrap().agent = Some("neo".into());
        app.tabs[app.active].draft = rune::TextEdit::new(format!("Personal draft on {name}"));
        if handoff && (i == 2 || mode == "restore") { app.tabs[app.active].draft.clear(); }
        app.preview_leader(&personal, i == 1 && !matches!(mode, "local" | "ambiguous"));
        if mode == "reconnected" && i == 1 { app.preview_interrupted_turn(&personal); }
        let mut catalog = CabinetCatalog { enabled: true, ..Default::default() };
        for (id, title) in [("governor", "Governor of site"), ("minister", "Minister of Design"), ("pin", "Review the release notes")] {
            if (id == "governor" && i > 1) || (id == "minister" && i == 3) || (id == "pin" && i != 1) { continue; }
            app.load_fixture(id, title, &serde_json::json!([{"id":"reply", "kind":"Assistant", "role":"Assistant", "text":format!("{title} on {name}")}]).to_string());
            let t = app.threads.last_mut().unwrap();
            t.git_repo_key = Some(format!("git:v1:{}", "a".repeat(64)));
            t.updated_at = now - (i as u64 + 1) * 60_000;
            t.pinned = id == "pin";
            app.tabs[app.active].draft = rune::TextEdit::new(format!("Draft for {title} on {name}"));
            if t.pinned { continue; }
            let office_id = (mode == "replicas").then(|| format!("{id}-{}", if i == 2 { 1 } else { i }));
            let entry = CabinetEntry { office_id, session_id: id.into(), directory: app.cwd.clone(), minister: Minister {
                name: title.into(), avatar: 3 + i as u32, responsibility: if id == "governor" { "Coordinate the launch" } else { "Review the new navigation" }.into(),
            }};
            if id == "governor" { catalog.governors.push(entry); } else { catalog.items.push(entry); }
        }
        app.apply_agent(AgentServerMessage::Cabinet(catalog));
        if i == 1 && matches!(mode, "offline" | "reconnected" | "lost" | "ineligible" | "saved") {
            app.apply(crate::daemon::Inbound::Disconnected("Asleep".into()));
            if mode == "reconnected" {
                app.apply(crate::daemon::Inbound::Connected { again: true });
                app.apply(crate::daemon::Inbound::PairedRecovered);
            }
        }
    }
    app.select_workspace(if mode == "local" { 1 } else { 0 });
    if mode == "copy" {
        use neoism_protocol::office_sync::{Entry, Office, Cursor, Kind};
        app.mobile_pairing.copies.preview = true;
        app.mobile_pairing.copies.entries.push(Entry { directory: app.cwd.clone(), cursor: Cursor { revision: 2, digest: "preview".into() },
            office: Office { origin_id: "Studio".into(), appointment_id: "design".into(), session_id: "ses_design".into(), kind: Kind::Minister,
                git_repo_key: format!("git:v1:{}", "a".repeat(64)), revoked: false,
                profile: Minister { name: "Minister of Design".into(), avatar: 8, responsibility: "Review navigation".into() } } });
    }
    super::open_history(app);
}

pub(super) fn recovery_scene(app: &mut App, reconnect: bool) {
    use crate::daemon::Inbound;
    use neoism_protocol::agent::{AgentServerMessage as Reply, SessionProjectSummary};
    if std::env::var_os("NEOISM_RUNE_OFFLINE").is_none() { return; }
    history_scene(app);
    let id = app.workspaces[1].id.clone();
    app.with_workspace(&id, |a| {
        a.apply(Inbound::Disconnected("Studio asleep".into()));
        if !reconnect { return; }
        a.apply(Inbound::Connected { again: true });
        let mut threads = a.threads.clone();
        let items = threads.iter().map(|t| SessionProjectSummary { directory: t.directory.clone().unwrap(), updated_ms: t.updated_at }).collect();
        a.apply_agent(Reply::SessionProjects { catalog_identity: "rune-sidebar".into(), generation: 1, items, pinned_sessions: Vec::new() });
        for mut t in threads.drain(..) {
            if t.session_id == "same" { t.title = "Studio after reconnect".into(); }
            a.apply_agent(Reply::ProjectSessionPage { catalog_identity: "rune-sidebar".into(), generation: 1,
                directory: t.directory.clone().unwrap(), requested_cursor: None, threads: vec![t], next_cursor: None });
        }
        let messages = serde_json::from_value(serde_json::json!([
            {"id":"reply", "kind":"Assistant", "role":"Assistant", "text":"Opened on Studio: /work/site"},
            {"id":"later", "kind":"Assistant", "role":"Assistant", "text":"Caught up after wake"}
        ])).unwrap();
        a.apply_agent(Reply::HistoryChunk { session_id: "same".into(), messages, next_cursor: None });
    });
    app.apply(Inbound::Woke);
}

pub(super) fn preview_instance(app: &mut App) {
    let device = parse_instance("https://studio.invalid", "preview", "Studio").unwrap();
    let selection = device.selection();
    let entry = &mut app.workspaces[app.workspace_active];
    entry.server = Some(selection.id.clone());
    entry.title = selection.name.clone();
    app.server.link.current = Some(selection);
    app.mobile_pairing.saved.push(device);
    app.cwd = "/workspace".into();
}

pub(super) fn preview_system(app: &mut App) {
    app.mobile_pairing.saved.push(Device { name: "Studio / neoism".into(), workspace_id: None, endpoint: "wss://example.com/session".into(), token: String::new(), profile: None, workspace_root: None, neo_look: None });
    open_systems(app, false);
}