//! Pairing state, device persistence, and connection flow.

mod view;
#[cfg(test)]
#[path = "pairing_tests.rs"]
mod tests;

pub(crate) use view::device_trigger;
pub(super) use view::{device_picker, pairing_view};

use super::navigation::close_history;
use crate::app::Sidebar;
use crate::app::{App, Connection};
use crate::device_pair::ChatProfile;

#[derive(Default)]
pub(crate) struct Pairing {
    pub(super) local_name: Option<String>,
    pub(super) gate: bool,
    pub(super) adding: bool,
    pub(crate) devices: bool,
    pub(crate) forgetting: Option<String>,
    invite: rune::TextEdit,
    password: rune::TextEdit,
    pending: Option<Device>,
    claim: Option<PendingClaim>,
    saved: Vec<Device>,
}

#[derive(Clone, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
struct Device {
    name: String,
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
struct ClaimReply { token: String, workspace_root: Option<String> }

struct PendingClaim { reply: crate::device_pair::Reply<ClaimReply>, name: String, endpoint: String, profile: Option<ChatProfile> }

impl App {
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

    pub(crate) fn device_neo_look(&self) -> Option<crate::ui::neo::Look> {
        self.mobile_pairing.saved[self.paired_device_index()?].neo_look
    }

    pub(super) fn save_device_neo_look(&mut self, look: Option<crate::ui::neo::Look>) {
        if let Err(error) = self.save_device_neo_look_at(look, &devices_path()) {
            self.modal = Some(crate::ui::modal::Modal::notice("Could not save appearance", &error.to_string()));
        }
    }

    fn save_device_neo_look_at(&mut self, look: Option<crate::ui::neo::Look>, path: &std::path::Path) -> std::io::Result<()> {
        let index = self.paired_device_index().ok_or(std::io::ErrorKind::NotConnected)?;
        let mut updated = self.mobile_pairing.saved.clone();
        updated[index].neo_look = look;
        save_devices_at(&updated, path)?;
        self.mobile_pairing.saved = updated;
        self.neo_lights.apply_device_look(look);
        Ok(())
    }
}

impl Device {
    fn selection(&self) -> crate::servers::Selection {
        let device = crate::device_pair::is_session(&self.endpoint);
        crate::servers::Selection { id: format!("mobile:{}", self.endpoint), name: self.name.clone(), endpoint: self.endpoint.clone(),
            paired_workspace: self.workspace_root.clone(),
            pairing_token: (!device).then(|| self.token.clone()), auth_token: Some(self.token.clone()), temporary: true, ..Default::default() }
    }
}

pub(crate) fn accept_scanned_invite(app: &mut App, value: &str) {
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

fn devices_path() -> std::path::PathBuf { crate::config::dir().join("mobile-devices.json") }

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
    if picker_opens_tab(app) {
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

fn select_device(app: &mut App, device: Device) {
    let new_tab = picker_opens_tab(app);
    app.mobile_pairing.devices = false;
    app.mobile_pairing.adding = false;
    let history_open = app.sidebar == Some(Sidebar::Conversations);
    let selection = device.selection();
    if !new_tab && let Some(index) = app.workspaces.iter().position(|entry| entry.server.as_deref() == Some(&selection.id)) {
        app.select_workspace(index);
    } else {
        let target = crate::daemon::Target { url: selection.endpoint.clone(), auth_token: selection.auth_token.clone(), pairing_token: selection.pairing_token.clone() };
        let mut link = crate::servers::flow::Link::default();
        link.current = Some(selection.clone());
        if selection.paired_workspace.is_none() { link.adopt = Some(crate::servers::flow::Adopt::Resolve); }
        let cwd = selection.paired_workspace.unwrap_or_else(|| "~".into());
        app.open_workspace(crate::workspace::Opening { id: crate::workspace::new_id(), title: selection.name.clone(), cwd, target: Some(target),
            link });
    }
    if history_open { app.sidebar = Some(Sidebar::Conversations); }
    remember_device(app, device);
}

fn ask_forget(app: &mut App, endpoint: &str) {
    use crate::ui::modal::{Action, Button, Modal};
    let Some(device) = app.mobile_pairing.saved.iter().find(|d| d.endpoint == endpoint) else { return };
    app.mobile_pairing.forgetting = Some(endpoint.to_owned());
    app.mobile_pairing.devices = false;
    app.modal = Some(Modal { title: "Forget system?".into(),
        body: format!("Remove {} from this phone? Its chats and files stay on the host. You can pair again later.", device.name),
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
    // Drop the phone's parked socket and reconnect target, not the remote workspace.
    for i in (0..app.workspaces.len()).rev() {
        if i != app.workspace_active && app.workspaces[i].server.as_deref() == Some(&id) {
            app.workspaces.remove(i);
            if i < app.workspace_active { app.workspace_active -= 1; }
        }
    }
}

fn remember_device(app: &mut App, device: Device) {
    if let Err(error) = remember_device_at(&mut app.mobile_pairing.saved, device, &devices_path()) {
        app.modal = Some(crate::ui::modal::Modal::notice("Could not remember device", &error.to_string()));
    }
}

fn remember_device_at(saved: &mut Vec<Device>, device: Device, path: &std::path::Path) -> std::io::Result<()> {
    if saved.first() == Some(&device) { return Ok(()); }
    let mut updated = saved.clone();
    let previous_chat = device.workspace_root.as_ref().map(|_| device.endpoint.replacen(crate::device_pair::WORKSPACE, crate::device_pair::SESSION, 1));
    updated.retain(|entry| entry.endpoint != device.endpoint && previous_chat.as_ref() != Some(&entry.endpoint));
    updated.insert(0, device);
    save_devices_at(&updated, path)?;
    *saved = updated;
    Ok(())
}

fn pair_device(app: &mut App) {
    if app.server.progress().is_some() || app.mobile_pairing.pending.is_some() || app.mobile_pairing.claim.is_some() { return; }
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
        body["device_label"] = "Neoism Desktop".into();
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
    Ok(Device { name: join.name, endpoint: join.endpoint, token: join.token.ok_or("Enter the host password or use the desktop pairing QR.")?, profile: None, workspace_root: None, neo_look: None })
}

pub(crate) fn poll_pairing(app: &mut App) -> bool {
    if let Some(result) = app.mobile_pairing.claim.as_ref().and_then(|claim| claim.reply.lock().unwrap().take()) {
        let claim = app.mobile_pairing.claim.take().unwrap();
        match result {
            Ok(reply) if !reply.token.is_empty() => {
                let workspace_root = reply.workspace_root.filter(|root| !cfg!(target_os = "ios") && crate::startup::absolute(root));
                let endpoint = if workspace_root.is_some() {
                    claim.endpoint.replacen(crate::device_pair::SESSION, crate::device_pair::WORKSPACE, 1)
                } else { claim.endpoint };
                let device = Device { name: claim.name, endpoint, token: reply.token, profile: claim.profile, workspace_root, neo_look: None };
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
        app.mobile_pairing.adding = false;
        app.mobile_pairing.devices = false;
        app.mobile_pairing.invite = Default::default();
        app.mobile_pairing.password = Default::default();
        remember_device(app, device);
    }
    true
}

pub(crate) fn pairing_wordmark(app: &App) -> Option<String> {
    (app.chat_first && app.settings.is_none() && (app.mobile_pairing.gate || app.mobile_pairing.adding))
        .then(|| crate::wordmark::host_key("pairing", app.active_tab().id))
}

fn open_systems(app: &mut App) {
    app.close_project_menu();
    app.conv_query.focused = false;
    app.mobile_pairing.devices = !app.mobile_pairing.devices;
}

pub(super) fn preview_system(app: &mut App) {
    app.mobile_pairing.saved.push(Device { name: "Studio / neoism".into(), endpoint: "wss://example.com/session".into(), token: String::new(), profile: None, workspace_root: None, neo_look: None });
    open_systems(app);
}