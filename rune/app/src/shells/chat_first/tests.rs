//! Integration tests for chat-first navigation and gestures.

use super::{launch::fixture, new_chat_tab, open_history, view::root};
use crate::app::{App, Focus};
use crate::tabs::TabKind;
use crate::ui::theme::rgb;

#[path = "phone_neo_tests.rs"]
mod phone_neo;

#[path = "send_tests.rs"]
mod send;
mod image_tables;
mod modal_bounds;

#[test]
fn cabinet_is_not_a_setting_even_on_an_authorized_host() {
    use neoism_protocol::agent::{AgentServerMessage, CabinetCatalog};
    let mut app = App::new_surface("/example".into());
    app.apply_agent(AgentServerMessage::Cabinet(CabinetCatalog { enabled: true, items: vec![], governors: vec![] }));
    app.window = [1120.0, 740.0];
    let mut rt = chat_runtime(app, (1120.0, 740.0));
    rt.on_key = Some(super::navigation::on_key);
    rt.frame(0.0);
    rt.key(rune::KeyEvent { key: rune::Key::Text("p".into()), mods: rune::Mods { alt: true, ..Default::default() } });
    rt.frame(1.0 / 60.0);
    rt.key(rune::KeyEvent { key: rune::Key::Text("settings".into()), mods: Default::default() });
    rt.key(rune::KeyEvent { key: rune::Key::Enter, mods: Default::default() });
    for _ in 0..12 { rt.frame(1.0 / 60.0); }
    assert!(rt.find("show-home").is_some() && rt.find("show-fps").is_some());
    assert!(rt.find("cabinet").is_none());
    for query in ["agents", "models", "provider"] {
        rt.update(|app, _| app.settings.as_mut().unwrap().category_search = rune::TextEdit::new(query));
        rt.frame(1.0 / 60.0);
        assert!(rt.find("mobile-settings-models").is_some(), "{query}");
        assert!(rt.find("mobile-settings-system").is_none(), "{query}");
    }
    let (x, y) = rt.find("mobile-settings-models").unwrap();
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(1.0 / 60.0);
    assert!(rt.find("settings-default-model").is_some());
    assert!(rt.find("settings-model-providers").is_some());
    assert!(rt.find("cabinet").is_none());
    for query in ["cabinet", "minister", "governor", "delegation"] {
        rt.update(|app, _| app.settings.as_mut().unwrap().category_search = rune::TextEdit::new(query));
        for _ in 0..24 { rt.frame(1.0 / 60.0); }
        assert!(rt.find("mobile-settings-models").is_none(), "{query}");
        assert!(rt.elements().iter().any(|e| e.text.as_deref() == Some("No matching settings")), "{query}");
    }
}

fn chat_runtime(app: App, size: (f32, f32)) -> rune::Runtime<App> {
    let text = rune::text::TextSystem::new(crate::FONTS, (crate::ui::fonts::CHAT_SLOT, crate::ui::fonts::MONO));
    rune::Runtime::with_text(app, root, size, rune::Env::default(), text)
}

#[test]
fn minister_profile_preserves_workspace() {
    use crate::app::Sidebar::{Conversations, Files};
    for side in [Some(Conversations), Some(Files), None] {
        let mut app = App::new_surface(String::new());
        super::launch::minister_chat(&mut app, false);
        for i in 0..40 {
            let mut thread = app.threads[0].clone();
            thread.session_id = format!("other-{i}");
            thread.title = format!("Build {i}");
            app.threads.push(thread);
        }
        app.sidebar = side;
        app.sidebar_widths.insert("chat-shell", 314.0);
        app.conv_query = rune::TextEdit::new("Build");
        app.tree.query = rune::TextEdit::new("src");
        let tab = app.active_tab().id;
        let mut rt = chat_runtime(app, (1120.0, 800.0));
        rt.on_key = Some(super::navigation::on_key);
        let settle = |rt: &mut rune::Runtime<App>| { for _ in 0..15 { rt.frame(0.016); } };
        settle(&mut rt);
        if side == Some(Conversations) {
            rt.update(|a, tx| tx.scroll_to_instant(a.conversation_list_key(), 0.0, 120.0));
            settle(&mut rt);
            assert!(rt.state.conv_follow.scroll.get().0 > 0.0);
        }
        let scroll = rt.state.conv_follow.scroll.get().0;
        let check = |rt: &rune::Runtime<App>, open| {
            assert_eq!(rt.state.active_tab().id, tab);
            assert_eq!(rt.state.sidebar, side);
            assert_eq!(rt.state.sidebar_widths["chat-shell"], 314.0);
            assert_eq!(rt.state.conv_query.text, "Build");
            assert_eq!(rt.state.tree.query.text, "src");
            assert_eq!(rt.state.conv_follow.scroll.get().0, scroll);
            for (key, panel) in [("mobile-chat-sidebar", Conversations), ("file-tree", Files)] {
                assert_eq!(rt.find(key).is_some(), side == Some(panel));
                if side == Some(panel) { assert_eq!(rt.presented(key).unwrap().0[2], 314.0); }
            }
            assert_eq!(rt.state.minister_studio().is_some(), open);
            assert_eq!(rt.find("minister-name").is_some(), open);
        };
        check(&rt, false);
        for key in ["minister-profile", "Escape", "neo-close"] {
            for (action, open) in [("minister-profile", true), (key, false)] {
                if action == "Escape" { rt.key(rune::Key::Escape.into()); } else {
                    let (x,y) = rt.find(action).unwrap();
                    rt.pointer_move(x,y);
                    rt.pointer_down(x,y);
                    rt.pointer_up(x,y);
                }
                settle(&mut rt);
                check(&rt, open);
            }
        }
    }
}

#[test]
fn minister_profile_menu_keeps_selected_chat_and_yields_compact_drawer() {
    for width in [1120.0, 320.0] {
        let mut app = App::new_surface(String::new());
        super::launch::minister_chat(&mut app, false);
        app.load_fixture("other", "Other chat", "[]");
        app.open_conversation("other");
        open_history(&mut app);
        let tab = app.active_tab().id;
        let mut rt = chat_runtime(app, (width, 844.0));
        rt.frame(0.016);
        rt.update(|a,_| a.open_chat_context("preview-piper", [10.0, 100.0]));
        for key in ["context-row:2", "neo-close"] {
            for _ in 0..15 { rt.frame(0.016); }
            let (x,y) = rt.find(key).unwrap();
            rt.pointer_move(x,y);
            rt.pointer_down(x,y);
            rt.pointer_up(x,y);
            for _ in 0..15 { rt.frame(0.016); }
            assert_eq!(rt.state.active_tab().id, tab);
            assert_eq!(rt.state.active_session().as_deref(), Some("other"));
            assert_eq!(rt.state.sidebar, (width > 640.0).then_some(crate::app::Sidebar::Conversations));
            assert_eq!(rt.find("minister-name").is_some(), key != "neo-close");
        }
    }
}

fn cabinet_renderer() -> impl FnMut(&mut rune::Runtime<App>, &str) {
    use rune::render::{Gpu, Offscreen, Renderer, OFFSCREEN_FORMAT, write_png};
    let mut output = std::env::var_os("RUNE_CABINET_CAPTURE").map(|dir| {
        let gpu = Gpu::headless();
        let target = Offscreen::with_format(&gpu.device, 1280, 900, OFFSCREEN_FORMAT);
        let renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
        (std::path::PathBuf::from(dir), gpu, target, renderer)
    });
    move |rt, name| {
        let Some((dir, gpu, target, renderer)) = &mut output else { return };
        renderer.prepare(&gpu.device, &gpu.queue, &mut rt.text.atlas, &rt.instances, (1280, 900));
        renderer.upload_images(&gpu.device, &gpu.queue, &mut rt.images);
        let mut enc = gpu.device.create_command_encoder(&Default::default());
        renderer.draw(&mut enc, &target.view, [0., 0., 0., 1.]);
        target.copy(&mut enc);
        renderer.submit(&gpu.queue, enc);
        write_png(&dir.join(name), 1280, 900, &target.read(&gpu.device)).unwrap();
    }
}

#[test]
fn paired_cabinet_refresh_is_read_only_and_never_reports_a_failed_save() {
    use neoism_protocol::agent::{AgentServerMessage as M, CabinetCatalog, CabinetEntry, CabinetFailure, Minister};
    let mut capture = cabinet_renderer();
    let catalog = CabinetCatalog { enabled: true, items: vec![], governors: vec![CabinetEntry {
        session_id: "build".into(), directory: "/projects/studio".into(),
        minister: Minister { name: "Governor of studio".into(), avatar: 5, responsibility: "Check releases".into() },
    }] };
    for (endpoint, size) in [(crate::device_pair::WORKSPACE, (1280., 900.)), (crate::device_pair::SESSION, (390., 844.))] {
        let mut app = App::new_surface("/projects/studio".into());
        let (daemon, _requests) = crate::daemon::Daemon::capture_requests();
        app.daemon = Some(daemon);
        app.server.link.current = Some(crate::servers::Selection {
            name: "Studio Desktop".into(), endpoint: format!("wss://studio.invalid{endpoint}"), ..Default::default()
        });
        app.connection = crate::app::Connection::Connected;
        app.workspace_ready = true;
        app.load_fixture("build", "Check releases", "[]");
        new_chat_tab(&mut app);
        app.tabs[app.active].draft.replace_text("Unsent draft");
        open_history(&mut app);
        let mut rt = chat_runtime(app, size);
        let settle = |rt: &mut rune::Runtime<App>| { for _ in 0..30 { rt.frame(0.016); } };
        for failure in [M::CabinetError(CabinetFailure::Unauthorized), M::CabinetUpdateFailed] {
            rt.update(|a,_| { a.apply_agent(failure); });
            settle(&mut rt);
            if size.0 == 1280. { capture(&mut rt, "paired-refresh.png"); }
            assert!(rt.state.modal.is_none(), "a background snapshot is not an edit");
            assert!(!rt.state.cabinet_available());
            assert!(rt.find("thread:build").is_some());
            assert!(rt.find("minister-avatar:build").is_none());
            rt.update(|a,_| { a.apply_agent(M::Cabinet(catalog.clone())); });
            settle(&mut rt);
            assert!(rt.find("minister-avatar:build").is_some());
            assert!(!rt.state.can_manage_cabinet());
            assert!(rt.state.modal.is_none());
            assert_eq!(rt.state.active_tab().draft.text, "Unsent draft");
            if size.0 == 1280. { capture(&mut rt, "paired-restored.png"); }
        }
    }
}

#[test]
fn cabinet_fresh_and_upgraded_governor_visibility() {
    let mut capture_cabinet = cabinet_renderer();
    use neoism_protocol::agent::{AgentServerMessage as M, CabinetCatalog, CabinetEntry, Minister};
    let mut app = App::new_surface("/projects/studio".into());
    app.load_fixture("build", "Check releases", "[]");
    app.threads[0].agent = Some("build".into());
    open_history(&mut app);
    let mut rt = chat_runtime(app, (1280., 900.));
    let settle = |rt: &mut rune::Runtime<App>| { for _ in 0..30 { rt.frame(0.016); } };
    settle(&mut rt);
    assert!(!rt.state.can_promote("build"));
    let mut catalog = CabinetCatalog { enabled: true, items: vec![], governors: vec![] };
    rt.update(|a, _| { a.apply_agent(M::Cabinet(catalog.clone())); });
    settle(&mut rt);
    let (x,y) = rt.find("thread:build").unwrap();
    rt.secondary_down(x,y); rt.secondary_up(x,y);
    settle(&mut rt);
    for label in ["Appoint Minister", "Appoint Governor"] {
        assert!(rt.elements().iter().any(|e| e.text.as_deref() == Some(label)));
    }
    capture_cabinet(&mut rt, "menu.png");
    let (x,y) = rt.find("context-row:3").unwrap();
    rt.pointer_down(x,y); rt.pointer_up(x,y);
    settle(&mut rt);
    assert!(rt.find("minister-save").is_some());
    assert!(rt.elements().iter().any(|e| e.text.as_deref() == Some("Appoint Governor")));
    rt.update(|a,_| a.close_minister_studio());
    // A pre-Governor snapshot can still carry the old unavailable flag. Only
    // the host's refreshed, authorized snapshot should surface the saved chat.
    let mut previous: CabinetCatalog = serde_json::from_value(serde_json::json!({
        "enabled": false, "items": [{ "session_id": "build", "directory": "/projects/studio",
            "minister": { "name": "Piper", "avatar": 12, "responsibility": "Release checks" } }]
    })).unwrap();
    for available in [false, true] {
        previous.enabled = available;
        rt.update(|a, _| { a.apply_agent(M::Cabinet(previous.clone())); });
        settle(&mut rt);
        assert_eq!(rt.elements().iter().any(|e| !e.exiting && e.text.as_deref() == Some("Piper")), available);
        assert_eq!(rt.find("minister-avatar:build").is_some(), available);
    }
    catalog.governors.push(CabinetEntry { session_id: "build".into(), directory: "/projects/studio".into(),
        minister: Minister { name: "Rowan".into(), avatar: 5, responsibility: "Review releases".into() } });
    for (available, directory, visible) in [(false, "/projects/studio", false), (true, "/projects/studio", true),
        (true, "/projects/studio/sub", false)] {
        catalog.enabled = available;
        catalog.governors[0].directory = directory.into();
        rt.update(|a, _| { a.apply_agent(M::Cabinet(catalog.clone())); });
        settle(&mut rt);
        assert_eq!(rt.find("minister-avatar:build").is_some(), visible);
        assert_eq!(rt.elements().iter().any(|e| !e.exiting && e.text.as_deref() == Some("Rowan")), visible);
        assert_eq!(rt.elements().iter().any(|e| !e.exiting && e.text.as_deref() == Some("Check releases")), !visible);
        if available { capture_cabinet(&mut rt, if visible { "governor.png" } else { "other-directory.png" }); }
    }
}

#[test]
fn two_governors_share_a_project_not_a_profile() {
    let mut capture_cabinet = cabinet_renderer();
    use neoism_protocol::agent::{AgentClientMessage, AgentServerMessage as M, CabinetEntry};
    let mut app = App::new_surface("/projects/studio".into());
    app.images = Some(rune::ImageCache::new(std::sync::Arc::new(|| {})));
    app.load_fixture("release", "Review releases", "[]");
    app.threads[0].agent = Some("build".into());
    super::launch::minister_chat(&mut app, false);
    let mut catalog = app.catalog.cabinet.clone();
    let original = catalog.items.remove(0);
    catalog.governors.push(original.clone());
    app.apply_agent(M::Cabinet(catalog.clone()));
    open_history(&mut app);
    let mut rt = chat_runtime(app, (1280., 900.));
    let settle = |rt: &mut rune::Runtime<App>| { for _ in 0..30 { rt.frame(0.016); } };
    let press = |rt: &mut rune::Runtime<App>, key: &str| {
        let (x,y) = rt.find(key).unwrap_or_else(|| panic!("missing {key}"));
        rt.pointer_move(x,y); rt.pointer_down(x,y); rt.pointer_up(x,y);
        settle(rt);
    };
    let menu = |rt: &mut rune::Runtime<App>| {
        let (x,y) = rt.find("thread:release").unwrap();
        rt.secondary_down(x,y); rt.secondary_up(x,y);
        settle(rt);
    };
    let writes = |a: &App| a.agent_sent.borrow().iter().filter_map(|s| match serde_json::from_str(s).ok()? {
        AgentClientMessage::SetGovernor { session_id, directory, governor } => {
            assert_eq!((&*session_id, &*directory), ("release", "/projects/studio"));
            Some(governor)
        }
        _ => None,
    }).collect::<Vec<_>>();
    settle(&mut rt);
    menu(&mut rt);
    for label in ["Appoint Minister", "Appoint Governor"] {
        assert!(rt.elements().iter().any(|e| e.text.as_deref() == Some(label)));
    }
    capture_cabinet(&mut rt, "second-menu.png");
    press(&mut rt, "context-row:3");
    rt.update(|a,_| {
        let d = a.minister_draft.as_mut().unwrap();
        d.name.replace_text("Rowan");
        d.avatar = 12;
    });
    settle(&mut rt);
    assert!(writes(&rt.state).is_empty());
    capture_cabinet(&mut rt, "appoint.png");
    press(&mut rt, "minister-save");
    assert!(rt.state.cabinet_profile("release").is_none());
    let mut second = writes(&rt.state)[0].clone().unwrap();
    assert_eq!(second.name, "Rowan");
    catalog.governors.push(CabinetEntry { directory: original.directory.clone(), session_id: "release".into(), minister: second.clone() });
    let acknowledge = |rt: &mut rune::Runtime<App>, snapshot: &neoism_protocol::agent::CabinetCatalog| {
        let saved = serde_json::to_vec(snapshot).unwrap();
        rt.update(|a,_| { a.apply_agent(M::Cabinet(serde_json::from_slice(&saved).unwrap())); });
        settle(rt);
        assert_eq!(rt.state.cabinet_profile("preview-piper"), Some(&original.minister));
        assert_eq!(rt.state.active_session().as_deref(), Some("preview-piper"));
    };
    acknowledge(&mut rt, &catalog);
    assert!(!rt.state.minister_studio().unwrap().appointing());
    press(&mut rt, "neo-close");
    for id in ["release", "preview-piper"] { assert!(rt.find(&format!("minister-avatar:{id}")).is_some()); }
    let (x,y) = rt.find("minister-reply:a2").unwrap();
    rt.pointer_move(x,y);
    settle(&mut rt);
    assert!(rt.find("minister-tip:a2").is_some());
    capture_cabinet(&mut rt, "two-governors.png");
    menu(&mut rt);
    press(&mut rt, "context-row:2");
    rt.update(|a,_| {
        let d = a.minister_draft.as_mut().unwrap();
        d.name.replace_text("Maple");
        d.responsibility.replace_text("Review desktop releases");
    });
    settle(&mut rt);
    capture_cabinet(&mut rt, "edit.png");
    press(&mut rt, "minister-name-save");
    second.name = "Maple".into();
    assert_eq!(writes(&rt.state)[1].as_ref(), Some(&second));
    catalog.governors[1].minister = second.clone();
    acknowledge(&mut rt, &catalog);
    press(&mut rt, "minister-responsibility-save");
    second.responsibility = "Review desktop releases".into();
    assert_eq!(writes(&rt.state)[2].as_ref(), Some(&second));
    catalog.governors[1].minister = second.clone();
    acknowledge(&mut rt, &catalog);
    press(&mut rt, "neo-close");
    menu(&mut rt);
    press(&mut rt, "context-row:3");
    rt.update(|a,_| a.accept_prompt());
    assert_eq!(writes(&rt.state)[3], None);
    assert_eq!(rt.state.cabinet_profile("release"), Some(&second));
    catalog.governors.pop();
    acknowledge(&mut rt, &catalog);
    assert!(rt.state.can_promote("release") && rt.find("minister-avatar:release").is_none());
    capture_cabinet(&mut rt, "removed.png");
}

#[test]
fn minister_context_appointment_persists_while_editing_another_chat() {
    use neoism_protocol::agent::{AgentClientMessage, AgentServerMessage, CabinetEntry};
    let mut app = App::new_surface("/projects/studio".into());
    app.load_fixture("build", "Check releases", "[]");
    app.threads[0].agent = Some("build".into());
    super::launch::minister_chat(&mut app, false);
    open_history(&mut app);
    let mut rt = chat_runtime(app, (1280., 900.));
    let settle = |rt: &mut rune::Runtime<App>| { for _ in 0..20 { rt.frame(0.016); } };
    let press = |rt: &mut rune::Runtime<App>, key: &str| {
        let (x,y) = rt.find(key).unwrap_or_else(|| panic!("missing {key}"));
        rt.pointer_move(x,y);
        rt.pointer_down(x,y);
        rt.pointer_up(x,y);
        settle(rt);
    };
    let writes = |app: &App| app.agent_sent.borrow().iter().filter_map(|raw| match serde_json::from_str(raw).ok()? {
        AgentClientMessage::SetMinister { session_id, directory, minister: Some(minister) } => {
            assert_eq!((&*session_id, &*directory), ("build", "/projects/studio"));
            Some(CabinetEntry { session_id, directory, minister })
        }
        _ => None,
    }).collect::<Vec<_>>();
    settle(&mut rt);
    let (x,y) = rt.find("thread:build").unwrap();
    rt.secondary_down(x,y); rt.secondary_up(x,y);
    settle(&mut rt);
    assert!(writes(&rt.state).is_empty());
    assert!(rt.elements().iter().any(|e| e.text.as_deref() == Some("Appoint Minister")));
    press(&mut rt, "context-row:2");
    press(&mut rt, "minister-cancel");
    assert!(writes(&rt.state).is_empty());
    rt.secondary_down(x,y); rt.secondary_up(x,y);
    settle(&mut rt);
    press(&mut rt, "context-row:2");
    press(&mut rt, "minister-name");
    let replace = |rt: &mut rune::Runtime<App>, value: &str| {
        rt.key(rune::KeyEvent { key: rune::Key::Command('a'), mods: rune::Mods { ctrl: !cfg!(target_os = "macos"), cmd: true, ..Default::default() } });
        rt.key(rune::Key::Text(value.into()).into());
        settle(rt);
    };
    replace(&mut rt, "Minister of NPCs'");
    press(&mut rt, "minister-responsibility");
    replace(&mut rt, "Making all NPCs' in the Land of Oo");
    rt.update(|a,_| a.minister_draft.as_mut().unwrap().avatar = 2); // Steak
    assert!(writes(&rt.state).is_empty());
    press(&mut rt, "minister-save");
    press(&mut rt, "minister-save");
    assert_eq!(writes(&rt.state).len(), 1);
    assert!(rt.find("minister-avatar:build").is_none());
    rt.update(|a,_| { a.apply_agent(AgentServerMessage::CabinetRejected {
        session_id: "build".into(), directory: "/projects/studio".into(),
        reason: neoism_protocol::agent::CabinetRejection::Owner,
    }); });
    settle(&mut rt);
    cabinet_renderer()(&mut rt, "minister-rejected.png");
    assert!(rt.elements().iter().any(|e| e.text.as_deref().is_some_and(|t| t.contains("verify ownership"))));
    assert_eq!(rt.state.minister_studio().unwrap().value(), writes(&rt.state)[0].minister);
    press(&mut rt, "minister-retry");
    assert_eq!(writes(&rt.state).len(), 2);
    rt.update(|a,tx| { assert!(a.poll_minister_saves(tx, std::time::Instant::now() + std::time::Duration::from_secs(30))); });
    settle(&mut rt);
    press(&mut rt, "minister-retry");
    assert_eq!(writes(&rt.state).len(), 3);
    let mut catalog = rt.state.catalog.cabinet.clone();
    rt.update(|a,_| { a.apply_agent(AgentServerMessage::Cabinet(catalog.clone())); });
    press(&mut rt, "minister-responsibility");
    replace(&mut rt, "Verify releases");
    assert_eq!(writes(&rt.state).len(), 3);
    let first = writes(&rt.state).remove(0);
    assert_eq!(first.minister.name, "Minister of NPCs'");
    assert_eq!(first.minister.avatar, 2);
    assert_eq!(first.minister.responsibility, "Making all NPCs' in the Land of Oo");
    catalog.items.push(first);
    rt.update(|a,_| { a.apply_agent(AgentServerMessage::Cabinet(catalog.clone())); });
    settle(&mut rt);
    assert_eq!(writes(&rt.state).len(), 3);
    press(&mut rt, "minister-responsibility-save");
    assert_eq!(writes(&rt.state).len(), 4);
    catalog.items[1] = writes(&rt.state).remove(3);
    rt.update(|a,_| { a.apply_agent(AgentServerMessage::Cabinet(catalog.clone())); });
    settle(&mut rt);
    assert!(rt.find("minister-save").is_none());
    press(&mut rt, "neo-close");
    assert_eq!(rt.state.active_session().as_deref(), Some("preview-piper"));
    assert!(rt.find("minister-avatar:build").is_some());
    for value in ["Minister of NPCs'", "Verify releases"] { assert!(rt.elements().iter().any(|e| e.text.as_deref() == Some(value))); }
    let (x,y) = rt.find("thread:build").unwrap();
    rt.secondary_down(x,y); rt.secondary_up(x,y);
    settle(&mut rt);
    press(&mut rt, "context-row:2");
    assert_eq!(rt.state.minister_studio().unwrap().value(), catalog.items[1].minister);
    assert_eq!(writes(&rt.state).len(), 4);
}

#[test]
fn minister_profile_opens_exact_chat_and_refreshes_from_host() {
    use neoism_protocol::agent::{AgentServerMessage, AgentClientMessage};
    for size in [(1120.0, 900.0), (320.0, 844.0)] {
        let mut app = App::new_surface(String::new());
        app.load_fixture("other", "Unrelated", "[]");
        super::launch::minister_chat(&mut app, false);
        app.chat_chrome.hide_chat_title = true;
        let mut other = app.catalog.cabinet.items[0].clone();
        other.session_id = "other".into();
        other.directory = app.threads.iter().find(|t| t.session_id == "other").unwrap().directory.clone().unwrap();
        app.catalog.cabinet.items.insert(0, other);
        let mut rt = chat_runtime(app, size);
        let settle = |rt: &mut rune::Runtime<App>| { for _ in 0..15 { rt.frame(0.016); } };
        settle(&mut rt);
        let press = |rt: &mut rune::Runtime<App>, key: &str, t: f64| {
            let (x,y) = rt.find(key).unwrap_or_else(|| panic!("missing {key} at {size:?}"));
            if size.0 < 640.0 {
                rt.touch(1, rune::TouchPhase::Started, x, y, t);
                rt.touch(1, rune::TouchPhase::Ended, x, y, t + 0.05);
            } else {
                rt.pointer_move(x,y);
                rt.pointer_down(x,y);
                rt.pointer_up(x,y);
            }
            settle(rt);
        };
        let neo = (rt.state.neo_lights.name.clone(), rt.state.neo_lights.look);
        press(&mut rt, "minister-profile", 1.0);
        assert!(rt.find("neo-studio").is_some() && rt.find("context-prompt").is_none());
        assert!(rt.find("neo-rename").is_none() && rt.find("neo-name-input").is_none());
        let name = rt.presented("minister-name").unwrap().0;
        let role = rt.presented("minister-responsibility").unwrap().0;
        assert_eq!((name[0], name[2]), (role[0], role[2]));
        assert!(name[1] + name[3] < role[1]);
        press(&mut rt, "minister-name", 1.2);
        rt.key(rune::KeyEvent { key: rune::Key::Command('a'), mods: rune::Mods { ctrl: !cfg!(target_os = "macos"), cmd: true, ..Default::default() } });
        assert!(rt.find("minister-save").is_none() && rt.find("minister-cancel").is_none());
        let writes = |a: &App| a.agent_sent.borrow().iter().filter_map(|raw| match serde_json::from_str(raw).ok()? {
            AgentClientMessage::SetMinister { session_id, directory, minister: Some(m) } => {
                assert_eq!(session_id, "preview-piper");
                assert_eq!(directory, "/projects/studio");
                Some(m)
            }
            _ => None,
        }).collect::<Vec<_>>();
        let mut catalog = rt.state.catalog.cabinet.clone();
        rt.key(rune::Key::Text("A".into()).into());
        settle(&mut rt);
        assert_eq!(rt.state.minister_studio().unwrap().name.text, "A");
        assert!(writes(&rt.state).is_empty(), "typing sent {:?}", writes(&rt.state));
        rt.key(rune::Key::Text("tl".into()).into());
        settle(&mut rt);
        assert!(writes(&rt.state).is_empty());
        assert!(rt.find("minister-responsibility-save").is_none());
        press(&mut rt, "minister-name-save", 1.4);
        assert_eq!(writes(&rt.state).len(), 1);
        let mut expected = catalog.items[1].minister.clone();
        expected.name = "Atl".into();
        assert_eq!(writes(&rt.state)[0], expected);
        assert!(rt.find("minister-name-save").is_none());
        rt.key(rune::Key::Text("as".into()).into());
        for echo in [false, true] {
            if echo { catalog.items[1].minister = writes(&rt.state)[0].clone(); }
            rt.update(|a,_| { a.apply_agent(AgentServerMessage::Cabinet(catalog.clone())); });
            settle(&mut rt);
            let field = &rt.state.minister_studio().unwrap().name;
            assert!(field.focused && field.text == "Atlas" && field.focus == 5, "{size:?} {} {} {}", field.focused, field.text, field.focus);
        }
        press(&mut rt, "minister-responsibility", 1.6);
        rt.key(rune::KeyEvent { key: rune::Key::Command('a'), mods: rune::Mods { ctrl: !cfg!(target_os = "macos"), cmd: true, ..Default::default() } });
        for part in ["C", "heck releases"] {
            rt.key(rune::Key::Text(part.into()).into());
            settle(&mut rt);
            assert!(rt.state.minister_studio().unwrap().responsibility.focused);
            assert!(rt.find("minister-name-save").is_some() && rt.find("minister-responsibility-save").is_some());
            assert_eq!(writes(&rt.state).len(), 1);
        }
        press(&mut rt, "neo-option-Molar", 2.0);
        expected.avatar = rt.state.minister_studio().unwrap().avatar;
        assert_eq!(writes(&rt.state)[1], expected);
        press(&mut rt, "minister-responsibility-save", 2.2);
        assert!(rt.find("minister-name-save").is_some());
        assert_eq!(writes(&rt.state).len(), 2);
        catalog.items[1].minister = expected.clone();
        rt.update(|a,_| { a.apply_agent(AgentServerMessage::Cabinet(catalog.clone())); });
        settle(&mut rt);
        expected.responsibility = "Check releases".into();
        assert_eq!(writes(&rt.state)[2], expected);
        rt.key(rune::Key::Text(" later".into()).into());
        settle(&mut rt);
        press(&mut rt, "minister-name-save", 2.4);
        assert_eq!(rt.state.minister_studio().unwrap().responsibility.text, "Check releases later");
        for _ in 0..2 {
            catalog.items[1].minister = expected.clone();
            rt.update(|a,_| { a.apply_agent(AgentServerMessage::Cabinet(catalog.clone())); });
            settle(&mut rt);
        }
        expected.name = "Atlas".into();
        assert_eq!(writes(&rt.state).len(), 4);
        assert_eq!(writes(&rt.state)[3], expected);
        rt.update(|a,_| { a.apply_agent(AgentServerMessage::CabinetUpdateFailed); });
        settle(&mut rt);
        press(&mut rt, "minister-retry", 2.6);
        assert_eq!(writes(&rt.state)[4], expected);
        assert_eq!(rt.state.minister_studio().unwrap().responsibility.text, "Check releases later");
        press(&mut rt, "minister-name", 2.8);
        rt.key(rune::KeyEvent { key: rune::Key::Command('a'), mods: rune::Mods { ctrl: !cfg!(target_os = "macos"), cmd: true, ..Default::default() } });
        rt.key(rune::Key::Text(" ".into()).into());
        settle(&mut rt);
        press(&mut rt, "minister-name-save", 3.0);
        rt.key(rune::Key::Escape.into());
        settle(&mut rt);
        assert_eq!(rt.state.minister_studio().unwrap().name.text, "Atlas");
        assert!(rt.find("minister-responsibility-save").is_some());
        let previous = catalog.clone();
        catalog.items[1].minister = expected.clone();
        for snapshot in [catalog.clone(), previous] {
            rt.update(|a,_| { a.apply_agent(AgentServerMessage::Cabinet(snapshot.clone())); });
            settle(&mut rt);
            assert_eq!(rt.state.minister("preview-piper"), Some(&expected));
            assert_eq!(rt.state.minister_studio().unwrap().responsibility.text, "Check releases later");
        }
        press(&mut rt, "neo-close", 4.0);
        assert!(rt.find("neo-studio").is_none());
        assert_eq!((rt.state.neo_lights.name.clone(), rt.state.neo_lights.look), neo);
        assert_eq!(writes(&rt.state).len(), 5);
        assert_eq!(rt.elements().iter().filter(|e| !e.exiting && e.text.as_deref() == Some("Atlas")).count(), 1);
        press(&mut rt, "minister-profile", 4.2);
        assert_eq!(rt.state.minister_studio().unwrap().value(), expected);
        press(&mut rt, "neo-option-Brain", 4.4);
        press(&mut rt, "neo-close", 4.6);
        assert!(rt.find("neo-studio").is_none());
        assert_eq!(rt.state.minister("preview-piper"), Some(&catalog.items[1].minister));
        press(&mut rt, "minister-profile", 4.8);
        assert_eq!(rt.state.minister_studio().unwrap().value(), writes(&rt.state)[5]);
        rt.update(|a, _| { a.open_conversation("other"); });
        settle(&mut rt);
        assert!(rt.find("neo-studio").is_none());
        assert!(rt.state.minister_draft.is_none());
        assert_eq!(rt.state.minister("other").unwrap().name, "Piper");
        assert_eq!(writes(&rt.state).len(), 6);
        rt.update(|a,_| { a.server.link.current = Some(crate::servers::Selection::default()); });
        settle(&mut rt);
        press(&mut rt, "minister-profile", 5.0);
        assert!(rt.find("neo-studio").is_none());
        rt.update(|a,_| { catalog.enabled = false; a.apply_agent(AgentServerMessage::Cabinet(catalog)); });
        settle(&mut rt);
        assert!(rt.find("minister-profile").is_none());
    }
}

#[test]
fn delegated_neo_sender_only_labels_portrait_and_hover() {
    for (name, files) in [("Neo", "[]"), ("Nova", r#"[{"filename":"spec.txt","url":"data:text/plain,hello","mime":"text/plain"}]"#)] {
        let mut app = App::new_surface(String::new());
        app.neo_lights.name = name.into();
        app.load_fixture("build", "Build", &format!(r#"[
            {{"id":"task","kind":"System","role":"System","tool":"neo_message","author":"Neo","text":"Please verify","attachments":{files}}},
            {{"id":"own","kind":"User","role":"User","text":"Please verify","attachments":{files}}}
        ]"#));
        let mut rt = chat_runtime(app, (960., 800.));
        for _ in 0..24 { rt.frame(0.016); }
        assert_eq!(rt.presented("msg:task").unwrap().0[3], rt.presented("msg:own").unwrap().0[3]);
        let elements = rt.elements();
        assert!(elements.iter().any(|e| e.key.as_deref() == Some("sender:task") && e.label.as_deref() == Some(name)));
        assert_eq!(elements.iter().filter(|e| e.text.as_deref() == Some(name)).count(), 1);
        let (x,y) = rt.find("sender:task").unwrap();
        for (px, py, shown) in [(0.,0.,false), (x,y,true), (0.,0.,false)] {
            rt.pointer_move(px,py);
            for _ in 0..20 { rt.frame(0.016); }
            assert_eq!(rt.presented("sender-tip:task").unwrap().1 > 0.5, shown);
        }
    }
}

#[test]
fn minister_reply_reveals_without_reflow() {
    for streaming in [false, true] {
        for size in [(1120.0, 900.0), (430.0, 932.0)] {
            let mut app = App::new_surface(String::new());
            super::launch::minister_chat(&mut app, streaming);
            let mut rt = chat_runtime(app, size);
            for _ in 0..20 { rt.frame(0.016); }
            let before = rt.presented("minister-body:a2").unwrap().0;
            if streaming && size.0 == 1120.0 {
                assert!(rt.find("minister-reply:a2").is_none());
                assert!(rt.find("minister-reply:a1").is_some());
                continue;
            }
            let face = rt.presented("minister-reply:a2").unwrap().0;
            let (x,y) = rt.find("minister-reply:a2").unwrap();
            for step in 0..=2 {
                if step > 0 && size.0 < 640.0 {
                    rt.touch(1, rune::TouchPhase::Started, x, y, step as f64);
                    rt.touch(1, rune::TouchPhase::Ended, x, y, step as f64 + 0.05);
                } else if step == 1 { rt.pointer_move(x,y); }
                else { rt.pointer_move(0.0,0.0); }
                for _ in 0..18 { rt.frame(0.016); }
                assert_eq!(rt.presented("minister-body:a2").unwrap().0, before);
                assert_eq!(rt.state.minister_tip.is_some(), step == 1, "hover state {size:?} step {step}");
                let tip = rt.presented("minister-tip:a2");
                assert_eq!(tip.is_some(), step == 1, "{size:?} step {step}");
                if let Some(([x,y,w,h],_)) = tip {
                    assert!(x >= 0.0 && y >= 0.0 && x+w <= size.0 && y+h <= size.1);
                    assert!(y+h <= before[1] || y >= before[1]+before[3]);
                }
            }
            rt.update(|a,_| open_history(a));
            for _ in 0..24 { rt.frame(0.016); }
            let sidebar = rt.presented("minister-avatar:preview-piper").unwrap().0;
            assert_eq!(sidebar[2..], face[2..]);
            assert!(sidebar[0] + sidebar[2] <= rt.presented("title:thread:preview-piper").unwrap().0[0]);
        }
    }
}

mod minister_reply;
mod cabinet_motion;
mod cabinet_broadcast;

#[test]
fn minister_avatar_follows_stream_history_and_current_appointment() {
    use neoism_protocol::agent::{AgentServerMessage as M, CabinetCatalog, CabinetEntry, Minister};
    use serde_json::json;
    for size in [(1120.0, 900.0), (320.0, 844.0)] {
        let mut app = App::new_surface("/demo".into());
        app.load_fixture("build", "Review", "[]");
        let mut catalog = CabinetCatalog { governors: vec![], enabled: true, items: vec![CabinetEntry {
            session_id: "build".into(), directory: app.cwd.clone(),
            minister: Minister { name: "Piper".into(), avatar: 5, responsibility: "Review".into() },
        }] };
        app.apply_agent(M::Cabinet(catalog.clone()));
        let mut rt = chat_runtime(app, size);
        let user = json!({"id":"u","kind":"User","role":"User","text":"Status?"});
        let answer = |text: &str| json!({"id":"r","kind":"Assistant","role":"Assistant","text":text});
        let complete = answer("Ready.\n\n```sh\ncargo test\n```\n\n| Target | Result |\n|---|---|\n| iOS | Pass |");
        for stage in 0..7 {
            rt.update(|a, tx| {
                match stage {
                    0 | 1 => {
                        a.sessions.get_mut("build").unwrap().streaming = true;
                        a.apply_agent(M::MessageUpdated { session_id: "build".into(), parent_message_id: None,
                            message: serde_json::from_value(if stage == 0 { answer("Ready") } else { complete.clone() }).unwrap() });
                    }
                    2 => {
                        a.apply_agent(M::SessionIdle { session_id: "build".into() });
                        a.apply_agent(M::HistoryChunk { session_id: "build".into(), next_cursor: None,
                            messages: serde_json::from_value(json!([user, complete])).unwrap() });
                    }
                    _ => {
                        match stage {
                            3 => catalog.items[0].minister.name = "Atlas".into(),
                            4 => catalog.enabled = false,
                            5 => catalog.enabled = true,
                            _ => catalog.items.clear(),
                        }
                        a.apply_agent(M::Cabinet(catalog.clone()));
                    }
                }
                tx.instant();
            });
            for _ in 0..15 { rt.frame(0.016); }
            let avatars = rt.elements().iter().filter(|e| e.key.as_deref().is_some_and(|k| k.starts_with("minister-reply:"))).count();
            let visible = !matches!(stage, 4 | 6) && (stage >= 2 || size.0 == 320.0);
            assert_eq!(avatars, usize::from(visible), "stage {stage}, {size:?}");
            if avatars == 1 {
                let body = rt.presented("minister-body:r").unwrap().0;
                let icon = rt.presented("minister-reply:r").unwrap().0;
                assert!(icon[0] + icon[2] < body[0]);
                assert!((icon[1] + icon[3] - body[1] - body[3]).abs() < 1.0);
                assert!(rt.find("minister-tip:r").is_none());
            }
            assert!(rt.find("neo-reply-tail").is_none());
        }
    }
}

#[test]
fn normal_chat_renders_terminal_notices_after_idle() {
    use neoism_protocol::agent::AgentServerMessage as M;
    use rune::render::{Gpu, Offscreen, Renderer, OFFSCREEN_FORMAT, write_png};
    use serde_json::json;
    let capture = std::env::var("NEOISM_OUTCOME_CAPTURE").ok().map(|prefix| (prefix, Gpu::headless()));
    for size in [(1252.0, 900.0), (320.0, 740.0)] {
        let mut app = App::new_surface(String::new());
        app.load_fixture("normal", "Normal", "[]");
        let mut rt = chat_runtime(app, size);
        rt.frame(1.0 / 60.0);
        rt.update(|app, tx| {
            app.apply_agent(M::HistoryChunk { session_id: "normal".into(), next_cursor: None,
                messages: serde_json::from_value(json!([
                    {"id":"u", "role":"User", "kind":"User", "text":"Question"},
                    {"id":"agent-outcome:a", "role":"System", "kind":"System", "title":"No reply", "text":"The provider finished without returning a reply."},
                    {"id":"v", "role":"User", "kind":"User", "text":"Again"}
                ])).unwrap() });
            app.apply_agent(M::SessionEvent { session_id:"normal".into(), kind:"session.error".into(),
                properties:json!({"error":{"message":"Provider declined"}}) });
            app.apply_agent(M::SessionIdle { session_id:"normal".into() });
            tx.instant();
        });
        for _ in 0..10 { rt.frame(1.0 / 60.0); }
        for label in ["The provider finished without returning a reply.", "Agent error: Provider declined"] {
            assert_eq!(rt.elements().iter().filter(|e| e.text.as_deref() == Some(label)).count(), 1, "{label} at {size:?}");
        }
        if let Some((prefix, gpu)) = &capture {
            let (w, h) = (size.0 as u32, size.1 as u32);
            let target = Offscreen::with_format(&gpu.device, w, h, OFFSCREEN_FORMAT);
            let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
            renderer.prepare(&gpu.device, &gpu.queue, &mut rt.text.atlas, &rt.instances, (w, h));
            renderer.upload_images(&gpu.device, &gpu.queue, &mut rt.images);
            let mut enc = gpu.device.create_command_encoder(&Default::default());
            renderer.draw(&mut enc, &target.view, [0.0, 0.0, 0.0, 1.0]);
            target.copy(&mut enc);
            renderer.submit(&gpu.queue, enc);
            write_png(std::path::Path::new(&format!("{prefix}-{w}.png")), w, h, &target.read(&gpu.device)).unwrap();
        }
    }
}

#[test]
fn system_theme_first_and_selectable_on_desktop_and_phone() {
    for (width, height) in [(1252.0, 900.0), (320.0, 740.0)] {
        let mut app = App::new_surface(String::new());
        fixture(&mut app);
        app.select_theme("tokyo_night");
        let (daemon, requests) = crate::daemon::Daemon::capture_numbered_requests();
        app.daemon = Some(daemon);
        super::navigation::open_settings(&mut app);
        app.settings.as_mut().unwrap().category = crate::settings::Category::Themes;
        let mut rt = rune::Runtime::new(app, root, (width, height), rune::Env::default());
        for (i, name) in ["system", "neoism_dark"].into_iter().enumerate() {
            for _ in 0..10 { rt.frame(1.0 / 60.0); }
            let first = rt.find("theme-card:system").unwrap();
            let second = rt.find("theme-card:neoism_dark").unwrap();
            assert!(first.1 < second.1 || (first.1 == second.1 && first.0 < second.0));
            let (x, y) = rt.find(&format!("theme-card:{name}")).unwrap();
            assert!(x < width && y < height);
            if width < 640.0 {
                rt.touch(1, rune::TouchPhase::Started, x, y, i as f64);
                rt.touch(1, rune::TouchPhase::Ended, x, y, i as f64 + 0.05);
            } else {
                rt.pointer_move(x, y);
                rt.pointer_down(x, y);
                rt.pointer_up(x, y);
            }
            rt.frame(1.0 / 60.0);
            assert_eq!(rt.state.theme_selection(), name);
            assert!(requests().iter().any(|(_, _, v)| v["SetSetting"]["key"] == "appearance.theme" && v["SetSetting"]["value"] == name));
        }
        rt.update(|app, _| { app.settings.as_mut().unwrap().theme_search.replace_text("sysTem"); });
        for _ in 0..10 { rt.frame(1.0 / 60.0); }
        assert!(rt.find("theme-card:neoism_dark").is_none());
        assert!(rt.find("theme-card:system").is_some());
        for key in [rune::Key::Down, rune::Key::Enter] {
            assert!(rt.state.theme_key(&rune::KeyEvent { key, mods: Default::default() }));
        }
        assert_eq!(rt.state.theme_selection(), "system");
    }
}

#[test]
fn desktop_splash_click_opens_neo_and_waits_for_empty_history() {
    use crate::daemon::{Daemon, Target};
    use neoism_protocol::agent::AgentServerMessage as M;
    let mut app = App::new_surface(String::new());
    app.window = [1120.0, 740.0];
    let (daemon, requests) = Daemon::capture_requests();
    let endpoint = "wss://phone.test/mobile-device/session".to_owned();
    daemon.retarget(Target { url: endpoint.clone(), ..Default::default() });
    app.server.link.current = Some(crate::servers::Selection { endpoint, ..Default::default() });
    app.daemon = Some(daemon);
    app.connection = crate::app::Connection::Connected;
    app.workspace_ready = true;
    let mut rt = rune::Runtime::new(app, root, (1120.0, 740.0), rune::Env::default());
    for _ in 0..12 { rt.frame(1.0/60.0); }
    let bar = rt.presented("agent-composer-shell").unwrap().0;
    let shortcut = rt.presented("switch-to-neo").unwrap().0;
    let label = rt.presented("switch-to-neo-label").unwrap().0;
    assert!((shortcut[0] - bar[0]).abs() < 1.0);
    assert!((shortcut[1] - bar[1] - bar[3] - 10.0).abs() < 1.0);
    let (x,y) = (shortcut[0] + 4.0, shortcut[1] + 4.0);
    for (px, py, hovered) in [(0.0, 0.0, false), (x,y,true), (0.0,0.0,false), (x,y,true)] {
        rt.pointer_move(px,py);
        for _ in 0..24 { rt.frame(1.0/60.0); }
        assert_eq!(rt.presented("switch-to-neo-label").unwrap().0, label);
        assert_eq!(rt.presented("switch-to-neo").unwrap().0, shortcut);
        let (line, opacity) = rt.presented("switch-to-neo-underline").unwrap();
        assert_eq!(line[2], label[2]);
        assert_eq!(opacity > 0.5, hovered);
        assert!(rt.presented("splash-settings-underline").unwrap().1 < 0.5);
    }
    rt.pointer_down(x,y);
    rt.pointer_up(x,y);
    rt.update(|a,tx| { a.poll_neo(tx); });
    rt.frame(1.0/60.0);
    let sent = requests();
    assert!(!sent.iter().any(|(_,m)| m.get("CreateThread").is_some()));
    let request_id = sent.iter().find_map(|(_,m)| m["OpenNeo"]["request_id"].as_u64()).unwrap();
    assert!(rt.find("neo-welcome").is_none());
    rt.update(|a,_| { a.apply_agent(M::NeoOpened { request_id, session_id:Some("assistant".into()) }); });
    rt.frame(1.0/60.0);
    assert!(rt.state.is_neo());
    assert!(rt.find("history-skeleton").is_some());
    assert!(rt.find("neo-welcome").is_none());
    let empty = || M::HistoryChunk { session_id:"assistant".into(), messages:vec![], next_cursor:None };
    rt.update(|a,_| { a.apply_agent(empty()); });
    rt.frame(1.0/60.0);
    assert!(rt.find("neo-welcome-avatar").is_some());
    assert!(rt.find("agent-composer-overlay").is_some());
    assert!(rt.find("switch-to-neo").is_none());
    rt.update(|a,_| { a.agent_resync(true); });
    rt.frame(1.0/60.0);
    assert!(rt.find("neo-welcome").is_none());
    rt.update(|a,_| { a.apply_agent(empty()); });
    rt.frame(1.0/60.0);
    assert!(rt.find("neo-welcome").is_some());
    rt.update(|a,_| { a.submit_prompt("assistant", "Hello".into()); });
    rt.frame(1.0/60.0);
    assert!(rt.find("neo-welcome").is_none());
    assert!(rt.find("agent-composer-overlay").is_some());
}

#[test]
fn show_home_system_toggles_persist_and_keep_shells() {
    use crate::tabs::TabKind;
    if std::env::var_os("NEOISM_HOME_TOGGLE_CHILD").is_none() {
        let sandbox = tempfile::tempdir().unwrap();
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", std::thread::current().name().unwrap()])
            .current_dir(sandbox.path()).env_clear().env("HOME", sandbox.path())
            .env("NEOISM_CONFIG_HOME", sandbox.path()).env("NEOISM_RUNE_OFFLINE", "1")
            .env("NEOISM_HOME_TOGGLE_CHILD", "1").env("RUST_MIN_STACK", "16777216")
            .status().unwrap();
        assert!(status.success());
        return;
    }
    let mut app = super::init();
    assert!(!app.chat_chrome.show_fps);
    let chat = TabKind::Agent { session: None };
    assert_eq!(app.active_tab().kind, chat);
    app.close_tab_now(0);
    assert_eq!(app.active_tab().kind, chat);
    for enabled in [true, false] {
        app.window = [1120.0, 740.0];
        app.fps = Some(120);
        app.fps_presented = true;
        app.fps_live.set(crate::ui::status::fps_label(120));
        super::navigation::open_settings(&mut app);
        let mut rt = chat_runtime(app, (1120.0, 740.0));
        for key in ["mobile-settings-system", "show-fps", "show-home"] {
            for _ in 0..12 { rt.frame(1.0/60.0); }
            if key == "show-home" {
                assert_eq!(rt.state.show_home(), !enabled);
                assert_eq!(super::init().chat_chrome.show_fps, enabled);
                assert_eq!(rt.find("bottom-fps").is_some(), enabled);
            } else { assert_eq!(rt.find("bottom-fps").is_some(), !enabled); }
            let (x, y) = rt.find(key).unwrap();
            rt.pointer_down(x, y);
            rt.pointer_up(x, y);
        }
        rt.frame(1.0/60.0);
        assert_eq!(rt.state.show_home(), enabled);
        assert_eq!(rt.state.chat_chrome.show_fps, enabled);
        rt.update(|a, _| a.chat_chrome.status_bar = true);
        rt.frame(1.0/60.0);
        assert!(rt.presented("original-statusline").is_some());
        assert_eq!(rt.find("bottom-fps").is_some(), enabled);
        app = super::init();
        assert_eq!(app.chat_chrome.show_fps, enabled);
        assert_eq!(app.show_home(), enabled);
        if enabled {
            assert_eq!(app.active_tab().kind, TabKind::Home);
            app.tabs[0].draft.replace_text("keep command");
            app.new_workspace();
            assert_eq!(app.active_tab().kind, TabKind::Home);
        } else {
            assert_eq!(app.active_tab().kind, chat);
            rt.update(|a, _| a.settings = None);
            for _ in 0..12 { rt.frame(1.0/60.0); }
            assert!(rt.presented("agent-composer-shell").is_some());
            rt.update(|a, _| a.select_workspace(0));
            assert_eq!(rt.state.active_tab().kind, chat);
            assert_eq!(rt.state.tabs[0].kind, TabKind::Terminal);
            assert_eq!(rt.state.tabs[0].draft.text, "keep command");
            assert!(rt.state.terminals.contains_key(&rt.state.tabs[0].id));
            app.new_workspace();
            assert_eq!(app.active_tab().kind, chat);
        }
    }
}

#[test]
fn desktop_splash_settings_aligns_and_opens_preferences() {
    for (width, font_size) in [(1120.0, 14.0), (320.0, 14.0), (260.0, 17.0)] {
        let mut app = App::new_surface(String::new());
        app.window = [width, 740.0];
        app.ty.size = font_size;
        app.chat_chrome.chat_width_percent = Some(75);
        app.images = Some(rune::ImageCache::new(std::sync::Arc::new(|| {})));
        let mut rt = chat_runtime(app, (width, 740.0));
        for _ in 0..12 { rt.frame(1.0/60.0); }
        let bar = rt.presented("agent-composer-shell").unwrap().0;
        let left = rt.presented("switch-to-neo").unwrap().0;
        let right = rt.presented("splash-settings").unwrap().0;
        assert!(left[0] + left[2] <= right[0] || left[1] + left[3] <= right[1]);
        if width >= 320.0 {
            assert_eq!(left[1], right[1], "width={width} bar={bar:?} left={left:?} right={right:?}");
            assert!((right[0] + right[2] - bar[0] - bar[2]).abs() < 1.0);
        }
        let (x,y) = rt.find("splash-settings").unwrap();
        rt.pointer_move(x,y);
        for _ in 0..24 { rt.frame(1.0/60.0); }
        assert_eq!(rt.presented("splash-settings").unwrap().0, right);
        assert_eq!(rt.presented("switch-to-neo").unwrap().0, left);
        assert!(rt.presented("splash-settings-underline").unwrap().1 > 0.5);
        assert!(rt.presented("switch-to-neo-underline").unwrap().1 < 0.5);
        rt.pointer_down(x,y);
        rt.pointer_up(x,y);
        rt.frame(1.0/60.0);
        assert!(rt.state.settings.is_some());
    }
}

#[test]
fn empty_regular_chat_named_neo_has_no_greeting() {
    let mut app = App::new_surface(String::new());
    app.load_fixture("regular", "Neo", "[]");
    let mut rt = rune::Runtime::new(app, root, (320.0, 520.0), rune::Env::default());
    rt.frame(1.0/60.0);
    assert!(rt.find("neo-welcome").is_none());
    assert!(rt.find("agent-composer-overlay").is_some());
}

#[test]
fn delivery_alert_and_sheet_are_separate_tap_targets() {
    for (width, choice) in [(320.0, 0), (390.0, 1), (1120.0, 0)] {
        let mut app = App::new_surface(String::new());
        fixture(&mut app);
        app.load_fixture("preview-neo", "Neo", "[]");
        app.sessions.get_mut("preview-neo").unwrap().selection.get_or_insert_with(Default::default).agent = "neo".into();
        app.server.link.current = Some(crate::servers::Selection { endpoint: "wss://preview.invalid/mobile-device/session".into(), auth_token: Some("fixture".into()), ..Default::default() });
        app.submit_prompt("preview-neo", "Please send the summary.".into());
        let key = format!("delivery:{}", app.sessions["preview-neo"].messages[0].id);
        let mut rt = rune::Runtime::new(app, root, (width, 844.0), rune::Env::default());
        let settle = |r: &mut rune::Runtime<App>| for _ in 0..35 { r.frame(1.0 / 60.0); };
        let press = |r: &mut rune::Runtime<App>, key: &str| {
            let rect = r.presented(key).unwrap_or_else(|| panic!("{width}: {key}")).0;
            assert!(rect[2] >= 44.0 && rect[3] >= 44.0 && rect[0] + rect[2] <= width, "{key} {rect:?}");
            let (x,y) = r.find(key).unwrap();
            r.pointer_down(x,y);
            r.pointer_up(x,y);
            settle(r);
        };
        settle(&mut rt);
        let original = rt.elements().into_iter().find(|e| e.text.as_deref() == Some("Please send the summary.")).unwrap().rect;
        rt.update(|a,_| a.preview_delivery("retrying"));
        settle(&mut rt);
        assert_eq!(rt.elements().into_iter().find(|e| e.text.as_deref() == Some("Please send the summary.")).unwrap().rect, original);
        assert!(!rt.elements().iter().any(|e| matches!(e.text.as_deref(),Some("Sending" | "Queued" | "Retrying"))));
        rt.update(|a,_| a.preview_delivery("failed"));
        settle(&mut rt);
        press(&mut rt, &key);
        press(&mut rt, "delivery-action:2");
        assert!(rt.state.modal.is_none());
        press(&mut rt, &key);
        press(&mut rt, &format!("delivery-action:{choice}"));
        assert!(rt.find(&key).is_none() && rt.state.modal.is_none());
        assert_eq!(rt.state.sessions["preview-neo"].messages.is_empty(), choice == 1);
    }
}

#[test]
fn desktop_background_survives_idle_refresh_until_last_job_exits() {
    use neoism_protocol::agent::{AgentRuntimeSnapshot, AgentServerMessage as M, BackgroundJobRuntime};
    let tasks = |count| (0..count).map(|i| BackgroundJobRuntime {
        job_id: i.to_string(), session_id: "jobs".into(), started_at: 1,
    }).collect();
    let snapshot = |revision, count| M::RuntimeSnapshot { session_id: "jobs".into(), snapshot: AgentRuntimeSnapshot {
        root_session_id: "jobs".into(), background_jobs_epoch: Some("host".into()), background_jobs_revision: Some(revision),
        running_background_tasks: Some(tasks(count)), ..Default::default()
    }};
    let update = |revision, count| M::BackgroundTasksUpdated {
        session_id: "jobs".into(), epoch: "host".into(), revision, tasks: tasks(count),
    };
    for neo in [false, true] {
        let mut app = App::new();
        app.load_fixture("jobs", "Tasks", "[]");
        if neo { app.sessions.get_mut("jobs").unwrap().selection.get_or_insert_with(Default::default).agent = "neo".into(); }
        app.apply_agent(snapshot(1, 1));
        let mut rt = rune::Runtime::new(app, root, (1000.0, 700.0), rune::Env::default());
        for frame in 0..240 {
            let event = match frame {
                30 => Some(update(2, 2)),
                60 | 120 => Some(M::CatalogActivity { session_id: "jobs".into(), activity: "idle".into(), neo_completed: false }),
                61 => Some(snapshot(2, 2)),
                90 => Some(update(3, 1)),
                121 => Some(snapshot(2, 0)),
                239 => Some(snapshot(4, 0)),
                _ => None,
            };
            if let Some(event) = event { rt.update(|a,_| { a.apply_agent(event); }); }
            if rt.state.poll_chat_animation(frame as f64 / 60.0).1 { rt.invalidate(); }
            rt.frame(1.0 / 60.0);
            if frame < 20 { continue; }
            let row = rt.presented("activity-background");
            if frame == 239 { assert!(row.is_none() && rt.state.activity.is_none()); break; }
            assert!(row.is_some_and(|(r, alpha)| alpha > 0.95 && r[1] >= 0.0 && r[1]+r[3] <= 700.0), "neo={neo} frame={frame} {row:?}");
            assert_eq!(rt.state.activity.as_ref().unwrap().background, if (30..90).contains(&frame) { 2 } else { 1 });
        }
    }
}

#[test]
fn phone_background_jobs_hold_their_slot_and_do_not_repin_history() {
    use neoism_protocol::agent::{AgentServerMessage as M, BackgroundJobRuntime};
    let jobs = |revision, count| M::BackgroundTasksUpdated {
        session_id: "jobs".into(), epoch: "host".into(), revision,
        tasks: (0..count).map(|i| BackgroundJobRuntime { job_id: i.to_string(), session_id: "jobs".into(), started_at: 1 }).collect(),
    };
    let catalog = |activity: &str| M::CatalogActivity { session_id: "jobs".into(), activity: activity.into(), neo_completed: false };
    let settle = |rt: &mut rune::Runtime<App>, frames| for _ in 0..frames {
        rt.update(|a,tx| { a.conversations_keep_scroll(tx); a.tick_activity(); });
        rt.frame(1.0 / 60.0);
    };
    for neo in [false, true] {
        let mut app = App::new_surface(String::new());
        app.server.link.current = Some(crate::servers::Selection {
            endpoint: "wss://preview.invalid/mobile-device/session".into(), auth_token: Some("fixture".into()), ..Default::default()
        });
        app.connection = crate::app::Connection::Connected;
        let rows: Vec<_> = (0..60).map(|i| serde_json::json!({"id":format!("a{i}"),"kind":"Assistant","role":"Assistant","text":format!("Earlier reply {i}")})).collect();
        app.load_fixture("jobs", "Tasks", &serde_json::to_string(&rows).unwrap());
        if neo { app.sessions.get_mut("jobs").unwrap().selection.get_or_insert_with(Default::default).agent = "neo".into(); }
        let mut rt = rune::Runtime::new(app, root, (390.0,844.0), rune::Env::default());
        settle(&mut rt, 40);
        rt.update(|a,_| { a.apply_agent(catalog("background")); });
        settle(&mut rt, 40);
        let initial = rt.presented("activity-background").unwrap().0;
        for event in [jobs(1,1), jobs(2,3), jobs(1,0), jobs(2,3), jobs(3,2)] {
            rt.update(|a,_| { a.apply_agent(event); });
            settle(&mut rt, 2);
            assert!(rt.find("neo-typing").is_none() && rt.find("activity-pinned").is_some());
            assert!((rt.presented("activity-background").unwrap().0[1] - initial[1]).abs() < 1.0);
        }
        assert!(rt.elements().iter().any(|e| e.text.as_deref().is_some_and(|t| t.contains("2 background tasks running"))));
        use neoism_protocol::agent::{CompactionPhase as Phase, StreamingState};
        let compact = |phase| M::Compaction { session_id:"jobs".into(), phase, run_continues:None, text:None, reason:None };
        let height = rt.state.activity_row_height();
        for event in [compact(Phase::Started), jobs(4,0), compact(Phase::Delta), jobs(5,2), M::StreamingState {
            session_id:"jobs".into(), state:StreamingState::Compacting, label:None
        }] {
            rt.update(|a,_| { a.apply_agent(event); });
            settle(&mut rt, 3);
            assert!(rt.find("activity-compacting").is_some() && rt.find("activity-pinned").is_some());
            assert!(rt.find("neo-typing").is_none() && rt.find("activity-background").is_none());
            assert_eq!(height, rt.state.activity_row_height());
        }
        rt.update(|a,_| { a.apply_agent(compact(Phase::Ended)); });
        settle(&mut rt, 4);
        assert!(rt.find("activity-background").is_some() && rt.find("activity-compacting").is_none());
        if neo {
            rt.update(|a,_| {
                a.apply_agent(M::MessageUpdated { session_id: "jobs".into(), parent_message_id: None,
                    message: serde_json::from_value(serde_json::json!({"id":"ask","kind":"User","role":"User","text":"Any news?"})).unwrap() });
                a.apply_agent(catalog("running"));
            });
            settle(&mut rt, 20);
            assert!(rt.find("neo-typing").is_some() && rt.find("activity-background").is_none());
            rt.update(|a,_| { a.apply_agent(compact(Phase::Started)); });
            settle(&mut rt, 3);
            assert!(rt.find("activity-compacting").is_some() && rt.find("neo-typing").is_none());
            rt.update(|a,_| { a.apply_agent(compact(Phase::Ended)); });
            settle(&mut rt, 3);
            assert!(rt.find("neo-typing").is_some() && rt.find("activity-compacting").is_none());
            rt.update(|a,_| { a.apply_agent(M::ContentDelta { session_id:"jobs".into(), message_id:"answer".into(), text:"Still running.".into(),
                kind:neoism_protocol::agent::ContentKind::Text, parent_message_id:None }); });
            settle(&mut rt, 5);
            assert!(rt.find("neo-typing").is_none() && rt.find("activity-background").is_some());
            rt.update(|a,_| { a.apply_agent(catalog("background")); });
            settle(&mut rt, 20);
        }
        for height in [520.0, 495.0, 844.0] {
            rt.set_viewport((390.0,height), 1.0);
            rt.update(|a,_| a.tabs[a.active].draft.replace_text(if height == 495.0 { "Long\nmultiline\ndraft" } else { "" }));
            settle(&mut rt, 4);
            let row = rt.presented("activity-background").unwrap().0;
            let card = rt.state.rects[&format!("composer-card:{}",rt.state.active_tab().id)];
            assert!(row[1] + row[3] <= card[1] && card[1] - row[1] < 60.0, "{neo} {row:?} {card:?}");
        }
        settle(&mut rt, 35);
        assert!(rt.state.sessions["jobs"].following_bottom.get());
        rt.update(|_,tx| tx.scroll_to_instant("conversation:jobs", 0.0, 350.0));
        settle(&mut rt, 45);
        let anchor = rt.elements().into_iter().find(|e| e.text.as_deref().is_some_and(|t| t.starts_with("Earlier reply"))
            && (170.0..450.0).contains(&e.rect[1])).unwrap();
        for event in [jobs(6,1), compact(Phase::Started), compact(Phase::Delta), compact(Phase::Ended),
            jobs(7,0), jobs(6,2), catalog("background"), jobs(8,2)] {
            rt.update(|a,_| { a.apply_agent(event); });
            settle(&mut rt, 12);
            assert!(rt.find("activity-pinned").is_none());
            let after = rt.elements().into_iter().find(|e| e.text == anchor.text).unwrap();
            assert!((after.rect[1]-anchor.rect[1]).abs() < 2.0);
        }
        rt.update(|a,_| { a.apply_inbound(crate::daemon::Inbound::Disconnected("lost".into())); });
        settle(&mut rt, 3);
        assert!(rt.state.activity.is_none());
        rt.update(|a,_| { a.apply_inbound(crate::daemon::Inbound::Connected { again: true }); });
        settle(&mut rt, 3);
        assert!(rt.state.activity.is_none());
        rt.update(|a,_| { a.apply_agent(jobs(6,2)); });
        settle(&mut rt, 3);
        assert!(rt.state.activity.is_none());
        rt.update(|a,_| { a.apply_inbound(crate::daemon::Inbound::PairedRecovered); });
        settle(&mut rt, 3);
        assert_eq!(rt.state.activity.as_ref().unwrap().background, 2);
        assert!(!rt.state.sessions["jobs"].following_bottom.get());
        rt.update(|a,_| { a.apply_agent(jobs(7,0)); });
        settle(&mut rt, 3);
        assert!(rt.state.activity.is_none());
        rt.update(|a,_| { a.apply_agent(compact(Phase::Started)); });
        settle(&mut rt, 3);
        rt.update(|a,_| { a.apply_agent(compact(Phase::Ended)); });
        settle(&mut rt, 3);
        assert!(rt.state.activity.is_none());
    }
}

#[test]
fn neo_typing_tracks_composer_on_a_full_phone_without_pulling_history() {
    use neoism_protocol::agent::{AgentServerMessage as M, ContentKind};
    let mut app = App::new_surface(String::new());
    fixture(&mut app);
    let rows: Vec<_> = (0..80).map(|i| serde_json::json!({
        "id":format!("a{i}"), "kind":"Assistant", "role":"Assistant", "text":format!("Earlier reply {i} in the conversation.")
    })).collect();
    app.load_fixture("waiting", "Neo", &serde_json::to_string(&rows).unwrap());
    app.sessions.get_mut("waiting").unwrap().selection.get_or_insert_with(Default::default).agent = "neo".into();
    app.connection = crate::app::Connection::Connected;
    let mut rt = rune::Runtime::new(app, root, (390.0, 844.0), rune::Env::default());
    let frame = |rt: &mut rune::Runtime<App>| {
        rt.update(|a, tx| { a.conversations_keep_scroll(tx); let (busy, _) = a.tick_activity(); a.tick_neo_lights(1.0, busy); });
        rt.frame(1.0/60.0);
    };
    for _ in 0..50 { frame(&mut rt); }
    rt.update(|a, _| a.submit_prompt("waiting", "What should I pack?".into()));
    for height in [844.0, 520.0, 495.0, 844.0] {
        rt.set_viewport((390.0, height), 1.0);
        rt.update(|a, _| a.tabs[a.active].draft.replace_text(if height == 495.0 { "Another\nlonger\ndraft" } else { "" }));
        for _ in 0..3 { frame(&mut rt); }
        let dots = rt.presented("neo-typing").expect("prompt dispatched, no ack yet").0;
        let card = rt.state.rects[&format!("composer-card:{}", rt.state.active_tab().id)];
        assert!(dots[1] > 0.0 && dots[1] + dots[3] <= card[1] && card[1] - dots[1] < 80.0, "height={height} {dots:?} {card:?}");
    }
    rt.update(|_, tx| tx.scroll_to_instant("conversation:waiting", 0.0, 240.0));
    for _ in 0..60 { frame(&mut rt); }
    assert!(rt.find("activity-pinned").is_none());
    let (y, max) = rt.state.sessions["waiting"].scroll.get();
    assert!(max - y > 100.0);
    let anchor = rt.elements().into_iter().find(|e| e.text.as_deref().is_some_and(|t| t.starts_with("Earlier reply"))
        && (180.0..520.0).contains(&e.rect[1])).expect("visible history row");
    rt.update(|a, _| {
        a.apply_agent(M::CatalogActivity { session_id:"waiting".into(), activity:"running".into(), neo_completed:false });
        a.apply_agent(M::ContentDelta { session_id:"waiting".into(), message_id:"reply".into(), text:"Rain jacket".into(), kind:ContentKind::Text, parent_message_id:None });
    });
    for _ in 0..10 { frame(&mut rt); }
    assert!(!rt.state.tick_activity().0 && rt.find("neo-typing").is_none());
    let after = rt.elements().into_iter().find(|e| e.text == anchor.text).expect("reading position retained");
    assert!((after.rect[1] - anchor.rect[1]).abs() < 2.0, "before {:?} after {:?}", anchor.rect, after.rect);
}

#[test]
fn neo_sent_text_wraps_inside_the_reply_gutter_and_short_text_hugs_the_right() {
    // Narrow phone, upper forced-wrap boundary, tablet and desktop.
    for width in [320.0, 440.0, 768.0, 1200.0] {
        let mut app = App::new_surface(String::new());
        super::launch::neo_wrap(&mut app);
        let scale = app.ty.scale();
        let mut rt = rune::Runtime::new(app, root, (width, 960.0), rune::Env::default());
        for _ in 0..30 { rt.frame(1.0/60.0); }
        let nodes = rt.elements();
        let bounds = |prefix: &str| nodes.iter().find(|e| e.text.as_deref().is_some_and(|t| t.starts_with(prefix))).unwrap().rect;
        let [x, _, w, h] = bounds("yes keep");
        let [sx, _, sw, sh] = bounds("Thanks");
        // Both speakers use the same horizontal text inset at these widths.
        for reply in ["The agent", "I’ll keep"] {
            let [left, _, len, _] = bounds(reply);
            assert!(x >= left - 1.0 && left + len <= width, "{width}: {x} vs {left}");
            if h > sh {
                assert!((x - left).abs() < 1.0 && (x + w - left - len).abs() < 1.0,
                    "{width}: wrapped text columns differ: {x} + {w} vs {left} + {len}");
            }
        }
        assert!((x + w - sx - sw).abs() < 1.0 && x + w + 12.0 * scale < width, "{width}: {x} {w} {sx} {sw}");
        assert!(sw < w && (width > 440.0 || h > sh));
    }
}

#[test]
fn paired_neo_choice_during_sync_uses_host_style_and_latest_selection() {
    use neoism_protocol::agent::{NeoAvatar, NeoProfileUpdate};
    let mut app = App::new_surface(String::new());
    let selection = crate::servers::Selection {
        endpoint: "wss://desk.invalid/mobile-device/session#pin".into(), auth_token: Some("token".into()), ..Default::default()
    };
    let (daemon, requests) = crate::daemon::Daemon::capture_numbered_requests();
    daemon.retarget(crate::daemon::Target { url: selection.endpoint.clone(), auth_token: selection.auth_token.clone(), ..Default::default() });
    app.server.link.current = Some(selection);
    app.daemon = Some(daemon);
    app.connection = crate::app::Connection::Connected;
    app.workspace_ready = true;
    let local = app.neo_lights.avatar();
    // Even selecting the visible fallback Circle is an explicit choice.
    app.choose_neo_identity(None, 0);
    let mut host = NeoAvatar::default();
    host.look.clay = Some(50);
    host.look.clay_shapes = 0;
    host.look.shape_rgb = Some([3,7,17]);
    let receive = |app: &mut App, avatar: NeoAvatar, id| {
        assert!(app.receive_neo_profile("socket".into(), avatar, id, None));
    };
    receive(&mut app, host.clone(), 0);
    let confirm = |app: &mut App, host: &mut NeoAvatar| {
        let edits = requests();
        let [(id, _, message)] = edits.as_slice() else { panic!("expected one edit") };
        let edit: NeoProfileUpdate = serde_json::from_value(message.clone()).unwrap();
        assert_eq!(edit.expected, *host);
        edit.change.apply(host).unwrap();
        receive(app, host.clone(), *id);
    };
    app.choose_neo_identity(Some(0), 0);
    app.choose_neo_identity(None, 6);
    confirm(&mut app, &mut host);
    assert_eq!((host.look.clay, host.look.shape), (None, 0));
    confirm(&mut app, &mut host);
    assert_eq!((host.look.shape, host.look.shape_rgb, host.look.clay_shapes), (6, Some([3,7,17]), 0));
    app.neo_profile.disconnect();
    receive(&mut app, host.clone(), 0);
    assert!(requests().is_empty());
    assert_eq!(app.neo_lights.avatar(), host);
    app.neo_lights.set_paired(None);
    assert_eq!(app.neo_lights.avatar(), local);
}

#[test]
fn desktop_neo_clay_choices_survive_reload_and_preserve_classic() {
    // A separate process keeps config isolation independent of parallel tests.
    if std::env::var_os("NEO_CLAY_TEST_CHILD").is_none() {
        let home = tempfile::tempdir().unwrap();
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .arg("desktop_neo_clay_choices_survive_reload_and_preserve_classic")
            .env("NEOISM_CONFIG_HOME",home.path()).env("NEO_CLAY_TEST_CHILD","1")
            .status().unwrap();
        assert!(status.success());
        return;
    }
    use neoism_protocol::agent::NeoProfileChange;
    let mut app = App::new_surface(String::new());
    fixture(&mut app);
    let mut look = app.neo_lights.look;
    assert_eq!((look.clay,look.shape),(None,0));
    assert!(look.clay_style());
    assert_eq!(crate::ui::neo::shape_colour(look),0xffffff);
    let stale = crate::daemon::Inbound::LocalNeo(std::time::Instant::now(), app.neo_lights.avatar());
    app.choose_neo_identity(Some(50), 0);
    app.apply_inbound(stale);
    assert_eq!(app.neo_lights.look.clay, Some(50));
    look.dough_color=5;
    look.dough_rgb=Some([59,176,189]);
    look.dough_plain=true;
    look.shape=7;
    look.shape_rgb=Some([15,120,230]);
    look.clay_shapes=0b10101010;
    look.color=4;
    look.face=10;
    for id in neoism_protocol::agent::NeoLook::CLAY_IDS.into_iter().map(Some).chain([None,Some(0)]) {
        look.clay=id;
        app.edit_neo_profile(NeoProfileChange::Look(look));
        assert_eq!(app.neo_lights.look,look);
        assert_eq!(crate::ui::neo::Lights::default().look,look);
    }
    app.load_fixture("assistant", "Neo", "[]");
    app.sessions.get_mut("assistant").unwrap().selection.get_or_insert_with(Default::default).agent = "neo".into();
    app.neo_lights.open = true;
    let mut rt = rune::Runtime::new(app, root, (1060.0,840.0), rune::Env::default());
    for _ in 0..5 { rt.frame(1.0/60.0); }
    for key in ["neo-option-Dough", "neo-done", "neo-option-Cloud", "neo-style-Textured",
                "neo-style-Smooth", "neo-style-Textured",
                "neo-done", "neo-option-Cloud", "neo-option-Dough"] {
        let (x,y) = rt.find(key).unwrap_or_else(|| panic!("missing {key}"));
        rt.pointer_move(x,y);
        rt.pointer_down(x,y);
        rt.pointer_up(x,y);
        for _ in 0..5 { rt.frame(1.0/60.0); }
        if key == "neo-done" {
            assert!(rt.find("neo-sheet").is_none());
            continue;
        }
        let dough = key == "neo-option-Dough";
        assert_eq!(rt.state.neo_lights.look.clay,dough.then_some(0));
        assert!(rt.find("neo-custom-colour").is_some());
        assert_eq!(rt.find("neo-style-Smooth").is_some(),!dough);
        assert_eq!(rt.find("neo-style-Textured").is_some(),!dough);
        if !dough {
            assert!(rt.find("neo-style-Textured").unwrap().0 < rt.find("neo-style-Smooth").unwrap().0);
            if key.starts_with("neo-style-") {
                assert_eq!(rt.state.neo_lights.look.clay_style(),key == "neo-style-Textured");
            }
        }
    }
    look.shape = 6;
    look.clay_shapes |= 1 << 6;
    assert_eq!(crate::ui::neo::Lights::default().look,look);
}

#[test]
fn desktop_neo_rename_real_input_keeps_focus_and_saves_or_cancels() {
    // Exercise local persistence without writing another test's (or the user's) profile.
    if std::env::var_os("NEO_RENAME_TEST_CHILD").is_none() {
        let home = tempfile::tempdir().unwrap();
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .arg("desktop_neo_rename_real_input_keeps_focus_and_saves_or_cancels")
            .env("NEOISM_CONFIG_HOME", home.path()).env("NEO_RENAME_TEST_CHILD", "1")
            .status().unwrap();
        assert!(status.success());
        return;
    }
    use rune::{Key, KeyEvent, Mods};
    let mut app = App::new_surface(String::new());
    fixture(&mut app);
    app.load_fixture("assistant", "Neo", "[]");
    app.sessions.get_mut("assistant").unwrap().selection.get_or_insert_with(Default::default).agent = "neo".into();
    app.tabs[app.active].draft.text = "keep me".into();
    app.neo_lights.open = true;
    let mut rt = rune::Runtime::new(app, root, (1060.0, 840.0), rune::Env::default());
    rt.on_key = Some(super::navigation::on_key);
    // Production polls this too: without it a field-only test misses the composer stealing focus.
    rt.poll = Some(|a, _, _| a.sync_field_focus());
    let frame = |rt: &mut rune::Runtime<App>| { for _ in 0..5 { rt.frame(1.0 / 60.0); } };
    let click = |rt: &mut rune::Runtime<App>, name: &str| {
        let (x, y) = rt.find(name).unwrap_or_else(|| panic!("missing {name}"));
        rt.pointer_move(x, y);
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        frame(rt);
    };
    let key = |rt: &mut rune::Runtime<App>, key: Key| { rt.key(key.into()); frame(rt); };
    let select_all = |rt: &mut rune::Runtime<App>| {
        rt.key(KeyEvent { key: Key::Command('a'), mods: Mods { ctrl: !cfg!(target_os = "macos"), cmd: true, ..Default::default() } });
        frame(rt);
    };
    frame(&mut rt);
    click(&mut rt, "neo-rename");
    assert!(!rt.state.active_tab().draft.focused);
    assert!(rt.state.neo_lights.rename.as_ref().unwrap().focused);
    assert_eq!(rt.state.focused_field_mut().unwrap().selected().to_owned(), rt.state.neo_lights.name);
    key(&mut rt, Key::Text("xSky!".into()));
    assert_eq!(rt.state.neo_lights.rename.as_ref().unwrap().text, "xSky!");
    // Re-click the real field, not its state: it must remain editable, not dismiss/reset.
    click(&mut rt, "neo-name-input");
    assert!(rt.state.neo_lights.open);
    assert_eq!(rt.state.neo_lights.rename.as_ref().unwrap().text, "xSky!");
    key(&mut rt, Key::Home);
    key(&mut rt, Key::Delete);
    key(&mut rt, Key::End);
    key(&mut rt, Key::Backspace);
    assert_eq!(rt.state.neo_lights.rename.as_ref().unwrap().text, "Sky");
    select_all(&mut rt);
    key(&mut rt, Key::Backspace);
    assert!(rt.state.neo_lights.rename.as_ref().unwrap().text.is_empty());
    click(&mut rt, "neo-save-name");
    assert!(rt.state.neo_lights.rename.is_some());
    assert!(rt.state.modal.is_none(), "an empty name is not submitted");
    click(&mut rt, "neo-name-input");
    key(&mut rt, Key::Text("Sky".into()));
    key(&mut rt, Key::Enter);
    assert!(rt.state.neo_lights.rename.is_none());
    assert_eq!(crate::ui::neo::Lights::default().name, "Sky");
    click(&mut rt, "neo-rename");
    key(&mut rt, Key::Text("Pip".into()));
    click(&mut rt, "neo-save-name");
    assert!(rt.state.neo_lights.rename.is_none());
    assert_eq!(crate::ui::neo::Lights::default().name, "Pip");
    for cancel in 0..3 {
        click(&mut rt, "neo-rename");
        key(&mut rt, Key::Text("discard me".into()));
        if cancel == 2 { click(&mut rt, "neo-preview"); }
        if cancel == 1 { click(&mut rt, "neo-close"); } else { key(&mut rt, Key::Escape); }
        assert!(rt.state.neo_lights.rename.is_none());
        assert!(rt.state.neo_lights.open, "cancel leaves the studio open");
        assert_eq!(rt.state.neo_lights.name, "Pip");
        assert_eq!(crate::ui::neo::Lights::default().name, "Pip");
    }
    assert_eq!(rt.state.active_tab().draft.text, "keep me");
    click(&mut rt, "neo-close");
    assert!(!rt.state.neo_lights.open);
}

#[test]
fn neo_sidebar_poke_targets_only_the_visible_portrait() {
    for width in [390.,1200.] {
        let phone = width < 640.;
        let mut app = App::new_surface(String::new());
        app.window = [width,780.];
        app.neo_lights.reduced = false;
        app.neo_lights.look = Default::default();
        app.load_fixture("personal", "Neo", "[]");
        app.sessions.get_mut("personal").unwrap().selection.get_or_insert_with(Default::default).agent = "neo".into();
        open_history(&mut app);
        let mut rt = rune::Runtime::new(app,root,(width,780.),rune::Env::default());
        for _ in 0..35 { rt.frame(1./60.); }
        let (x,y) = rt.find("neo-sidebar-avatar").unwrap();
        if phone {
            rt.touch(1,rune::TouchPhase::Started,x,y,1.);
            rt.touch(1,rune::TouchPhase::Ended,x,y,1.05);
            rt.frame(1./60.);
            assert!(rt.state.sidebar.is_none());
            assert!(rt.find("neo-avatar").is_some());
            let (_,redraw) = rt.state.poll_chat_animation(0.78);
            assert!(redraw);
        } else {
            for i in 1..=4 {
                rt.pointer_down(x,y);
                rt.pointer_up(x,y);
                rt.frame(1./60.);
                assert_eq!(rt.find("neo-grumble").is_some(), i==4);
                assert_eq!(rt.find("neo-sidebar-avatar"),Some((x,y)));
            }
            rt.update(|a,_| { a.poll_chat_animation(3.); });
            rt.frame(1./60.);
            assert!(rt.find("neo-greeting").is_none());
            assert!(rt.find("neo-grumble").is_none());
        }
        assert!(rt.state.modal.is_none());
        assert_eq!(rt.state.neo_lights.look,Default::default());
    }
}

#[test]
fn phone_neo_avatar_touch_opens_paired_studio_and_returns_to_draft() {
    use neoism_protocol::agent::{AgentServerMessage::NeoProfile, NeoAvatar};
    let mut app = App::new_surface(String::new());
    fixture(&mut app);
    app.server.link.current = Some(crate::servers::Selection {
        endpoint: "wss://desk.invalid/mobile-device/session#pin".into(), auth_token: Some("token".into()), ..Default::default()
    });
    let (daemon, requests) = crate::daemon::Daemon::capture_numbered_requests();
    daemon.retarget(crate::daemon::Target { url: app.server.link.current.as_ref().unwrap().endpoint.clone(), auth_token: Some("token".into()), ..Default::default() });
    app.daemon = Some(daemon);
    app.connection = crate::app::Connection::Connected;
    app.workspace_ready = true;
    app.load_fixture("assistant", "Neo", "[]");
    app.sessions.get_mut("assistant").unwrap().selection.get_or_insert_with(Default::default).agent = "neo".into();
    app.tabs[app.active].draft.text = "keep me".into();
    let mut avatar = NeoAvatar { name: "Neo".into(), ..Default::default() };
    avatar.look.clay = Some(51);
    avatar.look.dough_plain = true;
    let snapshot = |request_id, avatar| NeoProfile { request_id, avatar, session: "socket".into(), error: None };
    assert!(app.apply_agent(snapshot(0, avatar.clone())));
    let mut rt = rune::Runtime::new(app, root, (320.0, 568.0), rune::Env::default());
    for _ in 0..10 { rt.frame(1.0 / 60.0); }
    for (i, key) in ["neo-avatar", "neo-close", "mobile-chat-title"].iter().enumerate() {
        let (x, y) = rt.find(key).unwrap();
        let t = i as f64;
        rt.touch(1, rune::TouchPhase::Started, x, y, t);
        rt.touch(1, rune::TouchPhase::Ended, x, y, t + 0.05);
        for _ in 0..10 { rt.frame(1.0 / 60.0); }
        assert_eq!(rt.find("neo-studio").is_some(), i != 1, "tap {key}");
        assert_eq!(rt.find("neo-rename").is_some(), i != 1);
        assert_eq!(rt.state.active_tab().draft.text, "keep me");
        assert!(rt.state.is_neo());
    }
    let tap = |rt: &mut rune::Runtime<App>, key: &str, t: f64| {
        let (x, y) = rt.find(key).unwrap();
        rt.touch(1, rune::TouchPhase::Started, x, y, t);
        rt.touch(1, rune::TouchPhase::Ended, x, y, t + 0.05);
        for _ in 0..5 { rt.frame(1.0 / 60.0); }
    };
    let edits = || requests().into_iter().filter(|(_, family, _)| *family == crate::daemon::Family::NeoProfile).collect::<Vec<_>>();
    assert_eq!(rt.state.neo_lights.avatar(),avatar);
    assert!(rt.find("neo-option-Loki").is_none());
    for name in crate::ui::neo::CLAY.into_iter().filter(|&name| name != "Loki") {
        assert!(rt.find(&format!("neo-option-{name}")).is_some(),"missing {name}");
    }
    assert!(rt.find("neo-sheet").is_none());
    tap(&mut rt, "neo-option-Cloud", 3.0);
    assert!(rt.find("neo-sheet").is_some());
    tap(&mut rt,"neo-style-Smooth",3.2);
    let sent = edits();
    assert_eq!(sent[0].2["change"]["Look"]["shape"], 6);
    assert!(sent[0].2["change"]["Look"].get("clay").is_none());
    assert_eq!(rt.state.neo_lights.look.shape, 0, "wait for confirmation");
    avatar.look.clay = None;
    avatar.look.shape = 6;
    assert!(rt.state.apply_agent(snapshot(sent[0].0, avatar.clone())));
    tap(&mut rt,"neo-done",3.5);
    assert!(rt.find("neo-sheet").is_none());
    tap(&mut rt, "neo-rename", 4.0);
    rt.state.neo_lights.rename.as_mut().unwrap().replace_text("Sky");
    tap(&mut rt, "neo-save-name", 5.0);
    let sent = edits();
    assert_eq!(sent[0].2["change"]["Name"], "Sky");
    assert_eq!(sent[0].2["expected"]["shape"], 6);
    avatar.name = "Sky".into();
    assert!(rt.state.apply_agent(snapshot(sent[0].0, avatar.clone())));
    assert_eq!(rt.state.neo_lights.avatar(), avatar);
    assert!(rt.find("neo-option-Snail").is_some());
    tap(&mut rt,"neo-option-Cloud",5.05);
    assert!(edits().is_empty(),"reopening should not write");
    let (_,before) = rt.find("neo-option-Circle").unwrap();
    let (_,fixed) = rt.find("neo-style-Smooth").unwrap();
    for (phase,y,t) in [(rune::TouchPhase::Started,before,5.06), (rune::TouchPhase::Moved,before-32.0,5.07),
                        (rune::TouchPhase::Ended,before-32.0,5.08)] {
        rt.touch(1,phase,40.0,y,t);
        rt.frame(1.0/60.0);
    }
    assert!(rt.find("neo-option-Circle").unwrap().1 < before);
    assert_eq!(rt.find("neo-style-Smooth").unwrap().1,fixed);
    assert!(rt.find("neo-colour-Cream").is_some());
    assert!(rt.find("neo-style-Textured").unwrap().0 < rt.find("neo-style-Smooth").unwrap().0);
    for (key,textured,t) in [("neo-style-Smooth",false,5.1),("neo-style-Textured",true,5.17)] {
        tap(&mut rt,key,t);
        let sent = edits();
        assert_eq!(sent.len(),1,"{key}");
        avatar.look.set_clay_style(textured);
        assert_eq!(sent[0].2["change"]["Look"],serde_json::json!(avatar.look));
        assert!(rt.state.apply_agent(snapshot(sent[0].0,avatar.clone())));
        for _ in 0..5 { rt.frame(1.0/60.0); }
    }
    tap(&mut rt,"neo-custom-colour",5.24);
    rt.state.neo_lights.colour_edit.as_mut().unwrap().replace_text("#147D92");
    tap(&mut rt,"neo-apply-colour",5.31);
    let sent = edits();
    avatar.look.shape_rgb=Some([20,125,146]);
    assert_eq!(sent[0].2["change"]["Look"],serde_json::json!(avatar.look));
    assert!(rt.state.apply_agent(snapshot(sent[0].0,avatar.clone())));
    for (i,(key,clay,color)) in [
        ("neo-option-Dough",Some(0),0), ("neo-colour-Mint",Some(0),6),
        ("neo-custom-colour",Some(0),6), ("neo-option-Snail",Some(50),6),
        ("neo-option-Wizard",Some(38),6), ("neo-option-Donut",Some(18),6),
        ("neo-option-Cloud",None,6), ("neo-option-Dough",Some(0),6),
        ("neo-option-Cloud",None,6),
    ].into_iter().enumerate() {
        let (_,y) = rt.find(key).unwrap_or_else(|| panic!("missing {key}"));
        if key.starts_with("neo-option-") {
            let (_,start) = rt.find("neo-option-Circle").unwrap();
            rt.update(|_,tx| tx.scroll_to_instant("neo-look",0.0,(y-start-10.0).max(0.0)));
            for _ in 0..5 { rt.frame(1.0/60.0); }
        }
        tap(&mut rt,key,5.4+i as f64*0.15);
        if key=="neo-custom-colour" {
            rt.state.neo_lights.colour_edit.as_mut().unwrap().replace_text("#3BB0BD");
            tap(&mut rt,"neo-apply-colour",5.4+i as f64*0.15+0.07);
            avatar.look.dough_rgb=Some([59,176,189]);
        }
        let sent = edits();
        assert_eq!(sent.len(),1,"{key} {:?}",rt.find(key));
        avatar.look.clay = clay;
        avatar.look.dough_color = color;
        assert_eq!(sent[0].2["change"]["Look"], serde_json::json!(avatar.look),"{key}");
        assert!(rt.state.apply_agent(snapshot(sent[0].0, avatar.clone())));
        for _ in 0..5 { rt.frame(1.0/60.0); }
        assert_eq!(rt.find("neo-colour-Cream").is_some(),matches!(clay,None|Some(0)));
        assert_eq!(rt.find("neo-style-Smooth").is_some(),clay.is_none());
        assert_eq!(rt.find("neo-style-Textured").is_some(),clay.is_none());
        assert_eq!(rt.find("neo-custom-colour").is_some(),matches!(clay,None|Some(0)));
        if key=="neo-option-Dough" {
            assert!(rt.state.neo_lights.look.clay_style());
            for _ in 0..30 { rt.frame(1.0/60.0); }
            let gap = rt.find("neo-custom-colour").unwrap().1 - rt.find("neo-done").unwrap().1;
            assert!(gap < 55.0, "Dough colour row gap: {gap}");
            let time = 5.4+i as f64*0.15;
            let (x,y) = rt.find("neo-sheet-handle").unwrap();
            rt.touch(1,rune::TouchPhase::Started,x,y,time+0.06);
            rt.touch(1,rune::TouchPhase::Moved,x,y+70.0,time+0.07);
            rt.touch(1,rune::TouchPhase::Ended,x,y+70.0,time+0.08);
            for _ in 0..5 { rt.frame(1.0/60.0); }
            assert!(rt.find("neo-sheet").is_none());
            tap(&mut rt,key,time+0.09);
            assert!(rt.find("neo-sheet").is_some());
            assert!(edits().is_empty());
        }
    }
    rt.update(|_,tx| tx.scroll_to_instant("neo-look",0.0,0.0));
    for _ in 0..5 { rt.frame(1.0/60.0); }
    tap(&mut rt, "neo-option-Pebble", 8.0);
    let pending = edits()[0].0;
    rt.state.apply_inbound(crate::daemon::Inbound::Disconnected("offline".into()));
    rt.state.connection = crate::app::Connection::Connected;
    assert!(!rt.state.apply_agent(snapshot(pending, Default::default())));
    assert_eq!(rt.state.neo_lights.avatar(), avatar);
    assert!(rt.state.poll_neo_profile(&mut rune::Tx::default()));
    assert!(rt.state.modal.is_some());
    assert_eq!(rt.state.active_tab().draft.text, "keep me");
    super::new_chat(&mut rt.state);
    assert!(!rt.state.neo_lights.open);
}

#[test]
fn neo_ordinary_activity_keeps_the_turn_disclosure() {
    let mut app = App::new_surface(String::new());
    fixture(&mut app);
    app.focused_view = true;
    app.load_fixture("assistant", "Neo", r#"[
        {"id":"prompt","kind":"User","role":"User","text":"Check the notes"},
        {"id":"call","kind":"Tool","role":"Assistant","tool":"bash","title":"List notes","text":"notes.txt","status":"completed"},
        {"id":"reply","kind":"Assistant","role":"Assistant","text":"Found notes."}
    ]"#);
    let session = app.sessions.get_mut("assistant").unwrap();
    session.selection.get_or_insert_with(Default::default).agent = "neo".into();
    session.streaming = true;
    let mut rt = rune::Runtime::new(app, root, (390.0, 844.0), rune::Env::default());
    for _ in 0..30 { rt.frame(1.0 / 60.0); }
    assert!(rt.elements().iter().any(|e| e.text.as_deref() == Some("Working")));
    rt.state.sessions.get_mut("assistant").unwrap().streaming = false;
    rt.invalidate();
    for _ in 0..30 { rt.frame(1.0 / 60.0); }
    for label in ["Worked", "· 1 step"] {
        assert!(rt.elements().iter().any(|e| e.text.as_deref() == Some(label)));
    }
    let (x, y) = rt.find("work-line").unwrap();
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.sessions["assistant"].open_turns.contains("prompt"));
    assert!(rt.find("neo-open-task").is_none());
}

#[test]
fn linked_build_footer_hydrates_without_sidebar_and_tracks_queued_reuse() {
    use neoism_protocol::agent::{AgentClientMessage as C, AgentServerMessage as M};
    let id = "ses_d7042a2a6ffeXYRhHQpZx9QfOX";
    for paired in [true, false] {
        let mut app = App::new_surface(String::new());
        fixture(&mut app);
        app.connection = crate::app::Connection::Connected;
        app.workspace_ready = true;
        if paired { app.server.link.current = Some(crate::servers::Selection { endpoint: "wss://phone.invalid/mobile-device/session".into(), ..Default::default() }); }
        app.chat_chrome.neo_placement = super::NeoPlacement::Footer;
        app.load_fixture("assistant", "Neo", "[]");
        app.sessions.get_mut("assistant").unwrap().selection.get_or_insert_with(Default::default).agent = "neo".into();
        let rows = serde_json::json!([
            {"id":"q1","kind":"User","role":"User","text":"Check sync"},
            {"id":"prt_start","kind":"Tool","role":"Assistant","tool":"neo_task","title":"NeoTask","status":"completed","text":"Investigate sync","detail":format!("task_id: {id} (use this to check or continue the subagent task)\nstatus: running")},
            {"id":"ans1","kind":"Assistant","role":"Assistant","text":"Checking the phone."},
            {"id":"q2","kind":"User","role":"User","text":"Include desktop"},
            {"id":"prt_again","kind":"Tool","role":"Assistant","tool":"neo_task","title":"NeoTask","status":"completed","text":"Check desktop","detail":format!("task_id: {id}\nstatus: queued\nqueue: 1")},
            {"id":"ans2","kind":"Assistant","role":"Assistant","text":"Included desktop."}
        ]);
        app.apply_agent(M::HistoryChunk { session_id: "assistant".into(), messages: serde_json::from_value(rows).unwrap(), next_cursor: None });
        app.agent_sent.borrow_mut().clear();
        let mut rt = rune::Runtime::new(app, root, if paired { (390.0,844.0) } else { (1160.0,790.0) }, rune::Env::default());
        let settle = |rt: &mut rune::Runtime<App>| for _ in 0..10 { rt.frame(1.0 / 60.0); };
        settle(&mut rt);
        assert!(rt.find("neo-task-loader").is_none());
        assert_eq!(rt.state.agent_sent.borrow().iter().filter(|wire| matches!(serde_json::from_str::<C>(wire), Ok(C::GetNeoTaskActivity { session_id }) if session_id == id)).count(), 1);
        for (activity, label) in [("running", "Check desktop"), ("permission", "Needs permission"), ("idle", "Completed")] {
            let event = M::CatalogActivity { session_id: id.into(), activity: activity.into(), neo_completed: activity == "idle" };
            rt.update(|a, _| assert!(a.apply_inbound(crate::daemon::Inbound::Agent(Box::new(event)))));
            settle(&mut rt);
            assert!(rt.elements().iter().any(|e| e.text.as_deref() == Some(label)), "{label}");
            assert_eq!(rt.find("neo-task-loader").is_some(), activity == "running");
            if activity == "running" { assert!(rt.state.running_tools()); }
        }
    }
}

#[test]
fn neo_placement_links_are_independent_of_disclosure_and_each_other() {
    use super::NeoPlacement::*;
    use neoism_protocol::agent::AgentServerMessage::CatalogActivity;
    for placement in [Above, Below, Footer] {
        for paired in [false, true] {
            let mut app = App::new_surface(String::new());
            fixture(&mut app);
            if paired {
                app.server.link.current = Some(crate::servers::Selection {
                    endpoint: "wss://desk.invalid/mobile-device/session#pin".into(),
                    auth_token: Some("test".into()), temporary: true, ..Default::default()
                });
                assert!(app.paired_chat_device());
            }
            app.chat_chrome.neo_placement = placement;
            app.load_fixture("assistant", "Neo", r#"[
                {"id":"prompt","kind":"User","role":"User","text":"Check two projects"},
                {"id":"one","kind":"Tool","role":"Assistant","title":"Investigate startup","tool":"neo_task","text":"task_id: preview-history-3"},
                {"id":"two","kind":"Tool","role":"Assistant","title":"Review changes","tool":"neo_task","text":"task_id: preview-history-2"},
                {"id":"reply","kind":"Assistant","role":"Assistant","text":"Checking both projects."}
            ]"#);
            app.sessions.get_mut("assistant").unwrap().selection.get_or_insert_with(Default::default).agent = "neo".into();
            let activity = |value: &str| CatalogActivity { session_id: "preview-history-3".into(), activity: value.into(), neo_completed: false };
            app.apply_agent(activity("running"));
            let mut rt = rune::Runtime::new(app, root, if paired { (390.0, 844.0) } else { (1180.0, 850.0) }, rune::Env::default());
            let settle = |rt: &mut rune::Runtime<App>| for _ in 0..30 { rt.frame(1.0 / 60.0); };
            let click = |rt: &mut rune::Runtime<App>, key: &str| {
                let (x,y) = rt.find(key).unwrap_or_else(|| panic!("{placement:?} paired={paired} {key}"));
                rt.pointer_down(x,y);
                rt.pointer_up(x,y);
                settle(rt);
            };
            settle(&mut rt);
            assert!(rt.find("neo-task-loader").is_some(), "{placement:?} paired={paired}");
            assert!(rt.elements().iter().any(|e| e.text.as_deref() == Some("Investigating")));
            assert!(rt.state.running_tools());
            let y = rt.find("neo-open-task").unwrap().1;
            let reply = rt.elements().into_iter().find(|e| e.text.as_deref() == Some("Checking both projects.")).unwrap().rect;
            assert_eq!(y < reply[1], placement == Above);
            let elements = rt.elements();
            let rect = |key: &str| elements.iter().find(|e| e.key.as_deref() == Some(key)).unwrap().rect;
            let [x, top, _, h] = rect("neo-reply-tail");
            let [ax, ay, aw, ah] = rect("neo-portrait:reply");
            let scale = rt.state.ty.scale();
            assert!((x - (ax + aw + 5.0 * scale)).abs() < 1.0);
            assert!((top + h - (ay + ah + 5.0 * scale)).abs() < 1.0);
            assert_eq!(top + h > y, placement != Below);
            assert!(rt.find("work-line").unwrap().1 < reply[1]);
            assert_eq!(elements.iter().filter(|e| e.text.as_deref() == Some("· 2 steps")).count(), 1);
            click(&mut rt, "work-line");
            assert!(rt.state.sessions["assistant"].open_turns.contains("prompt"));
            assert_eq!(rt.state.active_session().as_deref(), Some("assistant"));
            click(&mut rt, "work-line");
            rt.state.apply_agent(activity("idle"));
            rt.invalidate();
            settle(&mut rt);
            assert!(rt.find("neo-task-loader").is_none());
            assert!(!rt.state.running_tools());
            assert!(rt.elements().iter().any(|e| e.text.as_deref() == Some("Idle")));
            rt.state.neo_completed.insert("preview-history-3".into());
            rt.invalidate();
            settle(&mut rt);
            assert!(rt.elements().iter().any(|e| e.text.as_deref() == Some("Completed")));
            click(&mut rt, "work-line");
            assert!(rt.state.sessions["assistant"].open_turns.contains("prompt"));
            click(&mut rt, "work-line");
            click(&mut rt, if paired { "neo-open-task:1" } else { "neo-open-task" });
            assert_eq!(rt.state.active_session().as_deref(), Some(if paired { "preview-history-2" } else { "preview-history-3" }));
            assert!(!rt.state.is_neo());
            assert!(rt.state.sessions["assistant"].open_turns.is_empty());
        }
    }
}

#[test]
fn delegated_build_prompt_owns_its_work_across_history_pages() {
    use neoism_protocol::agent::AgentServerMessage as M;
    let mut app = App::new_surface(String::new());
    app.set_focused_view(true);
    app.open_conversation("build");
    // The mapper emits one System/neo_message prompt, not a User or a peer notification.
    let mut rows: Vec<neoism_protocol::agent::HistoryMessage> = serde_json::from_value(serde_json::json!([
        {"id":"previous","kind":"User","role":"User","text":"Previous request"},
        {"id":"prior","kind":"Assistant","role":"Assistant","text":"Previous answer"},
        {"id":"msg_task","kind":"System","role":"System","tool":"neo_message","author":"Neo","title":"Agent message","text":"Update the paired appearance editor."},
        {"id":"a","kind":"Tool","role":"Assistant","tool":"compose","status":"completed"},
        {"id":"progress","kind":"Assistant","role":"Assistant","text":"Removing the heading."},
        {"id":"b","kind":"Tool","role":"Assistant","tool":"read","status":"completed"},
        {"id":"c","kind":"Tool","role":"Assistant","tool":"apply_patch","status":"completed"},
        {"id":"d","kind":"Tool","role":"Assistant","tool":"compose","status":"completed"},
        {"id":"e","kind":"Tool","role":"Assistant","tool":"compose","status":"completed"},
        {"id":"final","kind":"Assistant","role":"Assistant","text":"Removed the heading.","status":"Build"}
    ])).unwrap();
    app.apply_agent(M::HistoryChunk { session_id:"build".into(), messages:rows.split_off(5), next_cursor:Some("older".into()) });
    app.sessions.get_mut("build").unwrap().loading_older = true;
    app.apply_agent(M::HistoryChunk { session_id:"build".into(), messages:rows, next_cursor:None });
    let mut rt = rune::Runtime::new(app, root, (1220.0, 900.0), rune::Env::default());
    for _ in 0..30 { rt.frame(1.0/60.0); }
    let (x,y) = rt.find("work-line").unwrap();
    assert!(rt.find("msg:msg_task").unwrap().1 < y && y < rt.find("msg:progress").unwrap().1,
        "work must follow the delegated prompt, not the previous request");
    assert!(rt.elements().iter().any(|e| e.text.as_deref().is_some_and(|t| t.starts_with("5 steps"))));
    assert!(rt.find("msg:c").is_none());
    rt.pointer_move(x,y);
    rt.pointer_down(x,y);
    rt.pointer_up(x,y);
    for _ in 0..30 { rt.frame(1.0/60.0); }
    assert!(rt.find("msg:c").is_some() && rt.find("msg:final").is_some());
}

#[test]
fn regular_work_disclosure_precedes_reply_and_reveals_tools() {
    use neoism_protocol::agent::AgentServerMessage as M;
    for width in [1220.0, 390.0] {
        for live in [false, true] {
            let mut app = App::new_surface(String::new());
            app.set_focused_view(crate::config::focused_view(&serde_json::json!({})));
            if width == 390.0 {
                app.server.link.current = Some(crate::servers::Selection {
                    endpoint: "wss://preview.invalid/mobile-device/session".into(),
                    auth_token: Some("fixture".into()), ..Default::default()
                });
                assert!(app.paired_chat_device());
            }
            let session_id = "regular".to_owned();
            app.open_conversation(&session_id);
            let mut messages: Vec<neoism_protocol::agent::HistoryMessage> = serde_json::from_value(serde_json::json!([
                {"id":"ask","kind":"User","role":"User","text":"Check the onboarding shortcut."},
                {"id":"read","kind":"Tool","role":"Assistant","tool":"read","title":"Read shortcuts.md","text":"Open workspace: Cmd+O","status":"completed"},
                {"id":"check","kind":"Tool","role":"Assistant","tool":"bash","title":"Run shortcut tests","text":"2 tests passed","status":"completed"},
                {"id":"answer","kind":"Assistant","role":"Assistant","text":"Both shortcut tests passed."}
            ])).unwrap();
            let updates = if live { messages.split_off(1) } else { Vec::new() };
            app.apply_agent(M::HistoryChunk { session_id:session_id.clone(), messages, next_cursor:None });
            if live {
                app.apply_agent(M::CatalogActivity {session_id:session_id.clone(), activity:"running".into(), neo_completed:false});
                for message in updates {
                    app.apply_agent(M::MessageUpdated {session_id:session_id.clone(), message, parent_message_id:None});
                }
            }
            assert!(!app.is_neo());
            let mut rt = rune::Runtime::new(app, root, (width,844.0), rune::Env::default());
            let settle = |rt: &mut rune::Runtime<App>| for _ in 0..35 { rt.frame(1.0/60.0); };
            settle(&mut rt);
            let (_, y) = rt.find("work-line").expect("regular turn should have a disclosure");
            let label = if live { "Working" } else { "Worked" };
            assert!(rt.elements().iter().any(|el| el.text.as_deref() == Some(label)));
            assert!(rt.find("msg:ask").unwrap().1 < y && y < rt.find("msg:answer").unwrap().1 && y < 844.0);
            assert!(rt.find("msg:check").is_none());
            for expanded in [true, false] {
                let (x, y) = rt.find("work-line").unwrap();
                if width == 390.0 {
                    let t = if expanded { 1.0 } else { 2.0 };
                    rt.touch(1, rune::TouchPhase::Started, x, y, t);
                    rt.touch(1, rune::TouchPhase::Ended, x, y, t + 0.05);
                } else {
                    rt.pointer_move(x, y);
                    rt.pointer_down(x, y);
                    rt.pointer_up(x, y);
                }
                settle(&mut rt);
                assert_eq!(rt.find("msg:check").is_some(), expanded, "{width} {label}");
            }
            if live {
                rt.update(|a, _| { a.apply_agent(M::SessionIdle { session_id }); });
                settle(&mut rt);
                assert!(rt.elements().iter().any(|el| el.text.as_deref() == Some("Worked")));
                assert!(rt.find("work-line").unwrap().1 < rt.find("msg:answer").unwrap().1);
            }
        }
    }
}

#[test]
fn reply_tasks_native() {
    use crate::agent::task_state::host;
    use rune::render::{Gpu, Offscreen, Renderer, OFFSCREEN_FORMAT, write_png};
    let capture = std::env::var("NEOISM_TASK_CAPTURE").ok().map(|prefix| (prefix, Gpu::headless()));
    let source = "- [] Review notes\n- [ ] Review notes\n  - [X] Follow the [guide](https://example.invalid) and confirm the details on a narrow screen\n- [x] Finish\n\n```md\n- [] Example\n```";
    for (w, h, neo) in [(1120, 740, false), (1120, 740, true), (390, 844, false), (390, 844, true)] {
        let mut app = App::new_surface(String::new());
        app.window = [w as f32, h as f32];
        app.ty.size = if w == 390 { 17.0 } else { 15.0 };
        app.chat_chrome.chat_width_percent = None;
        let (daemon, requests) = crate::daemon::Daemon::capture_requests();
        app.daemon = Some(daemon);
        if w == 390 {
            app.server.link.current = Some(crate::servers::Selection {
                endpoint: "wss://preview.invalid/mobile-device/session".into(), auth_token: Some("fixture".into()), ..Default::default()
            });
        }
        app.connection = crate::app::Connection::Connected;
        app.load_fixture("jobs", "Tasks", &serde_json::json!([{"id":"reply","kind":"Assistant","role":"Assistant","text":source}]).to_string());
        if neo { app.sessions.get_mut("jobs").unwrap().selection.get_or_insert_with(Default::default).agent = "neo".into(); }
        let mut rt = chat_runtime(app, (w as f32, h as f32));
        for _ in 0..60 { rt.frame(1.0 / 60.0); }
        let _ = requests();
        assert_eq!(rt.state.is_neo(), neo);
        let (x,y) = rt.find("control").expect("native checkbox");
        let key = host(&rt.state);
        for checked in [true, false] {
            if w == 390 {
                let time = if checked { 2.0 } else { 3.0 };
                rt.touch(1, rune::TouchPhase::Started, x, y, time);
                rt.touch(1, rune::TouchPhase::Ended, x, y, time + 0.04);
            } else {
                rt.pointer_move(x,y);
                rt.pointer_down(x,y);
                rt.pointer_up(x,y);
            }
            for _ in 0..24 { rt.frame(1.0 / 60.0); }
            assert_eq!(rt.state.reply_tasks.get(&key, "jobs", "reply"), Some(&[(2, checked)].into()), "{w} neo={neo} at {x},{y}");
            if checked && let Some((prefix, gpu)) = &capture {
                let target = Offscreen::with_format(&gpu.device, w, h, OFFSCREEN_FORMAT);
                let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
                renderer.prepare(&gpu.device, &gpu.queue, &mut rt.text.atlas, &rt.instances, (w, h));
                renderer.upload_images(&gpu.device, &gpu.queue, &mut rt.images);
                let mut enc = gpu.device.create_command_encoder(&Default::default());
                renderer.draw(&mut enc, &target.view, [0.0, 0.0, 0.0, 1.0]);
                target.copy(&mut enc);
                renderer.submit(&gpu.queue, enc);
                write_png(std::path::Path::new(&format!("{prefix}-{w}-{neo}.png")), w, h, &target.read(&gpu.device)).unwrap();
            }
        }
        rt.pointer_move(x+20.0,y);
        rt.pointer_down(x+20.0,y);
        rt.pointer_move(x+95.0,y);
        rt.pointer_up(x+95.0,y);
        assert!(rt.selected_text().is_some());
        assert_eq!(rt.state.sessions["jobs"].messages[0].text, source);
        assert!(requests().is_empty());
        assert_eq!(rt.state.reply_tasks.get(&key, "jobs", "reply"), Some(&[(2, false)].into()));
    }
}

#[test]
fn desktop_linked_build_returns_to_neo_reading_position() {
    use rune::render::{Gpu, Offscreen, Renderer, OFFSCREEN_FORMAT, write_png};
    let mut output = std::env::var("NEOISM_LINK_CAPTURE").ok().map(|prefix| {
        let gpu = Gpu::headless();
        let target = Offscreen::with_format(&gpu.device, 1220, 790, OFFSCREEN_FORMAT);
        let renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
        (prefix, gpu, target, renderer)
    });
    let mut capture = |rt: &mut rune::Runtime<App>, name: &str| {
        let Some((prefix, gpu, target, renderer)) = output.as_mut() else { return };
        renderer.prepare(&gpu.device, &gpu.queue, &mut rt.text.atlas, &rt.instances, (1220, 790));
        renderer.upload_images(&gpu.device, &gpu.queue, &mut rt.images);
        let mut enc = gpu.device.create_command_encoder(&Default::default());
        renderer.draw(&mut enc, &target.view, [0.0, 0.0, 0.0, 1.0]);
        target.copy(&mut enc);
        renderer.submit(&gpu.queue, enc);
        write_png(std::path::Path::new(&format!("{prefix}-{name}.png")), 1220, 790, &target.read(&gpu.device)).unwrap();
    };
    let settle = |rt: &mut rune::Runtime<App>, frames| {
        for _ in 0..frames {
            rt.update(|a, tx| { a.conversations_keep_scroll(tx); });
            rt.frame(1.0 / 60.0);
        }
    };
    let press = |rt: &mut rune::Runtime<App>, key: &str| {
        let (x,y) = rt.find(key).unwrap_or_else(|| panic!("missing {key}"));
        assert!((0.0..790.0).contains(&y), "{key} y={y}");
        rt.pointer_move(x,y);
        assert!(matches!(rt.cursor(), rune::Cursor::Pointer), "disabled {key}");
        rt.pointer_down(x,y);
        rt.pointer_up(x,y);
    };
    for (bottom, existing, tabs, cross) in [
        (false,true,true,true), (false,false,true,true), (false,true,true,false),
        (true,false,true,false), (false,false,false,false),
    ] {
        let mut app = App::new_surface(String::new());
        app.set_content_tabs_visible(tabs);
        let source = app.workspace_id.clone();
        if cross {
            app.open_workspace(crate::workspace::Opening { id: "notes".into(), title: "Notes".into(),
                cwd: "/projects/notes".into(), target: None, link: Default::default() });
        }
        if existing {
            app.cwd = "/projects/notes".into();
            app.load_fixture("preview-history-3", "Build", r#"[{"id":"check","kind":"User","role":"User","text":"Check the notes"}]"#);
            if cross { app.close_tab(0); }
        }
        app.select_workspace(0);
        if cross && !existing {
            app.threads.push(serde_json::from_value(serde_json::json!({"session_id":"preview-history-3", "title":"Build", "directory":"/projects/notes"})).unwrap());
        }
        app.cwd = "/".into();
        let replies = |range: std::ops::Range<usize>| range.map(|i| serde_json::json!({
            "id":format!("r{i}"), "kind":"Assistant", "role":"Assistant", "text":format!("Conversation reply {i}")
        }));
        let mut rows: Vec<_> = replies(0..80).collect();
        rows.extend(serde_json::json!([
            {"id":"prompt","kind":"User","role":"User","text":"Check the notes"},
            {"id":"task","kind":"Tool","role":"Assistant","tool":"neo_task","text":"task_id: preview-history-3"},
            {"id":"reply","kind":"Assistant","role":"Assistant","text":"Checking."},
            {"id":"notice","kind":"System","role":"Assistant","text":"Subagent finished.\ntask_id: preview-history-3\nstatus: completed"}
        ]).as_array().unwrap().iter().cloned());
        if !bottom { rows.extend(replies(80..140)); }
        app.load_fixture("assistant", "Neo", &serde_json::to_string(&rows).unwrap());
        app.close_tab(0);
        if !tabs { app.chat_navigation.view = Some(app.active_tab().id); }
        app.sessions.get_mut("assistant").unwrap().selection.get_or_insert_with(Default::default).agent = "neo".into();
        app.hide_neo_session("assistant");
        app.images = Some(rune::ImageCache::new(std::sync::Arc::new(|| {})));
        app.window = [1220.0, 790.0];
        open_history(&mut app);
        let mut rt = rune::Runtime::with_text(app, root, (1220.0, 790.0), rune::Env::new(true, 1.0),
            rune::text::TextSystem::new(crate::FONTS, (crate::ui::fonts::CHAT_SLOT, crate::ui::fonts::MONO)));
        settle(&mut rt, 30);
        if !bottom {
            rt.update(|_, tx| tx.scroll_center_in_instant("conversation:assistant", "msg:reply"));
            settle(&mut rt, 25);
        }
        let before = rt.find("neo-open-task").unwrap().1;
        if existing && cross { capture(&mut rt, "source"); }
        press(&mut rt, "neo-open-task");
        settle(&mut rt, 45);
        assert_eq!(rt.state.active_session().as_deref(), Some("preview-history-3"));
        assert_eq!(rt.state.workspace_active, usize::from(cross));
        if existing && cross { capture(&mut rt, "build"); }
        if !existing {
            rt.update(|a, _| {
                a.apply_agent(neoism_protocol::agent::AgentServerMessage::HistoryChunk {
                    session_id: "preview-history-3".into(), messages: vec![], next_cursor: None,
                });
                a.cwd = "/projects/notes".into();
            });
            settle(&mut rt, 8);
        }
        rt.update(|a, _| a.with_workspace(&source, |a| {
            let s = a.sessions.get_mut("assistant").unwrap();
            let page = replies(150..195).map(|r| serde_json::from_value(r).unwrap());
            if bottom { s.messages.extend(page); } else { s.messages.splice(0..0, page); }
            s.structure += 1;
        }));
        for pass in 0..2 {
            let mut delayed = Vec::new();
            if pass == 1 && !bottom {
                rt.update(|a, _| a.with_workspace(&source, |a| {
                    let s = a.sessions.get_mut("assistant").unwrap();
                    delayed.extend(s.messages.drain(..130));
                    s.structure += 1;
                }));
            }
            press(&mut rt, "desktop-prev-tab");
            if !delayed.is_empty() {
                settle(&mut rt, 10);
                rt.update(|a, _| {
                    let s = a.sessions.get_mut("assistant").unwrap();
                    s.messages.splice(0..0, delayed);
                    s.structure += 1;
                });
            }
            settle(&mut rt, 45);
            assert_eq!(rt.state.active_session().as_deref(), Some("assistant"));
            assert_eq!(rt.state.workspace_id, source);
            if existing && cross && pass == 0 { capture(&mut rt, "returned"); }
            let s = &rt.state.sessions["assistant"];
            let (y,max) = s.scroll.get();
            if bottom {
                assert!(max > 2000.0 && max-y < 2.0 && s.following_bottom.get(), "{pass}: {y}/{max}");
            } else {
                let after = rt.find("neo-open-task").map(|p| p.1);
                assert!(after.is_some_and(|v| (v-before).abs() < 2.0), "{pass}: {before} -> {after:?} at {y}/{max}");
            }
            press(&mut rt, "desktop-next-tab");
            settle(&mut rt, 12);
            assert_eq!(rt.state.workspace_active, usize::from(cross));
            assert_eq!(rt.state.active_session().as_deref(), Some("preview-history-3"));
        }
        if !bottom {
            press(&mut rt, "desktop-prev-tab");
            settle(&mut rt, 1);
            rt.wheel(790.0, 360.0, 120.0);
            rt.update(|_, tx| tx.scroll_to_instant("conversation:assistant", 0.0, 100.0));
            settle(&mut rt, 15);
            assert!(rt.state.sessions["assistant"].scroll.get().0 < 500.0);
            if tabs {
                rt.update(|a, _| a.open_conversation("another"));
                settle(&mut rt, 30);
                press(&mut rt, "desktop-prev-tab");
                settle(&mut rt, 30);
                assert_eq!(rt.state.active_session().as_deref(), Some("assistant"));
                press(&mut rt, "desktop-next-tab");
                settle(&mut rt, 30);
                assert_eq!(rt.state.active_session().as_deref(), Some("another"));
            }
        }
    }
}

#[test]
fn paired_foreground_status_tracks_link_and_completion() {
    use crate::{app::Connection, daemon::Inbound};
    use neoism_protocol::agent::AgentServerMessage as M;
    for (neo, long) in [(false, false), (true, false), (false, true), (true, true)] {
        let mut app = App::new_surface(String::new());
        app.window = [390.0,844.0];
        app.server.link.current = Some(crate::servers::Selection {
            endpoint:"wss://phone.invalid/mobile-device/session".into(), name:"Test computer".into(),
            auth_token:Some("fixture".into()), ..Default::default()
        });
        app.apply_inbound(Inbound::Connected { again:false });
        let mut rows: Vec<_> = (0..if long { 80 } else { 0 }).map(|i| serde_json::json!({
            "id":format!("a{i}"), "kind":"Assistant", "role":"Assistant", "text":"Earlier reply."
        })).collect();
        rows.push(serde_json::json!({"id":"ask","kind":"User","role":"User","text":"Check the guide."}));
        app.load_fixture("active", "Active", &serde_json::to_string(&rows).unwrap());
        if neo { app.sessions.get_mut("active").unwrap().selection.get_or_insert_with(Default::default).agent="neo".into(); }
        let running = || M::CatalogActivity {session_id:"active".into(),activity:"running".into(),neo_completed:false};
        let mut rt = rune::Runtime::new(app, |a, cx| root(a, cx).child(super::device_trigger(a).absolute(0.0, 0.0)), (390.0,844.0),rune::Env::default());
        rt.poll = Some(|a,clock,tx| {
            a.conversations_keep_scroll(tx);
            let (wait,changed) = a.poll_chat_animation(clock);
            if let Some(delay) = wait { tx.wake_after(delay); }
            changed
        });
        let key = if neo { "neo-typing" } else if long { "activity-pinned" } else { "activity" };
        for _ in 0..20 { rt.frame(1.0/60.0); }
        for step in 0..=13 {
            rt.update(|a,_| { match step {
                9 if neo => {
                    // Neo can resume with only a runtime snapshot, no QueueUpdate.
                    a.apply_agent(M::RuntimeSnapshot { session_id: "active".into(), snapshot: neoism_protocol::agent::AgentRuntimeSnapshot {
                        execution: Some(neoism_protocol::agent::ExecutionActivity { root_session_id: "active".into(), ..Default::default() }),
                        ..Default::default()
                    }});
                }
                0 | 2 | 9 => { a.apply_agent(running()); }
                1 => { a.apply_inbound(Inbound::Woke); }
                3 | 6 | 10 => { a.apply_inbound(Inbound::Disconnected("lost".into())); }
                4 => { a.apply_inbound(Inbound::Connecting); }
                5 | 7 | 11 => { a.apply_inbound(Inbound::Connected { again:true }); }
                8 | 13 => { a.apply_inbound(Inbound::PairedRecovered); }
                _ => { a.apply_agent(M::SessionIdle {session_id:"active".into()}); }
            }});
            let online = matches!(step,0..=2|8|9|13);
            let working = matches!(step,0..=2|9);
            for frame in 0..if step == 2 { 180 } else { 6 } {
                if step == 2 && frame % 10 == 0 { rt.update(|a,_| { a.apply_agent(running()); }); }
                rt.frame(1.0/60.0);
                assert_eq!(rt.state.connection == Connection::Connected && rt.state.workspace_ready, !matches!(step,3|4|6|10));
                assert!(rt.find(if online { "selector-green" } else { "selector-gray" }).is_some());
                if !long || frame > 1 || !working {
                    // presented also includes exiting nodes, find only includes mounted rows.
                    assert_eq!(rt.find(key).is_some(), working, "{key} step {step} frame {frame}");
                    if step == 2 { assert!(rt.presented(key).is_some_and(|(_, opacity)| opacity > 0.0)); }
                }
            }
        }
    }
}

fn bind_phone_outbox(app: &mut App, url: &str, dir: &std::path::Path) {
    let (daemon, _) = crate::daemon::Daemon::capture_requests();
    daemon.retarget(crate::daemon::Target { url:url.into(), auth_token:Some("test".into()), ..Default::default() });
    app.daemon = Some(daemon);
    app.server.link.current = Some(crate::servers::Selection {endpoint:url.into(), auth_token:Some("test".into()), ..Default::default()});
    app.mobile_outbox.bind(url,"test",dir);
    app.connection = crate::app::Connection::Connected;
    app.workspace_ready = true;
    app.apply_agent(neoism_protocol::agent::AgentServerMessage::MobilePromptReady);
}

#[test]
fn desktop_regular_first_frame_crafting() {
    use neoism_protocol::agent::AgentServerMessage as M;
    use rune::render::{Gpu, Offscreen, Renderer, OFFSCREEN_FORMAT, write_png};
    let mut app = App::new_surface(String::new());
    app.daemon = Some(crate::daemon::Daemon::capture_requests().0);
    app.connection = crate::app::Connection::Connected;
    app.workspace_ready = true;
    app.window = [1252., 800.];
    app.pal = crate::ui::theme::palette("neoism_dark");
    new_chat_tab(&mut app);
    let mut rt = chat_runtime(app, (1252., 800.));
    for _ in 0..40 { rt.frame(1./60.); }
    let mut capture = std::env::var("NEOISM_CRAFT_CAPTURE").ok().map(|prefix| {
        let gpu = Gpu::headless();
        let target = Offscreen::with_format(&gpu.device,1252,800,OFFSCREEN_FORMAT);
        let renderer = Renderer::new(&gpu.device,OFFSCREEN_FORMAT);
        (prefix,gpu,target,renderer)
    });
    let mut frame = |rt: &mut rune::Runtime<App>, name: &str, visible: bool| {
        rt.update(|a,tx| { a.conversations_keep_scroll(tx); a.tick_activity(); });
        rt.frame(1./60.);
        if let Some((prefix,gpu,target,renderer)) = &mut capture {
            renderer.prepare(&gpu.device,&gpu.queue,&mut rt.text.atlas,&rt.instances,(1252,800));
            renderer.upload_images(&gpu.device,&gpu.queue,&mut rt.images);
            let mut enc = gpu.device.create_command_encoder(&Default::default());
            renderer.draw(&mut enc,&target.view,[0.,0.,0.,1.]);
            target.copy(&mut enc); renderer.submit(&gpu.queue,enc);
            let pixels = target.read(&gpu.device);
            write_png(std::path::Path::new(&format!("{prefix}-{name}.png")),1252,800,&pixels).unwrap();
            // Scan the label column, including the pinned slot. A clipped word or
            // second copy must fail even when the layout reports full opacity.
            let mut ink = 0;
            let mut first = 800;
            let mut last = 0;
            let bottom = if name == "creating" { 628 } else { 730 };
            for (y, line) in pixels.chunks_exact(1252*4).enumerate().take(bottom).skip(86) {
                let bright = line[250*4..360*4].chunks_exact(4).filter(|p| p[..3].iter().all(|v| *v > 150)).count();
                if bright > 0 { ink += bright; first = first.min(y); last = y; }
            }
            eprintln!("{name}: {ink} bright label pixels, rows {first}..{last}");
            assert!(if visible { ink > 100 && last - first < 32 } else { ink == 0 }, "{name}");
        }
        assert_eq!(rt.state.activity.is_some(), visible, "{name}");
        if visible {
            let (rect, alpha) = rt.presented("activity").unwrap_or_else(|| panic!("missing {name}"));
            assert!(alpha > 0.95 && rect[3] > 20. && rect[1] < 600., "{name}: {rect:?} {alpha}");
            assert!(rt.find("activity-pinned").is_none(), "{name}");
        }
    };
    rt.update(|a,_| a.create_thread(a.active,"Check the guide".into()));
    frame(&mut rt,"creating",true);
    rt.update(|a,_| { a.apply_agent(M::ThreadCreated {session_id:"s".into(), title:None,directory:None,agent:None,model:None}); });
    frame(&mut rt,"sent",true);
    let id = rt.state.sessions["s"].messages[0].id.clone();
    let queue = |action,count| M::SessionEvent {session_id:"s".into(),kind:"session.queue.updated".into(),
        properties:serde_json::json!({"action":action,"messageID":id,"queue":{"count":count}})};
    rt.update(|a,_| { a.apply_agent(queue("enqueue",1)); });
    frame(&mut rt,"waiting",false);
    rt.update(|a,_| { a.apply_agent(queue("dequeue",0)); });
    frame(&mut rt,"promoted",true);
    rt.update(|a,_| { a.apply_agent(M::SessionIdle {session_id:"s".into()}); });
    frame(&mut rt,"idle",false);
    for _ in 0..40 { rt.frame(1./60.); }
    rt.update(|a,_| a.submit_prompt("s","Next question".into()));
    frame(&mut rt,"direct",true);
    rt.update(|a,_| { a.apply_agent(M::CatalogActivity {session_id:"s".into(),activity:"running".into(),neo_completed:false}); });
    frame(&mut rt,"ack",true);
    rt.update(|a,_| { a.apply_agent(M::SessionIdle {session_id:"s".into()}); });
    frame(&mut rt,"finished",false);
    for _ in 0..40 { rt.frame(1./60.); }
    rt.update(|a,_| {
        a.submit_prompt("s","One more".into());
        a.apply_agent(M::CatalogActivity {session_id:"s".into(),activity:"running".into(),neo_completed:false});
    });
    frame(&mut rt,"fast-ack",true);
}

#[test]
fn paired_regular_first_frame_crafting() {
    use neoism_protocol::agent::AgentServerMessage as M;
    use rune::render::{Gpu, Offscreen, Renderer, OFFSCREEN_FORMAT, write_png};
    let dir = tempfile::tempdir().unwrap();
    let mut app = App::new_surface(String::new());
    app.window = [390.,844.];
    app.ty.size = 17.;
    app.local_name = "Fixture phone".into();
    bind_phone_outbox(&mut app, "wss://fixture.invalid/mobile-device/session#pin", dir.path());
    new_chat_tab(&mut app);
    let mut rt = chat_runtime(app, (390., 844.));
    let mut capture = std::env::var("NEOISM_CRAFT_CAPTURE").ok().map(|prefix| {
        let gpu = Gpu::headless();
        let target = Offscreen::with_format(&gpu.device,390,844,OFFSCREEN_FORMAT);
        let renderer = Renderer::new(&gpu.device,OFFSCREEN_FORMAT);
        (prefix,gpu,target,renderer)
    });
    let mut frame = |rt: &mut rune::Runtime<App>, name: &str, visible: bool| {
        rt.update(|a,tx| { a.conversations_keep_scroll(tx); a.tick_activity(); });
        rt.frame(1./60.);
        let status = if name == "returning" { "activity-pinned" } else { "activity" };
        if let Some((prefix,gpu,target,renderer)) = &mut capture {
            renderer.prepare(&gpu.device,&gpu.queue,&mut rt.text.atlas,&rt.instances,(390,844));
            renderer.upload_images(&gpu.device,&gpu.queue,&mut rt.images);
            let mut enc = gpu.device.create_command_encoder(&Default::default());
            renderer.draw(&mut enc,&target.view,[0.,0.,0.,1.]);
            target.copy(&mut enc); renderer.submit(&gpu.queue,enc);
            let pixels = target.read(&gpu.device);
            write_png(std::path::Path::new(&format!("{prefix}-{name}.png")),390,844,&pixels).unwrap();
            if visible {
                let rect = rt.presented(status).unwrap().0;
                let y = (rect[1]+rect[3]) as usize;
                let ink = pixels.chunks_exact(390*4).take(y).skip(y.saturating_sub(32))
                    .flat_map(|line| line[75*4..195*4].chunks_exact(4))
                    .filter(|px| px[..3].iter().all(|c| *c>150)).count();
                assert!(ink>80,"{name}: {ink} bright letter pixels at {rect:?}");
            }
        }
        assert_eq!(rt.state.activity.is_some(),visible,"{name}");
        if visible {
            let (rect,alpha) = rt.presented(status).unwrap_or_else(|| panic!("missing {name}"));
            assert!(alpha > 0.95 && (name=="returning" || rect[1]<350.),"{name}: {rect:?} {alpha}");
        }
    };
    rt.update(|a,_| a.create_thread(a.active,"Check the guide".into()));
    frame(&mut rt,"creating",true);
    rt.update(|a,_| a.tabs[a.active].creating_since = Some(std::time::Instant::now()-std::time::Duration::from_secs(31)));
    frame(&mut rt,"expired",false);
    rt.update(|a,_| a.tabs[a.active].creating_since = Some(std::time::Instant::now()));
    frame(&mut rt,"resumed",true);
    rt.update(|a,_| { a.apply_agent(M::ThreadCreated {session_id:"s".into(), title:None,directory:None,agent:None,model:None}); });
    frame(&mut rt,"sent",true);
    let id = rt.state.sessions["s"].messages[0].id.clone();
    let queue = |action,count| M::SessionEvent {session_id:"s".into(),kind:"session.queue.updated".into(),
        properties:serde_json::json!({"action":action,"messageID":id,"queue":{"count":count}})};
    rt.update(|a,_| { a.apply_agent(queue("enqueue",1)); });
    frame(&mut rt,"waiting",false);
    assert!(rt.state.sessions["s"].messages.is_empty());
    rt.update(|a,_| { a.apply_agent(queue("dequeue",0)); });
    frame(&mut rt,"promoted",true);
    rt.update(|a,_| { a.apply_agent(M::SessionIdle {session_id:"s".into()}); });
    frame(&mut rt,"idle",false);
    for _ in 0..40 { rt.frame(1./60.); }
    rt.update(|a,_| { a.submit_prompt("s","Next question".into()); });
    frame(&mut rt,"direct",true);
    let echo = rt.state.sessions["s"].messages.last().unwrap().clone();
    rt.update(|a,tx| {
        a.poll_mobile_outbox(tx,std::time::Instant::now());
        a.apply_agent(M::MobilePromptReceipt {session_id:"s".into(),message_id:echo.id.clone(),accepted:true,retryable:false,error:None});
    });
    frame(&mut rt,"accepted",true);
    rt.update(|a,_| {
        a.apply_agent(M::SessionEvent {session_id:"s".into(),kind:"session.error".into(),properties:serde_json::json!({})});
        a.apply_agent(M::MessageUpdated {session_id:"s".into(),message:echo,parent_message_id:None});
    });
    frame(&mut rt,"error",false);
    rt.update(|a,_| {
        a.apply_agent(M::CatalogActivity {session_id:"r".into(),activity:"running".into(),neo_completed:false});
        a.open_conversation("r");
    });
    frame(&mut rt,"returning",true);
    assert!(rt.find("activity-pinned").is_some() && rt.find("history-skeleton").is_some());
    rt.update(|a,_| {a.open_conversation("idle");});
    frame(&mut rt,"cold-idle",false);
}

#[test]
fn regular_phone_crafting_pins_only_during_initial_history() {
    use neoism_protocol::agent::AgentServerMessage as M;
    for returning in [false, true] {
        let mut app = App::new_surface(String::new());
        app.daemon = Some(crate::daemon::Daemon::capture_requests().0);
        app.connection = crate::app::Connection::Connected;
        app.window = [390.0,844.0];
        app.ty.size = 17.0;
        app.chat_chrome.chat_width_percent = None;
        app.images = Some(rune::ImageCache::new(std::sync::Arc::new(|| {})));
        app.pal = crate::ui::theme::palette("neoism_dark");
        if returning {
            app.open_conversation("regular");
        } else {
            app.load_fixture("regular", "New chat", r#"[{"id":"ask","kind":"User","role":"User","text":"Check the release notes."}]"#);
        }
        app.apply_agent(M::CatalogActivity {session_id:"regular".into(),activity:"running".into(),neo_completed:false});
        let mut rt = chat_runtime(app, (390., 844.));
        for frame in 0..60 {
            if frame == 35 { rt.set_viewport((390.0,520.0),1.0); }
            rt.update(|a,tx| {
                a.conversations_keep_scroll(tx);
                a.tick_activity();
                a.history_skeleton_tick(std::time::Instant::now());
            });
            rt.frame(1.0/60.0);
            let skeleton = rt.presented("history-skeleton");
            assert_eq!(skeleton.is_some(), returning);
            if let Some((rect,_)) = skeleton {
                let pin = rt.presented("activity-pinned").unwrap_or_else(|| panic!("frame {frame} {:?} {:?}",rt.state.activity_state("regular"),rt.state.window)).0;
                let card = rt.presented("agent-composer-overlay").unwrap().0;
                assert!(rect[1]+rect[3] <= pin[1]+1.0 && (card[1]-pin[1]-pin[3]-6.0).abs()<1.0,
                    "{frame}: {rect:?} {pin:?} {card:?}");
            } else {
                assert!(rt.find("activity-pinned").is_none());
                assert!(rt.find("activity").unwrap().1 < 300.0);
            }
        }
        if returning {
            rt.update(|a,_| {
                a.apply_agent(M::HistoryChunk { session_id:"regular".into(), next_cursor:None,
                    messages:serde_json::from_value(serde_json::json!([
                        {"id":"ask","kind":"User","role":"User","text":"Check the release notes."}
                    ])).unwrap() });
                a.tick_activity();
            });
            for _ in 0..25 { rt.frame(1.0/60.0); }
            assert!(rt.find("history-skeleton").is_none() && rt.find("activity-pinned").is_none());
            assert!(rt.find("activity").unwrap().1 < 300.0);
        }
    }
}

#[test]
fn neo_finished_replies_do_not_restart_typing_on_late_rows_or_refresh() {
    use neoism_protocol::agent::{AgentServerMessage as M, ContentKind};
    for width in [390.0, 1220.0] {
        let mut app = App::new_surface(String::new());
        app.ty.size = 17.0;
        app.chat_chrome.chat_width_percent = None;
        app.images = Some(rune::ImageCache::new(std::sync::Arc::new(|| {})));
        app.pal = crate::ui::theme::palette("neoism_dark");
        app.connection = crate::app::Connection::Connected;
        if width == 390.0 {
            app.server.link.current = Some(crate::servers::Selection { endpoint:"wss://test.invalid/mobile-device/session".into(), auth_token:Some("fixture".into()), ..Default::default() });
        }
        app.load_fixture("plain", "Neo", "[]");
        app.sessions.get_mut("plain").unwrap().selection.get_or_insert_with(Default::default).agent="neo".into();
        app.hide_neo_session("plain");
        app.tabs[app.active].draft.focused = false;
        let mut rt = chat_runtime(app, (width, 844.));
        rt.poll = Some(|a,clock,tx| {
            let restoring = a.conversations_keep_scroll(tx);
            let (wait,changed) = a.poll_chat_animation(clock);
            if let Some(delay) = wait { tx.wake_after(delay); }
            restoring || changed
        });
        let id = || "plain".to_string();
        let running = || M::CatalogActivity {session_id:id(),activity:"running".into(),neo_completed:false};
        let update = |value| M::MessageUpdated {session_id:id(),message:serde_json::from_value(value).unwrap(),parent_message_id:None};
        for (n,(prompt,reply)) in [("What changed?","The guide now covers pairing."),("And shortcuts?","Press Cmd+O to open a workspace."),("What about mobile?","Open Chats and tap Choose device."),("Thanks!","You’re welcome.")].into_iter().enumerate() {
            let ask = serde_json::json!({"id":format!("u{n}"),"kind":"User","role":"User","text":prompt});
            let answer = serde_json::json!({"id":format!("a{n}"),"kind":"Assistant","role":"Assistant","text":reply});
            let tail = match n {
                1 => Some(serde_json::json!({"id":"empty","kind":"Assistant","role":"Assistant","text":""})),
                2 => Some(serde_json::json!({"id":"notice","kind":"System","role":"Assistant","text":""})),
                3 => Some(serde_json::json!({"id":"handoff","kind":"Tool","role":"Assistant","tool":"neo_task","status":"running","text":"task_id: build"})),
                _ => None
            };
            for frame in 0..120 {
                if matches!(frame,0|30|42|62|72|84|110) || (n == 3 && matches!(frame, 65 | 69)) {
                    rt.update(|a,_| match frame {
                        0 => { a.apply_agent(update(ask.clone())); a.apply_agent(running()); }
                        30 => { a.apply_agent(M::ContentDelta { session_id:id(),message_id:format!("a{n}"),text:reply.into(),kind:ContentKind::Text,parent_message_id:None }); }
                        42 => { a.apply_agent(update(answer.clone())); if let Some(row) = &tail { a.apply_agent(update(row.clone())); } }
                        62 | 110 => { a.apply_agent(M::SessionIdle {session_id:id()}); }
                        65 => { a.apply_inbound(crate::daemon::Inbound::Disconnected("offline".into())); }
                        69 => { a.apply_inbound(crate::daemon::Inbound::Connected {again:true}); }
                        72 => { a.apply_agent(M::HistoryChunk {session_id:id(),messages:serde_json::from_value(serde_json::json!([ask,answer])).unwrap(),next_cursor:None}); }
                        84 => {
                            a.apply_agent(running());
                            if n == 3 {
                                a.apply_agent(update(serde_json::json!({"id":"lagged","kind":"Tool","role":"Assistant","tool":"read","status":"running"})));
                            }
                        }
                        _ => unreachable!(),
                    });
                }
                rt.frame(1.0/60.0);
                if frame == 22 { assert!(rt.find("neo-typing").is_some(),"{width} turn {n}"); }
                if width > 600.0 && (30..62).contains(&frame) {
                    assert!(rt.state.neo_typing() && rt.find("neo-typing").is_some());
                } else if frame >= 30 {
                    assert!(!rt.state.neo_typing() && rt.find("neo-typing").is_none(),"{width} turn {n} frame {frame}");
                }
            }
        }
    }
}

#[test]
fn phone_neo_returns_to_live_tool_without_new_events() {
    use neoism_protocol::agent::AgentServerMessage as M;
    let mut app = App::new_surface(String::new());
    app.ty.size = 17.0;
    app.chat_chrome.chat_width_percent = None;
    app.images = Some(rune::ImageCache::new(std::sync::Arc::new(|| {})));
    app.pal = crate::ui::theme::palette("neoism_dark");
    app.reload_wallpaper_from(Some(serde_json::json!({})));
    app.set_focused_view(true);
    app.load_fixture("other", "Release notes", r#"[{"id":"note","kind":"Assistant","role":"Assistant","text":"The release notes are ready for review."}]"#);
    let rows = serde_json::json!([
        {"id":"ask","kind":"User","role":"User","text":"Can you check the phone guide?"},
        {"id":"tool","kind":"Tool","role":"Assistant","tool":"bash","status":"running","title":"Check guide links","text":"Checking links"},
        {"id":"progress","kind":"Assistant","role":"Assistant","text":"I’m checking the links in the guide."}
    ]);
    app.load_fixture("stream","Neo",&rows.to_string());
    app.sessions.get_mut("stream").unwrap().selection.get_or_insert_with(Default::default).agent="neo".into();
    app.hide_neo_session("stream");
    app.apply_agent(M::CatalogActivity { session_id:"stream".into(), activity:"running".into(), neo_completed:false });
    let mut rt = chat_runtime(app, (390., 844.));
    rt.poll = Some(|a,clock,tx| {
        let restoring = a.conversations_keep_scroll(tx);
        let (wait,changed) = a.poll_chat_animation(clock);
        if let Some(delay) = wait { tx.wake_after(delay); }
        if a.running_tools() { a.tools.spinner.tick(clock,a.ty.scale()); }
        restoring || changed
    });
    for frame in 0..240 {
        if frame == 108 {
            let (x,y) = rt.find("work-line").unwrap();
            rt.touch(1,rune::TouchPhase::Started,x,y,2.0);
            rt.touch(1,rune::TouchPhase::Ended,x,y,2.05);
        }
        if matches!(frame, 36 | 72 | 80) { rt.update(|a,_| {
            match frame {
                36 => a.open_conversation("other"),
                72 => a.open_conversation("stream"),
                80 => { a.apply_agent(M::HistoryChunk {session_id:"stream".into(),messages:serde_json::from_value(rows.clone()).unwrap(), next_cursor:None}); }
                _ => {}
            }
        }); }
        let motion = rt.frame(1.0 / 60.0);
        if frame > 90 {
            assert!(rt.find("neo-typing").is_some() && rt.state.running_tools());
            assert!(motion || rt.wake_deadline().is_some(), "motion stopped at {frame}");
        }
        if frame == 180 { assert!(rt.find("msg:tool").is_some()); }
    }
    rt.update(|a,_| { a.apply_agent(M::SessionIdle {session_id:"stream".into()}); });
    rt.frame(1.0/60.0);
    assert!(rt.find("neo-typing").is_none());
}

#[test]
fn phone_neo_completion_keeps_the_last_line_above_the_composer() {
    use neoism_protocol::agent::{AgentServerMessage as M, ContentKind};
    for case in ["short", "wrap", "snapshot", "late", "worked", "footer"] {
        let mut app = App::new_surface(String::new());
        app.ty.size = 17.0;
        app.chat_chrome.chat_width_percent = None;
        app.chat_chrome.neo_placement = super::NeoPlacement::Footer;
        app.images = Some(rune::ImageCache::new(std::sync::Arc::new(|| {})));
        app.pal = crate::ui::theme::palette("neoism_dark");
        app.set_focused_view(true);
        let mut rows: Vec<_> = (0..25).map(|i| serde_json::json!({"id":format!("old{i}"),"kind":"Assistant","role":"Assistant","text":format!("Review note {i}")})).collect();
        rows.extend(serde_json::json!([
            {"id":"a","kind":"User","role":"User","text":"What changed in the guide?"},
            {"id":"b","kind":"Assistant","role":"Assistant","text":"I added keyboard shortcuts for opening a workspace and switching tabs."},
            {"id":"c","kind":"User","role":"User","text":"And the phone version?"},
            {"id":"d","kind":"Assistant","role":"Assistant","text":"It covers pairing and getting back to your conversations."},
            {"id":"ask","kind":"User","role":"User","text":"Walk me through pairing."}
        ]).as_array().unwrap().iter().cloned());
        if case == "worked" || case == "footer" {
            rows.push(serde_json::json!({"id":"tool","kind":"Tool","role":"Assistant","tool":if case == "footer" {"neo_task"} else {"read"},"status":"completed","text":"task_id: build"}));
        }
        app.load_fixture("stream", "Neo", &serde_json::to_string(&rows).unwrap());
        app.sessions.get_mut("stream").unwrap().selection.get_or_insert_with(Default::default).agent = "neo".into();
        app.tabs[app.active].draft.focused = false;
        let id = || "stream".to_string();
        app.apply_agent(M::CatalogActivity {session_id:id(),activity:"running".into(),neo_completed:false});
        let mut rt = chat_runtime(app, (390., 844.));
        let prefix = if case == "short" { "Open Chats" } else { "On your phone, open Chats and tap Choose device. Scan the code on your desktop, then confirm the name of your" };
        let end = if case == "short" { "." } else { " computer." };
        let answer = serde_json::json!({"id":"response","kind":"Assistant","role":"Assistant","text":format!("{prefix}{end}"),"status":"Neo"});
        rows.push(answer.clone());
        let delta = |text: &str| M::ContentDelta {session_id:id(), message_id:"response".into(),text:text.into(),kind:ContentKind::Text,parent_message_id:None};
        let mut samples = Vec::new();
        for frame in 0..240 {
            rt.update(|a,tx| {
                if (40..100).contains(&frame) && (frame-40)%3 == 0 {
                    let i = (frame-40)/3;
                    let text = &prefix[i*prefix.len()/20..(i+1)*prefix.len()/20];
                    if !text.is_empty() { a.apply_agent(delta(text)); }
                }
                if frame == 110 {
                    if case != "snapshot" && case != "late" { a.apply_agent(delta(end)); }
                    if case != "late" { a.apply_agent(M::MessageUpdated {session_id:id(),message:serde_json::from_value(answer.clone()).unwrap(),parent_message_id:None}); }
                    a.apply_agent(M::SessionIdle {session_id:id()});
                }
                if frame == 150 {
                    a.apply_agent(M::HistoryChunk {session_id:id(),messages:serde_json::from_value(serde_json::Value::Array(rows.clone())).unwrap(),next_cursor:None});
                }
                a.turn_tick(tx);
                a.place_conversations(tx);
                a.conversations_keep_scroll(tx);
                a.poll_chat_animation(frame as f64/60.0);
            });
            rt.frame(1.0/60.0);
            if frame >= 100 {
                let [_,y,_,h] = rt.presented("msg:response").unwrap().0;
                let card = rt.presented("agent-composer-overlay").unwrap().0[1];
                samples.push((frame,y,h,y+h,card));
                assert!(rt.find("neo-typing").is_none());
            }
        }
        let final_frame = if case == "late" { 150 } else { 110 };
        let settled = samples.last().unwrap();
        if case != "short" { assert!(settled.2 > samples[0].2 + 10.0, "{case}: final line missing"); }
        let mut previous = samples[0].1;
        for &(frame, top, _, bottom, card) in &samples {
            let floor = if frame < final_frame { samples[0].1 } else { settled.1 };
            // Neo's 180 ms append animation spans 11 frames at 60 Hz.
            let ceiling = if frame >= final_frame + 11 { settled.1 } else { previous };
            assert!(top >= floor - 0.5 && top <= ceiling + 0.5 && bottom <= card && (bottom - samples[0].3).abs() < 0.5 && card == samples[0].4,
                "{case} frame {frame}: top {top} expected {floor}..{ceiling}, bottom {bottom}, composer {card}");
            previous = top;
        }
    }
}

#[test]
fn paired_phone_queue_retracts_and_promotes_once() {
    use neoism_protocol::agent::AgentServerMessage as M;
    use rune::render::{Gpu, Offscreen, Renderer, OFFSCREEN_FORMAT, write_png};
    let output = std::env::var("NEOISM_PAIR_CAPTURE").ok().map(|prefix| (prefix, Gpu::headless()));
    for neo in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let mut app = App::new_surface(String::new());
        app.window = [390., 844.];
        app.local_name = "Phone".into();
        app.orbs = crate::ui::orb::Orbs::new(Some("Phone".into()));
        bind_phone_outbox(&mut app, "wss://fixture.invalid/mobile-device/session#fixture", dir.path());
        app.load_fixture("s", "Fixture", r#"[{"id":"first","kind":"User","role":"User","text":"Check this","author":"Host"}]"#);
        if neo { app.sessions.get_mut("s").unwrap().selection.get_or_insert_with(Default::default).agent = "neo".into(); }
        let mut rt = rune::Runtime::new(app, root, (390., 844.), rune::Env::default());
        rt.poll = Some(|a, clock, tx| {
            let scroll = a.conversations_keep_scroll(tx);
            let (delay, changed) = a.poll_chat_animation(clock);
            if let Some(delay) = delay { tx.wake_after(delay); }
            scroll || changed
        });
        for _ in 0..24 { rt.frame(1./60.); }
        rt.update(|a,tx| {
            a.submit_prompt("s", "Review this next".into());
            a.poll_mobile_outbox(tx, std::time::Instant::now());
        });
        let mut echo = rt.state.sessions["s"].messages.last().unwrap().clone();
        echo.author = Some("Neoism Mobile".into());
        let key = format!("msg:{}", echo.id);
        let mut capture = output.as_ref().map(|(prefix, gpu)| {
            let target = Offscreen::with_format(&gpu.device, 390, 844, OFFSCREEN_FORMAT);
            let renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
            (prefix, gpu, target, renderer)
        });
        let mut alpha = Vec::new();
        for frame in 0..72 {
            rt.update(|a,_| {
                match frame {
                    18 => { a.apply_agent(M::MobilePromptReceipt { session_id:"s".into(), message_id:echo.id.clone(), accepted:true, retryable:false, error:None }); }
                    23 => { a.apply_agent(M::CatalogActivity {session_id:"s".into(),activity:"running".into(),neo_completed:false}); }
                    24 | 28 | 52 => { a.apply_agent(M::SessionEvent {session_id:"s".into(),kind:"session.queue.updated".into(),
                        properties:serde_json::json!({"action":"enqueue","queue":{"count":1,"primaryMessageID":"first"},"messageID":echo.id})}); }
                    48 => { a.apply_agent(M::HistoryChunk {session_id:"s".into(), messages:vec![a.sessions["s"].messages[0].clone(),echo.clone()], next_cursor:None}); }
                    50 | 58 => { a.apply_agent(M::MessageUpdated {session_id:"s".into(), message:echo.clone(), parent_message_id:None}); }
                    _ => {}
                }
            });
            rt.frame(1./60.);
            let queued = (24..48).contains(&frame);
            assert_eq!(rt.find(&key).is_some(), !queued, "frame={frame} neo={neo}");
            assert_eq!(rt.find("activity-queued").is_some(), queued, "frame={frame} neo={neo}");
            if frame >= 48 { alpha.push(rt.presented(&key).unwrap().1); }
            if matches!(frame, 0..=10 | 17 | 21 | 44 | 48..=58 | 70) && let Some((prefix, gpu, target, renderer)) = capture.as_mut() {
                renderer.prepare(&gpu.device, &gpu.queue, &mut rt.text.atlas, &rt.instances, (390,844));
                renderer.upload_images(&gpu.device, &gpu.queue, &mut rt.images);
                let mut enc = gpu.device.create_command_encoder(&Default::default());
                renderer.draw(&mut enc, &target.view, [0.,0.,0.,1.]);
                target.copy(&mut enc);
                renderer.submit(&gpu.queue, enc);
                write_png(std::path::Path::new(&format!("{prefix}-{neo}-{frame}.png")), 390, 844, &target.read(&gpu.device)).unwrap();
            }
        }
        if neo && !crate::glass_cursor::reduce_motion() {
            assert!(alpha[0] < alpha[4] && alpha.windows(2).all(|w| w[0] <= w[1]), "{alpha:?}");
        }
    }
}

#[test]
fn desktop_neo_queue_keeps_dots_and_promotes_once() {
    use neoism_protocol::agent::{AgentServerMessage as M, ContentKind};
    for (echo_first, reduced, history_first) in [(false, false, false), (true, false, false), (false, true, false), (false, false, true)] {
        let mut app = App::new_surface(String::new());
        app.window = [1160.0, 760.0];
        app.neo_lights.reduced = reduced;
        app.load_fixture("local", "Neo", r#"[{"id":"first","kind":"User","role":"User","text":"Check this"}]"#);
        app.sessions.get_mut("local").unwrap().selection.get_or_insert_with(Default::default).agent = "neo".into();
        app.daemon = Some(crate::daemon::Daemon::capture_requests().0);
        app.connection = crate::app::Connection::Connected;
        app.workspace_ready = true;
        let running = || M::CatalogActivity {session_id:"local".into(),activity:"running".into(),neo_completed:false};
        app.apply_agent(running());
        let mut rt = rune::Runtime::new(app, root, (1160.0,760.0), rune::Env::default());
        rt.poll = Some(|a, clock, tx| {
            let scroll = a.conversations_keep_scroll(tx);
            let (delay, changed) = a.poll_chat_animation(clock);
            if let Some(delay) = delay { tx.wake_after(delay); }
            scroll || changed
        });
        for _ in 0..24 { rt.frame(1.0/60.0); }
        let dots = rt.presented("neo-typing").unwrap().0;
        rt.update(|a,_| a.submit_prompt("local", "And this".into()));
        let prompt = rt.state.sessions["local"].pending_prompts.values().next().unwrap().clone();
        let key = format!("msg:{}", prompt.id);
        let queue = |action: &str, count| M::SessionEvent {session_id:"local".into(),kind:"session.queue.updated".into(),
            properties:serde_json::json!({"action":action,"queue":{"count":count},"request":{"messageId":prompt.id}})};
        let echo = || M::MessageUpdated {session_id:"local".into(),message:prompt.clone(),parent_message_id:None};
        let mut alpha = Vec::new();
        for frame in 0..80 {
            rt.update(|a,_| {
                match frame {
                    0 | 3 => { a.apply_agent(queue("enqueue",1)); }
                    6 => { a.apply_agent(M::ContentDelta {session_id:"local".into(),message_id:"note".into(),text:"On it.".into(),kind:ContentKind::Text,parent_message_id:None}); }
                    12 | 20 => { a.apply_agent(M::MessageUpdated { session_id:"local".into(), parent_message_id:None,
                        message:serde_json::from_value(serde_json::json!({"id":"tool","role":"Assistant","kind":"Tool","tool":"read","status":if frame==12 {"running"} else {"completed"}})).unwrap() }); }
                    30 if history_first => {
                        let mut messages = a.sessions["local"].messages.clone();
                        messages.push(prompt.clone());
                        a.apply_agent(M::HistoryChunk {session_id:"local".into(), messages, next_cursor:None});
                    }
                    30 => { a.apply_agent(if echo_first { echo() } else { queue("dequeue",0) }); }
                    33 => { a.apply_agent(if echo_first { queue("dequeue",0) } else { echo() }); }
                    36 | 48 => { a.apply_agent(echo()); a.apply_agent(queue("dequeue",0)); }
                    56 => { a.apply_agent(M::SessionIdle {session_id:"local".into()}); }
                    63 => { a.apply_agent(running()); }
                    _ => {}
                }
            });
            rt.frame(1.0/60.0);
            if frame < 56 {
                let (rect, ink) = rt.presented("neo-typing").unwrap_or_else(|| panic!("dots missing at {frame}"));
                let queued = rt.state.sessions["local"].queued_prompts > 0;
                let bottom_line = rect[1] + if queued { rect[3] } else { 0.0 };
                assert!(ink > 0.95 && (bottom_line-dots[1]).abs()<1.0, "frame {frame}: {rect:?} vs {dots:?}, ink {ink}");
                assert_eq!(rt.find("activity-queued").is_some(), queued);
            } else { assert!(rt.find("neo-typing").is_none(), "stale dots at {frame}"); }
            if frame < 30 {
                assert!(rt.find(&key).is_none());
                if frame == 24 {
                    let queue = rt.presented("activity-queued").unwrap().0;
                    assert!((queue[1]-dots[1]).abs()<1.0);
                    assert_eq!(rt.elements().iter().filter(|e| e.text.as_deref() == Some("╰─ Queued")).count(), 1);
                }
            } else {
                assert_eq!(rt.state.sessions["local"].messages.iter().filter(|m| m.id == prompt.id).count(),1);
                alpha.push(rt.presented(&key).unwrap().1);
            }
        }
        if reduced || crate::glass_cursor::reduce_motion() { assert!(alpha.iter().all(|&a| a == 1.0)); }
        else { assert!(alpha[0] > 0.5 && alpha[0] < alpha[4] && alpha.windows(2).all(|w| w[0] <= w[1]), "{alpha:?}"); }
        assert!(alpha[10..].iter().all(|&a| a == 1.0));
    }
}

#[test]
fn neo_direct_send_lifts_once_through_ack() {
    use neoism_protocol::agent::AgentServerMessage as M;
    for (neo, reduced) in [(true, false), (true, true), (false, false)] {
        let mut app = App::new_surface(String::new());
        app.load_fixture("direct", "Test", "[]");
        app.neo_lights.reduced = reduced;
        if neo { app.sessions.get_mut("direct").unwrap().selection.get_or_insert_with(Default::default).agent = "neo".into(); }
        app.daemon = Some(crate::daemon::Daemon::capture_requests().0);
        app.connection = crate::app::Connection::Connected;
        app.workspace_ready = true;
        let mut rt = rune::Runtime::new(app, root, (390.0, 844.0), rune::Env::default());
        for _ in 0..10 { rt.frame(1.0/60.0); }
        rt.update(|a,_| a.submit_prompt("direct", "Hi there".into()));
        let message = rt.state.sessions["direct"].messages[0].clone();
        let key = format!("msg:{}", message.id);
        let mut opacity = vec![];
        for i in 0..20 {
            rt.update(|a,_| {
                if i == 3 || i == 14 {
                    a.apply_agent(M::MessageUpdated {session_id:"direct".into(), message:message.clone(), parent_message_id:None});
                }
                a.poll_chat_animation(i as f64 / 60.0);
            });
            rt.frame(1.0/60.0);
            assert_eq!(rt.state.sessions["direct"].messages.len(), 1);
            opacity.push(rt.presented(&key).unwrap().1);
        }
        if neo && !reduced && !crate::glass_cursor::reduce_motion() {
            assert!(opacity[0] > 0.5 && opacity[0] < opacity[4], "{opacity:?}");
            assert!(opacity.windows(2).all(|a| a[0] <= a[1]));
        } else { assert!(rt.state.neo_lights.sent.is_none()); }
        assert!(opacity[10..].iter().all(|a| *a == 1.0));
    }
}

#[test]
fn phone_neo_stream_grows_up_without_reversing_at_wraps() {
    use neoism_protocol::agent::{AgentServerMessage as M, ContentKind};
    let mut app = App::new_surface(String::new());
    app.ty.size = 17.0;
    app.chat_chrome.chat_width_percent = None;
    app.pal = crate::ui::theme::palette("neoism_dark");
    app.images = Some(rune::ImageCache::new(std::sync::Arc::new(|| {})));
    app.reload_wallpaper_from(Some(serde_json::json!({})));
    let mut rows: Vec<_> = (0..40).map(|i| serde_json::json!({"id":format!("old{i}"),"kind":"Assistant","role":"Assistant","text":format!("Review note {i}")})).collect();
    rows.extend(serde_json::json!([
        {"id":"a","kind":"User","role":"User","text":"What changed in the guide?"},
        {"id":"b","kind":"Assistant","role":"Assistant","text":"I added keyboard shortcuts for opening a workspace and switching tabs."},
        {"id":"c","kind":"User","role":"User","text":"And the phone version?"},
        {"id":"d","kind":"Assistant","role":"Assistant","text":"It covers pairing and getting back to your conversations."},
        {"id":"ask","kind":"User","role":"User","text":"Walk me through pairing."}
    ]).as_array().unwrap().iter().cloned());
    app.load_fixture("stream", "Neo", &serde_json::to_string(&rows).unwrap());
    app.sessions.get_mut("stream").unwrap().selection.get_or_insert_with(Default::default).agent = "neo".into();
    app.tabs[app.active].draft.focused = false;
    app.apply_agent(M::CatalogActivity {session_id:"stream".into(),activity:"running".into(),neo_completed:false});
    let mut rt = chat_runtime(app, (390., 844.));
    let prose = "Open Neoism on your desktop and choose Pair a device. A QR code will appear on your screen.\n\nOn your phone, open the Chats menu and tap Choose device. Scan the code, then confirm that the desktop name matches.\n\nOnce connected, your recent chats will appear in the sidebar. Tap any conversation to pick up where you left off.";
    let mut pieces = prose.as_bytes().chunks(4);
    let mut samples = Vec::new();
    let mut previous_question = None;
    for frame in 0..330 {
        rt.update(|a,tx| {
            if frame >= 60 && frame % 3 == 0 && let Some(part) = pieces.next() {
                a.apply_agent(M::ContentDelta { session_id:"stream".into(),message_id:"response".into(),text:String::from_utf8(part.to_vec()).unwrap(),kind:ContentKind::Text,parent_message_id:None });
            }
            if frame == 300 { a.apply_agent(M::SessionIdle {session_id:"stream".into()}); }
            a.turn_tick(tx);
            a.place_conversations(tx);
            a.conversations_keep_scroll(tx);
            a.tick_activity();
            a.tick_neo_lights(frame as f64 / 60.0, a.neo_typing());
        });
        rt.frame(1.0 / 60.0);
        if frame == 59 { previous_question = Some(rt.presented("msg:ask").unwrap().0[1]); }
        if frame == 60 && !rt.state.neo_lights.reduced && !crate::glass_cursor::reduce_motion() {
            let y = rt.presented("msg:ask").unwrap().0[1];
            assert!((y - previous_question.unwrap()).abs() < 1., "first reply snapped the pinned transcript: {previous_question:?} -> {y}, {:?}",rt.presented("msg:response"));
        }
        if frame >= 60 {
            let [_,y,_,h] = rt.presented("msg:response").unwrap().0;
            let composer = rt.state.rects[&format!("composer-card:{}",rt.state.active_tab().id)][1];
            samples.push((frame,y,h,y+h,composer,rt.state.sessions["stream"].scroll.get()));
        }
    }
    let reversed: Vec<_> = samples.windows(2).filter(|w| w[1].1-w[0].1 > 0.5).collect();
    let steps: Vec<_> = samples.windows(2).map(|w| w[1].2-w[0].2).collect();
    let wraps = steps.windows(2).filter(|w| w[0] <= 0.0 && w[1] > 0.0).count();
    if !rt.state.neo_lights.reduced && !crate::glass_cursor::reduce_motion() {
        assert!(steps.iter().all(|step| *step < 12.0), "abrupt line growth: {steps:?}");
    }
    eprintln!("{wraps} wraps, {} reversals, first {:?}, last {:?}, examples {:?}",reversed.len(),samples.first(),samples.last(),reversed.iter().take(3).collect::<Vec<_>>());
    assert!(wraps >= 6 && reversed.is_empty());
    assert!(samples.iter().all(|s| (s.3-samples[0].3).abs() < 0.5 && s.4 == samples[0].4));
    rt.update(|a,tx| {
        a.apply_agent(M::CatalogActivity {session_id:"stream".into(),activity:"running".into(),neo_completed:false});
        tx.scroll_to_instant("conversation:stream",0.0,250.0);
    });
    for _ in 0..30 { rt.frame(1.0/60.0); }
    let before = rt.elements().into_iter().find(|e| e.text.as_deref().is_some_and(|t| t.starts_with("Review note")) && (200.0..500.0).contains(&e.rect[1])).unwrap();
    for _ in 0..20 {
        rt.update(|a,_| { a.apply_agent(M::ContentDelta {session_id:"stream".into(), message_id:"response".into(), text:" More details.".into(), kind:ContentKind::Text,parent_message_id:None}); });
        rt.frame(1.0/60.0);
        let after = rt.elements().into_iter().find(|e| e.text == before.text).unwrap();
        assert!((after.rect[1]-before.rect[1]).abs() < 1.0);
    }
}

#[test]
fn phone_first_open_keeps_history_visible_through_resolution_and_reconnect() {
    use crate::daemon::{Daemon, Inbound, Target};
    use neoism_protocol::agent::AgentServerMessage as M;
    use std::time::{Duration, Instant};
    for neo in [false, true] {
        let mut app = App::new_surface(String::new());
        app.pal = crate::ui::theme::palette("neoism_dark");
        app.reload_wallpaper_from(Some(serde_json::json!({})));
        app.ty.size = 17.0;
        app.chat_chrome.chat_width_percent = None;
        app.images = Some(rune::ImageCache::new(std::sync::Arc::new(|| {})));
        app.load_fixture("old", "Previous", r#"[{"id":"old-text","kind":"Assistant","role":"Assistant","text":"Previous conversation"}]"#);
        app.threads.push(serde_json::from_value(serde_json::json!({"session_id":"new", "title":"New conversation"})).unwrap());
        let (daemon, requests) = Daemon::capture_requests();
        let endpoint = "wss://phone.test/mobile-device/session".to_owned();
        daemon.retarget(Target { url:endpoint.clone(), ..Default::default() });
        app.server.link.current = Some(crate::servers::Selection { endpoint, ..Default::default() });
        app.daemon = Some(daemon);
        app.connection = crate::app::Connection::Connected;
        app.workspace_ready = true;
        open_history(&mut app);
        let mut rt = chat_runtime(app, (390., 844.));
        for _ in 0..30 { rt.frame(1.0/60.0); }
        let (x,y) = rt.find(if neo { "open-neo" } else { "thread:new" }).unwrap();
        rt.touch(1, rune::TouchPhase::Started, x,y,1.0);
        rt.frame(1.0/60.0);
        rt.touch(1, rune::TouchPhase::Ended, x,y,1.05);
        let clock = Instant::now();
        let mut open = None;
        let mut stale = None;
        for frame in 0..150 {
            rt.update(|a,tx| {
                match frame {
                    8 | 53 => { a.apply_inbound(Inbound::Disconnected("offline".into())); }
                    16 | 65 => { a.apply_inbound(Inbound::Connected { again:true }); }
                    20 if neo => { a.apply_agent(M::NeoOpened {request_id:stale.unwrap(), session_id:Some("wrong".into())}); }
                    33 if neo => { a.apply_agent(M::NeoOpened {request_id:open.unwrap(), session_id:Some("new".into())}); }
                    41 if neo => a.open_neo(),
                    41 => a.open_conversation("new"),
                    72 => a.chat_activation(1),
                    76 => { a.apply_agent(M::Error {message:"Unrelated catalog failure".into()}); }
                    82 => { a.apply_agent(M::MessageUpdated {session_id:"new".into(), parent_message_id:None,
                        message:serde_json::from_value(serde_json::json!({"id":"reply","kind":"Assistant","role":"Assistant","text":""})).unwrap()}); }
                    105 | 130 => { a.apply_agent(M::HistoryChunk {session_id:"new".into(),next_cursor:None,
                        messages:serde_json::from_value(serde_json::json!([
                            {"id":"question","kind":"User","role":"User","text":"What changed in the guide?"},
                            {"id":"reply","kind":"Assistant","role":"Assistant","text":"The desktop guide now includes keyboard shortcuts for opening a workspace and switching tabs."},
                            {"id":"question2","kind":"User","role":"User","text":"How about the phone version?"},
                            {"id":"reply2","kind":"Assistant","role":"Assistant","text":"The phone guide covers pairing, sending photos and returning to an earlier chat."}
                        ])).unwrap()}); }
                    121 if neo => a.open_neo(),
                    121 => a.open_conversation("new"),
                    _ => {}
                }
                a.poll_neo(tx);
                a.history_skeleton_tick(clock + Duration::from_millis(frame * 16));
                a.conversations_keep_scroll(tx);
            });
            for (_,request) in requests() {
                if let Some(id) = request["OpenNeo"]["request_id"].as_u64() { stale = open.replace(id); }
            }
            rt.frame(1.0/60.0);
            assert!(rt.find("msg:old-text").is_none(), "previous chat: {neo} {frame}");
            if frame < 105 {
                let rect = rt.presented("history-skeleton").unwrap_or_else(|| panic!("gap: {neo} {frame}")).0;
                assert!(rect[2] > 100.0 && rect[3] > 100.0, "{neo} {frame}: {rect:?}");
                assert_eq!(rt.find("history-reply-tail:0").is_some(), neo);
            } else {
                assert!(rt.find("history-skeleton").is_none());
                assert!(rt.find("msg:question").is_some(), "no history: {neo} {frame}");
            }
        }
    }
}

#[test]
fn phone_neo_status_follows_paired_host_and_uncovered_transcript() {
    use crate::agent::sidebar::Status;
    use neoism_protocol::agent::{AgentServerMessage as M, StreamingState};
    let mut app = App::new_surface(String::new());
    let pair = |app: &mut App, host: &str| {
        app.server.link.current = Some(crate::servers::Selection {
            endpoint: format!("wss://{host}.invalid/mobile-device/session"), auth_token:Some("fixture".into()), ..Default::default()
        });
        app.connection = crate::app::Connection::Connected;
        assert!(app.paired_chat_device());
        app.load_fixture("personal", "Assistant", r#"[{"id":"a","kind":"Assistant","role":"Assistant","text":"Hello"}]"#);
        app.sessions.get_mut("personal").unwrap().selection.get_or_insert_with(Default::default).agent = "neo".into();
        app.hide_neo_session("personal");
        open_history(app);
    };
    let status = |value: &str| M::CatalogActivity { session_id:"personal".into(), activity:value.into(), neo_completed:false };
    pair(&mut app,"one");
    let mut rt = rune::Runtime::new(app, root, (390.0,844.0), rune::Env::default());
    let settle = |rt: &mut rune::Runtime<App>| for _ in 0..25 {
        rt.update(|a,tx| { a.conversations_keep_scroll(tx); a.conversation_autoload(); });
        rt.frame(1.0/60.0);
    };
    settle(&mut rt);
    for (event, expected) in [
        (status("running"), Status::Running),
        (M::StreamingState {session_id:"personal".into(),state:StreamingState::Compacting,label:None}, Status::Compacting),
        (M::SessionIdle {session_id:"personal".into()}, Status::Finished),
        (status("background"), Status::Background),
        (status("permission"), Status::NeedsYou),
        (status("running"), Status::Running),
        (M::SessionEvent { session_id:"personal".into(),kind:"session.error".into(),properties:serde_json::json!({}) },Status::NeedsYou),
    ] {
        rt.update(|a,_| { a.apply_agent(event); });
        settle(&mut rt);
        assert_eq!(Status::for_neo(&rt.state),expected);
        assert_eq!(rt.state.sidebar_working(),expected.animated());
        assert!(!rt.state.read_neo_reply());
        let mark = rt.presented("neo-status").unwrap().0;
        let row = rt.presented("open-neo").unwrap().0;
        assert!(mark[0] > row[0]+row[2]-50.0 && mark[0]+mark[2] <= row[0]+row[2]);
    }
    rt.update(|a,_| {
        a.new_workspace_from_strip();
        pair(a,"two");
        assert_eq!(Status::for_neo(a),Status::Idle);
        a.apply_agent(status("running"));
        a.apply_agent(status("idle"));
        assert_eq!(Status::for_neo(a),Status::Finished);
        a.select_workspace(0);
        assert_eq!(Status::for_neo(a),Status::NeedsYou);
        a.select_workspace(1);
    });
    settle(&mut rt);
    assert!(!rt.state.read_neo_reply());
    assert_eq!(Status::for_neo(&rt.state),Status::Finished);
    rt.update(|a,_| super::close_history(a));
    settle(&mut rt);
    assert!(rt.state.read_neo_reply());
    assert_eq!(Status::for_neo(&rt.state),Status::Idle);
}

#[test]
fn desktop_neo_sidebar_uses_only_root_activity_and_waits_for_visible_reply() {
    use crate::agent::sidebar::Status;
    use neoism_protocol::agent::{AgentServerMessage as M, ContentKind, StreamingState};
    let mut app = App::new_surface(String::new());
    app.window = [1220.0, 790.0];
    app.set_content_tabs_visible(true);
    app.load_fixture("personal", "Assistant", "[]");
    app.sessions.get_mut("personal").unwrap().selection.get_or_insert_with(Default::default).agent = "neo".into();
    app.hide_neo_session("personal");
    app.load_fixture("build", "Neo", "[]");
    open_history(&mut app);
    let activity = |id: &str, value: &str, completed| M::CatalogActivity {
        session_id: id.into(), activity: value.into(), neo_completed: completed,
    };
    app.apply_agent(activity("build", "running", false));
    assert_eq!(Status::for_neo(&app), Status::Idle);
    app.apply_agent(activity("build", "idle", true));
    assert!(!app.finished.contains("build"));
    app.apply_agent(activity("personal", "running", false));
    assert_eq!(Status::for_neo(&app), Status::Running);
    assert!(app.sidebar_working());
    app.apply_agent(M::PermissionsUpdated { session_id: "personal".into(), requests: vec![serde_json::json!({"id":"p"})] });
    assert_eq!(Status::for_neo(&app), Status::NeedsYou);
    app.apply_agent(M::StreamingState { session_id:"personal".into(), state:StreamingState::Compacting, label:None });
    assert_eq!(Status::for_neo(&app), Status::Compacting);
    app.apply_agent(M::PermissionRemoved { session_id:"personal".into(), request_id:"p".into() });
    app.apply_agent(M::SessionIdle { session_id:"personal".into() });
    app.apply_agent(activity("personal", "idle", true));
    assert_eq!(Status::for_neo(&app), Status::Finished);
    app.apply_agent(activity("personal", "background", false));
    assert_eq!(Status::for_neo(&app), Status::Background);
    app.apply_agent(activity("personal", "permission", false));
    assert_eq!(Status::for_neo(&app), Status::NeedsYou);
    app.apply_agent(activity("personal", "idle", false));
    app.apply_agent(M::SessionEvent { session_id:"personal".into(), kind:"session.error".into(), properties:serde_json::json!({}) });
    assert_eq!(Status::for_neo(&app), Status::NeedsYou);
    app.apply_agent(activity("personal", "running", false));
    app.apply_agent(M::ContentDelta { session_id:"personal".into(), message_id:"response".into(), text:"Ready for review.".into(), kind:ContentKind::Text, parent_message_id:None });
    assert_eq!(Status::for_neo(&app), Status::Running);
    app.apply_agent(activity("personal", "idle", false));
    app.open_conversation("personal");
    app.conversation_autoload();
    assert!(!app.read_neo_reply());
    assert_eq!(Status::for_neo(&app), Status::Finished);
    let mut rt = rune::Runtime::new(app, root, (1220.0, 790.0), rune::Env::default());
    for _ in 0..15 {
        rt.update(|a,tx| { a.conversations_keep_scroll(tx); });
        rt.frame(1.0/60.0);
    }
    assert!(rt.state.read_neo_reply());
    assert_eq!(Status::for_neo(&rt.state), Status::Idle);
    rt.update(|a,_| {
        a.open_conversation("build");
        a.neo_lights.name = "A very long custom assistant name that cannot fit the sidebar".into();
        a.apply_agent(M::ContentDelta { session_id:"personal".into(), message_id:"another".into(), text:"Another reply.".into(), kind:ContentKind::Text, parent_message_id:None });
    });
    for _ in 0..30 { rt.frame(1.0/60.0); }
    assert_eq!(Status::for_neo(&rt.state), Status::Finished);
    let pill = rt.presented("neo-pill").unwrap().0;
    let mark = rt.presented("neo-status").unwrap().0;
    let row = rt.presented("open-neo").unwrap().0;
    assert!(pill[0] == row[0] && pill[0]+pill[2] < mark[0] && mark[0]+mark[2] <= row[0]+row[2], "{pill:?} {mark:?} {row:?}");
    rt.update(|a,_| { super::close_history(a); a.apply_agent(activity("personal", "running", false)); });
    for _ in 0..30 { rt.frame(1.0/60.0); }
    assert!(!rt.state.sidebar_working() && rt.find("neo-status").is_none());
}

#[test]
fn markdown_table_inline_alignment() {
    let mut app = App::new_surface(String::new());
    app.ty.size = 16.0;
    app.load_fixture("alignment", "Tables", r#"[{"id":"reply","kind":"Assistant","role":"Assistant","text":"| Episodes | Existing files | Transfers started | Pending |\n|---|---:|---:|:---:|\n| S01E08–09 | 0 | 0/12 | 12 |\n| **Total** | **0** | **0**/12 | *12* |"}]"#);
    let mut rt = rune::Runtime::new(app, root, (1180.0, 780.0), rune::Env::default());
    for _ in 0..16 { rt.frame(1.0 / 60.0); }
    let elements = rt.elements();
    for (header, value, anchor) in [("Existing files", "0", 1.0), ("Transfers started", "0/12", 1.0), ("Pending", "12", 0.5)] {
        let [x, _, w, _] = elements.iter().find(|e| e.text.as_deref() == Some(header)).unwrap().rect;
        let cells: Vec<_> = elements.iter().filter(|e| e.text.as_deref() == Some(value)).map(|e| e.rect).collect();
        assert_eq!(cells.len(), 2, "{value}: {cells:?}");
        for [left, _, width, _] in &cells {
            assert!((left + anchor * width - (x + anchor * w)).abs() < 1.0, "{header}: {cells:?}");
        }
        // Even a box inflated by hidden markup can have the correct right edge.
        assert!((cells[0][0] - cells[1][0]).abs() < 3.0, "{value}: {cells:?}");
    }
}

#[test]
fn markdown_table_fits_desktop_and_overflows_on_narrow_phone() {
    for (width, overflow) in [(1180.0, false), (320.0, true)] {
        let mut app = App::new_surface(String::new());
        app.ty.size = 16.0;
        app.load_fixture("fit", "Tables", r#"[{"id":"reply","kind":"Assistant","role":"Assistant","text":"| From | To | Amount | Reference |\n|---|---|---:|---|\n| Checking | Savings | $1,250.00 | Monthly reserve |"}]"#);
        let key = format!("table-x:{}:reply:0", app.active_tab().id);
        let mut rt = rune::Runtime::new(app, root, (width, 780.0), rune::Env::default());
        for _ in 0..16 { rt.frame(1.0 / 60.0); }
        let grid = rt.presented(&format!("{key}:grid")).unwrap().0;
        if overflow {
            let viewport = rt.presented(&key).unwrap().0;
            assert!(grid[2] > viewport[2]);
        } else {
            assert!(rt.presented(&key).is_none());
            assert!(grid[0] >= 0.0 && grid[0] + grid[2] <= width + 1.0);
        }
    }
}

mod fences;

#[test]
fn markdown_table_scroll_round_trip() {
    use rune::TouchPhase::{Started, Moved, Ended};
    for (window, touch) in [((360.0, 840.0), true), ((1180.0, 840.0), false)] {
        let mut app = App::new_surface(String::new());
        let table = format!("| From | Reference | Amount |\n|---|:---:|---:|\n| Checking | {} | $48.75 |", "Wide content ".repeat(18));
        let rows = serde_json::json!([
            {"id":"before","kind":"Assistant","role":"Assistant","text":"Earlier message\n\n".repeat(60)},
            {"id":"reply","kind":"Assistant","role":"Assistant","text":format!("{table}\n\nNext\n\n{table}")}
        ]);
        app.load_fixture("tables", "Tables", &rows.to_string());
        if touch {
            app.sessions.get_mut("tables").unwrap().selection.get_or_insert_with(Default::default).agent = "neo".into();
            app.restore_composer_selection();
        }
        let prefix = format!("table-x:{}:reply", app.active_tab().id);
        let key = format!("{prefix}:0");
        let first = format!("{key}:grid");
        let second = format!("{prefix}:2:grid");
        let mut rt = rune::Runtime::new(app, root, window, rune::Env::default());
        let mut frame = 0;
        let mut settle = |rt: &mut rune::Runtime<App>| for _ in 0..30 {
            frame += 1;
            rt.update(|a,tx| {
                a.scrollers.step(frame as f64 / 60.0, tx);
                a.place_conversations(tx);
                a.conversations_keep_scroll(tx);
            });
            rt.frame(1.0 / 60.0);
        };
        settle(&mut rt);
        let [x,y,w,h] = rt.presented(&key).unwrap().0;
        let grid = rt.presented(&first).unwrap().0;
        let other = rt.presented(&second).unwrap().0[0];
        assert!(grid[2] > w && (grid[0] - x).abs() < 1.0);
        let mut time = 1.0;
        let mut swipe = |rt: &mut rune::Runtime<App>, dx: f32, dy: f32| {
            let (px,py) = (x + w * 0.5,y + h * 0.5);
            if touch {
                rt.touch(1, Started, px, py, time);
                rt.touch(1, Moved, px + dx, py + dy, time + 0.1);
                rt.touch(1, Ended, px + dx, py + dy, time + 0.3);
                time += 1.0;
            } else {
                let mut e = rune::WheelEvent::new(dx, dy).precise(true).phase(rune::GesturePhase::Began);
                (e.x, e.y) = (px, py);
                rt.wheel_event(e);
            }
            settle(rt);
        };
        swipe(&mut rt, -grid[2], 0.0);
        let end = rt.presented(&first).unwrap().0[0];
        assert!((end + grid[2] - x - w).abs() < 1.0, "touch={touch} grid={grid:?} end={end} viewport={x},{y},{w},{h}");
        assert_eq!(rt.presented(&second).unwrap().0[0], other);
        swipe(&mut rt, grid[2], 0.0);
        assert!((rt.presented(&first).unwrap().0[0] - x).abs() < 1.0);
        // Virtualization refines the height above the reply; compare its visible position.
        assert!((rt.presented(&first).unwrap().0[1] - y).abs() < 1.0);
        swipe(&mut rt, 0.0, 80.0);
        assert!(rt.presented(&first).unwrap().0[1] > y + 10.0, "touch={touch} y={y} -> {:?}", rt.presented(&first));
    }
}

#[test]
fn desktop_regular_tabs_keep_independent_scroll_positions() {
    let mut app = App::new_surface(String::new());
    app.set_content_tabs_visible(true);
    for id in ["first", "second"] {
        let rows: Vec<_> = (0..36).map(|i| serde_json::json!({
            "id":format!("{id}-{i}"), "kind":"Assistant", "role":"Assistant", "text":format!("Reply {i} in {id}")
        })).collect();
        app.load_fixture(id, id, &serde_json::to_string(&rows).unwrap());
    }
    let mut rt = rune::Runtime::new(app, root, (1220.0, 790.0), rune::Env::default());
    let settle = |rt: &mut rune::Runtime<App>| for _ in 0..18 {
        rt.update(|a, tx| { a.conversations_keep_scroll(tx); });
        rt.frame(1.0 / 60.0);
    };
    for (id, y) in [("second", 360.0), ("first", 100.0)] {
        rt.update(|a,_| a.open_conversation(id));
        settle(&mut rt);
        rt.update(|_,tx| tx.scroll_to_instant(format!("conversation:{id}"), 0.0, y));
        settle(&mut rt);
    }
    for (id, y) in [("second", 360.0), ("first", 100.0)] {
        rt.update(|a,_| a.open_conversation(id));
        settle(&mut rt);
        assert!(!rt.state.is_neo());
        assert!((rt.state.sessions[id].scroll.get().0 - y).abs() < 2.0);
    }
}

#[test]
fn neo_handoff_opens_a_regular_chat_even_with_focused_view_disabled() {
    let mut app = App::new_surface(String::new());
    fixture(&mut app);
    app.focused_view = false;
    app.load_fixture("assistant", "Neo", r#"[
        {"id":"prompt","kind":"User","role":"User","text":"Check the notes"},
        {"id":"handoff","kind":"Tool","role":"Assistant","tool":"neo_task","text":"task_id: preview-history-3"},
        {"id":"reply","kind":"Assistant","role":"Assistant","text":"Checking."},
        {"id":"notice","kind":"System","role":"Assistant","text":"Subagent finished.\ntask_id: preview-history-3\nstatus: completed"}
    ]"#);
    app.sessions.get_mut("assistant").unwrap().selection.get_or_insert_with(Default::default).agent = "neo".into();
    let mut rt = rune::Runtime::new(app, root, (390.0, 844.0), rune::Env::default());
    for _ in 0..30 { rt.frame(1.0 / 60.0); }
    for label in ["Worked", "· 1 step", "Completed", "Open session ↗"] {
        assert_eq!(rt.elements().iter().filter(|e| e.text.as_deref() == Some(label)).count(), 1, "{label}");
    }
    let reply = rt.elements().into_iter().find(|e| e.text.as_deref() == Some("Checking.")).unwrap().rect;
    assert!(rt.find("work-line").unwrap().1 < reply[1]);
    assert!(rt.find("neo-open-task").unwrap().1 > reply[1] + reply[3]);
    let (x, y) = rt.find("neo-open-task").expect("folded handoff link");
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.active_session().as_deref(), Some("preview-history-3"));
    assert!(!rt.state.is_neo());
}

#[cfg(not(target_os = "ios"))]
#[test]
fn header_glass_keeps_sidebar_and_terminal_targets() {
    for (cursor, allowed) in [(true, true), (false, true), (true, false)] {
        let mut app = App::new_surface(String::new());
        fixture(&mut app);
        open_history(&mut app);
        app.cursor.liquid_glass = cursor;
        app.glass_selection_policy.0 = allowed;
        let mut rt = rune::Runtime::new(app, root, (1200.0, 700.0), rune::Env::default());
        rt.frame(0.0);
        let lenses = rt.instances.iter().filter(|i| i.params[1] == rune::render::KIND_EFFECT).count();
        let supported = cfg!(target_os = "macos") && crate::glass_selection::header_supported();
        assert_eq!(lenses, if supported && cursor && allowed { 3 } else { 0 });
        let click = |rt: &mut rune::Runtime<App>, key: &str| {
            for _ in 0..30 { rt.frame(1.0 / 60.0); }
            let (x, y) = rt.find(key).unwrap();
            rt.pointer_down(x, y);
            rt.pointer_up(x, y);
            rt.frame(1.0 / 60.0);
        };
        click(&mut rt, "mobile-sidebar-switch");
        assert_eq!(rt.state.sidebar, Some(crate::app::Sidebar::Files));
        click(&mut rt, "mobile-history");
        assert_eq!(rt.state.sidebar, None);
        click(&mut rt, "mobile-new-terminal");
        assert!(matches!(rt.state.active_tab().kind, TabKind::Terminal));
    }
}

#[test]
fn settings_picker_escape_preserves_settings_on_desktop_and_phone() {
    use rune::{Key, KeyEvent};
    for (width, height) in [(1252.0, 800.0), (390.0, 844.0)] {
        let mut app = App::new_surface(String::new());
        fixture(&mut app);
        app.settings = Some(crate::settings::Settings::default());
        let mut rt = rune::Runtime::new(app, root, (width, height), rune::Env::default());
        rt.on_key = Some(super::navigation::on_key);
        for _ in 0..30 { rt.frame(1.0 / 60.0); }
        let modal = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("settings-modal")).unwrap().rect;
        assert!(modal[0] >= 0.0 && modal[1] >= 0.0);
        assert!(modal[0] + modal[2] <= width && modal[1] + modal[3] <= height);
        rt.update(|a, _| a.open_selection(crate::agent::slash::Kind::Model));
        for _ in 0..30 { rt.frame(1.0 / 60.0); }
        rt.key(KeyEvent { key: Key::Escape, mods: Default::default() });
        for _ in 0..30 { rt.frame(1.0 / 60.0); }
        assert!(rt.state.composer.picker.is_none());
        assert!(rt.state.settings.is_some());
        rt.key(KeyEvent { key: Key::Escape, mods: Default::default() });
        for _ in 0..30 { rt.frame(1.0 / 60.0); }
        assert!(rt.state.settings.is_none());
    }
}

#[cfg(not(target_os = "ios"))]
#[cfg(target_os = "macos")]
#[test]
fn mac_workspace_shortcuts_open_a_new_workspace() {
    use rune::{Key, KeyEvent, Mods};
    for (text, mods) in [("w", Mods { alt: true, ..Default::default() }),
                         ("W", Mods { ctrl: true, shift: true, ..Default::default() })] {
        let mut app = App::new_surface("/project".into());
        app.keybindings = serde_json::json!([]);
        app.tabs[app.active].draft.focused = true;
        let previous = app.workspace_id.clone();
        let mut rt = rune::Runtime::new(app, root, (1100.0, 674.0), rune::Env::default());
        rt.on_key = Some(super::navigation::on_key);
        rt.frame(0.0);
        rt.key(KeyEvent { key: Key::Text(text.into()), mods });
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.workspaces.len(), 2, "{text}");
        assert_ne!(rt.state.workspace_id, previous, "{text}");
    }
}

#[test]
fn alt_n_toggles_the_default_notes_tree_in_chat_first() {
    use crate::app::Sidebar;
    use rune::{Key, KeyEvent, Mods};

    for width in [1100.0, 520.0] {
        let mut app = App::new_surface("/project".into());
        app.keybindings = serde_json::json!([]);
        app.apply_dir_listing("", &serde_json::json!([{"name": "project.txt"}]));
        app.apply_notes_vault("/default-vault");
        app.apply_dir_listing("/default-vault", &serde_json::json!([{"name": "daily.md"}]));
        let mut rt = rune::Runtime::new(app, root, (width, 674.0), rune::Env::default());
        rt.on_key = Some(super::navigation::on_key);
        let has = |rt: &rune::Runtime<App>, key| rt.elements().iter().any(|e| e.key.as_deref() == Some(key));
        let alt_n = || KeyEvent { key: Key::Text("n".into()), mods: Mods { alt: true, ..Default::default() } };

        rt.frame(0.0);
        assert!(!has(&rt, "tree:daily.md"));
        rt.key(alt_n());
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.sidebar, Some(Sidebar::Notes));
        assert_eq!(rt.state.focus, Focus::Sidebar);
        assert!(has(&rt, "tree:daily.md"));
        assert!(!has(&rt, "tree:project.txt"));

        rt.key(alt_n());
        for _ in 0..30 { rt.frame(1.0 / 60.0); }
        assert_eq!(rt.state.sidebar, None);
        assert!(!has(&rt, "tree:daily.md"));
    }
}

#[cfg(not(target_os = "ios"))]
#[test]
fn notes_sidebar_search_creation_and_settings() {
    use crate::app::Sidebar;
    use rune::{Key, KeyEvent};

    let mut app = App::new_surface("/project".into());
    app.sidebar = Some(Sidebar::Notes);
    app.apply_notes_vault("/default-vault");
    app.apply_dir_listing("/default-vault", &serde_json::json!([{"name": "daily.md"}, {"name": "ideas.md"}]));
    let mut rt = rune::Runtime::new(app, root, (1100.0, 674.0), rune::Env::default());
    rt.on_key = Some(super::navigation::on_key);
    let settle = |rt: &mut rune::Runtime<App>| for _ in 0..30 { rt.frame(1.0 / 60.0); };
    let click = |rt: &mut rune::Runtime<App>, key| {
        let [x, y, w, h] = rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).unwrap().rect;
        rt.pointer_down(x + w / 2.0, y + h / 2.0);
        rt.pointer_up(x + w / 2.0, y + h / 2.0);
        settle(rt);
    };
    settle(&mut rt);
    click(&mut rt, "notes-search");
    rt.key(KeyEvent { key: Key::Text("daily".into()), mods: Default::default() });
    settle(&mut rt);
    let has = |rt: &rune::Runtime<App>, key| rt.elements().iter().any(|e| e.key.as_deref() == Some(key));
    assert!(has(&rt, "tree:daily.md"));
    assert!(!has(&rt, "tree:ideas.md"));

    click(&mut rt, "notes-new-folder");
    rt.update(|a, _| {
        a.apply_file_created("New Folder", true);
        a.notes.query.replace_text("");
    });
    settle(&mut rt);
    assert!(has(&rt, "tree:New Folder"));
    click(&mut rt, "notes-new-note");
    rt.update(|a, _| a.apply_file_created("Untitled.md", false));
    settle(&mut rt);
    assert_eq!(rt.state.active_tab().kind, TabKind::Editor { path: "/default-vault/Untitled.md".into() });

    click(&mut rt, "mobile-settings");
    assert!(rt.state.settings.is_some());
}

#[cfg(not(target_os = "ios"))]
#[test]
fn screenshot_paste_sends_the_image_with_or_without_composer_focus() {
    let pixels = image::RgbaImage::from_fn(2, 3, |x, y| image::Rgba([x as u8 * 200, y as u8 * 100, 40, 255]));
    let mut png = std::io::Cursor::new(Vec::new());
    pixels.write_to(&mut png, image::ImageFormat::Png).unwrap();
    let image = rune::ClipboardImage::from_png(png.into_inner()).unwrap();
    for focused in [false, true] {
        let mut app = App::new_surface(String::new());
        app.load_fixture("clipboard-chat", "Screenshot paste", "[]");
        app.focus = Focus::Content;
        app.tabs[app.active].draft.focused = focused;
        let clipboard = rune::clipboard::memory();
        clipboard.set_content(rune::ClipboardContent::default().with_image(image.clone()));
        let mut rt = rune::Runtime::new(app, root, (1100.0, 674.0), rune::Env::new(true, 1.0));
        rt.use_clipboard(&clipboard);
        rt.frame(0.0);
        assert_eq!(rt.has_focus(), focused);
        rt.update(|_, tx| tx.request_paste());
        rt.frame(0.0);
        rt.frame(0.0);
        let (attachments, _) = rt.state.take_attachments("clipboard-chat");
        assert_eq!(attachments.len(), 1, "composer focused: {focused}");
        assert_eq!(attachments[0].kind, "image/png");
        assert_eq!(image::load_from_memory(&attachments[0].bytes).unwrap().into_rgba8(), pixels);
    }
}

fn phone_timeline() -> rune::Runtime<App> {
    let mut app = App::new_surface(String::new());
    fixture(&mut app);
    let messages: Vec<_> = (0..32).map(|i| serde_json::json!({
        "id":format!("row-{i}"), "kind":"User", "role":"User", "text":format!("Question {i}")
    })).collect();
    app.load_fixture("mobile-preview", "History", &serde_json::to_string(&messages).unwrap());
    app.turn_at_top = false;
    app.composer.selection.model = "local/one".into();
    app.connection = crate::app::Connection::Connected;
    app.workspace_ready = true;
    let mut rt = rune::Runtime::new(app, root, (390.0, 674.0), rune::Env::default());
    rt.poll = Some(|a, _, tx| a.conversations_keep_scroll(tx) | a.timeline_away_tick());
    for _ in 0..30 { rt.frame(1.0 / 60.0); }
    rt
}

#[test]
fn keyboard_tracks_the_last_message_without_moving_a_reader() {
    let mut rt = phone_timeline();
    let bounds = |rt: &rune::Runtime<App>, key: &str| {
        rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).unwrap_or_else(|| panic!("missing {key}")).rect
    };
    let bottom = |r: [f32; 4]| r[1] + r[3];
    let resting = bottom(bounds(&rt, "agent-input-card"));
    rt.touch(1, rune::TouchPhase::Started, 190.0, 310.0, 0.0);
    rt.frame(1.0 / 60.0);
    rt.touch(1, rune::TouchPhase::Ended, 190.0, 310.0, 0.05);
    rt.set_safe_area([0.0, 0.0, 282.0, 0.0]);
    for _ in 0..60 { rt.frame(1.0 / 60.0); }
    for inset in [282.0, 256.0, 200.0, 128.0, 64.0, 34.0, 34.0] {
        rt.set_safe_area([0.0, 0.0, inset, 0.0]);
        rt.frame(1.0 / 60.0);
        let card = bounds(&rt, "agent-input-card");
        assert!((bottom(card) + inset - resting).abs() < 1.0, "card {card:?}, resting {resting}, inset {inset}");
        let last = bounds(&rt, "msg:row-31");
        let gap = card[1] - bottom(last);
        assert!((-0.5..42.0).contains(&gap), "last row {last:?}, card {card:?}, inset {inset}");
    }
    rt.update(|_, tx| tx.scroll_to_instant("conversation:mobile-preview", 0.0, 100.0));
    for _ in 0..20 { rt.frame(1.0 / 60.0); }
    let before = rt.state.sessions["mobile-preview"].scroll.get().0;
    for inset in [282.0, 128.0, 34.0] {
        rt.set_safe_area([0.0, 0.0, inset, 0.0]);
        rt.frame(1.0 / 60.0);
        assert!((rt.state.sessions["mobile-preview"].scroll.get().0 - before).abs() < 1.0);
    }
}

#[test]
fn local_send_returns_to_latest_even_when_queued() {
    let mut rt = phone_timeline();
    for busy in [false, true] {
        rt.update(|a, tx| {
            a.sessions.get_mut("mobile-preview").unwrap().streaming = busy;
            tx.scroll_to_instant("conversation:mobile-preview", 0.0, 100.0);
        });
        for _ in 0..8 { rt.frame(1.0 / 60.0); }
        assert!(rt.state.sessions["mobile-preview"].away);
        rt.update(|a, _| {
            a.tabs[a.active].draft.replace_text("Follow up");
            a.submit();
        });
        for _ in 0..30 { rt.frame(1.0 / 60.0); }
        let session = &rt.state.sessions["mobile-preview"];
        assert!(session.following_bottom.get() && !session.away, "busy={busy}: {:?}", session.scroll.get());
    }
}

#[test]
fn chat_scroll_to_bottom_arrow_is_above_composer_and_resumes_following() {
    use rune::render::{Gpu, Offscreen, Renderer, OFFSCREEN_FORMAT};
    let capture = std::env::var_os("NEOISM_RUNE_JUMP_PNG").map(|prefix| (prefix, Gpu::headless()));
    for width in [1252.0, 390.0] {
        let mut app = App::new_surface(String::new());
        fixture(&mut app);
        app.images = Some(rune::ImageCache::new(std::sync::Arc::new(|| {})));
        let messages: Vec<_> = (0..30).map(|i| serde_json::json!({"id": format!("reply-{i}"), "kind": "Assistant", "role": "Assistant", "text": format!("Reply {i}: scroll back to read earlier messages, then return to the latest response.")})).collect();
        app.load_fixture("mobile-preview", "Scroll to latest", &serde_json::to_string(&messages).unwrap());
        let mut rt = rune::Runtime::with_text(app, root, (width, 674.0), rune::Env::new(true, 1.0),
            rune::text::TextSystem::new(crate::FONTS, (crate::ui::fonts::CHAT_SLOT, crate::ui::fonts::MONO)));
        rt.poll = Some(|a, clock, tx| {
            let moving = a.scrollers.step(clock, tx);
            a.place_conversations(tx);
            moving | a.timeline_away_tick()
        });
        let settle = |rt: &mut rune::Runtime<App>| for _ in 0..120 { rt.frame(1.0 / 60.0); };
        settle(&mut rt);
        if width > 1000.0 {
            // Reversing at the live edge must escape even within one display frame.
            assert!(rt.state.sessions["mobile-preview"].following_bottom.get());
            for dy in [-120.0, 40.0] {
                let mut e = rune::WheelEvent::new(0.0, dy).precise(false);
                e.x = 800.0;
                e.y = 330.0;
                rt.wheel_event(e);
            }
            for _ in 0..3 { rt.frame(1.0 / 120.0); }
            assert!(!rt.state.sessions["mobile-preview"].following_bottom.get());
            rt.update(|a, _| {
                let s = a.sessions.get_mut("mobile-preview").unwrap();
                s.messages.last_mut().unwrap().text.push_str(&"\nMore output".repeat(10));
                s.structure += 1;
            });
            settle(&mut rt);
            assert!(rt.state.sessions["mobile-preview"].away);
        }
        rt.update(|_, tx| tx.scroll_to_instant("conversation:mobile-preview", 0.0, 0.0));
        settle(&mut rt);
        let session = &rt.state.sessions["mobile-preview"];
        assert!(session.away, "fixture must be scrolled away: {:?}", session.scroll.get());
        // Workspace switches clear these cached bounds; unchanged layout need not report
        // them again. The responsive arrow must not depend on either measurement.
        rt.update(|a, _| {
            let id = a.active_tab().id;
            a.rects.remove(&format!("agent-area:{id}"));
        });
        settle(&mut rt);
        let key = format!("agent-jump-latest:{}", rt.state.active_tab().id);
        let button = rt.elements().into_iter().find(|e| e.key.as_deref() == Some(&key)).expect("scroll-to-bottom arrow");
        let [x, y, w, h] = button.rect;
        let card = rt.state.rects[&format!("composer-card:{}", rt.state.active_tab().id)];
        if let Some((prefix, gpu)) = &capture {
            // SVG icon decoding is asynchronous; give the headless image worker time.
            for _ in 0..30 {
                std::thread::sleep(std::time::Duration::from_millis(10));
                rt.frame(1.0 / 60.0);
            }
            let target = Offscreen::with_format(&gpu.device, width as u32, 674, OFFSCREEN_FORMAT);
            let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
            renderer.prepare(&gpu.device, &gpu.queue, &mut rt.text.atlas, &rt.instances, (width as u32, 674));
            renderer.upload_images(&gpu.device, &gpu.queue, &mut rt.images);
            let mut enc = gpu.device.create_command_encoder(&Default::default());
            renderer.draw(&mut enc, &target.view, [0.0, 0.0, 0.0, 1.0]);
            target.copy(&mut enc);
            renderer.submit(&gpu.queue, enc);
            let path = format!("{}-{width}.png", prefix.to_string_lossy());
            rune::render::write_png(std::path::Path::new(&path), width as u32, 674, &target.read(&gpu.device)).unwrap();
        }
        assert!(w > 0.0 && h > 0.0 && y >= 0.0 && y + h <= card[1], "arrow {:?} must sit above composer {card:?}", button.rect);
        assert!(x >= card[0] && x + w <= card[0] + card[2] + 1.0, "arrow {:?} must align inside composer {card:?}", button.rect);
        rt.pointer_down(x + w / 2.0, y + h / 2.0);
        rt.pointer_up(x + w / 2.0, y + h / 2.0);
        settle(&mut rt);
        let session = &rt.state.sessions["mobile-preview"];
        let (offset, max) = session.scroll.get();
        assert!((max - offset).abs() <= 1.0 && session.following_bottom.get(), "click must resume following: {offset}/{max}");
        assert!(!session.away);
        assert!(!rt.elements().iter().any(|e| e.key.as_deref() == Some(&key)));
    }
}

#[test]
fn new_chat_tab_keeps_existing_unsent_drafts() {
    let mut app = App::new_surface(String::new());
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
fn browsing_with_tabs_hidden_only_keeps_the_current_chat_and_explicit_tabs() {
    let mut app = App::new_surface(String::new());
    app.set_content_tabs_visible(false);
    for i in 0..20 { app.open_conversation(&format!("chat-{i}")); }
    assert_eq!(app.tabs.len(), 1);
    assert_eq!(app.active_session().as_deref(), Some("chat-19"));
    assert!(!app.sessions.contains_key("chat-0"));
    app.set_content_tabs_visible(true);
    let kept = app.active_tab().id;
    app.open_conversation("chat-0");
    assert_eq!(app.tabs.len(), 2);
    let other = app.active_tab().id;
    app.set_content_tabs_visible(false);
    app.open_conversation("chat-1");
    assert_eq!(app.tabs.len(), 3);
    app.open_conversation("chat-19");
    assert_eq!(app.active_tab().id, kept);
    assert_eq!(app.tabs.iter().map(|tab| tab.id).collect::<Vec<_>>(), [kept, other]);
}

#[test]
fn hidden_chat_navigation_keeps_drafts_through_restart_without_extra_tabs() {
    let mut app = App::new_surface(String::new());
    app.set_content_tabs_visible(false);
    app.tabs[app.active].draft.replace_text("An unsent new chat");
    app.open_conversation("first");
    app.tabs[app.active].draft.replace_text("A reply to first");
    app.open_conversation("second");
    let snapshot = serde_json::to_string(&app.capture_session()).unwrap();
    let mut app = App::new_surface(String::new());
    app.set_content_tabs_visible(false);
    app.restore_session(serde_json::from_str(&snapshot).unwrap());
    assert_eq!(app.active_session().as_deref(), Some("second"));
    app.open_conversation("first");
    assert_eq!(app.active_tab().draft.text, "A reply to first");
    super::new_chat(&mut app);
    assert_eq!(app.active_tab().draft.text, "An unsent new chat");
    assert_eq!(app.tabs.len(), 1);
}

#[test]
fn history_highlights_only_the_open_chat() {
    let mut app = App::new_surface(String::new());
    fixture(&mut app);
    open_history(&mut app);
    app.focus = Focus::Sidebar;
    let active_fill = rgb(app.pal.surface).alpha(0.45);
    let mut rt = rune::Runtime::new(app, |a, _| crate::agent::sidebar::conversations(a), (340.0, 844.0), rune::Env::default());
    rt.frame(0.0);
    let elements = rt.elements();
    let first = elements.iter().find(|e| e.key.as_deref() == Some("thread:preview-history-3")).unwrap();
    let active = elements.iter().find(|e| e.key.as_deref() == Some("thread:mobile-preview")).unwrap();
    assert_eq!(first.fill, rune::Color::TRANSPARENT);
    assert_eq!(active.fill, active_fill, "the open chat must retain its highlight");
}

#[test]
fn workspace_switch_restores_each_conversation_scroll() {
    let mut app = App::new_surface("/first".into());
    open_history(&mut app);
    let threads = |host: &str| (0..40).map(|i| serde_json::from_value(serde_json::json!({
        "session_id": format!("{host}-{i}"), "title": format!("Chat {i}"),
    })).unwrap()).collect();
    app.threads = threads("first");
    let mut rt = rune::Runtime::new(app, root, (390.0, 844.0), rune::Env::default());
    let settle = |rt: &mut rune::Runtime<App>| { for _ in 0..6 { rt.frame(1.0 / 60.0); } };
    let scroll = |rt: &mut rune::Runtime<App>, offset| {
        rt.update(|app, tx| tx.scroll_to_instant(app.conversation_list_key(), 0.0, offset));
        settle(rt);
        assert!((rt.state.conv_follow.scroll.get().0 - offset).abs() < 1.0);
    };
    settle(&mut rt);
    scroll(&mut rt, 450.0);
    rt.update(|app, _| {
        app.new_workspace_from_strip();
        app.threads = threads("second");
    });
    settle(&mut rt);
    assert_eq!(rt.state.conv_follow.scroll.get().0, 0.0);
    scroll(&mut rt, 200.0);
    for (index, expected) in [(0, 450.0), (1, 200.0)] {
        rt.update(|app, _| app.select_workspace(index));
        settle(&mut rt);
        assert!((rt.state.conv_follow.scroll.get().0 - expected).abs() < 1.0);
    }
}

#[test]
fn wide_code_swipes_under_a_stationary_header() {
    let mut app = App::new_surface(String::new());
    fixture(&mut app);
    app.load_fixture("graph", "Graph", r#"[{"id":"graph","kind":"Assistant","role":"Assistant","text":"```text\nSTART ---------------------------------------------------------------> END\n```"}]"#);
    let mut rt = rune::Runtime::new(app, root, (390.0, 844.0), rune::Env::default());
    rt.frame(0.0);
    rt.frame(0.016);
    let rect = |rt: &rune::Runtime<App>, prefix: &str| rt.elements().iter()
        .find(|e| e.text.as_deref().is_some_and(|s| s.starts_with(prefix))).unwrap().rect;
    let header = rect(&rt, "text");
    let [x, y, w, h] = rect(&rt, "START");
    assert!(w > 390.0 && h < 40.0, "{w} x {h}");
    rt.touch(1, rune::TouchPhase::Started, 290.0, y + 8.0, 0.02);
    rt.touch(1, rune::TouchPhase::Moved, 250.0, y + 8.0, 0.04);
    rt.touch(1, rune::TouchPhase::Moved, 130.0, y + 8.0, 0.08);
    rt.frame(0.08);
    assert!(rect(&rt, "START")[0] < x - 30.0);
    assert_eq!(rect(&rt, "text"), header);
}

#[test]
fn page_arrows_round_trip_through_list_and_chat() {
    for (scene, detail, list) in [
        (super::skills::edit_scene as fn(&mut App), "skill-form", "skills-page"),
        (crate::workflows::detail_scene as fn(&mut App), "workflow-detail:daily-summary", "automations-page"),
    ] {
        let mut app = App::new_surface(String::new());
        if list == "automations-page" {
            fixture(&mut app);
            open_history(&mut app);
            crate::workflows::scene(&mut app);
        }
        scene(&mut app);
        let tab = app.active_tab().id;
        let root_dir = app.cwd.clone();
        let mut rt = rune::Runtime::new(app, root, (1300.0, 760.0), rune::Env::default());
        rt.frame(0.0);
        for (arrow, has_list, has_detail) in [("desktop-prev-tab",true,false),("desktop-prev-tab",false,false),
            ("desktop-next-tab",true,false),("desktop-next-tab",true,true)] {
            let [x,y,w,h] = rt.elements().iter().find(|e|e.key.as_deref()==Some(arrow)).unwrap().rect;
            rt.pointer_move(x+w/2.0,y+h/2.0);
            rt.pointer_down(x+w/2.0,y+h/2.0);
            rt.pointer_up(x+w/2.0,y+h/2.0);
            for _ in 0..24 { rt.frame(0.016); }
            let visible = |key: &str| rt.elements().iter().any(|e|e.key.as_deref()==Some(key));
            assert_eq!(visible(detail),has_detail,"{detail} after {arrow}");
            if !has_detail { assert_eq!(visible(list),has_list,"{list} after {arrow}"); }
            assert_eq!(rt.state.active_tab().id == tab, has_list || has_detail);
            assert_eq!(rt.state.cwd,root_dir);
        }
    }
}

#[test]
fn skills_page_opens_editor_without_changing_chat_draft() {
    for personal in [false, true] {
    let mut app = App::new_surface(String::new());
    super::skills::scene(&mut app);
    if personal {
        use neoism_protocol::agent::{AgentServerMessage, SkillInfo};
        let path = dirs::home_dir().unwrap().join(".config/neoism/skills/rune-test-personal/SKILL.md");
        app.apply_slash_event(&AgentServerMessage::SkillCatalog { skills: vec![SkillInfo {
            name: "rune-test-personal".into(), description: "Personal skill".into(), path: Some(path.display().to_string()),
        }] });
    }
    let cwd = app.cwd.clone();
    app.tabs[app.active].draft = rune::TextEdit::new("Please check ");
    let mut rt = rune::Runtime::new(app, root, (1300.0, 710.0), rune::Env::default());
    rt.frame(0.0);
    let [x,y,w,h] = rt.elements().iter().find(|e| e.key.as_deref() == Some("skills-row:0")).unwrap().rect;
    assert!(!rt.elements().iter().any(|e| e.key.as_deref() == Some("edit-skill:0")));
    rt.pointer_move(x+w/2.0,y+h/2.0);
    rt.frame(0.016);
    assert!(!rt.elements().iter().any(|e| e.key.as_deref() == Some("edit-skill:0")));
    rt.touch(1, rune::TouchPhase::Started, x+w/2.0, y+h/2.0, 0.0);
    rt.touch(1, rune::TouchPhase::Ended, x+w/2.0, y+h/2.0, 0.05);
    rt.frame(0.016);
    assert!(rt.elements().iter().any(|e| e.key.as_deref() == Some("skill-button:Save changes")));
    assert_eq!(rt.state.cwd, cwd);
    assert!(rt.state.pending_cd.is_none());
    let tab = rt.state.active_tab();
    assert_eq!(tab.draft.text, "Please check ");
    assert!(tab.pending_prompt.is_none());
    }
}

fn exercise_live_markdown(rt: &mut rune::Runtime<App>, key: &str, first: &str, later: &str) {
    let field = |rt: &rune::Runtime<App>| rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).unwrap();
    let rendered = field(rt).text.unwrap();
    assert!(!rendered.contains(first) && !rendered.contains(later), "{rendered}");
    let [x,y,_,_] = field(rt).rect;
    let scale = rt.state.ty.scale();
    rt.pointer_move(x+11.0*scale,y+16.0*scale);
    rt.pointer_down(x+11.0*scale,y+16.0*scale);
    rt.pointer_up(x+11.0*scale,y+16.0*scale);
    rt.frame(0.016);
    rt.key(rune::Key::Text("é ".into()).into());
    rt.frame(0.016);
    let active = field(rt).text.unwrap();
    assert!(active.starts_with("é ") && active.contains(first) && !active.contains(later), "{active}");
    for _ in 0..later.lines().count()+1 {
        rt.key(rune::Key::Down.into());
        rt.frame(0.016);
        if field(rt).text.unwrap().contains(later) { break; }
    }
    let moved = field(rt).text.unwrap();
    assert!(moved.contains(later) && !moved.contains(first), "{moved}");
    rt.key(rune::Key::Text("✓".into()).into());
    rt.frame(0.016);
    assert!(field(rt).text.unwrap().lines().skip(1).any(|line| line.contains('✓')));
}

#[test]
fn management_markdown_paints_one_caret_after_file_switch() {
    use rune::Key;
    use rune::render::{Gpu, Offscreen, Renderer, OFFSCREEN_FORMAT, write_png};
    type Rt = rune::Runtime<App>;
    fn settle(rt: &mut Rt) { for _ in 0..28 { rt.frame(1.0/60.0); } }
    fn click(rt: &mut Rt, key: &str) {
        let (x,y) = rt.find(key).unwrap_or_else(|| panic!("missing {key}"));
        rt.pointer_move(x,y);
        rt.pointer_down(x,y);
        rt.pointer_up(x,y);
        rt.frame(1.0/60.0);
        if matches!(rt.state.active_tab().kind, TabKind::Skills | TabKind::Automations) && rt.state.markdown_cursor().is_none() {
            let old = rt.presented("window-cursor");
            // Input dispatch can precede the next poll. The presented cursor must already be gone.
            assert!(old.is_none_or(|(_, alpha)| alpha == 0.0), "{key} first frame: {old:?}");
        }
        settle(rt);
    }
    let capture = std::env::var_os("NEOISM_RUNE_CARET_PNG").map(|dir| {
        let gpu = Gpu::headless();
        let target = Offscreen::with_format(&gpu.device, 1200, 900, OFFSCREEN_FORMAT);
        let renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
        (std::path::PathBuf::from(dir), gpu, target, renderer)
    });
    let capture = std::cell::RefCell::new(capture);
    let snap = |rt: &mut Rt, key: &str, mode: &str| {
        if let Some((dir, gpu, target, renderer)) = &mut *capture.borrow_mut() {
            renderer.prepare(&gpu.device, &gpu.queue, &mut rt.text.atlas, &rt.instances, (1200,900));
            renderer.upload_images(&gpu.device, &gpu.queue, &mut rt.images);
            let mut enc = gpu.device.create_command_encoder(&Default::default());
            renderer.draw(&mut enc, &target.view, [0.0,0.0,0.0,1.0]);
            target.copy(&mut enc);
            renderer.submit(&gpu.queue,enc);
            let path = dir.join(format!("{}-{mode}.png",key.split(':').next().unwrap()));
            write_png(&path,1200,900,&target.read(&gpu.device)).unwrap();
        }
    };
    let check = |rt: &mut Rt, key: &str, mode: &str| {
        settle(rt);
        let fields: Vec<_> = rt.elements().into_iter().filter(|e| e.caret.is_some()).collect();
        assert_eq!(fields.len(), 1);
        assert_eq!(fields[0].key.as_deref(), Some(key));
        assert!(rt.state.active_buffer().is_none());
        let cursor = visible_markdown_cursor(rt);
        assert_eq!(cursor[2] > 2.0, matches!(mode, "normal" | "visual"), "{key} {mode}: {cursor:?}");
        let [x,y,w,h] = fields[0].rect;
        let marks: Vec<_> = rt.instances.iter().filter(|i| {
            let [a,b,width,height] = i.rect;
            i.params[1] == 0.0 && i.fill[3] > 0.95 && a>x && a<x+w && b>y && b<y+h
                && width > 0.0 && width < 30.0 && height > 9.0
        }).map(|i| i.rect).collect();
        snap(rt,key,mode);
        assert!(marks.is_empty(), "second static caret {key} {mode}: {marks:?}");
    };
    let mut app = App::new_surface(String::new());
    open_history(&mut app);
    app.chat_chrome.show_skills = true;
    app.chat_chrome.show_automations = true;
    app.editor_vi = true;
    app.open_file("notes.md",None);
    app.apply_opened_file("notes.md", b"Review the **changes**.");
    let file = format!("pane-tab:{}",app.active_tab().id);
    let mut rt = Rt::with_text(app,root,(1200.0,900.0),rune::Env::new(true,1.0),
        rune::text::TextSystem::new(crate::FONTS,(crate::ui::fonts::CHAT_SLOT,crate::ui::fonts::MONO)));
    rt.on_key = Some(super::navigation::on_key);
    rt.poll = Some(|a,clock,_| {
        crate::ui::window_cursor::tick(a, a.cursor.frame_time(clock));
        a.cursor.place(a.cursor_clip())
    });
    settle(&mut rt);
    let motion = |rt: &mut Rt, key: &str| {
        let start = visible_markdown_cursor(rt);
        rt.key(Key::Text("w".into()).into());
        let mut frames = Vec::new();
        for frame in 0..70 {
            rt.frame(0.008);
            if matches!(frame, 0|2|4|8|16|32|69) { snap(rt,key,&format!("motion-{frame:02}")); }
            let (rect, alpha) = rt.presented("window-cursor").unwrap();
            if rt.state.cursor.trail.animating() { assert!(alpha > 0.95); }
            let quad = rt.state.cursor.trail.quad();
            assert!((rect[0] - quad.iter().map(|p|p[0]).fold(f32::MAX,f32::min)).abs()<1.1);
            frames.push(quad.map(|p| [p[0]-start[0],p[1]-start[1]]));
        }
        let end = visible_markdown_cursor(rt);
        assert!(end[0]-start[0]>20.0 && frames.windows(2).filter(|f| (f[0][0][0]-f[1][0][0]).abs()>0.1).count()>4,
            "{start:?} -> {end:?} without intermediate movement");
        assert!(frames.iter().any(|q| q[0][0]>1.0 && q[2][0]-q[0][0]>start[2]+1.0), "no stretched intermediate quad");
        rt.key(Key::Text("0".into()).into());
        settle(rt);
        frames
    };
    let reference = motion(&mut rt,"notes");
    for (sidebar,add,key) in [("sidebar-skills","add:New Skill","skill-input:Instructions"),
        ("sidebar-automations","add:New Automation","automation-input:Prompt")] {
        assert!(rt.state.cursor.placed() && rt.find("window-cursor").is_some());
        click(&mut rt,sidebar);
        assert!(!rt.state.cursor.placed());
        click(&mut rt,add);
        click(&mut rt,key);
        rt.key(Key::Text("i".into()).into());
        rt.key(Key::Text("Review the **changes**.".into()).into());
        rt.key(Key::Escape.into());
        rt.key(Key::Text("0".into()).into());
        check(&mut rt,key,"normal");
        let frames = motion(&mut rt,key);
        assert_eq!(frames.len(), reference.len());
        for (i,(file,field)) in reference.iter().zip(&frames).enumerate() {
            assert!(file.iter().flatten().zip(field.iter().flatten()).all(|(a,b)| (a-b).abs()<1.1),
                "{key} frame {i}: {field:?} != file {file:?}");
        }
        rt.key(Key::Text("v".into()).into());
        rt.key(Key::Text("l".into()).into());
        check(&mut rt,key,"visual");
        rt.key(Key::Escape.into());
        rt.key(Key::Text("i".into()).into());
        check(&mut rt,key,"insert");
        rt.update(|a,_| { a.set_editor_vi(false); });
        check(&mut rt,key,"off");
        let mut dark = false;
        for _ in 0..110 {
            rt.frame(0.016);
            let (_,alpha) = rt.presented("window-cursor").unwrap();
            if alpha == 0.0 { dark = true; }
            if dark && alpha > 0.95 { break; }
        }
        assert!(dark && rt.state.cursor.visible, "blink never went dark and relit");
        rt.ime(rune::Ime::Preedit("あ".into(),Some((3,3))));
        settle(&mut rt);
        assert!(rt.state.focused_field_mut().unwrap().is_composing());
        assert!(!rt.state.cursor.placed() && rt.presented("window-cursor").is_none());
        rt.ime(rune::Ime::Commit("あ".into()));
        settle(&mut rt);
        assert!(rt.state.focused_field_mut().unwrap().text.contains('あ'));
        visible_markdown_cursor(&mut rt);
        click(&mut rt, &format!("{}:Name",key.split(':').next().unwrap()));
        assert!(rt.presented("window-cursor").is_none());
        assert_eq!(rt.elements().iter().filter(|e| e.caret.is_some()).count(),1);
        click(&mut rt,key);
        rt.update(|a,_| a.modal = Some(crate::ui::modal::Modal::notice("Test", "Synthetic notice")));
        settle(&mut rt);
        assert!(!rt.state.cursor.placed() && rt.presented("window-cursor").is_none());
        rt.update(|a,_| a.dismiss_modal());
        settle(&mut rt);
        click(&mut rt,key);
        check_markdown_geometry(&mut rt, key);
        rt.update(|a,_| { a.set_editor_vi(true); });
        click(&mut rt,&file);
        assert!(rt.elements().iter().all(|e| e.caret.is_none()));
    }
}

fn visible_markdown_cursor(rt: &mut rune::Runtime<App>) -> [f32;4] {
    assert!(!rt.state.cursor.trail.animating(), "didn't settle");
    for _ in 0..36 {
        if rt.state.cursor.visible { break; }
        rt.frame(0.016);
    }
    assert_eq!(rt.elements().iter().filter(|e| e.key.as_deref()==Some("window-cursor")).count(), 1);
    let (rect,alpha) = rt.presented("window-cursor").unwrap();
    let target = rt.state.cursor_target().unwrap();
    assert!(alpha > 0.95 && rect.iter().zip(target).all(|(a,b)| (a-b).abs()<1.1), "{rect:?} alpha={alpha} target={target:?}");
    rect
}

fn check_markdown_geometry(rt: &mut rune::Runtime<App>, key: &str) {
    use crate::editor::{Mode, markdown, vim::Pos};
    use rune::Key;
    let settle = |rt: &mut rune::Runtime<App>| { for _ in 0..32 { rt.frame(0.016); } };
    let field = |rt: &rune::Runtime<App>| rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).unwrap();
    let mut source = format!("# Heading\n> Review **café** now\n{}\n- **end**", "wrapping words ".repeat(25));
    let select_all = |rt: &mut rune::Runtime<App>| {
        rt.key(rune::KeyEvent { key: Key::Command('a'), mods: rune::Mods { ctrl: !cfg!(target_os = "macos"), cmd: true, ..Default::default() } });
        rt.frame(0.016);
    };
    select_all(rt);
    rt.key(Key::Text(source.clone()).into());
    settle(rt);
    assert_eq!(rt.state.focused_field_mut().unwrap().text, source);
    for (line,col) in [(1, 14), (2, 160), (43, 14)] {
        if line == 43 {
            let tail = "\n> Review **café** now".repeat(42);
            source.push_str(&tail);
            select_all(rt);
            rt.key(Key::Text(source.clone()).into());
            settle(rt);
            assert!(field(rt).rect[1] < 0.0, "expected caret-follow scroll");
        }
        let expected = |rt: &rune::Runtime<App>, text: &str, col, mode| {
            let [x,y,w,_] = field(rt).rect;
            let s = rt.state.ty.scale();
            let mut b = markdown::field_buffer(text);
            b.view_rect = Some([x-22.0*s,y-14.0*s,w+44.0*s,900.0]);
            b.doc.mode = mode;
            b.doc.set_cursor(Pos { line, col });
            markdown::cursor_rect(&rt.state,&b).unwrap()
        };
        let [x,y,_,h] = expected(rt,&source,col,Mode::Normal);
        rt.pointer_move(x,y+h/2.0);
        rt.pointer_down(x,y+h/2.0);
        rt.pointer_up(x,y+h/2.0);
        settle(rt);
        let index = rt.state.focused_field_mut().unwrap().line_range(line).start + col;
        assert_eq!(rt.state.focused_field_mut().unwrap().focus,index,"{key} line {line}");
        for typed in ["", "✓"] {
            if !typed.is_empty() {
                source.insert_str(index,typed);
                rt.key(Key::Text(typed.into()).into());
                settle(rt);
            }
            assert_eq!(rt.state.focused_field_mut().unwrap().text,source);
            let [a,b,w,h] = expected(rt,&source,col+typed.len(),Mode::Insert);
            let rect = field(rt).rect;
            let painted: Vec<_> = rt.instances.iter().filter(|i| {
                let [x,y,width,height] = i.rect;
                i.params[1]==0.0 && i.fill[3]>0.95 && width==w && height>9.0 && x>rect[0] && x<rect[0]+rect[2] && y>rect[1] && y<rect[1]+rect[3]
            }).map(|i| i.rect).collect();
            assert!(painted.is_empty(),"static caret {key}: {painted:?}");
            let [x,y,width,height] = visible_markdown_cursor(rt);
            assert!((width-w).abs()<0.1);
            assert!((x-a).abs()<1.1 && (y-b).abs()<1.1 && (height-h).abs()<1.1,"{key} {painted:?} expected {a},{b},{w},{h}");
        }
        if line == 43 {
            let [_,top,_,h] = rt.state.cursor_clip().unwrap();
            let [_,y,_,height] = rt.state.cursor_target().unwrap();
            assert!(top>0.0 && y>=top && y+height<=top+h);
            let cursor = rt.state.markdown_cursor().unwrap();
            let scroll = cursor.scroll;
            let origin = field(rt).rect[1];
            rt.update(|_,tx| tx.scroll_to_y(scroll,0.0));
            for _ in 0..8 {
                rt.frame(0.016);
                assert!(!rt.state.cursor.trail.animating(), "scroll restarted trail");
            }
            let dy = field(rt).rect[1] - origin;
            assert!(dy > 100.0 && (rt.state.cursor.trail.quad()[0][1]-y-dy).abs()<1.1, "cursor did not ride scroll {dy}");
            let [_,top,_,h] = rt.state.cursor_clip().unwrap();
            assert!(rt.state.cursor.trail.quad()[0][1] > top+h, "cursor should now be clipped");
        }
    }
}

#[test]
fn management_tabs_preserve_markdown_and_keyboard_ownership() {
    use rune::{Key, KeyEvent, Mods};
    use crate::tabs::TabKind;
    type Rt = rune::Runtime<App>;
    fn settle(rt: &mut Rt) { for _ in 0..24 { rt.frame(0.016); } }
    fn click(rt: &mut Rt, key: &str) {
        let [x,y,w,h] = rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key))
            .unwrap_or_else(|| panic!("missing {key} on {:?}", rt.state.active_tab().kind)).rect;
        let (x,y) = (x+w/2.0,y+h/2.0);
        rt.pointer_move(x,y);
        rt.pointer_down(x,y);
        rt.pointer_up(x,y);
        settle(rt);
    }
    fn switch(rt: &mut Rt, key: Key) {
        rt.key(KeyEvent { key, mods: Mods { ctrl: true, shift: true, ..Default::default() } });
        settle(rt);
    }
    fn text(rt: &Rt, key: &str) -> String {
        rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).unwrap().text.unwrap()
    }
    let skill = "skill-input:Instructions";
    let prompt = "automation-input:Prompt";
    for vi in [false, true] {
        let mut app = App::new_surface(String::new());
        open_history(&mut app);
        app.chat_chrome.show_skills = true;
        app.chat_chrome.show_automations = true;
        app.editor_vi = vi;
        app.open_file("notes.md", None);
        app.apply_opened_file("notes.md", b"# Notes");
        let file = app.active_tab().id;
        assert!(app.active_buffer().is_some());
        let count = app.tabs.len();
        let mut rt = Rt::new(app, root, (1440.0, 1050.0), rune::Env::default());
        rt.on_key = Some(super::navigation::on_key);
        settle(&mut rt);
        let mut ids = vec![];
        for (sidebar, add, field, value) in [("sidebar-skills", "add:New Skill", skill, "Review"),
            ("sidebar-automations", "add:New Automation", prompt, "Summary")] {
            click(&mut rt, sidebar);
            assert!(rt.state.active_buffer().is_none());
            assert!(!rt.state.active_tab().draft.focused);
            ids.push(rt.state.active_tab().id);
            click(&mut rt, add);
            click(&mut rt, field);
            if vi {
                rt.key(Key::Text("l".into()).into());
                rt.frame(0.016);
                assert!(!text(&rt, field).contains('l'));
                rt.key(Key::Text("i".into()).into());
            }
            rt.key(Key::Text(value.into()).into());
            if vi { rt.key(Key::Escape.into()); }
            settle(&mut rt);
            assert_eq!(text(&rt, field), value);
        }
        click(&mut rt, &format!("pane-tab:{file}"));
        assert_eq!(rt.state.active_tab().id, file, "{:?}", rt.state.active_tab().kind);
        assert_eq!(rt.state.active_buffer().unwrap().doc.lines, ["# Notes"]);
        if vi { rt.key(Key::Text("A".into()).into()); }
        rt.key(Key::Text("!".into()).into());
        settle(&mut rt);
        assert!(rt.state.active_buffer().unwrap().doc.lines[0].contains('!'));
        switch(&mut rt, Key::Right);
        assert_eq!(rt.state.active_tab().kind, TabKind::Skills);
        assert_eq!(text(&rt, skill), "Review");
        switch(&mut rt, Key::Right);
        assert_eq!(rt.state.active_tab().kind, TabKind::Automations);
        assert_eq!(text(&rt, prompt), "Summary");
        click(&mut rt, prompt);
        if vi { rt.key(Key::Text("i".into()).into()); }
        rt.key(KeyEvent { key: Key::Left, mods: Mods { shift: true, ..Default::default() } });
        settle(&mut rt);
        let selected = rt.state.focused_field_mut().unwrap().selected().to_owned();
        assert!(!selected.is_empty());
        switch(&mut rt, Key::Left);
        assert_eq!(rt.state.active_tab().kind, TabKind::Skills);
        switch(&mut rt, Key::Right);
        assert_eq!(rt.state.focused_field_mut().unwrap().selected(), selected);
        rt.key(Key::Text("!".into()).into());
        settle(&mut rt);
        assert!(text(&rt, prompt).contains('!'));
        switch(&mut rt, Key::Left);
        click(&mut rt, "sidebar-skills");
        assert_eq!(rt.state.tabs.len(), count+2);
        assert_eq!(text(&rt, skill), "Review");
        for (id, field, other) in [(ids[0], skill, ids[1]), (ids[1], prompt, ids[0])] {
            click(&mut rt, &format!("pane-tab:{id}"));
            click(&mut rt, field);
            if vi && field == skill { rt.key(Key::Text("i".into()).into()); }
            rt.key(Key::Text("line\n".repeat(100)).into());
            settle(&mut rt);
            let top = |rt: &Rt| rt.elements().into_iter().find(|e| e.key.as_deref() == Some(field)).unwrap().rect[1];
            let before = top(&rt);
            rt.wheel(810.0, 720.0, 250.0);
            settle(&mut rt);
            if (top(&rt)-before).abs() < 5.0 {
                rt.wheel(810.0, 720.0, -250.0);
                settle(&mut rt);
            }
            let scrolled = top(&rt);
            assert!((before-scrolled).abs() > 5.0, "scroll {field}: {before} -> {scrolled}");
            click(&mut rt, &format!("pane-tab:{other}"));
            click(&mut rt, &format!("pane-tab:{id}"));
            assert!((top(&rt)-scrolled).abs() < 2.0, "restore {field}: {scrolled} -> {}", top(&rt));
        }
        for id in ids { click(&mut rt, &format!("pane-close:{id}")); }
        assert_eq!(rt.state.tabs.len(), count);
    }
}

#[test]
fn skill_live_markdown() {
    let mut app = App::new_surface(String::new());
    app.editor_vi = false;
    super::skills::edit_scene(&mut app);
    let mut rt = rune::Runtime::new(app, root, (1300.0, 760.0), rune::Env::default());
    rt.frame(0.0);
    exercise_live_markdown(&mut rt, "skill-input:Instructions", "**severity**", "- Include");
}

#[test]
fn automations_schedule_is_a_field_below_name_on_create_and_edit() {
    for width in [410.0, 882.0, 1440.0] {
        for editing in [false, true] {
            let mut app = App::new_surface(String::new());
            fixture(&mut app);
            if width > 640.0 { open_history(&mut app); }
            app.chat_chrome.show_automations = true;
            crate::workflows::scene(&mut app);
            if editing { crate::workflows::edit_scene(&mut app); } else { app.draft_automation(); }
            let mut rt = rune::Runtime::new(app, root, (width, 820.0), rune::Env::default());
            for _ in 0..16 { rt.frame(0.016); }
            let elements = rt.elements();
            let rect = |key: &str| elements.iter().find(|e| e.key.as_deref() == Some(key)).unwrap().rect;
            let [_,ny,_,nh] = rect("automation-input:Name");
            let [x,y,w,h] = rect("automation-schedule");
            let [px,py,pw,_] = rect("automation-input:Prompt");
            assert!(y > ny+nh && y+h < py && y-ny-nh < 60.0, "schedule between Name and Prompt: {width} {editing}");
            assert!((x-px).abs() < 1.0 && (w-pw).abs() < 1.0 && x+w <= width);
            assert_eq!(elements.iter().filter(|e| e.key.as_deref() == Some("automation-schedule")).count(), 1);
            rt.pointer_move(x+12.0, y+h/2.0);
            rt.pointer_down(x+12.0, y+h/2.0);
            rt.pointer_up(x+12.0, y+h/2.0);
            for _ in 0..12 { rt.frame(0.016); }
            assert!(rt.find("schedule-apply").is_some());
        }
    }
}

#[test]
fn automations_inspect_then_create_native_draft() {
    let mut app = App::new_surface(String::new());
    app.editor_vi = false;
    fixture(&mut app);
    open_history(&mut app);
    app.chat_chrome.show_automations = true;
    crate::workflows::scene(&mut app);
    let mut rt = rune::Runtime::new(app, root, (1440.0, 1050.0), rune::Env::default());
    rt.frame(0.0);
    let tap = |rt: &mut rune::Runtime<App>, key: &str| {
        let [x,y,w,h] = rt.elements().iter().find(|e| e.key.as_deref() == Some(key)).unwrap_or_else(||panic!("Missing {key}")).rect;
        rt.touch(1, rune::TouchPhase::Started, x+w/2.0, y+h/2.0, 0.0);
        rt.touch(1, rune::TouchPhase::Ended, x+w/2.0, y+h/2.0, 0.05);
        for _ in 0..24 { rt.frame(0.016); }
    };
    assert!(!rt.elements().iter().any(|e| e.key.as_deref() == Some("edit-automation:0")));
    for _ in 0..30 { rt.frame(0.016); }
    for key in ["workflow-row:0", "edit-automation:0"] {
        let [x,y,w,h] = rt.elements().iter().find(|e| e.key.as_deref() == Some(key)).unwrap().rect;
        rt.pointer_move(x+w/2.0,y+h/2.0);
        rt.frame(0.016);
    }
    let (x,y) = rt.pointer().unwrap();
    rt.pointer_down(x,y);
    rt.pointer_up(x,y);
    rt.frame(0.016);
    tap(&mut rt, "workflow-button:Back");
    tap(&mut rt, "workflow-row:0");
    exercise_live_markdown(&mut rt, "automation-input:Prompt", "**changes**", "- Include");
    tap(&mut rt, "automation-delete");
    let modal = rt.state.modal.as_ref().unwrap();
    assert!(modal.body.contains("Daily summary") && modal.body.contains("history"));
    assert_eq!(modal.buttons[modal.selected].label, "Cancel");
    let [x,y,w,h] = rt.elements().iter().find(|e| !e.exiting && e.text.as_deref() == Some("Cancel")).unwrap().rect;
    rt.pointer_down(x+w/2.0, y+h/2.0);
    rt.pointer_up(x+w/2.0, y+h/2.0);
    for _ in 0..24 { rt.frame(0.016); }
    assert!(rt.state.modal.is_none() && rt.state.workflows.as_ref().unwrap().editing_draft());
    tap(&mut rt, "workflow-button:Back");
    tap(&mut rt, "automation-details:0");
    assert!(rt.elements().iter().any(|e| e.key.as_deref() == Some("workflow-detail:daily-summary")));
    tap(&mut rt, "automation-more");
    tap(&mut rt, "context-row:0");
    assert!(rt.elements().iter().any(|e| e.key.as_deref() == Some("workflow-button:Save")));
    tap(&mut rt, "workflow-button:Back");
    tap(&mut rt, "automation-more");
    tap(&mut rt, "context-row:2");
    assert!(rt.state.context.is_none() && rt.state.modal.is_some());
    rt.update(|a,_| a.modal = None);
    rt.frame(0.016);
    tap(&mut rt, "workflow-button:Back");
    tap(&mut rt, "add:New Automation");
    assert!(rt.find("automation-delete").is_none());
    assert!(rt.elements().iter().any(|e| e.key.as_deref() == Some("automation-create")));
    tap(&mut rt, "automation-input:Prompt");
    let prompt_y = |rt: &rune::Runtime<App>| rt.elements().iter().find(|e| e.key.as_deref()==Some("automation-input:Prompt")).unwrap().rect[1];
    let before = prompt_y(&rt);
    tap(&mut rt, "select:Action");
    assert!((prompt_y(&rt) - before).abs() < 1.0);
    tap(&mut rt, "action:Shell");
    assert!(!rt.elements().iter().any(|e| e.key.as_deref()==Some("select:Destination")));
    tap(&mut rt, "select:Action");
    tap(&mut rt, "action:Prompt");
    tap(&mut rt, "select:Destination");
    tap(&mut rt, "Existing conversation");
    tap(&mut rt, "chat-choice:preview-history-3");
    tap(&mut rt, "automation-schedule");
    let day = rt.elements().iter().filter_map(|e| e.key.as_deref()).find(|key| key.starts_with("calendar:")).unwrap().to_owned();
    tap(&mut rt, &day);
    tap(&mut rt, "automation-option:weekly");
    tap(&mut rt, "automation-option:Wed");
    tap(&mut rt, "schedule-cancel");
    tap(&mut rt, "automation-schedule");
    assert!(rt.elements().iter().any(|e| e.key.as_deref()==Some(day.as_str())));
    tap(&mut rt, "automation-option:weekly");
    tap(&mut rt, "schedule-apply");
    tap(&mut rt, "workflow-button:Back");
    assert!(rt.elements().iter().any(|e| e.key.as_deref() == Some("workflow-row:0")));
    assert!(rt.state.active_tab().pending_prompt.is_none());
}

#[test]
fn automations_sidebar_opens_in_place_and_respects_visibility() {
    let mut app = App::new_surface(String::new());
    fixture(&mut app);
    open_history(&mut app);
    app.chat_chrome.show_automations = true;
    let mut rt = rune::Runtime::new(app, root, (1200.0, 760.0), rune::Env::default());
    rt.frame(0.0);
    let [x,y,w,h] = rt.elements().iter().find(|e| e.key.as_deref() == Some("sidebar-automations")).unwrap().rect;
    rt.touch(1, rune::TouchPhase::Started, x+w/2.0, y+h/2.0, 0.0);
    rt.touch(1, rune::TouchPhase::Ended, x+w/2.0, y+h/2.0, 0.05);
    rt.frame(0.016);
    assert!(rt.elements().iter().any(|e| e.key.as_deref() == Some("automations-page")));
    rt.state.chat_chrome.show_automations = false;
    assert!(rt.state.poll_workflows());
    assert!(rt.state.workflows.is_none());
    rt.invalidate();
    for _ in 0..30 { rt.frame(1.0 / 60.0); }
    assert!(!rt.elements().iter().any(|e| matches!(e.key.as_deref(), Some("sidebar-automations" | "automations-page"))));
    rt.update(|a,_| { a.chat_chrome.show_skills = false; a.chat_chrome.show_automations = true; });
    for _ in 0..30 { rt.frame(1.0 / 60.0); }
    assert!(!rt.elements().iter().any(|e| e.key.as_deref() == Some("sidebar-skills")));
    assert!(rt.elements().iter().any(|e| e.key.as_deref() == Some("sidebar-automations")));
}

#[test]
fn added_project_button_is_visible_and_tappable_without_chats() {
    for (width, sidebar) in [(1252.0, 220.0), (1252.0, 320.0), (390.0, 320.0)] {
        let mut app = App::new_surface("/empty".into());
        app.sidebar_widths.insert("chat-shell", sidebar);
        open_history(&mut app);
        let mut rt = rune::Runtime::new(app, root, (width, 844.0), rune::Env::default());
        for _ in 0..30 { rt.frame(0.016); }
        let rect = |key: &str| {
            let elements = rt.elements();
            let mut found = elements.iter().filter(|e| e.key.as_deref() == Some(key));
            let r = found.next().unwrap().rect;
            assert!(found.next().is_none());
            r
        };
        let [left, _, span, _] = rect("sidebar-heading");
        let [filter, _, fw, _] = rect("project-directory");
        let [x, y, w, h] = rect("add-project");
        let [chat, _, cw, _] = rect("new-chat");
        assert!(filter >= left && filter + fw <= x && w > 0.0 && x + w <= chat && chat + cw <= left + span);
        rt.touch(1, rune::TouchPhase::Started, x + w / 2.0, y + h / 2.0, 0.0);
        rt.touch(1, rune::TouchPhase::Ended, x + w / 2.0, y + h / 2.0, 0.05);
        rt.frame(0.016);
        assert!(rt.find("project-add").is_some());
    }
}

mod composer_project;

#[test]
fn mobile_project_filter_taps_request_the_selected_project() {
    fn tap(rt: &mut rune::Runtime<App>, key: &str) {
        let [x, y, w, h] = rt.elements().iter().find(|e| e.key.as_deref() == Some(key)).unwrap().rect;
        rt.touch(1, rune::TouchPhase::Started, x + w / 2.0, y + h / 2.0, 0.0);
        rt.touch(1, rune::TouchPhase::Ended, x + w / 2.0, y + h / 2.0, 0.05);
        rt.frame(0.016);
    }
    let mut app = App::new_surface(String::new());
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
        rt.state.apply(crate::daemon::Inbound::Disconnected("background".into()));
        rt.state.apply(crate::daemon::Inbound::Connected { again: true });
        assert!(!rt.state.conv_all);
        assert_eq!(rt.state.cwd, directory);
        tap(&mut rt, "project-directory");
        tap(&mut rt, "project-row:all-projects");
        assert!(rt.state.conv_all);
    }
}

fn mobile_history() -> rune::Runtime<App> {
    let mut app = App::new_surface(String::new());
    fixture(&mut app);
    open_history(&mut app);
    let mut rt = rune::Runtime::new(app, root, (390.0, 844.0), rune::Env::default());
    rt.frame(0.0);
    rt
}

#[test]
fn mobile_history_tap_scroll_and_cancel_do_not_open_the_hold_menu() {
    for gesture in ["tap", "scroll", "cancel"] {
        let mut rt = mobile_history();
        let [x, y, w, h] = rt.elements().iter().find(|e| e.key.as_deref() == Some("thread:preview-history-3")).unwrap().rect;
        let (x, y) = (x + w / 2.0, y + h / 2.0);
        let neo_y = rt.elements().iter().find(|e| e.key.as_deref() == Some("open-neo")).unwrap().rect[1];
        rt.touch(1, rune::TouchPhase::Started, x, y, 0.0);
        if gesture == "scroll" {
            rt.touch(1, rune::TouchPhase::Moved, x, y - 30.0, 0.05);
            rt.frame(0.55);
            assert!(rt.elements().iter().find(|e| e.key.as_deref() == Some("open-neo")).unwrap().rect[1] < neo_y);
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
    let mut rt = mobile_history();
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
fn desktop_composer_cursor_clip_keeps_its_glass_room_after_switching_workspaces() {
    if cfg!(target_os = "ios") { return; }
    let mut app = App::new_surface("/test".into());
    // A large desktop zoom: the glass block is as tall as the text line itself.
    app.ty.size = 32.0;
    let mut rt = rune::Runtime::new(app, root, (1400.0, 900.0), rune::Env::new(true, 2.0));
    let settle = |rt: &mut rune::Runtime<App>| for _ in 0..60 { rt.frame(1.0 / 120.0); };
    let focus = |rt: &mut rune::Runtime<App>| rt.update(|a, _| {
        a.focus = Focus::Content;
        let i = a.active;
        a.tabs[i].draft.focused = true;
    });
    // The clip gives the block its padding above and below the text line, inside the card,
    // and the card's recorded bounds are the card's own.
    let check = |rt: &rune::Runtime<App>, when: &str| -> [f32; 4] {
        let app = &rt.state;
        let id = app.active_tab().id;
        assert!(matches!(app.active_tab().kind, TabKind::Agent { session: None }), "{when}: blank composer");
        let [_, y, _, h] = app.rects[&format!("composer:{id}")];
        let card = *app.rects.get(&format!("composer-card:{id}"))
            .unwrap_or_else(|| panic!("{when}: the composer card's bounds were lost"));
        let drawn = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("agent-input-card")).unwrap().rect;
        assert!(card.iter().zip(drawn).all(|(a, b)| (a - b).abs() < 0.5), "{when}: recorded {card:?}, card at {drawn:?}");
        let clip = app.cursor_clip().unwrap_or_else(|| panic!("{when}: no composer clip"));
        let pad = (app.ty.size * 0.25).max(6.0);
        assert!(clip[1] <= y - pad + 0.5 && clip[1] >= card[1] - 0.5, "{when}: clip top {clip:?} vs input y {y} card {card:?}");
        assert!(clip[1] + clip[3] >= y + h + pad - 0.5 && clip[1] + clip[3] <= card[1] + card[3] + 0.5,
            "{when}: clip bottom {clip:?} vs input bottom {} card {card:?}", y + h);
        clip
    };
    settle(&mut rt);
    focus(&mut rt);
    settle(&mut rt);
    let before = check(&rt, "before switching");
    rt.update(|a, _| a.new_workspace());
    focus(&mut rt);
    settle(&mut rt);
    check(&rt, "in the new workspace");
    for index in [0, 1, 0] {
        rt.update(|a, _| a.select_workspace(index));
        focus(&mut rt);
        // No frame after the switch may draw the block with a tighter clip either.
        for frame in 0..60 {
            rt.frame(1.0 / 120.0);
            let app = &rt.state;
            let target = app.cursor_target();
            let rect = app.rects.get(&format!("composer:{}", app.active_tab().id)).copied();
            let (Some(target), Some(clip)) = (target, app.cursor_clip()) else { continue };
            assert!(clip[1] <= target[1] + 0.5 && clip[1] + clip[3] >= target[1] + target[3] - 0.5, "frame {frame} on workspace {index}: {target:?} cut by {clip:?}");
            if let Some([_, y, _, h]) = rect {
                let pad = (app.ty.size * 0.25).max(6.0);
                assert!(clip[1] <= y - pad + 0.5 && clip[1] + clip[3] >= y + h + pad - 0.5, "frame {frame} on workspace {index}: {clip:?}");
            }
        }
        let after = check(&rt, &format!("after switching to workspace {index}"));
        if index == 0 { assert!(before.iter().zip(after).all(|(a, b)| (a - b).abs() < 0.5), "{before:?} != {after:?}"); }
    }
    // A new blank chat lands its card exactly where the last one was: it still hears its bounds.
    rt.update(|a, _| super::new_chat_tab(a));
    focus(&mut rt);
    settle(&mut rt);
    check(&rt, "in a new chat");
}

mod sidebar_cursor;

#[test]
fn sidebar_popovers_open_after_switching_workspaces_without_moving_controls() {
    let mut app = App::new_surface("/test".into());
    fixture(&mut app);
    open_history(&mut app);
    let mut rt = rune::Runtime::new(app, root, (1400.0, 900.0), rune::Env::default());
    let settle = |rt: &mut rune::Runtime<App>| for _ in 0..60 { rt.frame(1.0 / 120.0); };
    settle(&mut rt);
    rt.update(|a, _| { a.new_workspace(); open_history(a); });
    settle(&mut rt);
    for index in [0, 1, 0] {
        rt.update(|a, _| a.select_workspace(index));
        settle(&mut rt);
        for (trigger, panel) in [("project-directory", "project-menu"), ("mobile-systems", "mobile-devices")] {
            let [x, y, w, h] = rt.elements().iter().find(|e| e.key.as_deref() == Some(trigger)).unwrap().rect;
            rt.touch(1, rune::TouchPhase::Started, x + w / 2.0, y + h / 2.0, 0.0);
            rt.touch(1, rune::TouchPhase::Ended, x + w / 2.0, y + h / 2.0, 0.05);
            settle(&mut rt);
            assert!(rt.elements().iter().any(|e| e.key.as_deref() == Some(panel)), "{panel} missing after switching to workspace {index}");
            rt.update(|a, _| { a.close_project_menu(); a.mobile_pairing.devices = false; });
            settle(&mut rt);
        }
    }
}

#[test]
fn editor_completion_stays_open_while_typing_in_chat_first() {
    use rune::{Key, KeyEvent};
    let mut app = App::new_surface("/test".into());
    app.editor_vi = true;
    app.open_file("demo.rs", None);
    app.apply_opened_file("demo.rs", b"items");
    let mut rt = rune::Runtime::new(app, root, (900.0, 600.0), rune::Env::default());
    rt.on_key = Some(super::navigation::on_key);
    let frame = |rt: &mut rune::Runtime<App>| { for _ in 0..30 { rt.frame(1.0 / 60.0); } };
    let key = |rt: &mut rune::Runtime<App>, key| {
        rt.key(KeyEvent { key, mods: Default::default() });
        frame(rt);
    };
    frame(&mut rt);
    key(&mut rt, Key::Text("A".into()));
    assert!(rt.state.active_buffer().unwrap().lsp.completion.is_none());
    key(&mut rt, Key::Text(".".into()));
    let seq = rt.state.active_buffer().unwrap().lsp.completion.as_ref().unwrap().seq;
    rt.update(|app, _| app.apply_editor_reply(serde_json::json!({"LspCompletions": {
        "seq": seq, "items": [
            {"label": "push", "kind": "method", "insert_text": "push", "payload": {"textEdit": {
                "range": {"start": {"line": 0, "character": 6}, "end": {"line": 0, "character": 6}},
                "newText": "push()"
            }}},
            {"label": "pop", "kind": "method", "insert_text": "pop"}
        ]
    }})));
    frame(&mut rt);
    let popup = |rt: &rune::Runtime<App>| rt.elements().iter().any(|e| e.key.as_deref() == Some("lsp-completion"));
    assert!(popup(&rt));
    key(&mut rt, Key::Text("p".into()));
    key(&mut rt, Key::Text("u".into()));
    assert!(popup(&rt), "typing a longer prefix should not hide the popup");
    key(&mut rt, Key::Tab);
    assert_eq!(rt.state.active_buffer().unwrap().doc.lines, ["items.push()"]);
    assert!(rt.state.active_buffer().unwrap().lsp.completion.is_none());
    assert!(!popup(&rt));
}

#[test]
fn rename_chat_keeps_keyboard_focus_while_typing() {
    let mut app = App::new_surface("/test".into());
    fixture(&mut app);
    open_history(&mut app);
    app.focus = Focus::Content;
    let mut rt = rune::Runtime::new(app, root, (1400.0, 900.0), rune::Env::default());
    rt.poll = Some(|a, _, _| a.sync_field_focus());
    rt.on_key = Some(super::navigation::on_key);
    let settle = |rt: &mut rune::Runtime<App>| for _ in 0..30 { rt.frame(1.0 / 60.0); };
    settle(&mut rt);
    rt.update(|a, _| a.open_chat_context("preview-history-3", [100.0, 280.0]));
    settle(&mut rt);
    let [x, y, w, h] = rt.elements().iter().find(|e| e.key.as_deref() == Some("context-row:1")).unwrap().rect;
    rt.touch(1, rune::TouchPhase::Started, x + w / 2.0, y + h / 2.0, 0.0);
    rt.touch(1, rune::TouchPhase::Ended, x + w / 2.0, y + h / 2.0, 0.05);
    settle(&mut rt);
    assert_eq!(rt.elements().iter().filter(|e| e.key.as_deref() == Some("context-prompt-field")).count(), 1);
    for c in "New title".chars() {
        rt.key(rune::KeyEvent { key: rune::Key::Text(c.to_string()), mods: Default::default() });
        settle(&mut rt);
        assert!(!rt.state.active_tab().draft.focused);
    }
    assert!(rt.state.active_tab().draft.text.is_empty());
    rt.key(rune::KeyEvent { key: rune::Key::Enter, mods: Default::default() });
    settle(&mut rt);
    assert!(rt.state.prompt.is_none());
    assert_eq!(rt.state.threads.iter().find(|t| t.session_id == "preview-history-3").unwrap().title, "New title");
    assert!(rt.state.agent_sent.borrow().iter().any(|m| m.contains("SetTitle") && m.contains("New title")));
}

#[cfg(not(target_os = "ios"))]
#[test]
fn git_panel_stays_open_while_typing_in_chat() {
    let mut app = App::new_surface("/test".into());
    fixture(&mut app);
    app.git_panel.open = false;
    app.focus = Focus::Content;
    let composer = format!("composer:{}", app.active_tab().id);
    let mut rt = rune::Runtime::new(app, root, (1252.0, 674.0), rune::Env::default());
    rt.poll = Some(|a, _, _| a.sync_field_focus());
    rt.on_key = Some(super::navigation::on_key);
    let frame = |rt: &mut rune::Runtime<App>| { for _ in 0..12 { rt.frame(1.0 / 60.0); } };
    let key = |rt: &mut rune::Runtime<App>, key: rune::Key| { rt.key(key.into()); frame(rt); };
    frame(&mut rt);
    rt.update(|a, _| a.toggle_git_panel());
    frame(&mut rt);
    key(&mut rt, rune::Key::Text("First".into()));
    assert_eq!(rt.state.active_tab().draft.text, "First");

    let click = |rt: &mut rune::Runtime<App>, key| {
        let [x, y, w, h] = rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).unwrap().rect;
        rt.pointer_down(x + w / 2.0, y + h / 2.0);
        rt.pointer_up(x + w / 2.0, y + h / 2.0);
        frame(rt);
    };
    click(&mut rt, "git-commit-message");
    key(&mut rt, rune::Key::Text("Commit".into()));
    assert_eq!(rt.state.focus, Focus::Details);
    assert_eq!(rt.state.active_tab().draft.text, "First");

    click(&mut rt, &composer);
    key(&mut rt, rune::Key::Text(" again".into()));
    assert_eq!(rt.state.focus, Focus::Content);
    assert_eq!(rt.state.active_tab().draft.text, "First again");
    assert!(rt.state.git_panel.open);
}