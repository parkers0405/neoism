use super::{App, chat_runtime};
use crate::tabs::TabKind;
use neoism_protocol::agent::AgentClientMessage as Request;
use rune::{Key, Runtime, TouchPhase};

fn draft(remote: bool) -> App {
    let mut app = App::new_surface("/projects/neoism".into());
    app.workspace_name = "neoism".into();
    if remote {
        app.server.link.current = Some(crate::servers::Selection {
            endpoint: "wss://desk.invalid/mobile-device/session".into(), ..Default::default()
        });
    }
    app.connection = crate::app::Connection::Connected;
    app.workspace_ready = true;
    app.load_fixture("old", "Previous chat", "[]");
    app.threads[0].directory = Some("/projects/studio".into());
    app.open_tab(TabKind::Agent { session: None });
    app.composer.selection.model = "mock/test".into();
    app.sidebar = None;
    app
}

fn press(rt: &mut Runtime<App>, key: &str) {
    let [x,y,w,h] = rt.elements().iter().find(|e| e.key.as_deref() == Some(key)).unwrap_or_else(|| panic!("missing {key}")).rect;
    let (x,y) = (x+w/2., y+h/2.);
    if rt.state.paired_chat_device() {
        rt.touch(1, TouchPhase::Started, x,y,0.0);
        rt.touch(1, TouchPhase::Ended, x,y,0.05);
    } else {
        rt.pointer_down(x,y);
        rt.pointer_up(x,y);
    }
    for _ in 0..4 { rt.frame(0.016); }
}

fn requests(app: &App) -> Vec<Request> {
    app.agent_sent.borrow().iter().map(|s| serde_json::from_str(s).unwrap()).collect()
}

#[test]
fn composer_project_selects_only_this_chat() {
    for (remote, size) in [(false, (1252., 800.)), (true, (390., 844.))] {
        let mut app = draft(remote);
        let index = app.active;
        app.conv_query.replace_text("unchanged");
        app.tabs[index].draft.replace_text("First message");
        assert!(app.attach_bytes("sample.png", "image/png", vec![1,2,3]));
        let original = app.active_tab().draft.text.clone();
        let mut rt = chat_runtime(app, size);
        rt.on_key = Some(super::super::navigation::on_key);
        for _ in 0..20 { rt.frame(0.016); }
        press(&mut rt, "mobile-composer-folder");
        assert!(rt.elements().iter().any(|e| e.text.as_deref() == Some("All Projects")), "{size:?}: menu={}, folder={:?}", rt.state.project_menu.is_some(), rt.state.rects.get("mobile-composer-folder"));
        assert!(!rt.elements().iter().any(|e| e.key.as_deref() == Some("project-add-new")));
        if remote { press(&mut rt, "project-row:project:/projects/studio"); } else {
            rt.key(Key::Text("stud".into()).into());
            rt.frame(0.016);
            assert_eq!(rt.state.project_menu.as_ref().unwrap().visible().len(), 1);
            rt.key(Key::Enter.into());
            rt.frame(0.016);
        }
        assert!(rt.state.project_menu.is_none());
        assert!(rt.elements().iter().any(|e| e.text.as_deref() == Some("studio")));
        press(&mut rt, "mobile-composer-folder");
        let rows = rt.state.project_menu.as_ref().unwrap().visible();
        assert_eq!(rows.iter().filter(|r| r.current).map(|r| r.title.as_str()).collect::<Vec<_>>(), ["studio"]);
        capture(remote, size);
        rt.key(Key::Escape.into());
        rt.frame(0.016);
        assert!(rt.state.project_menu.is_none());
        let app = &mut rt.state;
        assert_eq!(app.active_tab().draft.text, original);
        app.agent_sent.borrow_mut().clear();
        app.submit();
        assert!(requests(app).iter().any(|r| matches!(r, Request::CreateThread {directory: Some(d), ..} if d == "/projects/studio")));
        let next = app.open_tab(TabKind::Agent { session: None });
        assert_eq!(app.new_chat_directory().as_deref(), Some("/projects/neoism"));
        app.apply_agent(serde_json::from_value(serde_json::json!({"ThreadCreated":{"session_id":"chosen", "directory":"/projects/studio"}})).unwrap());
        app.submit_prompt("chosen", "Follow up".into());
        let sent = requests(app);
        let prompts: Vec<_> = sent.iter().filter_map(|r| match r {
            Request::SubmitPrompt { session_id, text, attachments, .. } => Some((session_id.as_str(), text.as_str(), attachments.len())),
            _ => None,
        }).collect();
        assert_eq!(prompts, [("chosen", original.trim(), 1), ("chosen", "Follow up", 0)]);
        assert_eq!(app.active, next);
        assert_eq!(app.cwd, "/projects/neoism");
        assert_eq!(app.conv_query.text, "unchanged");
        assert!(!app.conv_all && app.sidebar.is_none() && app.pending_cd.is_none());
    }
}

#[test]
fn composer_project_all_projects_is_host_scoped() {
    for remote in [false, true] {
        let mut app = draft(remote);
        let index = app.active;
        app.open_composer_project_menu();
        app.activate_project("all-projects");
        assert_eq!(app.new_chat_folder_label(), "All Projects");
        let other = app.open_tab(TabKind::Agent { session: None });
        assert_eq!(app.new_chat_folder_label(), "neoism");
        app.create_thread(index, "/goal test".into());
        let expected = (!remote).then(crate::startup::home);
        assert!(requests(&app).iter().any(|r| matches!(r, Request::CreateThread {directory, ..} if directory == &expected)));
        app.open_composer_project_menu();
        app.activate_project("project:/projects/studio");
        assert_eq!(app.new_chat_folder_label(), "studio");
        app.open_composer_project_menu();
        app.server.link.current = Some(crate::servers::Selection { endpoint: "wss://other.invalid/mobile-device/session".into(), ..Default::default() });
        app.cwd = "/other/root".into();
        app.activate_project("all-projects");
        assert_eq!(app.new_chat_directory().as_deref(), Some("/other/root"));
        assert_eq!(app.active, other);
    }
}

#[test]
fn pending_project_does_not_take_another_drafts_reply() {
    let mut app = draft(true);
    let first = app.active;
    app.open_composer_project_menu();
    app.activate_project("project:/projects/studio");
    app.create_thread(first, "Private".into());
    app.apply_agent(serde_json::from_value(serde_json::json!({"Error":{"message":"Choose an existing chat project"}})).unwrap());
    let second = app.open_tab(TabKind::Agent { session: None });
    app.create_thread(second, "/goal next".into());
    app.apply_agent(serde_json::from_value(serde_json::json!({"ThreadCreated":{"session_id":"ambiguous"}})).unwrap());
    assert!(app.active_session().is_none());
    app.apply_agent(serde_json::from_value(serde_json::json!({"ThreadCreated":{"session_id":"second", "directory":"/projects/neoism"}})).unwrap());
    assert_eq!(app.active_session().as_deref(), Some("second"));
    assert!(!requests(&app).iter().any(|r| matches!(r, Request::SubmitPrompt { text, .. } if text == "Private")));
    assert_eq!(app.cwd, "/projects/neoism");
}

#[test]
fn paired_workspace_checks_scope_but_creates_in_draft_directory() {
    let mut app = draft(false);
    let draft = app.active_tab().id;
    let index = app.open_tab(TabKind::Terminal);
    let terminal = app.tabs[index].id;
    app.select_tab(draft);
    app.sidebar = Some(crate::app::Sidebar::Files);
    app.update_git_summary(Some("main"), &[]);
    app.apply_dir_listing("", &serde_json::json!([{"name":"original.rs","is_dir":false}]));
    let (daemon, drain) = crate::daemon::Daemon::capture_scoped_requests();
    let endpoint = "wss://desk.invalid/mobile-device/workspace".to_owned();
    let auth_token = Some("fixture".to_owned());
    daemon.retarget(crate::daemon::Target { url: endpoint.clone(), auth_token: auth_token.clone(), ..Default::default() });
    app.daemon = Some(daemon);
    app.server.link.current = Some(crate::servers::Selection { endpoint, auth_token, ..Default::default() });
    app.open_composer_project_menu();
    app.activate_project("project:/projects/studio");
    app.create_thread(app.active, "First".into());
    app.apply_agent(serde_json::from_value(serde_json::json!({"ThreadCreated":{"session_id":"new", "directory":"/projects/studio"}})).unwrap());
    app.submit_prompt("new", "Second".into());
    let sent: Vec<_> = drain().into_iter().filter(|(_,_,m,_)| m.get("CreateThread").is_some() || m.get("SubmitPrompt").is_some()).collect();
    assert_eq!(sent.len(), 3);
    assert_eq!(sent[0].2["CreateThread"]["directory"], "/projects/studio");
    assert!(sent.iter().all(|(_,_,_,scope)| scope.as_deref() == Some("/projects/neoism")));
    assert!(sent[1..].iter().all(|(_,_,m,_)| m["SubmitPrompt"]["session_id"] == "new"));
    assert_eq!(app.cwd, "/projects/neoism");
    assert_eq!(app.sidebar, Some(crate::app::Sidebar::Files));
    assert!(app.git.is_some() && app.tree.loaded() && app.pending_cd.is_none());
    assert_eq!(app.terminals[&terminal].shell.cwd, "/projects/neoism");
    let next = app.open_tab(TabKind::Terminal);
    assert_eq!(app.terminals[&app.tabs[next].id].shell.cwd, "/projects/neoism");
}

fn capture(remote: bool, size: (f32, f32)) {
    use rune::render::{Gpu, Offscreen, Renderer, OFFSCREEN_FORMAT, write_png};
    let Some(dir) = std::env::var_os("NEOISM_PICKER_CAPTURE") else { return };
    let mut rt = chat_runtime(draft(remote), size);
    rt.set_viewport(size, 2.0);
    for _ in 0..20 { rt.frame(0.016); }
    press(&mut rt, "mobile-composer-folder");
    press(&mut rt, "project-row:project:/projects/studio");
    press(&mut rt, "mobile-composer-folder");
    assert_eq!(rt.state.new_chat_folder_label(), "studio");
    assert!(rt.state.project_menu.is_some());
    for _ in 0..20 { rt.frame(0.016); }
    let gpu = Gpu::headless();
    let (w, h) = (size.0 as u32 * 2, size.1 as u32 * 2);
    let target = Offscreen::with_format(&gpu.device, w, h, OFFSCREEN_FORMAT);
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    renderer.prepare(&gpu.device, &gpu.queue, &mut rt.text.atlas, &rt.instances, (w,h));
    renderer.upload_images(&gpu.device, &gpu.queue, &mut rt.images);
    let mut enc = gpu.device.create_command_encoder(&Default::default());
    renderer.draw(&mut enc, &target.view, [0.,0.,0.,1.]);
    target.copy(&mut enc);
    renderer.submit(&gpu.queue, enc);
    write_png(&std::path::Path::new(&dir).join(format!("picker-{w}.png")), w, h, &target.read(&gpu.device)).unwrap();
}