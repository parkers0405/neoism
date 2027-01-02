use super::{App, root};
use neoism_protocol::agent::{AgentServerMessage, CabinetCatalog, CabinetEntry, Minister};
use rune::{Runtime, WheelEvent};
use serde_json::json;

const ROLES: [&str; 3] = ["Neo", "Governor of Trails", "Minister of Maps"];
const PROMPT: &str = "Which trail should we take from the old mill to the north gate?";

fn desktop(role: &str, tabs: bool) -> Runtime<App> {
    let mut app = App::new_surface("/projects/trails".into());
    app.images = Some(rune::ImageCache::new(std::sync::Arc::new(|| {})));
    let mut rows = vec![];
    for (i, stop) in ["lake", "footbridge", "pine forest", "lookout", "north gate"].iter().enumerate() {
        rows.push(json!({"id":format!("u{i}"),"kind":"User","role":"User",
            "text":if i == 0 { PROMPT.to_owned() } else { format!("How far to the {stop}?") }}));
        rows.push(json!({"id":format!("a{i}"),"kind":"Assistant","role":"Assistant",
            "text":format!("Follow the blue trail along the ridge. The {stop} is about {} minutes away on foot.", 5 + i*4)}));
    }
    app.load_fixture("map", "Trail guide", &json!(rows).to_string());
    if role == "Neo" {
        app.sessions.get_mut("map").unwrap().selection.get_or_insert_with(Default::default).agent = "neo".into();
        app.restore_composer_selection();
    } else if !role.is_empty() {
        let mut catalog = CabinetCatalog { enabled: true, governors: vec![], items: vec![] };
        let list = if role.starts_with("Governor") { &mut catalog.governors } else { &mut catalog.items };
        list.push(CabinetEntry { office_id: None, session_id: "map".into(), directory: app.cwd.clone(),
            minister: Minister { name: role.into(), avatar: 12, responsibility: "Trail guide".into() } });
        app.apply_agent(AgentServerMessage::Cabinet(catalog));
    }
    super::super::close_history(&mut app);
    app.chat_chrome.content_tabs = tabs;
    app.chat_chrome.workspace_tabs = false;
    app.connection = crate::app::Connection::Connected;
    app.workspace_ready = true;
    app.tabs[app.active].draft.focused = false;
    let text = rune::text::TextSystem::new(crate::FONTS, (crate::ui::fonts::CHAT_SLOT, crate::ui::fonts::MONO));
    let mut rt = Runtime::with_text(app, root, (960., 560.), rune::Env::default(), text);
    rt.poll = Some(|a, clock, tx| {
        a.scrollers.step(clock, tx);
        a.place_conversations(tx);
        a.timeline_away_tick()
    });
    for _ in 0..40 { rt.frame(0.016); }
    wheel(&mut rt, 250., 10000.);
    for _ in 0..30 { rt.frame(0.016); }
    assert!(rt.state.sessions["map"].scroll.get().0 < 1.);
    rt
}

fn wheel(rt: &mut Runtime<App>, y: f32, dy: f32) {
    rt.pointer_move(680., y);
    let dy = if cfg!(target_os = "macos") { dy } else { dy/2. };
    rt.wheel_event(WheelEvent::new(0., dy).precise(true).phase(rune::GesturePhase::Began).at(680., y));
    rt.frame(0.016);
}

#[test]
#[ignore = "requires native GPU and an empty RUNE_FLOATING_FRAMES directory"]
fn capture_floating_header() {
    use rune::render::{Gpu, Offscreen, Renderer, OFFSCREEN_FORMAT, write_png};
    let dir = std::path::PathBuf::from(std::env::var_os("RUNE_FLOATING_FRAMES").unwrap());
    let gpu = Gpu::headless();
    let target = Offscreen::with_format(&gpu.device, 960, 560, OFFSCREEN_FORMAT);
    for (index, role) in ROLES.into_iter().enumerate() {
        let mut rt = desktop(role, true);
        let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
        let title = rt.presented("mobile-chat-title").unwrap().0;
        for frame in 0..60 {
            if frame >= 8 { wheel(&mut rt, title[1]+8., -5.); }
            assert_eq!(rt.presented("mobile-chat-title").unwrap().0, title);
            renderer.prepare(&gpu.device, &gpu.queue, &mut rt.text.atlas, &rt.instances, (960, 560));
            renderer.upload_images(&gpu.device, &gpu.queue, &mut rt.images);
            let mut enc = gpu.device.create_command_encoder(&Default::default());
            renderer.draw(&mut enc, &target.view, [0.,0.,0.,1.]);
            target.copy(&mut enc);
            renderer.submit(&gpu.queue, enc);
            write_png(&dir.join(format!("{:03}.png", index*60+frame)), 960, 560, &target.read(&gpu.device)).unwrap();
        }
        assert!(rt.state.sessions["map"].scroll.get().0 > 240.);
    }
}