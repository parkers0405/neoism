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