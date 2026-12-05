//! Neoism's phone surface. The workspace daemon and chat state are shared with desktop.

use crate::app::{App, Connection, Focus, Sidebar};
use crate::device_pair::ChatProfile;
use crate::tabs::TabKind;
use crate::ui::{ChildIf, feather::Icon, theme::rgb};
use rune::{AppSpec, Cx, El, Key, KeyEvent, Tx, col, el, row, text};

const WIDTH: f32 = 390.0;
const HEIGHT: f32 = 844.0;
const HEADER_HEIGHT: f32 = 56.0;
const HEADER_INSET: f32 = 12.0;
const HEADER_BUTTON: f32 = 44.0;
pub(crate) const DEFAULT_FONT_SIZE: f32 = if cfg!(target_os = "ios") { 17.0 } else { 16.0 };

#[cfg(target_os = "ios")]
mod native_header;

#[derive(Clone, Copy, Default, serde::Deserialize, serde::Serialize)]
#[serde(default)]
pub(crate) struct DesktopChrome {
    pub content_tabs: bool,
    pub workspace_tabs: bool,
    pub status_bar: bool,
    pub hide_chat_title: bool,
    pub header: HeaderStyle,
}

#[derive(Clone, Copy, Default, PartialEq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum HeaderStyle { #[default] Theme, Black, Wallpaper }

pub(crate) fn header_palette(app: &App) -> &'static crate::ui::theme::Palette {
    if app.mobile && app.chat_chrome.header == HeaderStyle::Black { crate::ui::theme::palette("pastel_dark") } else { app.pal }
}

impl DesktopChrome {
    fn path() -> std::path::PathBuf { crate::config::dir().join("chat-chrome.json") }

    fn load() -> Self {
        std::fs::read(Self::path()).ok().and_then(|data| serde_json::from_slice(&data).ok()).unwrap_or_default()
    }

    pub(crate) fn save(self) {
        let path = Self::path();
        let result = (|| -> std::io::Result<()> {
            let parent = path.parent().expect("config directory");
            std::fs::create_dir_all(parent)?;
            let mut file = tempfile::NamedTempFile::new_in(parent)?;
            serde_json::to_writer(file.as_file_mut(), &self)?;
            file.persist(path)?;
            Ok(())
        })();
        if let Err(error) = result { eprintln!("could not save desktop layout preferences: {error}"); }
    }
}

#[derive(Default)]
pub(crate) struct Pairing {
    local_name: Option<String>,
    gate: bool,
    adding: bool,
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
    profile: Option<ChatProfile>,
}

#[derive(serde::Deserialize)]
struct ClaimReply { token: String }

struct PendingClaim { reply: crate::device_pair::Reply<ClaimReply>, name: String, endpoint: String, profile: Option<ChatProfile> }

impl App {
    /// Only an explicit profile saved for the selected device session and credential can
    /// supply a chat identity. Host labels and other authors are never used to infer one.
    pub(crate) fn paired_chat_profile(&self) -> Option<&ChatProfile> {
        if !self.paired_chat_device() { return None; }
        let current = self.server.link.current.as_ref()?;
        self.mobile_pairing.saved.iter().find(|device| {
            device.endpoint == current.endpoint && current.auth_token.as_deref() == Some(device.token.as_str())
        })?.profile.as_ref()
    }
}

impl Device {
    fn selection(&self) -> crate::servers::Selection {
        let device = crate::device_pair::is_session(&self.endpoint);
        crate::servers::Selection { id: format!("mobile:{}", self.endpoint), name: self.name.clone(), endpoint: self.endpoint.clone(),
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
    app.mobile_pairing.gate = app.mobile_pairing.local_name.is_none();
    app.mobile_pairing.saved = std::fs::read(devices_path()).ok()
        .and_then(|contents| serde_json::from_slice(&contents).ok()).unwrap_or_default();
    if let Some(device) = app.mobile_pairing.saved.first().cloned() {
        app.mobile_pairing.gate = false;
        select_device(app, device);
    } else if app.mobile_pairing.local_name.is_some() {
        select_local_device(app);
    }
}

fn select_local_device(app: &mut App) {
    let Some(index) = app.workspaces.iter().position(|entry| entry.server.is_none()) else { return };
    close_history(app);
    app.select_workspace(index);
    if app.workspace_active != index || app.daemon.is_some() || std::env::var_os("NEOISM_RUNE_OFFLINE").is_some() { return; }
    if let Some(wake) = app.waker.clone() {
        let (daemon, inbox) = crate::daemon::Daemon::start(move || wake());
        app.daemon = Some(daemon);
        app.inbox = Some(inbox);
    }
}

fn select_device(app: &mut App, device: Device) {
    app.mobile_pairing.devices = false;
    app.mobile_pairing.adding = false;
    close_history(app);
    let selection = device.selection();
    if let Some(index) = app.workspaces.iter().position(|entry| entry.server.as_deref() == Some(&selection.id)) {
        app.select_workspace(index);
    } else {
        let target = crate::daemon::Target { url: selection.endpoint.clone(), auth_token: selection.auth_token.clone(), pairing_token: selection.pairing_token.clone() };
        let mut link = crate::servers::flow::Link::default();
        link.current = Some(selection.clone());
        link.adopt = Some(crate::servers::flow::Adopt::Resolve);
        app.open_workspace(crate::workspace::Opening { id: crate::workspace::new_id(), title: selection.name.clone(), cwd: "~".into(), target: Some(target),
            link });
    }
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
    updated.retain(|entry| entry.endpoint != device.endpoint);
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
                let body = claim_body(&invite, &app.mobile_pairing.password.text);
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

fn claim_body(invite: &crate::device_pair::Invite, password: &str) -> serde_json::Value {
    let mut body = serde_json::json!({ "code": invite.code, "device_label": "Neoism Mobile" });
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
    Ok(Device { name: join.name, endpoint: join.endpoint, token: join.token.ok_or("Enter the host password or use the desktop pairing QR.")?, profile: None })
}

pub(crate) fn poll_pairing(app: &mut App) -> bool {
    if let Some(result) = app.mobile_pairing.claim.as_ref().and_then(|claim| claim.reply.lock().unwrap().take()) {
        let claim = app.mobile_pairing.claim.take().unwrap();
        match result {
            Ok(reply) if !reply.token.is_empty() => {
                let device = Device { name: claim.name, endpoint: claim.endpoint, token: reply.token, profile: claim.profile };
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

pub fn run() {
    if cfg!(target_os = "ios") { rune::set_app_id("ai.neoism.mobile"); } else {
        let app_id = std::env::var("NEOISM_RUNE_APP_ID").unwrap_or_else(|_| "ai.neoism.rune".into());
        rune::set_app_id(Box::leak(app_id.into_boxed_str()));
    }
    let spec = AppSpec {
        min_size: Some((300.0, 360.0)),
        fonts: crate::FONTS,
        families: (crate::ui::fonts::CHAT_SLOT, crate::ui::fonts::MONO),
        setup: Some(crate::setup),
        poll: Some(|app, clock, tx| {
            #[cfg(target_os = "ios")]
            let header = native_header::poll(app);
            #[cfg(not(target_os = "ios"))]
            let header = false;
            crate::poll(app, clock, tx) | header
        }),
        on_key: Some(on_key),
        scenes: &[
            ("welcome", |_| {}),
            ("pair", |app| app.mobile_pairing.gate = true),
            ("pair-add", |app| { fixture(app); open_history(app); app.mobile_pairing.adding = true; }),
            ("splash-replay", |app| { app.replay_empty_wordmark(); }),
            ("settings", |app| { fixture(app); open_history(app); open_settings(app); }),
            ("themes", |app| { fixture(app); open_history(app); open_settings(app); app.settings.as_mut().unwrap().category = crate::settings::Category::Themes; }),
            ("backgrounds", |app| { fixture(app); open_history(app); open_settings(app); app.settings.as_mut().unwrap().category = crate::settings::Category::Backgrounds; }),
            ("composer-menu", |app| { fixture(app); app.mobile_composer_menu = true; }),
            ("chat", fixture),
            ("chat-title-hidden", |app| {
                fixture(app);
                app.chat_chrome.content_tabs = true;
                app.chat_chrome.hide_chat_title = true;
            }),
            ("desktop-git-review", |app| {
                fixture(app);
                open_history(app);
                app.chat_chrome.status_bar = true;
                crate::git::fixture(app, true);
            }),
            ("desktop-presence", |app| {
                use neoism_protocol::crdt::{CrdtCursorPosition, CrdtPeerPresence, CrdtPresenceColor};
                fixture(app);
                app.sidebar = Some(Sidebar::Files);
                app.apply_dir_listing("", &serde_json::json!([{"name":"shared.rs","is_dir":false}]));
                app.open_file("shared.rs", None);
                app.apply_opened_file("shared.rs", b"fn main() {\n    let shared = true;\n}\n");
                app.collab.stage(vec![CrdtPeerPresence {
                    buffer_id: App::buffer_id(&format!("{}/shared.rs", app.cwd.trim_end_matches('/'))),
                    peer_id: "ada@scene".into(), display_name: "Ada".into(), client_os: None,
                    color: CrdtPresenceColor { r: 97, g: 175, b: 239 },
                    cursor: CrdtCursorPosition { line: 1, column: 8, offset: None }, selection: None,
                    insert: true, rainbow: false, updated_at_ms: 0,
                }]);
            }),
            ("workspace-phone-share", |app| {
                fixture(app);
                let invite = include_str!("../fixtures/device-v2-qr.txt").trim();
                app.modal = Some(crate::ui::phone_share::ready(app, invite.into()));
            }),
            ("chat-tabs", |app| {
                fixture(app);
                open_history(app);
                app.chat_chrome.workspace_tabs = true;
                app.chat_chrome.content_tabs = true;
            }),
            ("chat-tab-navigation", |app| {
                fixture(app);
                open_history(app);
                app.chat_chrome.content_tabs = false;
                app.chat_chrome.workspace_tabs = false;
            }),
            ("chat-tab-reorder", |app| {
                fixture(app);
                app.open_workspace(crate::workspace::Opening { id: "preview-second".into(), title: "Second project".into(), cwd: "/projects/second".into(), target: None, link: Default::default() });
                app.select_workspace(0);
                open_history(app);
                app.chat_chrome.workspace_tabs = true;
                app.chat_chrome.content_tabs = true;
            }),
            ("themed-chrome", |app| {
                fixture(app);
                app.pal = crate::ui::theme::palette("tokyo_night");
                app.chat_chrome.workspace_tabs = true;
                app.chat_chrome.content_tabs = true;
            }),
            ("workspace-picker", |app| {
                fixture(app);
                app.cwd = env!("CARGO_MANIFEST_DIR").into();
                app.chat_chrome.workspace_tabs = true;
                new_chat(app);
            }),
            ("vi-settings", |app| {
                fixture(app);
                open_settings(app);
                app.settings.as_mut().unwrap().category = crate::settings::Category::Vi;
            }),
            ("top-chrome-settings", |app| {
                fixture(app);
                open_settings(app);
            }),
            ("chat-wallpaper", |app| {
                fixture(app);
                app.pal = crate::ui::theme::palette("neoism_light");
                app.chat_chrome.content_tabs = true;
                open_history(app);
                let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../neoism-frontend/shared/assets/illuminated/public-domain/reusable-art/A.jpeg");
                app.reload_wallpaper_from(Some(serde_json::json!({"ui": {"window": {"background-image": {"path": path, "opacity": 0.6}}}})));
            }),
            ("editor-scroll", |app| {
                if cfg!(target_os = "ios") { return; }
                fixture(app);
                app.set_editor_vi(true);
                app.chat_chrome.content_tabs = true;
                app.chat_chrome.workspace_tabs = true;
                app.apply_dir_listing("", &serde_json::json!([
                    {"name": "src", "is_dir": true}, {"name": "Cargo.toml", "is_dir": false}, {"name": "README.md", "is_dir": false}
                ]));
                app.open_link("src/scroll.rs:20");
                let source: String = (1..=120).map(|n| format!("let row_{n:03} = {n};\n")).collect();
                app.apply_opened_file("src/scroll.rs", source.as_bytes());
            }),
            ("editor-markdown", |app| {
                fixture(app);
                app.open_file("example.md", None);
                app.apply_opened_file("example.md", b"# Markdown heading\n\n- [x] Use the shared renderer\n\nA **bold** word and a [link](https://example.com).\n");
            }),
            ("queued", |app| {
                fixture(app);
                app.apply_agent(neoism_protocol::agent::AgentServerMessage::CatalogActivity { session_id: "mobile-preview".into(), activity: "running".into() });
                app.apply_agent(neoism_protocol::agent::AgentServerMessage::QueueUpdate {
                    session_id: "mobile-preview".into(), count: 2, preview: None, started_at: None,
                });
            }),
            ("history", |app| { fixture(app); open_history(app); }),
            ("history-menu", |app| { fixture(app); open_history(app); app.open_chat_context("preview-history-3", [100.0, 280.0]); }),
            ("links", |app| { fixture(app); app.load_fixture("mobile-links", "Website links", r#"[{"id":"links","kind":"Assistant","role":"Assistant","text":"Open [Example](https://example.com) in the in-app browser."}]"#); }),
            ("models", |app| app.open_selection(crate::agent::slash::Kind::Model)),
            ("systems", |app| { fixture(app); open_history(app); app.mobile_pairing.saved.push(Device { name: "Studio / neoism".into(), endpoint: "wss://example.com/session".into(), token: String::new(), profile: None }); open_systems(app); }),
            ("crafting", |app| {
                fixture(app);
                app.apply_agent(neoism_protocol::agent::AgentServerMessage::CatalogActivity { session_id: "mobile-preview".into(), activity: "running".into() });
            }),
        ],
        ..AppSpec::new("Neoism", (WIDTH, HEIGHT), init, root)
    };
    let app = rune::App::new(spec);
    #[cfg(target_os = "ios")]
    let app = app.on_window(native_header::attach);
    #[cfg(target_os = "macos")]
    let app = {
        use crate::palette::commands::Action;
        use rune::MenuItem;
        // AppKit handles Command key equivalents before sending keys to the focused view.
        app.titlebar(rune::Titlebar::new(44.0))
            .on_window(crate::glass_cursor::attach)
            .menu_item(MenuItem::new("Zoom In", |a: &mut App, tx| a.run_action(Action::IncreaseFontSize, tx))
                .menu("View").key_equivalent("cmd+=".parse().unwrap()))
            .menu_item(MenuItem::new("Zoom In (+)", |a: &mut App, tx| a.run_action(Action::IncreaseFontSize, tx))
                .menu("View").key_equivalent("cmd+shift+=".parse().unwrap()))
            .menu_item(MenuItem::new("Zoom Out", |a: &mut App, tx| a.run_action(Action::DecreaseFontSize, tx))
                .menu("View").key_equivalent("cmd+-".parse().unwrap()))
            .menu_item(MenuItem::new("Reset Zoom", |a: &mut App, tx| a.run_action(Action::ResetFontSize, tx))
                .menu("View").key_equivalent("cmd+0".parse().unwrap()))
    };
    app
        .on_close(|app, _| app.close_window_resources())
        .on_quit(|app, _| app.close_window_resources())
        .run();
    crate::workspace::finish_window_cleanup();
}

fn init() -> App {
    let directory = std::env::current_dir().map(|path| path.display().to_string()).unwrap_or_default();
    let mut app = App::new_surface(directory, true);
    if !cfg!(target_os = "ios") {
        let name = crate::startup::hostname();
        let short_name = name.split('.').next().filter(|name| !name.is_empty());
        app.mobile_pairing.local_name = Some(short_name.unwrap_or("This computer").to_owned());
        app.chat_chrome = DesktopChrome::load();
    }
    if !app.uses_shared_desktop_settings() {
        app.load_mobile_background();
        if let Ok(theme) = std::fs::read_to_string(theme_path()) {
            if let Some(theme) = crate::ui::theme::PALETTES.iter().find(|p| p.name == theme.trim()) { app.pal = theme; }
        }
        app.ty.size = std::fs::read_to_string(zoom_path()).ok()
            .and_then(|text| text.trim().parse::<f32>().ok())
            .filter(|size| (8.0..=40.0).contains(size))
            .unwrap_or(DEFAULT_FONT_SIZE);
        app.ty.weight = 450.0;
    }
    app.window = [WIDTH, HEIGHT];
    app.focused_view = true;
    app.conv_all = true;
    app.tabs[0].draft.focused = false;
    app
}

pub(crate) fn theme_path() -> std::path::PathBuf { crate::config::dir().join("mobile-theme") }

fn zoom_path() -> std::path::PathBuf { crate::config::dir().join("mobile-zoom") }

pub(crate) fn save_zoom(size: f32) {
    use std::io::Write;
    let path = zoom_path();
    let Some(dir) = path.parent() else { return };
    let result = (|| -> std::io::Result<()> {
        std::fs::create_dir_all(dir)?;
        let mut file = tempfile::NamedTempFile::new_in(dir)?;
        writeln!(file, "{size}")?;
        file.persist(&path)?;
        Ok(())
    })();
    if let Err(error) = result { eprintln!("could not save mobile zoom: {error}"); }
}

fn fixture(app: &mut App) {
    app.cwd = "/projects/neoism".into();
    app.workspace_name = "neoism".into();
    for (id, title, directory) in [
        ("preview-history-3", "Review the release notes", "/projects/neoism"),
        ("preview-history-2", "Map the agent event flow", "/projects/neoism"),
        ("preview-history-1", "Plan the next release", "/projects/studio"),
    ] {
        app.cwd = directory.into();
        app.load_fixture(id, title, "[]");
    }
    app.cwd = "/projects/neoism".into();
    app.load_fixture("mobile-preview", "A calmer onboarding", r#"[
        {"id":"prompt","kind":"User","role":"User","text":"How could we make onboarding feel lighter?"},
        {"id":"answer","kind":"Assistant","role":"Assistant","text":"Start with one action: **open a workspace**. Show the rest when it is useful.\n\n- Keep the first screen quiet.\n- Explain what the agent can do in context.\n- Make every setup step skippable."}
    ]"#);
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_millis() as u64;
    for (index, thread) in app.threads.iter_mut().enumerate() {
        thread.updated_at = now.saturating_sub((index as u64 + 1) * 3_600_000);
    }
    app.threads.iter_mut().find(|thread| thread.session_id == "preview-history-3").unwrap().pinned = true;
    app.tabs[app.active].draft.focused = false;
}

pub(crate) fn open_history(app: &mut App) {
    app.tree.query.focused = false;
    app.mobile_composer_menu = false;
    app.close_prompt_picker();
    if cfg!(target_os = "ios") {
        app.tabs[app.active].draft.focused = false;
        app.focus = Focus::Sidebar;
    } else {
        if compact_width(app.window[0]) && matches!(app.active_tab().kind, TabKind::Agent { .. }) {
            app.tabs[app.active].draft.focused = false;
        }
        app.focus = Focus::Content;
    }
    app.sidebar = Some(Sidebar::Conversations);
    app.refresh_threads();
}

pub(crate) fn close_history(app: &mut App) {
    if let Some(sidebar @ (Sidebar::Files | Sidebar::Conversations)) = app.sidebar {
        app.chat_sidebar_last = sidebar;
    }
    app.tree.query.focused = false;
    app.sidebar = None;
    app.mobile_pairing.devices = false;
    app.close_project_menu();
    app.conv_query.focused = false;
    app.focus = Focus::Content;
}

fn toggle_history(app: &mut App) {
    if app.sidebar == Some(Sidebar::Conversations) { close_history(app); } else { open_history(app); }
}

fn toggle_sidebar(app: &mut App) {
    if app.sidebar.is_some() { close_history(app); }
    else if app.chat_sidebar_last == Sidebar::Files { app.click_tree(Sidebar::Files); }
    else { open_history(app); }
}

fn switch_sidebar(app: &mut App) {
    if app.sidebar == Some(Sidebar::Files) {
        open_history(app);
    } else {
        app.conv_query.focused = false;
        app.mobile_pairing.devices = false;
        app.close_project_menu();
        app.click_tree(Sidebar::Files);
    }
}

fn new_terminal_tab(app: &mut App) {
    app.close_prompt_picker();
    app.tree.query.focused = false;
    app.conv_query.focused = false;
    app.tabs[app.active].draft.focused = false;
    app.open_tab(TabKind::Terminal);
    app.focus = Focus::Content;
}

pub(crate) fn desktop_shortcut(app: &mut App, event: &KeyEvent, tx: &mut Tx) -> bool {
    if cfg!(target_os = "ios") || app.settings.is_some() || app.modal.is_some() || app.browser.is_some()
        || app.mobile_pairing.gate || app.mobile_pairing.adding { return false; }
    let m = event.mods;
    let alt_move = m.alt && m.shift && !m.cmd && !m.logo;
    let ctrl_move = m.ctrl && m.alt && !m.shift && !m.cmd && !m.logo;
    let mac_move = cfg!(target_os = "macos") && m.ctrl && m.shift && m.logo && !m.alt;
    let switch_tab = m.ctrl && m.shift && !m.alt && !m.cmd && !m.logo;
    if (alt_move || ctrl_move || mac_move || switch_tab) && matches!(event.key, Key::Left | Key::Right) {
        if app.picker.is_some() || app.project_menu.is_some() || app.project_add.is_some() { return false; }
        let forward = event.key == Key::Right;
        if switch_tab {
            app.step_tab(forward);
            app.focus = Focus::Content;
        } else {
            app.move_chrome_tab(forward, (alt_move && m.ctrl) || matches!(app.focus, Focus::Workspaces(_)), tx);
        }
        tx.animated();
        return true;
    }
    if event.key == Key::Escape && matches!(app.focus, Focus::Buffers(_) | Focus::Workspaces(_)) {
        crate::keys::focus_down(app);
        return true;
    }
    let alt_only = m.alt && !m.ctrl && !m.cmd && !m.logo && !m.shift;
    if alt_only || (cfg!(target_os = "macos") && m.logo && m.ctrl && !m.alt && !m.shift) {
        let before = app.focus;
        match event.key {
            Key::Up => crate::keys::focus_up(app),
            Key::Down => crate::keys::focus_down(app),
            Key::Left => crate::keys::focus_step(app, true),
            Key::Right => crate::keys::focus_step(app, false),
            _ => {}
        }
        if matches!(event.key, Key::Up | Key::Down | Key::Left | Key::Right) {
            if app.focus == before && before == Focus::Content { return false; }
            if app.focus != Focus::Content {
                app.close_prompt_picker();
                app.tabs[app.active].draft.focused = false;
                app.tree.query.focused = false;
                app.conv_query.focused = false;
            }
            return true;
        }
    }
    if alt_only {
        let digit = tx.key_base().or_else(|| match &event.key {
            Key::Command(c) => Some(*c),
            Key::Text(s) if s.len() == 1 => s.chars().next(),
            _ => None,
        });
        if let Some(digit @ '1'..='9') = digit {
            app.select_workspace(digit as usize - '1' as usize);
            return true;
        }
    }
    let Some(action) = crate::settings::rebind::chat_binding(&app.keybindings, event, tx) else { return false; };
    if app.picker.is_some() && action != "opencommandpalette" { return false; }
    match action {
        "selectnexttab" | "selectprevtab" => {
            app.step_tab(action == "selectnexttab");
            app.focus = Focus::Content;
        }
        "togglefiletree" => {
            app.tree.query.focused = false;
            app.close_prompt_picker();
            app.mobile_pairing.devices = false;
            app.tabs[app.active].draft.focused = false;
            app.toggle_file_tree();
        }
        "toggleconversations" => toggle_history(app),
        "togglegitdiffpanel" => app.toggle_git_panel(),
        "createworkspaceterminaltab" => new_terminal_tab(app),
        "openagent" => new_chat_tab(app),
        "opencommandpalette" => {
            if app.picker.as_ref().is_some_and(|picker| picker.mode == crate::palette::Mode::Commands) {
                app.picker = None;
            } else {
                app.close_prompt_picker();
                app.close_project_menu();
                app.mobile_composer_menu = false;
                app.open_picker(crate::palette::Mode::Commands);
            }
        }
        _ => return false,
    }
    true
}

fn compact_width(width: f32) -> bool { width < 640.0 }

pub(crate) fn select_chat_from_history(app: &mut App) {
    if !app.mobile { return; }
    if compact_width(app.window[0]) { close_history(app); }
    else {
        app.conv_query.focused = false;
        app.focus = Focus::Content;
    }
}

pub(crate) fn pairing_wordmark(app: &App) -> Option<String> {
    (app.mobile && app.settings.is_none() && (app.mobile_pairing.gate || app.mobile_pairing.adding))
        .then(|| crate::wordmark::host_key("pairing", app.active_tab().id))
}

pub(crate) fn new_chat(app: &mut App) {
    open_chat_draft(app, true);
}

pub(crate) fn new_chat_tab(app: &mut App) {
    open_chat_draft(app, false);
}

fn open_chat_draft(app: &mut App, reuse: bool) {
    if cfg!(target_os = "ios") { close_history(app); } else {
        app.mobile_pairing.devices = false;
        app.close_project_menu();
        app.conv_query.focused = false;
        app.tree.query.focused = false;
    }
    app.close_prompt_picker();
    let draft = app.tabs.iter().find(|tab| reuse && matches!(tab.kind, TabKind::Agent { session: None })).map(|tab| tab.id);
    if let Some(id) = draft { app.select_tab(id); }
    else { app.open_tab(TabKind::Agent { session: None }); }
    app.tabs[app.active].draft.focused = false;
    app.focus = Focus::Content;
}

fn open_systems(app: &mut App) {
    app.close_project_menu();
    app.conv_query.focused = false;
    app.mobile_pairing.devices = !app.mobile_pairing.devices;
}

fn open_settings(app: &mut App) {
    app.mobile_pairing.devices = false;
    app.close_project_menu();
    app.conv_query.focused = false;
    app.mobile_composer_menu = false;
    app.close_prompt_picker();
    app.tabs[app.active].draft.focused = false;
    if app.uses_shared_desktop_settings() { app.open_settings(); return; }
    let mut settings = crate::settings::Settings::default();
    settings.category = crate::settings::Category::General;
    settings.loading = false;
    settings.values = app.mobile_backgrounds.config.clone();
    settings.backgrounds = crate::settings::mobile_backgrounds::catalog();
    app.settings = Some(settings);
}

fn on_key(app: &mut App, event: &KeyEvent, tx: &mut Tx) -> bool {
    if app.image_preview_key(event) { return true; }
    if app.capture_binding(event, tx) { return true; }
    if app.modal.is_none() && crate::keys::zoom_shortcut(app, event, tx) { return true; }
    if event.key == Key::Escape && app.modal.is_none() {
        if let Some(s) = app.settings.as_mut() && std::mem::take(&mut s.chrome_dropdown) { return true; }
        if app.settings.is_some() { crate::settings::mobile_back(app); return true; }
        if app.mobile_pairing.adding { app.mobile_pairing.adding = false; return true; }
        if app.mobile_pairing.devices { app.mobile_pairing.devices = false; return true; }
    }
    if app.mobile_composer_menu && event.key == Key::Escape {
        app.mobile_composer_menu = false;
        return true;
    }
    if app.sidebar.is_some() && !app.active_tree().is_some_and(|tree| tree.query.focused)
        && (app.focus == Focus::Sidebar || (compact_width(app.window[0]) && matches!(app.active_tab().kind, TabKind::Agent { .. })))
        && event.key == Key::Escape && app.picker.is_none()
        && app.project_menu.is_none() && app.project_add.is_none() && app.browser.is_none()
        && app.form.is_none() && app.modal.is_none() && app.context.is_none() && app.prompt.is_none() {
        close_history(app);
        return true;
    }
    if !cfg!(target_os = "ios") || matches!(app.focus, Focus::Content | Focus::Sidebar) {
        return crate::keys::on_key(app, event, tx);
    }
    false
}

#[cfg(target_os = "ios")]
fn native_header_visible(app: &App) -> bool {
    app.settings.is_none() && !app.mobile_pairing.gate && !app.mobile_pairing.adding
        // Keep Rune's overlay drawing order and let its scrims receive the first tap.
        && app.modal.is_none() && app.attach.preview.is_none() && app.picker.is_none()
        && app.browser.is_none() && app.form.is_none() && app.prompt.is_none()
        && app.project_add.is_none() && app.project_menu.is_none() && app.context.is_none()
        && app.composer.picker.is_none() && !app.mobile_composer_menu && !app.has_prompt()
        && app.server.progress().is_none()
}

fn root(app: &App, cx: &mut Cx<App>) -> El {
    let p = app.pal;
    let [top, right, bottom, left] = cx.safe_area();
    let chrome = cx.chrome_insets();
    let native_titlebar = chrome.height > 0.0 && (chrome.leading > 0.0 || chrome.trailing > 0.0);
    let history = app.sidebar == Some(Sidebar::Conversations);
    let files = !cfg!(target_os = "ios") && app.sidebar == Some(Sidebar::Files);
    #[cfg(target_os = "ios")]
    let glass = native_header::update(app, history);
    #[cfg(not(target_os = "ios"))]
    let glass = false;
    if app.settings.is_some() {
        if native_titlebar { cx.caption_color(rgb(p.fg)); }
        return col().key("app-shell").w_full().h_full().fill(rgb(p.bg))
            .pt(top).pr(right).pb(bottom).pl(left)
            .on_layout(|a: &mut App, [_, _, w, h]: [f32; 4]| a.window = [w, h])
            .child_if(native_titlebar, || el().key("settings-titlebar").w_full().h(chrome.height).window_drag())
            .child(crate::settings::mobile_view(app, left + right).grow(1.0).shrink())
            .children(crate::settings::view::chrome_dropdown(app))
            .child_if(app.modal.is_some(), || crate::ui::modal::view(app));
    }
    let pairing = app.mobile_pairing.gate || app.mobile_pairing.adding;
    let tool = !cfg!(target_os = "ios") && !matches!(app.active_tab().kind, TabKind::Agent { .. });
    let show_wallpaper = !pairing && (!tool || matches!(app.active_tab().kind, TabKind::Editor { .. } | TabKind::Terminal)) && app.wallpaper.active();
    let session = match &app.active_tab().kind {
        TabKind::Agent { session } => session.as_deref(),
        _ => None,
    };
    let link = if app.daemon.is_none() { "Not paired" } else { match &app.connection {
        Connection::Connected if app.workspace_ready => "Connected",
        Connection::Connected | Connection::Connecting => "Connecting",
        Connection::Reconnecting { .. } => "Reconnecting",
        Connection::Disconnected(_) => "Retrying",
    }};
    let desktop_chrome = !cfg!(target_os = "ios") && !pairing;
    let header_colors = if desktop_chrome { header_palette(app) } else { p };
    let header_fill = rgb(header_colors.bg).alpha(if desktop_chrome && show_wallpaper && app.chat_chrome.header == HeaderStyle::Wallpaper { 0.72 } else { 1.0 });
    if native_titlebar { cx.caption_color(rgb(header_colors.fg)); }
    let available = (app.window[0] - left - right).max(0.0);
    let compact = compact_width(app.window[0]);
    let side_open = history || files;
    let docked = side_open && (!compact || tool);
    const SIDEBAR_KEY: &str = "chat-shell";
    let default_sidebar_width = if side_open && tool && compact { available * 0.42 }
        else if compact { (available - 48.0).clamp(0.0, 380.0) } else { 350.0 };
    let min_sidebar_width = if compact { 180.0 } else { 220.0 };
    let max_sidebar_width = if docked { available - if compact { 200.0 } else { 280.0 } } else { available - 48.0 };
    let max_sidebar_width = max_sidebar_width.min(600.0);
    let resizable = desktop_chrome && side_open;
    let sidebar_width = if resizable {
        crate::ui::sidebar::width(app, SIDEBAR_KEY, default_sidebar_width, min_sidebar_width, max_sidebar_width)
    } else { default_sidebar_width };
    let show_git = desktop_chrome && app.git_panel.open;
    let git_max = crate::ui::sidebar::chrome_max(app).min((available - if docked { sidebar_width } else { 0.0 } - 220.0).max(0.0));
    let git_default = crate::git::WIDTH * app.ty.scale();
    let git_width = if show_git { crate::ui::sidebar::width(app, "git", git_default, 180.0, git_max) } else { 0.0 };
    let chat_width = (available - git_width - if docked && !pairing { sidebar_width } else { 0.0 }).max(0.0);
    let workspace_tabs = desktop_chrome && app.chat_chrome.workspace_tabs;
    let content_tabs = desktop_chrome && app.chat_chrome.content_tabs;
    let tabs_visible = workspace_tabs || content_tabs;
    let nav_height = if workspace_tabs && content_tabs { 84.0 } else { HEADER_HEIGHT };
    let titlebar_height = if native_titlebar { chrome.height } else if desktop_chrome { 30.0 } else { 0.0 };
    let header_bottom = top + nav_height + titlebar_height;
    let has_title = session.is_some() && (!history || docked) && !(desktop_chrome && app.chat_chrome.hide_chat_title);
    let show_link = app.server.link.current.is_some() && link != "Connected";
    let title_below_tabs = tabs_visible && (has_title || show_link);
    let title_height = 40.0;
    let with_sidebar_divider = |panel: El| if title_below_tabs {
        panel.child(el().key("sidebar-divider").pin(None, Some(title_height), Some(0.0), Some(0.0))
            .w(1.0).fill(rgb(p.border)))
    } else { panel.border_sides([0.0, 1.0, 0.0, 0.0], rgb(p.border)) };
    let sidebar_frame = |panel: El| {
        let panel = with_sidebar_divider(panel);
        if resizable {
            crate::ui::sidebar::view(app, SIDEBAR_KEY, panel, default_sidebar_width, min_sidebar_width, max_sidebar_width, false)
        } else { panel.w(sidebar_width) }
    };
    let heading = || col().min_w(0.0).px(12.0).items_center().gap(2.0)
        .child_if(has_title, || text(app.tab_title(app.active_tab())).key("mobile-chat-title")
            .max_w(f32::INFINITY).font(app.ty.sans(15.0, 600.0)).color(rgb(header_colors.fg)).truncate())
        .child_if(show_link, || text(link).font(app.ty.sans(11.0, 550.0)).color(rgb(header_colors.dim)));
    let sidebar_switch = desktop_chrome && side_open;
    let switch_gap = 6.0;
    let switch_width = if sidebar_switch { HEADER_BUTTON + switch_gap } else { 0.0 };
    let nav = row().key("mobile-controls").w_full().h(nav_height).px(HEADER_INSET).center_y()
        .child(if glass { el().w(HEADER_BUTTON) } else {
            if desktop_chrome { button(app, "mobile-history", if side_open { "Close sidebar" } else { "Open sidebar" }, Icon::Menu, true).on_press(toggle_sidebar) }
            else { button(app, "mobile-history", if history { "Close chats" } else { "Open chats" }, Icon::Menu, desktop_chrome).on_press(toggle_history) }
        })
        .child_if(sidebar_switch, || button(app, "mobile-sidebar-switch", if files { "Show Chats" } else { "Show Files" },
            if files { Icon::Sparkles } else { Icon::Folder }, desktop_chrome).ml(switch_gap).on_press(switch_sidebar))
        .child_if(docked, || el().w(if desktop_chrome {
            (sidebar_width - HEADER_INSET - HEADER_BUTTON - switch_width).max(0.0)
        } else { (sidebar_width - switch_width).max(0.0) }))
        .child_if(desktop_chrome && !content_tabs, || tab_arrows(app, header_colors).ml(12.0))
        .child(if tabs_visible {
            col().key("desktop-header-tabs").grow(1.0).shrink().min_w(0.0)
                .child_if(workspace_tabs, || crate::ui::chrome::workspace_tabs(app, false))
                .child_if(content_tabs, || row().w_full().center_y()
                    .child(tab_arrows(app, header_colors).ml(12.0))
                    .child(crate::panes::tab_row(app, app.layout.focused(), false).w(0.0).grow(1.0).min_w(0.0)))
        } else { heading().grow(1.0).shrink() })
        .child_if(desktop_chrome, || button(app, "mobile-new-terminal", "New terminal tab", Icon::Terminal, true)
            .mr(6.0).on_press(new_terminal_tab))
        .child(if (history && !desktop_chrome) || glass { el().w(HEADER_BUTTON) }
            else { button(app, "mobile-new-chat", "New chat", Icon::Edit, desktop_chrome).on_press(new_chat) });
    let chat = row().key("mobile-chat-body").w_full().grow(1.0).shrink().clip_rounded(0.0)
        .child_if(history && !pairing, || sidebar_frame(sidebar(app)))
        .child_if(files && !pairing, || sidebar_frame(col().h_full().fill(rgb(p.bg))
            .child(crate::tree::view(app).h(0.0).grow(1.0).shrink())
            .child(sidebar_settings(app))))
        .child(col().key("mobile-chat-content").h_full().w(chat_width).clip_rounded(0.0)
            // On a phone, push the full-width chat offscreen rather than crushing its layout.
            .min_w(chat_width)
            .child_if(cfg!(target_os = "ios") && show_wallpaper, || crate::ui::wallpaper::view(app))
            .child_if(title_below_tabs, || row().key("desktop-content-header").w_full().h(title_height)
                .fill(header_fill).center().child(heading().w_full().shrink()))
            .child(if pairing {
                let height = app.window[1] - top - bottom - titlebar_height;
                pairing_view(app, chat_width, height)
            } else { match &app.active_tab().kind {
                TabKind::Editor { .. } => crate::editor::view(app),
                TabKind::Image { path } => crate::image_viewer::view(app, path),
                TabKind::Terminal => crate::home::view(app),
                TabKind::GitDiff => crate::git::review(app),
                _ => crate::agent::timeline::mobile_pane(app, session, chat_width),
            } }.w_full().grow(1.0).shrink())
            .child_if(side_open && !docked && !pairing, || el().key("mobile-close-chats-edge").label("Close sidebar")
                .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0)).on_press(close_history)))
        .child_if(show_git, || crate::ui::sidebar::view(app, "git", crate::git::view(app).fill(rgb(p.bg)), git_default, 180.0, git_max, true));
    if !cfg!(target_os = "ios") { crate::ui::chrome::track_caret(app, cx); }
    col().key("app-shell").w_full().h_full().fill(rgb(p.bg))
        .pt(top).pr(right).pb(bottom).pl(left)
        .on_layout(|a: &mut App, [_, _, w, h]: [f32; 4]| a.window = [w, h])
        .child_if(!cfg!(target_os = "ios") && show_wallpaper, || crate::ui::wallpaper::view(app))
        .child_if(desktop_chrome, || el().key("mobile-chrome-backdrop").pin(Some(0.0), Some(0.0), Some(0.0), None)
            .h(header_bottom).fill(header_fill)
            .corners(if !side_open && !title_below_tabs { [0.0, 0.0, 16.0, 16.0] } else { [0.0; 4] }))
        .child_if(titlebar_height > 0.0, || el().key("mobile-titlebar").w_full().h(titlebar_height).window_drag()
            .child_if(desktop_chrome, || row().h(titlebar_height).gap(5.0).center_y()
                .pin(None, Some(0.0), Some(chrome.trailing + 8.0), None)
                .child(crate::ui::phone_share::button(app, titlebar_height))
                .children(crate::collab::view::titlebar_peers(app))))
        .child_if(!pairing, || nav)
        .child(chat)
        .child_if(desktop_chrome && app.chat_chrome.status_bar, || crate::ui::status::view(app))
        .child_if(desktop_chrome && app.tab_drag.is_some(), || crate::ui::tab_drag::overlay(app))
        .child_if(desktop_chrome && app.picker.is_none() && app.cursor.placed() && !app.cursor.native_glass, || crate::ui::chrome::cursor_quad(app))
        .child_if(tool && !pairing, || crate::editor::lsp_view::overlay(app))
        .child_if(tool && !pairing, || crate::home::block_menu_overlay(app))
        .child_if(tool && !pairing && app.diag_popup.is_some(), || crate::editor::diag_popup::view(app))
        .child_if(!cfg!(target_os = "ios") && app.context.is_some(), || crate::ui::context::menu_view(app))
        .child_if(!cfg!(target_os = "ios") && app.prompt.is_some(), || crate::ui::context::prompt_view(app))
        .child_if(files && !pairing && app.tree_dnd.is_some(), || crate::tree::drag::ghost(app))
        .child_if(history && app.mobile_pairing.devices && !pairing, || device_picker(app, header_bottom, bottom))
        .child_if((!history || !compact) && !pairing, || crate::agent::overlay(app, [top, right, bottom, left]))
        .child_if(app.mobile_composer_menu && (!history || !compact) && !pairing, || crate::agent::mobile_menu(app))
        .child_if(app.project_menu.is_some(), || crate::agent::project_menu(app))
        .child_if(app.project_add.is_some(), || crate::agent::project_add(app))
        .child_if(app.picker.is_some(), || crate::palette::view(app))
        .child_if(desktop_chrome && app.picker.is_some() && app.cursor.placed() && !app.cursor.native_glass, || crate::ui::chrome::cursor_quad(app))
        .child_if(app.browser.is_some(), || crate::browser::view::view(app))
        .child_if(app.form.is_some(), || crate::servers::form::view(app))
        .child_if(app.modal.is_some(), || crate::ui::modal::view(app))
        .child_if(app.context.is_some(), || crate::ui::context::menu_view(app))
        .child_if(app.prompt.is_some(), || crate::ui::context::prompt_view(app))
        .child_if(app.server.progress().is_some(), || crate::servers::flow::progress_view(app))
        .child_if(!cfg!(target_os = "ios"), || app.heartbeat.view())
        .children(crate::ui::phone_share::copy_toast(app))
}

fn sidebar(app: &App) -> El {
    let p = app.pal;
    col().key("mobile-chat-sidebar").h_full().fill(rgb(p.bg))
        .child(row().w_full().h(39.0).px(16.0).center_y()
            .child(text("Chats").font(app.ty.sans(20.0, 650.0)).color(rgb(p.fg)).grow(1.0)))
        .child(crate::agent::sidebar::conversations(app).w_full().grow(1.0).shrink())
        .child(sidebar_settings(app))
}

fn tab_arrows(app: &App, p: &crate::ui::theme::Palette) -> El {
    let pane = app.layout.focused();
    let back = pane.active.checked_sub(1).and_then(|i| pane.tabs.get(i)).copied();
    let forward = pane.tabs.get(pane.active + 1).copied();
    row().key("desktop-tab-arrows").h(32.0).px(2.0).gap(1.0).center_y()
        .children([
            ("desktop-prev-tab", "Previous tab", Icon::ArrowLeft, back),
            ("desktop-next-tab", "Next tab", Icon::ArrowRight, forward),
        ].into_iter().map(|(key, label, icon, target)| {
            let arrow = el().key(key).label(label).w(30.0).h(28.0).radius(7.0).center()
                .child(crate::ui::feather::view(app, icon, 16.0, p.fg).opacity(if target.is_some() { 0.9 } else { 0.32 }));
            if let Some(id) = target {
                arrow.hover(rgb(p.hover)).cursor(rune::Cursor::Pointer).on_press(move |a: &mut App| {
                    a.close_prompt_picker();
                    a.select_tab(id);
                    a.focus = Focus::Content;
                })
            } else { arrow }
        }))
}

fn sidebar_settings(app: &App) -> El {
    let p = app.pal;
    row().key("mobile-settings").label("Settings").w_full().h(54.0).px(18.0).gap(10.0).center_y()
        .fill(rgb(p.bg)).border_sides([1.0, 0.0, 0.0, 0.0], rgb(p.border)).hover(rgb(p.hover))
        .child(crate::ui::feather::view(app, Icon::Settings, 17.0, p.fg))
        .child(text("Settings").font(app.ty.sans(14.0, 550.0)).color(rgb(p.fg)).grow(1.0))
        .child(crate::ui::feather::view(app, Icon::Right, 14.0, p.dim))
        .on_press(open_settings)
}

fn pairing_view(app: &App, width: f32, height: f32) -> El {
    let p = app.pal;
    let state = &app.mobile_pairing;
    let field = |edit: &rune::TextEdit, key, placeholder| rune::text_input(edit, app.ty.sans(15.0, 450.0))
        .key(key).label(placeholder).w_full().single_line().secure().color(rgb(p.fg))
        .placeholder(placeholder, rgb(p.dim)).caret(rgb(p.fg), crate::ui::cursor::selection(app))
        .on_submit(|a: &mut App, _| pair_device(a));
    let surface = |child| row().w_full().h(48.0).px(14.0).center_y().radius(14.0)
        .fill(rgb(p.surface)).border(1.0, rgb(p.border)).child(child);
    let needs_password = if crate::device_pair::is_device_link(&state.invite.text) {
        crate::device_pair::parse(&state.invite.text).is_ok_and(|invite| !invite.scan_only)
    } else { normalize_invite(&state.invite.text, "").is_ok_and(|invite| invite.token.is_none()) };
    let ready = !state.invite.text.trim().is_empty() && state.pending.is_none() && state.claim.is_none()
        && (!needs_password || !state.password.text.is_empty());
    let wordmark = crate::wordmark::view(app, &pairing_wordmark(app).expect("pairing view is visible"), splash_width(width));
    let form = col().w_full().max_w(450.0).px(26.0).gap(14.0).items_center()
            .child(text("Pair a device").font(app.ty.sans(28.0, 650.0)).color(rgb(p.fg)))
            .child(text(if cfg!(target_os = "ios") {
                "Connect to Tailscale, then scan the QR code from desktop Neoism or paste an invite link. Older invites may ask for a password."
            } else { "Paste a Fast Server invite to join a shared workspace, or a device pairing link to access chats over Tailscale." })
                .font(app.ty.sans(14.0, 450.0).lh(21.0)).color(rgb(p.dim)).w_full().wrap())
            .child_if(state.adding, || text("To sync or refresh your chat profile, scan a fresh pairing code from the same desktop. You don’t need to forget it first.")
                .font(app.ty.sans(14.0, 450.0).lh(21.0)).color(rgb(p.dim)).w_full().wrap())
            .child(surface(field(&state.invite, "pair-invite", "Pairing link").on_edit(|a: &mut App| &mut a.mobile_pairing.invite)))
            .child_if(needs_password, || {
                surface(field(&state.password, "pair-password", "Host password").on_edit(|a: &mut App| &mut a.mobile_pairing.password))
            })
            .child(row().w_full().gap(8.0)
                .child(pair_button(app, "pair-scan", "Scan QR Code", !ready).grow(1.0)
                    .on_press_tx(|a: &mut App, tx| {
                        a.mobile_pairing.invite.focused = false;
                        a.mobile_pairing.password.focused = false;
                        if a.mobile_pairing.pending.is_none() && a.mobile_pairing.claim.is_none() { crate::mobile_qr::scan(a, tx); }
                    }))
                .child(pair_button(app, "pair-submit", if state.pending.is_some() || state.claim.is_some() { "Pairing..." } else { "Pair device" }, ready).grow(1.0)
                    .on_press(move |a: &mut App| if ready { pair_device(a) })));
    col().key("mobile-pair").w_full().h_full()
        .child(col().w_full().grow(1.0).shrink().min_h(0.0).items_center().scroll(rune::ScrollSpec { stick_bottom: false })
            .child(col().key("pair-content").w_full().min_h(height.max(0.0)).py(if state.adding { 56.0 } else { 20.0 })
                .justify_center().items_center().gap(22.0).child(wordmark).child(form)))
        .child_if(state.adding, || button(app, "pair-back", "Back to chats", Icon::Close, false).absolute(12.0, 6.0)
            .on_press(|a: &mut App| a.mobile_pairing.adding = false))
}

fn pair_button(app: &App, key: &'static str, title: &'static str, primary: bool) -> El {
    let p = app.pal;
    el().key(key).label(title).h(46.0).px(12.0).radius(14.0).center()
        .fill(rgb(if primary { p.fg } else { p.surface })).border(1.0, rgb(p.border))
        .child(text(title).font(app.ty.sans(14.0, 600.0)).color(rgb(if primary { p.bg } else { p.fg })))
}

pub(crate) fn device_trigger(app: &App) -> El {
    let p = app.pal;
    let open = app.mobile_pairing.devices;
    let current = match app.server.link.current.as_ref() {
        Some(device) => Some(device.name.as_str()).filter(|name| !name.is_empty()),
        None => app.mobile_pairing.local_name.as_deref(),
    };
    let connected = matches!(app.connection, Connection::Connected) && app.workspace_ready;
    row().key("mobile-systems").label("Choose device").h(44.0).mx(12.0).mb(4.0).px(4.0).gap(8.0).radius(6.0).center_y()
        .hover(rgb(p.hover))
        .child(crate::ui::feather::view(app, Icon::Server, 15.0, p.dim))
        .child(text(current.unwrap_or("Choose device")).font(app.ty.sans(13.0, 550.0)).color(rgb(p.fg)).grow(1.0).shrink().truncate())
        .child_if(current.is_some(), || el().w(6.0).h(6.0).radius(3.0).fill(rgb(if connected { p.green } else { p.muted })))
        .child(crate::ui::feather::view(app, if open { Icon::Up } else { Icon::Down }, 14.0, p.dim))
        .on_layout(|a: &mut App, r| { a.rects.insert("mobile-systems".into(), r); })
        .on_press(open_systems)
}

fn device_picker(app: &App, top: f32, bottom: f32) -> El {
    let Some([x, y, w, h]) = app.rects.get("mobile-systems").copied() else { return el() };
    let p = app.pal;
    let below = y + h + 6.0;
    let list_h = (app.window[1] - bottom - below - 98.0).clamp(44.0, 224.0);
    let mut devices = col().w_full().max_h(list_h).shrink().scroll(rune::ScrollSpec { stick_bottom: false });
    if let Some(name) = app.mobile_pairing.local_name.as_ref() {
        let selected = app.server.link.current.is_none();
        let local = row().key("device-local").grow(1.0).shrink().min_w(0.0).h(44.0).px(10.0).gap(9.0).center_y()
            .radius(7.0).fill(if selected { rgb(p.fg).alpha(0.07) } else { rune::Color::TRANSPARENT }).hover(rgb(p.hover))
            .child(crate::ui::feather::view(app, Icon::Server, 15.0, if selected { p.blue } else { p.dim }))
            .child(text(name.clone()).font(app.ty.sans(13.0, 550.0)).color(rgb(p.fg)).grow(1.0).shrink().truncate())
            .child_if(selected, || text(crate::ui::theme::glyph::CHECK).font(app.ty.icon_sized(12.0)).color(rgb(p.blue)))
            .on_press(select_local_device);
        devices = devices.child(row().w_full().h(44.0).gap(4.0).center_y().hover_group_focus().child(local)
            .child_if(!cfg!(target_os = "ios") && selected, || {
                let copying = app.device_invite.as_ref().is_some_and(crate::ui::phone_share::PendingInvite::copies_link) || app.pairing_copy.is_some();
                el().key("device-copy-local").label(if copying { "Generating pairing link" } else { "Copy pairing link" })
                    .help("Copy a one-time link to this computer's chats").w(36.0).h(36.0).radius(7.0).center().hover(rgb(p.hover))
                    .group_opacity(0.0, 1.0).press_scale(0.88).cursor(rune::Cursor::Pointer)
                    .child(crate::ui::feather::view(app, Icon::Copy, 16.0, if copying { p.dim } else { p.accent }))
                    .on_press(crate::ui::phone_share::copy_link)
            }));
    } else if app.mobile_pairing.saved.is_empty() {
        devices = devices.child(el().px(10.0).py(10.0).child(text("No paired devices").font(app.ty.sans(13.0, 450.0)).color(rgb(p.muted))));
    }
    for device in &app.mobile_pairing.saved {
        let selected = app.server.link.current.as_ref().is_some_and(|s| s.endpoint == device.endpoint);
        let device = device.clone();
        let endpoint = device.endpoint.clone();
        let forget = el().key(format!("forget:{endpoint}")).label(format!("Forget {}", device.name)).w(44.0).h(44.0).center().radius(7.0).hover(rgb(p.hover))
            .child(crate::ui::feather::view(app, Icon::Trash, 16.0, p.dim)).on_press(move |a: &mut App| ask_forget(a, &endpoint));
        devices = devices.child(row().w_full().h(44.0).child(row().key(format!("device:{}", device.endpoint)).grow(1.0).shrink().h(44.0).px(10.0).gap(9.0).center_y()
            .radius(7.0).fill(if selected { rgb(p.fg).alpha(0.07) } else { rune::Color::TRANSPARENT }).hover(rgb(p.hover))
            .child(crate::ui::feather::view(app, Icon::Server, 15.0, if selected { p.blue } else { p.dim }))
            .child(text(device.name.clone()).font(app.ty.sans(13.0, 550.0)).color(rgb(p.fg)).grow(1.0).shrink().truncate())
            .child_if(selected, || text(crate::ui::theme::glyph::CHECK).font(app.ty.icon_sized(12.0)).color(rgb(p.blue)))
            .on_press(move |a: &mut App| select_device(a, device.clone()))).child(forget));
    }
    let panel = col().key("mobile-devices").absolute(x, below - top).w(w)
        .padding(6.0).radius(13.0).fill(rgb(p.bg)).border(1.0, rgb(p.fg).alpha(0.13))
        .shadow(8.0, 28.0, rune::Color::BLACK.alpha(0.45))
        .on_press(|_: &mut App| {})
        .child(row().w_full().h(32.0).px(10.0).center_y()
            .child(text("Devices").font(app.ty.sans(13.0, 600.0)).color(rgb(p.dim))))
        .child(el().h(1.0).mx(4.0).mb(4.0).fill(rgb(p.blue).alpha(0.75)))
        .child(devices)
        .child(row().key("mobile-pair-another").label("Pair another device").w_full().h(44.0).px(10.0).gap(9.0).center_y().radius(7.0).hover(rgb(p.hover))
            .child(text("+").font(app.ty.sans(19.0, 500.0)).color(rgb(p.blue)))
            .child(text("Pair another device").font(app.ty.sans(13.0, 550.0)).color(rgb(p.fg)))
            .on_press(|a: &mut App| { a.mobile_pairing.devices = false; a.mobile_pairing.adding = true; }));
    el().key("mobile-devices-scrim").transition(rune::Transition::none()).pin(Some(0.0), Some(top), Some(0.0), Some(0.0))
        .on_press(|a: &mut App| a.mobile_pairing.devices = false).child(panel)
}

pub(crate) fn welcome(app: &App) -> El {
    let tab = app.active_tab().id;
    let available = app.rects.get(&format!("agent-area:{tab}")).map_or(app.window[0], |r| r[2]);
    col().items_center().justify_center()
        .child(crate::wordmark::view(app, &crate::wordmark::host_key("agent", tab), splash_width(available)))
}

fn splash_width(available: f32) -> f32 { (available - 72.0).clamp(100.0, 460.0) }

fn button(app: &App, key: &'static str, label: &'static str, icon: Icon, desktop_chrome: bool) -> El {
    let p = if desktop_chrome { header_palette(app) } else { app.pal };
    let (bg, fg, hover) = (p.bg, p.fg, p.hover);
    el().key(key).label(label).w(HEADER_BUTTON).h(HEADER_BUTTON).radius(HEADER_BUTTON / 2.0).center()
        .backdrop_blur(8.0).fill(rgb(bg).mix(rgb(fg), 0.07).alpha(0.78))
        .border(1.0, rgb(fg).alpha(0.16)).shadow(2.0, 8.0, rune::Color::BLACK.alpha(0.12)).hover(rgb(hover))
        .child(crate::ui::feather::view(app, icon, 18.0, fg))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_chat_tab_keeps_existing_unsent_drafts() {
        let mut app = App::new_surface(String::new(), true);
        new_chat_tab(&mut app);
        let first = app.active;
        app.tabs[first].draft.replace_text("Unsent draft");
        new_chat_tab(&mut app);
        assert_ne!(app.active, first);
        assert_eq!(app.tabs[first].draft.text, "Unsent draft");
        assert!(app.active_tab().draft.text.is_empty());
        assert!(matches!(app.active_tab().kind, TabKind::Agent { session: None }));
    }

    #[test]
    fn history_highlights_only_the_open_chat_on_mobile() {
        for mobile in [true, false] {
            let mut app = App::new_surface(String::new(), true);
            fixture(&mut app);
            open_history(&mut app);
            app.mobile = mobile;
            if !mobile { app.focus = Focus::Sidebar; }
            let active_fill = rgb(app.pal.surface).alpha(0.45);
            let first_fill = if mobile { rune::Color::TRANSPARENT } else { rgb(app.pal.hover) };
            let mut rt = rune::Runtime::new(app, |a, _| crate::agent::sidebar::conversations(a), (340.0, 844.0), rune::Env::default());
            rt.frame(0.0);
            let elements = rt.elements();
            let first = elements.iter().find(|e| e.key.as_deref() == Some("thread:preview-history-3")).unwrap();
            let active = elements.iter().find(|e| e.key.as_deref() == Some("thread:mobile-preview")).unwrap();
            assert_eq!(first.fill, first_fill, "only desktop should paint the default keyboard row");
            assert_eq!(active.fill, active_fill, "the open chat must retain its highlight");
        }
    }

    #[test]
    fn mobile_project_filter_taps_request_the_selected_project() {
        fn tap(rt: &mut rune::Runtime<App>, key: &str) {
            let [x, y, w, h] = rt.elements().iter().find(|e| e.key.as_deref() == Some(key)).unwrap().rect;
            rt.touch(1, rune::TouchPhase::Started, x + w / 2.0, y + h / 2.0, 0.0);
            rt.touch(1, rune::TouchPhase::Ended, x + w / 2.0, y + h / 2.0, 0.05);
            rt.frame(0.016);
        }
        let mut app = App::new_surface(String::new(), true);
        fixture(&mut app);
        app.server.link.current = Some(crate::servers::Selection {
            endpoint: "wss://desk.example.ts.net/mobile-device/session".into(), ..Default::default()
        });
        open_history(&mut app);
        let mut rt = rune::Runtime::new(app, root, (390.0, 844.0), rune::Env::default());
        rt.frame(0.0);
        for directory in ["/projects/studio", "/projects/neoism"] {
            tap(&mut rt, "project-directory");
            assert!(rt.elements().iter().any(|e| e.key.as_deref() == Some("project-menu")));
            tap(&mut rt, &format!("project-row:project:{directory}"));
            assert!(rt.state.project_menu.is_none());
            assert!(!rt.state.conv_all);
            assert_eq!(rt.state.cwd, directory);
            assert!(rt.state.agent_sent.borrow().iter().filter_map(|m| serde_json::from_str::<serde_json::Value>(m).ok())
                .any(|m| m["ListThreads"]["directory"] == directory));
            tap(&mut rt, "project-directory");
            tap(&mut rt, "project-row:all-projects");
            assert!(rt.state.conv_all);
        }
    }

    #[test]
    fn mobile_history_tap_scroll_and_cancel_do_not_open_the_hold_menu() {
        for gesture in ["tap", "scroll", "cancel"] {
            let mut app = App::new_surface(String::new(), true);
            fixture(&mut app);
            open_history(&mut app);
            let mut rt = rune::Runtime::new(app, root, (390.0, 844.0), rune::Env::default());
            rt.frame(0.0);
            let [x, y, w, h] = rt.elements().iter().find(|e| e.key.as_deref() == Some("thread:preview-history-3")).unwrap().rect;
            let (x, y) = (x + w / 2.0, y + h / 2.0);
            rt.touch(1, rune::TouchPhase::Started, x, y, 0.0);
            if gesture == "scroll" {
                rt.touch(1, rune::TouchPhase::Moved, x, y - 30.0, 0.05);
                rt.frame(0.55);
            }
            rt.touch(1, if gesture == "cancel" { rune::TouchPhase::Cancelled } else { rune::TouchPhase::Ended }, x, y, 0.1);
            rt.frame(0.6);
            assert!(rt.state.context.is_none(), "{gesture} must not open the menu");
            let expected = if gesture == "tap" { "preview-history-3" } else { "mobile-preview" };
            assert!(matches!(&rt.state.active_tab().kind, TabKind::Agent { session: Some(id) } if id == expected));
        }
    }

    #[test]
    fn mobile_history_long_press_menu_pins_and_confirms_deletion() {
        fn press(rt: &mut rune::Runtime<App>, key: &str, hold: bool) {
            let [x, y, w, h] = rt.elements().iter().find(|e| e.key.as_deref() == Some(key)).unwrap().rect;
            rt.touch(1, rune::TouchPhase::Started, x + w / 2.0, y + h / 2.0, 0.0);
            if hold {
                rt.frame(0.55);
                assert!(rt.state.context.is_some(), "the menu opens before lifting the finger");
            }
            rt.touch(1, rune::TouchPhase::Ended, x + w / 2.0, y + h / 2.0, if hold { 0.6 } else { 0.05 });
            rt.frame(0.016);
        }
        let mut app = App::new_surface(String::new(), true);
        fixture(&mut app);
        open_history(&mut app);
        let mut rt = rune::Runtime::new(app, root, (390.0, 844.0), rune::Env::default());
        rt.frame(0.0);
        let thread = "thread:preview-history-3";
        press(&mut rt, thread, true);
        assert!(matches!(&rt.state.active_tab().kind, TabKind::Agent { session: Some(id) } if id == "mobile-preview"));
        assert!(rt.elements().iter().any(|e| e.text.as_deref() == Some("Unpin Chat")));
        press(&mut rt, "context-row:0", false);
        assert!(!rt.state.threads.iter().find(|t| t.session_id == "preview-history-3").unwrap().pinned);
        press(&mut rt, thread, true);
        assert!(rt.elements().iter().any(|e| e.text.as_deref() == Some("Pin Chat")));
        press(&mut rt, "context-row:0", false);
        assert!(rt.state.threads.iter().find(|t| t.session_id == "preview-history-3").unwrap().pinned);
        press(&mut rt, thread, true);
        press(&mut rt, "context-row:2", false);
        assert!(rt.state.prompt.is_some());
        assert!(rt.state.threads.iter().any(|t| t.session_id == "preview-history-3"));
        press(&mut rt, "context-prompt-cancel", false);
        assert!(rt.state.prompt.is_none());
        assert!(rt.state.threads.iter().any(|t| t.session_id == "preview-history-3"));
        press(&mut rt, thread, true);
        press(&mut rt, "context-row:2", false);
        press(&mut rt, "context-prompt-accept", false);
        assert!(!rt.state.threads.iter().any(|t| t.session_id == "preview-history-3"));
        assert!(rt.state.agent_sent.borrow().iter().any(|m| m.contains("DeleteThread") && m.contains("preview-history-3")));
    }

    #[test]
    fn forget_system_cancels_safely_and_drops_only_the_confirmed_saved_connection() {
        let mut app = App::new_surface(String::new(), true);
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("mobile-devices.json");
        let device = |host: &str| Device { name: "Studio".into(), endpoint: format!("wss://{host}.invalid/session"), token: host.into(), profile: None };
        let first = device("one");
        let other = device("two");
        app.mobile_pairing.saved = vec![first.clone(), other.clone()];
        select_device(&mut app, first.clone());
        ask_forget(&mut app, &first.endpoint);
        app.run_modal_action(crate::ui::modal::Action::Close);
        assert_eq!(app.mobile_pairing.saved.len(), 2);
        ask_forget(&mut app, &first.endpoint);
        forget_at(&mut app, &path);
        let saved: Vec<Device> = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(saved.len(), 1);
        assert_eq!(saved[0].endpoint, other.endpoint);
        assert_eq!(app.server.link.current.as_ref().unwrap().endpoint, other.endpoint);
        assert!(!app.workspaces.iter().any(|w| w.server.as_deref() == Some(&first.selection().id)));
        ask_forget(&mut app, &other.endpoint);
        forget_at(&mut app, &path);
        assert!(app.mobile_pairing.gate && app.mobile_pairing.saved.is_empty());
        assert!(app.server.link.current.is_none());
        assert_eq!(std::fs::read(&path).unwrap(), b"[]");
    }

    #[test]
    fn scan_pinned_v2_immediately_starts_a_claim_and_retains_the_ca_for_reconnect() {
        let mut app = App::new_surface(String::new(), true);
        app.mobile_pairing.gate = true;
        let base = include_str!("../fixtures/device-v2-qr.txt").trim().replace("studio.example.invalid", "127.0.0.1:1");
        let profile = ChatProfile { author: "Párker".into(), gold: true };
        let qr = crate::device_pair::with_profile(&base, &profile).unwrap();
        let invite = crate::device_pair::parse(&qr).unwrap();
        let ca = invite.ca.as_deref().unwrap();
        assert_eq!(claim_body(&invite, "stale password"), serde_json::json!({"code":"fixture", "device_label":"Neoism Mobile"}));
        accept_scanned_invite(&mut app, &qr);
        let pending = app.mobile_pairing.claim.as_ref().unwrap();
        assert_eq!(pending.endpoint, format!("wss://127.0.0.1:1/mobile-device/session#{ca}"));
        assert_eq!(pending.profile.as_ref(), Some(&profile));
        assert!(app.mobile_pairing.saved.is_empty());
        assert!(app.mobile_pairing.password.text.is_empty());
    }

    #[test]
    fn chat_profile_refresh_is_persisted_and_scoped_to_the_paired_credential() {
        let mut app = App::new_surface(String::new(), true);
        app.local_name = "Phone".into();
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("mobile-devices.json");
        app.mobile_pairing.saved = serde_json::from_str(r#"[
            {"name":"Studio","endpoint":"wss://desk.invalid/mobile-device/session","token":"old"},
            {"name":"Studio","endpoint":"wss://other.invalid/mobile-device/session","token":"other"}
        ]"#).unwrap();
        let mut updated = app.mobile_pairing.saved[0].clone();
        let other = app.mobile_pairing.saved[1].selection();
        app.server.link.current = Some(updated.selection());
        assert_eq!(app.chat_author(), "Phone");
        updated.profile = Some(ChatProfile { author: "Exact desktop".into(), gold: true });
        updated.token = "new".into();
        remember_device_at(&mut app.mobile_pairing.saved, updated.clone(), &path).unwrap();
        app.mobile_pairing.saved = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(app.mobile_pairing.saved.len(), 2);
        assert_eq!(app.chat_author(), "Phone", "old credential must not select the new profile");
        app.server.link.current = Some(updated.selection());
        assert_eq!(app.chat_author(), "Exact desktop");
        assert_eq!(app.chat_orb_identity(Some("Exact desktop")), ("Exact desktop", true));
        assert_eq!(app.chat_orb_identity(Some("Exact desktop ")), ("Exact desktop", false));
        assert_eq!(app.chat_orb_identity(Some("Phone")), ("Phone", false));
        assert_eq!(app.chat_orb_identity(None), ("unknown-user", false));
        app.submit_prompt("profile-test", "hello".into());
        assert_eq!(app.sessions["profile-test"].messages[0].author.as_deref(), Some("Exact desktop"));

        // Even a palette-only refresh on an otherwise identical saved device is a write.
        updated.profile.as_mut().unwrap().gold = false;
        remember_device_at(&mut app.mobile_pairing.saved, updated, &path).unwrap();
        app.mobile_pairing.saved = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(app.chat_orb_identity(Some("Exact desktop")), ("Exact desktop", false));
        app.server.link.current = Some(other);
        assert_eq!(app.chat_author(), "Phone", "same host label is not a match");
        app.server.link.current = None;
        assert_eq!(app.chat_author(), "Phone");
    }

    #[test]
    fn scan_only_starts_claim_immediately_and_never_sends_stale_password() {
        let mut app = App::new_surface(String::new(), true);
        app.mobile_pairing.gate = true;
        // Reserve a local port; never contact a real host or save a credential.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let legacy = format!("neoism://device?origin=https://{}&code=sample", listener.local_addr().unwrap());
        accept_scanned_invite(&mut app, &legacy);
        pair_device(&mut app);
        assert!(app.mobile_pairing.claim.is_none());
        assert_eq!(claim_body(&crate::device_pair::parse(&legacy).unwrap(), "secret")["password"], "secret");
        let scan = format!("{legacy}&v=2");
        app.mobile_pairing.password.replace_text("stale");
        accept_scanned_invite(&mut app, &scan);
        assert!(app.mobile_pairing.claim.is_some());
        assert_eq!(claim_body(&crate::device_pair::parse(&scan).unwrap(), "stale"), serde_json::json!({"code":"sample", "device_label":"Neoism Mobile"}));
    }

    #[test]
    fn password_protected_desktop_qr_is_accepted_before_password_entry() {
        let mut app = App::new_surface(String::new(), true);
        app.mobile_pairing.gate = true;
        let invite = "https://sample.opentunnel.xyz/?name=Studio";
        accept_scanned_invite(&mut app, invite);
        assert!(app.modal.is_none());
        assert_eq!(app.mobile_pairing.invite.text, invite);
        assert!(parse_invite(&app.mobile_pairing.invite.text, "").is_err());
        let device = parse_invite(&app.mobile_pairing.invite.text, "host-password").unwrap();
        assert_eq!(device.endpoint, "wss://sample.opentunnel.xyz/session");
        assert_eq!(device.token, "host-password");

        accept_scanned_invite(&mut app, "not a pairing link");
        assert!(app.modal.is_some());
        assert_eq!(app.mobile_pairing.invite.text, invite);
    }

    #[test]
    fn qr_capability_is_kept_out_of_the_endpoint() {
        let token = "a".repeat(64);
        let device = parse_invite(&format!("https://example.com/?name=Studio#neoism-fast={token}"), "").unwrap();
        assert_eq!(device.name, "Studio");
        assert_eq!(device.endpoint, "wss://example.com/session");
        assert_eq!(device.selection().auth_token.as_deref(), Some(token.as_str()));
        assert!(parse_invite("https://example.com/", "").is_err());
    }
}