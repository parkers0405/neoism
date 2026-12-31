//! Integration tests for chat-first navigation and gestures.

use super::{launch::fixture, new_chat_tab, open_history, view::root};
use crate::app::App;
use crate::tabs::TabKind;

mod image_tables;
mod modal_bounds;

fn chat_runtime(app: App, size: (f32, f32)) -> rune::Runtime<App> {
    let text = rune::text::TextSystem::new(crate::FONTS, (crate::ui::fonts::CHAT_SLOT, crate::ui::fonts::MONO));
    rune::Runtime::with_text(app, root, size, rune::Env::default(), text)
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

mod minister_reply;
mod cabinet_motion;
mod crafting_motion;
mod cabinet_broadcast;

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

mod fences;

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
        app.focus = crate::app::Focus::Content;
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

mod composer_project;

mod sidebar_cursor;