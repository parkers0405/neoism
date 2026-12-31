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

fn is_instance(endpoint: &str) -> bool {
    endpoint.starts_with("https://") || endpoint.starts_with("http://")
}

impl App {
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
    let replaced = is_instance(&device.endpoint) && app.mobile_pairing.saved.iter().any(|old| old.endpoint == device.endpoint && old != &device);
    if !new_tab && !replaced && let Some(index) = app.workspaces.iter().position(|entry| entry.server.as_deref() == Some(&selection.id)) {
        app.select_workspace(index);
    } else {
        let target = crate::daemon::Target { url: selection.endpoint.clone(), auth_token: selection.auth_token.clone(), pairing_token: selection.pairing_token.clone() };
        let mut link = crate::servers::flow::Link::default();
        link.current = Some(selection.clone());
        if selection.paired_workspace.is_none() { link.adopt = Some(crate::servers::flow::Adopt::Resolve); }
        let cwd = selection.paired_workspace.unwrap_or_else(|| "~".into());
        app.open_workspace(crate::workspace::Opening { id: crate::workspace::new_id(), title: selection.name.clone(), cwd, target: Some(target),
            link });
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
    app.modal = Some(Modal { title: "Forget system?".into(),
        body: format!("Remove {} from this device? Its chats stay on the host. You can reconnect later.", device.name),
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
    Ok(Device { name: name.into(), endpoint: url.as_str().trim_end_matches('/').into(), token: String::new(),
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
    if let Some(result) = app.mobile_pairing.probe.as_ref().and_then(|reply| reply.lock().unwrap().take()) {
        app.mobile_pairing.probe = None;
        match result {
            Ok(device) => {
                app.mobile_pairing.gate = false;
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
    fn pair_index(&self) -> usize { self.saved.len() + usize::from(self.local_name.is_some()) }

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
            let i = state.device_focus;
            if i == last { pair_another(app); }
            else if i == 0 && state.local_name.is_some() { select_local_device(app); }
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
    state.device_follow = Default::default();
    state.device_follow.request();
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
    app.mobile_pairing.saved.push(Device { name: "Studio / neoism".into(), endpoint: "wss://example.com/session".into(), token: String::new(), profile: None, workspace_root: None, neo_look: None });
    open_systems(app, false);
}