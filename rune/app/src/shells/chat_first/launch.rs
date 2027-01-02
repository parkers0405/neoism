//! Window launch and headless preview scenes.

#[cfg(target_os = "ios")]
use super::native_header;
use super::{
    navigation::{new_chat, on_key, open_history, open_settings},
    pairing::preview_system,
    preferences::{DEFAULT_FONT_SIZE, DesktopChrome},
    root,
};
use crate::app::{App, Sidebar};
use rune::AppSpec;

#[cfg(debug_assertions)]
mod motion;
#[cfg(debug_assertions)]
mod first_sync;

const WINDOW_SIZE: (f32, f32) = if cfg!(target_os = "ios") { (390.0, 844.0) } else { (1252.0, 674.0) };

pub(crate) fn window() -> rune::App<App> {
    let spec = AppSpec {
        min_size: Some((300.0, 360.0)),
        fonts: crate::FONTS,
        families: (crate::ui::fonts::CHAT_SLOT, crate::ui::fonts::MONO),
        setup: Some(crate::setup),
        poll: Some(|app, clock, tx| {
            #[cfg(debug_assertions)]
            let fixture = motion::advance(app, clock) | first_sync::advance(app, clock);
            #[cfg(not(debug_assertions))]
            let fixture = false;
            #[cfg(target_os = "ios")]
            let header = native_header::poll(app);
            #[cfg(not(target_os = "ios"))]
            let header = false;
            crate::poll(app, clock, tx) | app.tick_first_sync(tx) | app.tick_incoming_links(tx) | header | fixture
        }),
        on_key: Some(on_key),
        scenes: &[
            #[cfg(debug_assertions)]
            ("neo-desktop-motion", motion::start),
            #[cfg(debug_assertions)]
            ("first-sync", first_sync::start),
            ("connected", crate::connection_celebration::fixture),
            ("goal-celebration", crate::goal_celebration::fixture),
            ("welcome", |_| {}),
            ("composer-zoom", |app| { app.ty.size = 32.0; app.tabs[0].draft.focused = true; }),
            ("composer-zoom-chat", |app| { fixture(app); app.ty.size = 40.0; app.tabs[app.active].draft.focused = true; }),
            ("pair", |app| app.mobile_pairing.gate = true),
            ("pair-add", |app| { fixture(app); open_history(app); app.mobile_pairing.adding = true; }),
            ("connect-instance", |app| { fixture(app); app.mobile_pairing.adding = true; super::pairing::change_form(app, true); }),
            ("instance-chats", |app| { fixture(app); open_history(app); super::pairing::preview_instance(app); }),
            ("splash-replay", |app| { app.replay_empty_wordmark(); }),
            ("settings", |app| { fixture(app); open_history(app); open_settings(app); }),
            ("minister-picker", |app| {
                fixture(app);
                app.catalog.cabinet.enabled = true;
                app.run_slash("/minister", &mut rune::Tx::default());
            }),
            ("minister-chat", |app| minister_chat(app, false)),
            ("minister-edit", |app| {
                minister_chat(app, false);
                app.edit_minister("preview-piper");
                app.minister_draft.as_mut().unwrap().name.replace_text("Minister of Releases");
            }),
            ("minister-delegation", |app| {
                minister_chat(app, false);
                let prompt = &mut app.sessions.get_mut("preview-piper").unwrap().messages[0];
                prompt.kind = neoism_protocol::agent::HistoryMessageKind::System;
                prompt.role = neoism_protocol::agent::Role::System;
                prompt.tool = "neo_message".into();
                app.edit_minister("preview-piper");
                open_history(app);
            }),
            ("minister-shapes", |app| {
                minister_chat(app, false);
                app.edit_minister("preview-piper");
                let look = neoism_protocol::agent::NeoLook { shape: 6, shape_rgb: Some([109, 190, 224]), ..Default::default() };
                app.minister_draft.as_mut().unwrap().avatar = look.to_minister_avatar().unwrap();
            }),
            ("minister-stream", |app| minister_chat(app, true)),
            ("cabinet", |app| {
                use neoism_protocol::agent::{CabinetCatalog, CabinetEntry, Minister};
                fixture(app);
                let items = [("preview-history-3", "Piper", 5), ("preview-history-2", "Atlas", 12)]
                    .into_iter().map(|(id, name, avatar)| CabinetEntry {
                        office_id: None,
                        session_id: id.into(), directory: "/projects/neoism".into(),
                        minister: Minister { name: name.into(), avatar, responsibility: match name {
                            "Piper" => "Review release notes and verify desktop and mobile builds before publication",
                            _ => "Map agent events",
                        }.into() },
                    }).collect();
                app.apply_agent(neoism_protocol::agent::AgentServerMessage::Cabinet(CabinetCatalog { governors: vec![], enabled: true, items }));
                open_history(app);
            }),
            ("layout-settings", |app| { open_settings(app); app.settings.as_mut().unwrap().category = crate::settings::Category::Layout; }),
            ("settings-first-dropdown", |app| {
                open_settings(app);
                app.settings.as_mut().unwrap().chrome_dropdown = Some(crate::settings::LayoutDropdown::ChatWidth);
            }),
            ("layout-chat-width", |app| {
                open_settings(app);
                if let Some(settings) = &mut app.settings {
                    settings.category = crate::settings::Category::Layout;
                    settings.chrome_dropdown = Some(crate::settings::LayoutDropdown::ChatWidth);
                }
            }),
            ("chat-padding", |app| { fixture(app); app.chat_chrome.chat_width_percent = Some(85); }),
            ("themes", |app| { fixture(app); open_history(app); open_settings(app); app.settings.as_mut().unwrap().category = crate::settings::Category::Themes; }),
            ("theme-picker", |app| { fixture(app); open_history(app); app.open_picker(crate::palette::Mode::Themes); }),
            ("backgrounds", |app| { fixture(app); open_history(app); open_settings(app); app.settings.as_mut().unwrap().category = crate::settings::Category::Backgrounds; }),
            ("composer-menu", |app| { fixture(app); app.mobile_composer_menu = true; }),
            ("chat", fixture),
            ("neo-table", |app| {
                fixture(app);
                app.chat_chrome = Default::default();
                app.reload_wallpaper_from(Some(serde_json::json!({})));
                app.load_fixture("preview-table", "Neo", r#"[{"id":"transfers","kind":"Assistant","role":"Assistant","text":"Here are the four transfers.\n\n| From | To | Amount | Date | Reference | Status |\n|---|---|---:|---|---|---|\n| Checking | Savings | $1,250.00 | Jun 12 | Monthly reserve | Complete |\n| Savings | Travel | $340.50 | Jun 14 | Summer trip | Complete |\n| Checking | Rent | $975.00 | Jun 15 | June payment | Pending |\n| Travel | Checking | $48.75 | Jun 18 | Fare refund | Complete |"}]"#);
                app.sessions.get_mut("preview-table").unwrap().selection.get_or_insert_with(Default::default).agent = "neo".into();
                app.restore_composer_selection();
                app.chat_chrome.chat_width_percent = Some(96);
                app.ty.size = 16.0;
            }),
            ("wide-code", |app| {
                fixture(app);
                app.chat_chrome.chat_width_percent = None;
                app.chat_chrome.workspace_tabs = false;
                app.chat_chrome.content_tabs = false;
                app.chat_chrome.status_bar = false;
                app.ty.size = 15.0;
                app.ty.weight = 450.0;
                app.reload_wallpaper_from(Some(serde_json::json!({})));
                app.load_fixture("wide-code", "Message delivery", r#"[{"id":"diagram","kind":"Assistant","role":"Assistant","text":"Here's how a message reaches your agent:\n\n```text\n     +------------------+\n     |      iPhone      |\n     +------------------+\n               |\n               v\n     +------------------+\n     |    Connected?    |--- No ---> [ Queue until online ]\n     +------------------+\n               | Yes\n               v\n     +------------------+\n     | Workspace server |\n     +------------------+\n               |\n               v\n     +------------------+\n     |      Agent       |\n     +------------------+\n```"}]"#);
            }),
            ("automations", automations),
            ("skills", super::skills::scene),
            ("skill-new", |a| { super::skills::scene(a); a.new_skill(); }),
            ("skill-edit", super::skills::edit_scene),
            ("skill-delete", super::skills::delete_scene),
            ("tabs-skills", |a| management_tabs(a, true)),
            ("tabs-automations", |a| management_tabs(a, false)),
            ("split-management", |app| {
                management_tabs(app, false);
                let automations = app.active_tab().id;
                app.layout.remove(automations);
                app.layout.split(crate::panes::Axis::Horizontal, automations);
                app.show_focused_pane();
            }),
            ("automation-detail", |app| { automations(app); crate::workflows::detail_scene(app); }),
            ("automation-edit", |app| { automations(app); crate::workflows::edit_scene(app); }),
            ("automation-delete", |app| { automations(app); crate::workflows::delete_scene(app); }),
            ("automation-project-edit", |app| { automations(app); crate::workflows::project_scene(app); }),
            ("automation-new", |app| { automations(app); app.draft_automation(); }),
            ("automation-split", |app| { automations(app); crate::workflows::design_scene(app,0); }),
            ("automation-dropdown", |app| { automations(app); crate::workflows::design_scene(app,3); }),
            ("automation-dropdown-phone", |app| { automations(app); super::close_history(app); crate::workflows::design_scene(app,3); }),
            ("automation-stacked", |app| { automations(app); crate::workflows::design_scene(app,1); }),
            ("automation-compact", |app| { automations(app); crate::workflows::design_scene(app,2); }),
            ("dictation-dark", |app| { fixture(app); crate::mobile_dictation::preview(app, "neoism_dark"); }),
            ("dictation-light", |app| { fixture(app); crate::mobile_dictation::preview(app, "neoism_light"); }),
            ("chat-fork", |app| { fixture(app); app.fork_at("preview", "question"); }),
            ("chat-context", context_fixture),
            ("chat-context-open", |app| { context_fixture(app); app.toggle_context_panel(); }),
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
            ("desktop-presence-group", |app| {
                use neoism_protocol::crdt::{CrdtCursorPosition, CrdtPeerPresence, CrdtPresenceColor, CrdtSelectionRange};
                fixture(app);
                app.sidebar = Some(Sidebar::Files);
                app.apply_dir_listing("", &serde_json::json!([{"name":"shared.rs"},{"name":"other.rs"}]));
                app.open_file("shared.rs", None);
                app.apply_opened_file("shared.rs", "let number = 42;\n".repeat(16).as_bytes());
                let pos = |line| CrdtCursorPosition { line, column: 6, offset: None };
                app.collab.stage(["Ada", "Bob", "Cy", "Dee", "Eli", "Grace"].into_iter().enumerate().map(|(i, name)| {
                    let file = if name == "Grace" { "other.rs" } else { "shared.rs" };
                    CrdtPeerPresence {
                        buffer_id: App::buffer_id(&format!("{}/{file}", app.cwd.trim_end_matches('/'))),
                        peer_id: format!("{name}@scene"), display_name: name.into(), sender: None, client_os: None,
                        color: CrdtPresenceColor { r: 97, g: 175, b: 239 },
                        cursor: pos(2 + i as u32 * 2), insert: name != "Cy",
                        selection: (i == 0).then(|| CrdtSelectionRange { anchor: pos(1), head: pos(2) }),
                        rainbow: false, updated_at_ms: 0,
                    }
                }).collect());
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
                    peer_id: "ada@scene".into(), display_name: "Ada".into(), sender: None, client_os: None,
                    color: CrdtPresenceColor { r: 97, g: 175, b: 239 },
                    cursor: CrdtCursorPosition { line: 1, column: 8, offset: None }, selection: None,
                    insert: true, rainbow: false, updated_at_ms: 0,
                }]);
            }),
            ("desktop-cursor-modes", |app| {
                use neoism_protocol::crdt::{CrdtCursorPosition, CrdtPeerPresence, CrdtPresenceColor};
                fixture(app);
                app.chat_chrome.workspace_tabs = true;
                app.workspaces[app.workspace_active].server = Some("studio".into());
                app.server.link.current = Some(crate::servers::Selection { name: "Studio".into(), id: "studio".into(), ..Default::default() });
                app.conv_all = true;
                app.workspace_name = "Neo".into();
                app.cwd = "/projects/Neo".into();
                app.sidebar = Some(Sidebar::Files);
                app.apply_dir_listing("", &serde_json::json!([{"name":"shared.rs","is_dir":false}]));
                app.open_file("shared.rs", None);
                app.apply_opened_file("shared.rs", b"fn main() {\n\n    let width = 640;\n\n    let height = 480;\n}\n");
                let peer = |name: &str, line, insert, [r, g, b]: [u8; 3]| CrdtPeerPresence {
                    buffer_id: App::buffer_id(&format!("{}/shared.rs", app.cwd.trim_end_matches('/'))),
                    peer_id: format!("{name}@scene"), display_name: name.into(), sender: None, client_os: None,
                    color: CrdtPresenceColor { r, g, b }, cursor: CrdtCursorPosition { line, column: 8, offset: None },
                    selection: None, insert, rainbow: false, updated_at_ms: 0,
                };
                app.collab.stage(vec![peer("Ada", 2, true, [35, 125, 240]), peer("Sam", 4, false, [232, 92, 33])]);
            }),
            ("paired-files", |app| {
                fixture(app);
                app.server.link.current = Some(crate::servers::Selection { endpoint: "wss://host.example.invalid/mobile-device/session".into(), ..Default::default() });
                app.tree.paired_root = Some("/srv/example".into());
                app.sidebar = Some(Sidebar::Files);
                app.apply_dir_listing("", &serde_json::json!([{"name":"src","is_dir":true},{"name":"README.md"}]));
            }),
            ("workspace-phone-share", |app| {
                fixture(app);
                let invite = include_str!("../../../fixtures/device-v2-qr.txt").trim();
                app.modal = Some(crate::ui::phone_share::ready(app, invite.into()));
            }),
            ("chat-tabs", |app| {
                fixture(app);
                open_history(app);
                app.chat_chrome.workspace_tabs = true;
                app.chat_chrome.content_tabs = true;
            }),
            ("drawing-tab", |app| {
                app.chat_chrome.content_tabs = true;
                app.open_file("sketch.neodraw", None);
                let scene = neoism_drawing::DrawPane::new("sketch.neodraw".into());
                app.apply_opened_file("sketch.neodraw", scene.to_source().as_bytes());
            }),
            ("terminal-tab", |app| {
                app.chat_chrome.content_tabs = true;
                app.open_tab(crate::tabs::TabKind::Terminal);
            }),
            ("tab-design-preview", |app| {
                app.open_workspace(crate::workspace::Opening { id: "preview-second".into(), title: "Design notes".into(), cwd: "/projects/design-notes".into(), target: None, link: Default::default() });
                app.select_workspace(0);
                app.open_file("layout.rs", None);
                app.open_tab(crate::tabs::TabKind::Terminal);
                fixture(app);
                app.chat_chrome.workspace_tabs = true;
                app.chat_chrome.content_tabs = true;
                app.chat_chrome.hide_chat_title = true;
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
                let path = "chat-wallpaper/A.jpeg";
                app.reload_wallpaper_from(Some(serde_json::json!({"ui": {"window": {"background-image": {"path": path, "opacity": 0.6}}}})));
                // A snap can finish before the first background worker is polled. Prime only
                // this scene, before the runtime installs its window image cache.
                let bytes = include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../neoism-frontend/shared/assets/illuminated/public-domain/reusable-art/A.jpeg"));
                let image = rune::ImageCache::new(std::sync::Arc::new(|| {})).load(bytes.as_slice());
                image.wait().expect("chat-wallpaper fixture");
                app.background_previews.get_mut().entries.insert((path.into(), app.wallpaper.effects), Some(image));
            }),
            ("desktop-keybindings", |app| {
                app.daemon = Some(crate::daemon::Daemon::capture_scoped_requests().0);
                open_settings(app);
                app.settings.as_mut().unwrap().category = crate::settings::Category::Keybinds;
            }),
            ("desktop-database", crate::database::fixture),
            ("desktop-editor", |app| {
                app.chat_chrome.workspace_tabs = true;
                app.chat_chrome.content_tabs = true;
                app.set_editor_vi(true);
                app.open_file("main.rs", None);
                app.apply_opened_file("main.rs", b"fn main() {\n}\n");
            }),
            ("editor-input", super::editor_scenes::input),
            ("editor-blood", super::editor_scenes::blood),
            ("editor-blood-fence", super::editor_scenes::blood_fence),
            ("editor-splits", super::editor_scenes::splits),
            ("lsp-complete-plain", |app| { app.set_editor_vi(false); lsp_completion_fixture(app); }),
            ("lsp-complete", lsp_completion_fixture),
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
                app.apply_opened_file("example.md", b"# Markdown heading\n\n- [] Shorthand task\n- [ ] Open task\n- [x] Use the shared renderer\n\nA **bold** word and a [link](https://example.com).\n");
            }),
            ("queued", |app| queued(app, false)),
            ("neo-queued", |app| queued(app, true)),
            ("history", |app| { fixture(app); open_history(app); }),
            ("device-history", super::pairing::history_scene),
            ("device-cabinet", |app| super::pairing::cabinet_scene(app, "local")),
            ("device-leader", |app| super::pairing::cabinet_scene(app, "remote")),
            ("device-leader-offline", |app| super::pairing::cabinet_scene(app, "offline")),
            ("device-leader-reconnected", |app| super::pairing::cabinet_scene(app, "reconnected")),
            ("device-ambiguous", |app| super::pairing::cabinet_scene(app, "ambiguous")),
            ("device-moved", |app| super::pairing::cabinet_scene(app, "moved")),
            ("device-lost", |app| super::pairing::cabinet_scene(app, "lost")),
            ("device-ineligible", |app| super::pairing::cabinet_scene(app, "ineligible")),
            ("device-busy", |app| super::pairing::cabinet_scene(app, "busy")),
            ("device-restore", |app| super::pairing::cabinet_scene(app, "restore")),
            ("compute", |app| super::pairing::compute_scene(app, "multi")),
            ("compute-long", |app| super::pairing::compute_scene(app, "long")),
            ("compute-single", |app| super::pairing::compute_scene(app, "single")),
            ("compute-offline", |app| super::pairing::compute_scene(app, "offline")),
            ("compute-fallback", |app| super::pairing::compute_scene(app, "fallback")),
            ("compute-unauthorized", |app| super::pairing::compute_scene(app, "unauthorized")),
            ("compute-duplicate", |app| super::pairing::compute_scene(app, "duplicate")),
            ("compute-reject", |app| super::pairing::compute_scene(app, "reject")),
            ("compute-continued", |app| super::pairing::compute_scene(app, "continued")),
            ("compute-phone", |app| super::pairing::compute_scene(app, "phone")),
            ("compute-relay", |app| super::pairing::compute_scene(app, "relay")),
            ("compute-wrong-epoch", |app| super::pairing::compute_scene(app, "epoch")),
            ("compute-saved", |app| super::pairing::compute_scene(app, "saved")),
            ("device-replicas", |app| super::pairing::cabinet_scene(app, "replicas")),
            ("device-office-copy", |app| super::pairing::cabinet_scene(app, "copy")),
            ("device-conflict", super::pairing::conflict_scene),
            ("device-offline", |app| super::pairing::recovery_scene(app, false)),
            ("device-recovered", |app| super::pairing::recovery_scene(app, true)),
            ("device-catalog", |app| {
                super::pairing::history_scene(app);
                if std::env::var_os("NEOISM_RUNE_OFFLINE").is_some() { app.preview_device_catalog(); }
            }),
            ("device-picker", |app| { super::pairing::history_scene(app); super::open_systems(app, false); }),
            #[cfg(debug_assertions)]
            ("linked-devices", App::linked_devices_scene),
            ("device-settings", |app| {
                super::pairing::history_scene(app);
                open_settings(app);
                app.settings.as_mut().unwrap().category = crate::settings::Category::Agent;
            }),
            #[cfg(debug_assertions)]
            ("unsync-preview", |app| {
                use crate::ui::modal::{Action, Modal};
                assert!(std::env::var_os("NEOISM_RUNE_OFFLINE").is_some());
                super::pairing::history_scene(app);
                open_settings(app);
                app.settings.as_mut().unwrap().category = crate::settings::Category::Devices;
                // The approval scene cannot modify data or invoke an installer.
                app.modal = Some(Modal::unsync(Action::Close, Action::Close));
            }),
            ("neo-wrap", neo_wrap),
            ("chat-emoji", |app| {
                fixture(app);
                app.ty.size = DEFAULT_FONT_SIZE;
                app.chat_chrome = Default::default();
                app.chat_chrome.chat_width_percent = Some(90);
                app.reload_wallpaper_from(Some(serde_json::json!({})));
                app.load_fixture("emoji", "Daily highlights", r#"[
                    {"id":"question","kind":"User","role":"User","text":"What needs attention today? 👀"},
                    {"id":"digest","kind":"Assistant","role":"Assistant","text":"🔴 **Security alert** — Review a new sign-in.\n\n🟠 **Model retirement** — Check the migration plan.\n\n🟡 **Storage usage** — Review the latest report.\n\n👩🏽‍💻 **Team update** — Design review at noon.\n\nWeather ☀️ · Favorites ❤️ · Ready ✅"}
                ]"#);
                let session = app.sessions.get_mut("emoji").unwrap();
                if std::env::var_os("NEOISM_PREVIEW_REGULAR").is_none() {
                    session.selection.get_or_insert_with(Default::default).agent = "neo".into();
                }
                session.streaming = std::env::var_os("NEOISM_PREVIEW_STREAMING").is_some();
                if let Ok(theme) = std::env::var("NEOISM_PREVIEW_NEO_THEME") { app.pal = crate::ui::theme::palette(&theme); }
                app.restore_composer_selection();
                app.tabs[app.active].draft.focused = false;
            }),
            ("neo-empty", |app| {
                fixture(app);
                app.load_fixture("preview-neo", "Neo", "[]");
                app.sessions.get_mut("preview-neo").unwrap().selection.get_or_insert_with(Default::default).agent = "neo".into();
            }),
            ("neo", |app| {
                app.ty.size = DEFAULT_FONT_SIZE;
                app.chat_chrome = Default::default();
                app.chat_chrome.chat_width_percent = Some(90);
                app.reload_wallpaper_from(Some(serde_json::json!({})));
                fixture(app);
                app.load_fixture("preview-neo", "Neo", r#"[
                    {"id":"q1","kind":"User","role":"User","author":"Parker","text":"Can you review the release notes while I finish onboarding?"},
                    {"id":"t1","kind":"Tool","role":"Assistant","tool":"neo_task","title":"Review the release notes","text":"task_id: preview-history-3"},
                    {"id":"a1","kind":"Assistant","role":"Assistant","text":"I started a separate review session. I’ll let you know what needs attention."},
                    {"id":"q2","kind":"User","role":"User","author":"Parker","text":"What should I put on the first screen?"},
                    {"id":"a2","kind":"Assistant","role":"Assistant","text":"Just **Open a workspace**. Let people try a real task before asking them to configure anything."},
                    {"id":"a3","kind":"Assistant","role":"Assistant","text":"The review is back. The notes are missing the new keyboard shortcut. Want me to add it?"},
                    {"id":"q3","kind":"User","role":"User","author":"Parker","text":"Yes, keep it short."},
                    {"id":"t2","kind":"Tool","role":"Assistant","tool":"neo_task","title":"Update release notes","text":"task_id: preview-history-3"},
                    {"id":"a4","kind":"Assistant","role":"Assistant","text":"Added one line under Shortcuts."}
                ]"#);
                app.sessions.get_mut("preview-neo").unwrap().selection.get_or_insert_with(Default::default).agent = "neo".into();
                if std::env::var_os("NEOISM_PREVIEW_PAIRED_STUDIO").is_some() {
                    let mut avatar = app.neo_lights.avatar();
                    if let Ok(id) = std::env::var("NEOISM_PREVIEW_CLAY") { avatar.look.clay = id.parse().ok(); }
                    app.neo_lights.set_paired(Some(avatar));
                    app.neo_lights.open = true;
                    if std::env::var_os("NEOISM_PREVIEW_FINISH").is_some() {
                        app.neo_lights.customizing = Some(crate::ui::neo::SHAPES[app.neo_lights.look.shape]);
                    }
                }
                app.restore_composer_selection();
                app.threads.retain(|t| t.session_id != "preview-neo");
                if std::env::var_os("NEOISM_PREVIEW_LINKED_BUILD").is_some() {
                    let id = "ses_d7042a2a6ffeXYRhHQpZx9QfOX";
                    let rows = &mut app.sessions.get_mut("preview-neo").unwrap().messages;
                    rows[7].title = "NeoTask".into();
                    rows[7].text = "Update release notes".into();
                    rows[7].detail = format!("task_id: {id}\nstatus: queued\nqueue: 1");
                    rows[7].status = "completed".into();
                    rows[8].text = "I queued that change in the Build session.".into();
                    app.chat_chrome.neo_placement = super::NeoPlacement::Footer;
                    app.apply_agent(neoism_protocol::agent::AgentServerMessage::CatalogActivity { session_id: id.into(), activity: "running".into(), neo_completed: false });
                }
                if let Ok(theme) = std::env::var("NEOISM_PREVIEW_NEO_THEME") {
                    app.pal = crate::ui::theme::palette(&theme);
                    let session = app.sessions.get_mut("preview-neo").unwrap();
                    session.messages[4].text = "Just **Open a workspace**. Try `⌘O` or see the [guide](https://example.org).".into();
                    session.messages[1].text = "task_id: preview-history-2".into();
                    app.note_activity("preview-history-2", "running", false);
                    app.note_activity("preview-history-3", "idle", true);
                }
                app.neo_lights.player.demo = std::env::var_os("NEOISM_PREVIEW_REACTIONS").is_some();
                if std::env::var_os("NEOISM_PREVIEW_WORKING").is_some() {
                    let session = app.sessions.get_mut("preview-neo").unwrap();
                    // The themed preview keeps the linked review and its reply together.
                    session.messages.truncate(if std::env::var_os("NEOISM_PREVIEW_NEO_THEME").is_some() { 3 } else { 7 });
                    session.streaming = true;
                } else if std::env::var_os("NEOISM_PREVIEW_STREAMING").is_some() {
                    app.sessions.get_mut("preview-neo").unwrap().streaming = true;
                }
                app.tabs[app.active].draft.focused = false;
                if std::env::var_os("NEOISM_PREVIEW_SIDEBAR").is_some() { open_history(app); }
                if std::env::var_os("NEOISM_PREVIEW_OUTBOX").is_some() {
                    app.server.link.current = Some(crate::servers::Selection { endpoint: "wss://preview.invalid/mobile-device/session".into(), auth_token: Some("fixture".into()), ..Default::default() });
                    app.submit_prompt("preview-neo", "Please send the summary.".into());
                    app.preview_delivery(&std::env::var("NEOISM_PREVIEW_OUTBOX").unwrap_or_default());
                }
            }),
            ("chrome-glass-light", |app| { fixture(app); open_history(app); app.pal = crate::ui::theme::palette("neoism_light"); app.chat_chrome.header = super::preferences::HeaderStyle::Theme; }),
            ("chrome-glass-dark", |app| { fixture(app); open_history(app); app.pal = crate::ui::theme::palette("neoism_dark"); app.chat_chrome.header = super::preferences::HeaderStyle::Theme; }),
            ("history-rail", |app| {
                fixture(app);
                open_history(app);
                let messages: Vec<_> = [
                    ("Where should onboarding start?", "Start with opening a workspace."),
                    ("What can we skip?", "Save optional setup for later."),
                    ("How do we handle returning users?", "Restore their last workspace."),
                    ("What about keyboard navigation?", "Focus the first action automatically."),
                    ("How do we test it?", "Try switching between two workspaces with the sidebar open."),
                ].into_iter().enumerate().flat_map(|(i, (text, answer))| [
                        serde_json::json!({"id":format!("q{i}"),"kind":"User","role":"User","text":text}),
                        serde_json::json!({"id":format!("a{i}"),"kind":"Assistant","role":"Assistant","text":answer}),
                    ]).collect();
                app.load_fixture("rail-preview", "Workspace onboarding", &serde_json::Value::Array(messages).to_string());
                app.chat_chrome.chat_width_percent = Some(100);
                app.question_hover = Some(("rail-preview".into(), 2));
            }),
            ("history-menu", |app| { fixture(app); open_history(app); app.open_chat_context("preview-history-3", [100.0, 280.0]); }),
            ("links", |app| { fixture(app); app.load_fixture("mobile-links", "Website links", r#"[{"id":"links","kind":"Assistant","role":"Assistant","text":"Open [Example](https://example.com) in the in-app browser."}]"#); }),
            ("short-bubble", |app| { fixture(app); app.load_fixture("short-bubble", "Short bubble", r#"[{"id":"u1","role":"User","kind":"User","text":"hi"}]"#); }),
            ("timeline-pdf", |app| { fixture(app); crate::agent::pdf::scene(app); }),
            ("assistant-gallery", |app| { fixture(app); crate::agent::gallery::scene(app); }),
            ("neo-gallery", |app| {
                fixture(app);
                crate::agent::gallery::scene(app);
                app.sessions.get_mut("assistant-gallery").unwrap().selection.get_or_insert_with(Default::default).agent = "neo".into();
                app.neo_lights.look.shape = 6;
                app.neo_lights.look.color = 6;
                app.neo_lights.look.shape_rgb = None;
            }),
            ("agent-messages", |app| {
                fixture(app);
                app.chat_chrome = DesktopChrome::default();
                app.chat_chrome.chat_width_percent = Some(100);
                app.set_content_tabs_visible(false);
                crate::agent::peer_message_scene(app);
            }),
            ("workflow-notices", |app| { fixture(app); crate::agent::workflow_notice_scene(app); }),
            ("timeline-inline-image", |app| {
                fixture(app);
                let source = concat!("## Screenshots\n\n### Town and woodland\n\n![Town preview](", env!("CARGO_MANIFEST_DIR"), "/assets/splash/neoism-wordmark.png)");
                for image in app.message_images("inline-image", source).values() { let _ = image.wait(); }
                app.load_fixture("inline-image", "Screenshots", &serde_json::json!([{
                    "id": "inline-image", "role": "Assistant", "kind": "Assistant", "text": source,
                }]).to_string());
            }),
            ("settings-models", |app| {
                context_fixture(app);
                open_settings(app);
                app.settings.as_mut().unwrap().category = crate::settings::Category::Agent;
                app.update_default_model(Some("openai/gpt-6.1-sol"));
                app.open_selection(crate::agent::slash::Kind::Model);
            }),
            ("model-preferences", |app| {
                context_fixture(app);
                open_settings(app);
                app.settings.as_mut().unwrap().category = crate::settings::Category::Agent;
                app.update_default_model(Some("openai/gpt-6.1-sol"));
            }),
            ("mcp-icons", |app| {
                fixture(app);
                app.open_mcp();
                app.apply_agent(neoism_protocol::agent::AgentServerMessage::McpCatalog {
                    directory: None,
                    status: serde_json::from_str(include_str!("../../../fixtures/mcp-catalog.json")).unwrap(),
                });
            }),
            ("mcp-timeline", |app| {
                app.load_fixture("mcp-art", "MCP", include_str!("../../../fixtures/mcp-timeline.json"));
            }),
            ("mcp-loading", |app| { fixture(app); app.open_mcp(); }),
            ("mcp-oauth-init", |app| {
                fixture(app);
                app.open_mcp();
                app.apply_agent(neoism_protocol::agent::AgentServerMessage::McpCatalog {
                    directory: None,
                    status: serde_json::json!({"supabase": {"status": "needs_auth", "enabled": true, "oauthCapable": true, "configWritable": false}}),
                });
                let mut tx = Default::default();
                app.accept_picker_row(Some(0), &mut tx); // Supabase
                app.accept_picker_row(Some(0), &mut tx); // Connect with OAuth
            }),
            ("connect-loading", |app| { fixture(app); app.open_connect(); }),
            ("connect-providers", |app| {
                fixture(app);
                app.connect_from_model_card();
                app.apply_agent(neoism_protocol::agent::AgentServerMessage::ConnectProviderCatalog {
                    request_id: None, auth: serde_json::json!({
                        "openai":[{"type":"oauth","label":"ChatGPT"},{"type":"api"}],
                        "anthropic":[{"type":"api"}], "google":[{"type":"api"}], "openrouter":[{"type":"api"}]
                    }),
                    providers: serde_json::json!({"connected":["openai"], "all":[
                        {"id":"openai","name":"OpenAI"}, {"id":"anthropic","name":"Anthropic"},
                        {"id":"google","name":"Google"}, {"id":"openrouter","name":"OpenRouter"}
                    ]}),
                });
            }),
            ("models", |app| {
                use neoism_protocol::agent::{AgentServerMessage, ModelInfo, ProviderInfo};
                fixture(app);
                app.load_fixture("mobile-preview", "Models", "[]");
                app.apply_agent(AgentServerMessage::ProviderCatalog {
                    providers: vec![ProviderInfo { id: "anthropic".into(), name: "Anthropic".into(), models: [
                        ("claude-haiku-4-5", "Claude Haiku 4.5"), ("claude-opus-4-6", "Claude Opus 4.6"),
                        ("claude-sonnet-5", "Claude Sonnet 5"),
                    ].into_iter().map(|(id, name)| ModelInfo { id: id.into(), name: name.into(), context_limit: None }).collect() }],
                    catalog_status: None, request_id: None,
                });
                app.update_default_model(Some("anthropic/claude-opus-4-6"));
                // Exercise Neo's inherited effort instead of preselecting the slider.
                app.composer.defaults.thinking = "high".into();
                app.apply_agent(AgentServerMessage::ProviderState {
                    session_id: "mobile-preview".into(), authoritative: true, provider_id: Some("anthropic".into()),
                    model: Some("claude-sonnet-5".into()), connection_id: None, agent: Some("neo".into()), thinking: None, context_limit: None,
                });
                app.open_selection(crate::agent::slash::Kind::Model);
            }),
            ("systems", |app| { fixture(app); open_history(app); preview_system(app); }),
            ("think-gpt63", |app| {
                fixture(app);
                app.load_fixture("gpt63-preview", "GPT-6.3 Astra reasoning", "[]");
                app.composer.selection.model = "openai/gpt-6.3-astra".into();
                app.composer.selection.thinking = "max".into();
                app.sync_chips();
                app.open_selection(crate::agent::slash::Kind::Thinking);
            }),
            ("crafting", |app| {
                fixture(app);
                app.apply_agent(neoism_protocol::agent::AgentServerMessage::CatalogActivity { neo_completed: false, session_id: "mobile-preview".into(), activity: "running".into() });
            }),
        ],
        ..AppSpec::new("Neoism", WINDOW_SIZE, init, root)
    };
    let app = rune::App::new(spec);
    #[cfg(target_os = "macos")]
    let app = if crate::glass_selection::header_supported() {
        app.compositor(crate::glass_selection::Compositor::default())
    } else { app };
    #[cfg(target_os = "windows")]
    let app = app.titlebar(rune::Titlebar::new(30.0));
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
}

pub(crate) fn init() -> App {
    let directory = std::env::current_dir().map(|path| path.display().to_string()).unwrap_or_default();
    init_at(directory)
}

pub(crate) fn init_at(directory: String) -> App {
    let mut app = App::surface_with_chrome(directory, DesktopChrome::load());
    app.configure_devices(&crate::config::read());
    app.glass_selection_policy.0 = crate::glass_selection::header_supported()
        && app.cursor.liquid_glass && crate::glass_selection::transparency_allowed();
    if !cfg!(target_os = "ios") {
        let name = crate::startup::hostname();
        let short_name = name.split('.').next().filter(|name| !name.is_empty());
        app.mobile_pairing.local_name = Some(short_name.unwrap_or("This computer").to_owned());
        app.set_content_tabs_visible(app.chat_chrome.content_tabs);
    }
    if !app.uses_shared_desktop_settings() {
        app.load_mobile_background();
        let local = crate::config::read();
        if let Some(theme) = local["mobile"]["theme"].as_str() { app.select_theme(theme); }
        app.ty.size = local["mobile"]["font-size"].as_f64().map(|n| n as f32)
            .filter(|size| (8.0..=40.0).contains(size))
            .unwrap_or(DEFAULT_FONT_SIZE);
        app.ty.weight = 450.0;
    }
    app.window = [WINDOW_SIZE.0, WINDOW_SIZE.1];
    app.focused_view = true;
    app.conv_all = true;
    app.tabs[0].draft.focused = false;
    app
}

fn lsp_completion_fixture(app: &mut App) {
    use crate::editor;
    app.open_file("src/demo.rs", None);
    app.apply_opened_file("src/demo.rs", b"fn main() {\n    let mut items = Vec::new();\n    items.pu\n    println!(\"{}\", items.len());\n}\n");
    app.apply_editor_reply(serde_json::json!({"LspSnapshot": {"surface_id": "rune-editor:src/demo.rs", "filetype": "rust",
        "servers": [{"name": "rust-analyzer", "binary": "rust-analyzer", "filetype": "rust", "state": "active"}]}}));
    let diag = |severity: &str, line: u32, col: u32, end: u32, message: &str| serde_json::json!({
        "severity": severity, "message": message, "source": "rust-analyzer", "line": line, "col": col, "end_line": line, "end_col": end, "lnum": line + 1});
    app.apply_editor_reply(serde_json::json!({"Diagnostics": {"surface_id": "rune-editor:src/demo.rs", "items": [
        diag("Warn", 1, 12, 17, "variable does not need to be mutable"),
        diag("Error", 2, 10, 12, "no field `pu` on type `Vec<_>`"),
    ]}}));
    if let Some(b) = app.active_buffer_mut() {
        b.doc.mode = editor::document::Mode::Insert;
        b.doc.set_cursor(editor::vim::Pos { line: 2, col: 12 });
        b.lsp.completion = Some(editor::lsp::Completion { seq: 9, line: 2, start: 10, items: Vec::new(), selected: 0 });
    }
    let item = |label: &str, kind: &str, detail: &str| serde_json::json!({"label": label, "kind": kind, "detail": detail, "insert_text": label});
    app.apply_editor_reply(serde_json::json!({"LspCompletions": {"surface_id": "rune-editor:src/demo.rs", "seq": 9, "items": [
        item("push", "method", "fn(&mut self, T)"), item("push_within_capacity", "method", "fn(&mut self, T) -> Result"),
        item("pop", "method", "fn(&mut self) -> Option<T>"), item("capacity", "method", "fn(&self) -> usize"),
        item("PUBLIC", "constant", "usize"),
    ]}}));
}

fn context_fixture(app: &mut App) {
    fixture(app);
    app.load_fixture("mobile-context", "Context preview", r#"[
        {"id":"prompt","kind":"User","role":"User","text":"What should I tackle next?"},
        {"id":"answer","kind":"Assistant","role":"Assistant","text":"Start with the smallest change you can test.","usage":{"input":14200,"output":300,"total":14500,"context_limit":200000}}
    ]"#);
    use neoism_protocol::agent::{AgentServerMessage, ModelInfo, ProviderInfo};
    app.apply_agent(AgentServerMessage::ProviderCatalog { providers: vec![ProviderInfo {
        id: "openai".into(), name: "OpenAI".into(), models: vec![ModelInfo {
            id: "gpt-6.1-sol".into(), name: "GPT-6.1 Sol".into(), context_limit: Some(200000),
        }],
    }], catalog_status: None, request_id: None });
    app.composer.selection.model = "openai/gpt-6.1-sol".into();
    app.tabs[app.active].draft.focused = false;
}

fn management_tabs(app: &mut App, skills: bool) {
    app.editor_vi = true;
    super::skills::edit_scene(app);
    let skill = app.active_tab().id;
    while app.tabs.len() > 2 { app.close_tab_now(0); }
    crate::workflows::scene(app);
    crate::workflows::edit_scene(app);
    if skills { app.select_tab(skill); }
}

fn automations(app: &mut App) {
    fixture(app);
    open_history(app);
    app.chat_chrome.show_automations = true;
    crate::workflows::scene(app);
}

pub(super) fn neo_wrap(app: &mut App) {
    fixture(app);
    app.ty.size = DEFAULT_FONT_SIZE;
    app.chat_chrome = Default::default();
    app.chat_chrome.chat_width_percent = Some(90);
    app.reload_wallpaper_from(Some(serde_json::json!({})));
    app.load_fixture("wrap", "Neo", r#"[
        {"id":"a1","kind":"Assistant","role":"Assistant","text":"The agent is testing the busiest part of the game. I asked it to measure frame times before changing anything, so we can tell which fixes actually help."},
        {"id":"u1","kind":"User","role":"User","text":"yes keep pushing that agent to do whats best to optimize the game"},
        {"id":"a2","kind":"Assistant","role":"Assistant","text":"I’ll keep the agent focused on smoother gameplay. It can compare each change against the same scene and check that the visuals still look right."},
        {"id":"u2","kind":"User","role":"User","text":"Thanks"}
    ]"#);
    app.sessions.get_mut("wrap").unwrap().selection.get_or_insert_with(Default::default).agent = "neo".into();
    app.restore_composer_selection();
    app.tabs[app.active].draft.focused = false;
}

fn queued(app: &mut App, neo: bool) {
    use neoism_protocol::agent::AgentServerMessage as M;
    let id = "mobile-preview";
    if neo {
        app.load_fixture(id, "Neo", r#"[{"id":"prompt","kind":"User","role":"User","text":"How could we make onboarding feel lighter?"}]"#);
        app.sessions.get_mut(id).unwrap().selection.get_or_insert_with(Default::default).agent = "neo".into();
    } else {
        fixture(app);
    }
    app.apply_agent(M::CatalogActivity { neo_completed: false, session_id: id.into(), activity: "running".into() });
    app.apply_agent(M::QueueUpdate { session_id: id.into(), count: 2, preview: None, started_at: None });
}

pub(super) fn minister_chat(app: &mut App, streaming: bool) {
    use neoism_protocol::agent::{AgentServerMessage, CabinetCatalog, CabinetEntry, Minister};
    app.cwd = "/projects/studio".into();
    app.load_fixture("preview-piper", "Build verification", r#"[
        {"id":"q1","kind":"User","role":"User","text":"Which targets passed?"},
        {"id":"tool1","kind":"Tool","role":"Assistant","tool":"bash","title":"Check build results","status":"completed","text":"2 passed"},
        {"id":"a1","kind":"Assistant","role":"Assistant","text":"Both targets passed.\n\n| Target | Checks | Result |\n|---|---:|---|\n| Desktop | 18 | Passed |\n| iOS | 12 | Passed |"},
        {"id":"q2","kind":"User","role":"User","text":"How do I run the sidebar checks?"},
        {"id":"a2","kind":"Assistant","role":"Assistant","text":"From the app directory, run:\n\n```sh\ncargo test sidebar\n```"}
    ]"#);
    app.sessions.get_mut("preview-piper").unwrap().streaming = streaming;
    app.apply_agent(AgentServerMessage::Cabinet(CabinetCatalog { governors: vec![], enabled: true, items: vec![CabinetEntry {
        office_id: None,
        session_id: "preview-piper".into(), directory: app.cwd.clone(),
        minister: Minister { name: "Piper".into(), avatar: 5, responsibility: "Verify builds".into() },
    }] }));
}

pub(super) fn fixture(app: &mut App) {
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
        {"id":"prompt","kind":"User","role":"User","author":"Parker","text":"How could we make onboarding feel lighter?"},
        {"id":"answer","kind":"Assistant","role":"Assistant","text":"Start with one action: **open a workspace**. Show the rest when it is useful.\n\n- Keep the first screen quiet.\n- Explain what the agent can do in context.\n- Make every setup step skippable."}
    ]"#);
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_millis() as u64;
    for (index, thread) in app.threads.iter_mut().enumerate() {
        thread.updated_at = now.saturating_sub((index as u64 + 1) * 3_600_000);
    }
    app.threads.iter_mut().find(|thread| thread.session_id == "preview-history-3").unwrap().pinned = true;
    app.tabs[app.active].draft.focused = false;
}