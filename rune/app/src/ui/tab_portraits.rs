use super::{App, El, neo::Look, tab_drag};
use crate::panes;
use neoism_protocol::agent::{CabinetEntry, Minister, NeoAvatar};
use rune::{Runtime, el};

fn strip(app: &App, _: &mut rune::Cx<App>) -> El {
    let mut root = el().w_full().h_full().fill(super::theme::rgb(app.pal.bg));
    for pane in app.layout.panes() {
        root = root.child(panes::tab_row(app, pane, app.layout.is_split()));
    }
    root.child(tab_drag::overlay(app))
}

fn mixed() -> (Runtime<App>, [u64; 4]) {
    let mut app = App::new_surface("/synthetic".into());
    app.images = Some(rune::ImageCache::new(std::sync::Arc::new(|| {})));
    app.neo_lights.name = "Neo".into();
    app.neo_lights.look = Look::from_minister_avatar(0x64_62c8ff).unwrap();
    let ids = [("personal", "Original Neo"), ("minister", "Launch the iOS app"), ("governor", "Old project chat"), ("regular", "Ordinary chat")].map(|(id, title)| {
        app.load_fixture(id, title, "[]");
        app.active_tab().id
    });
    app.sessions.get_mut("personal").unwrap().selection.get_or_insert_with(Default::default).agent = "neo".into();
    app.catalog.cabinet.enabled = true;
    app.catalog.cabinet.items.push(CabinetEntry {
        office_id: None,
        session_id: "minister".into(), directory: app.cwd.clone(),
        minister: Minister { name: "Minister of Releases".into(), avatar: 12, responsibility: "Builds".into() },
    });
    app.catalog.cabinet.governors.push(CabinetEntry {
        office_id: None,
        session_id: "governor".into(), directory: app.cwd.clone(),
        minister: Minister { name: "Rowan".into(), avatar: 5, responsibility: "Project review".into() },
    });
    app.layout.focused_mut().tabs = ids.to_vec();
    app.layout.focused_mut().active = 0;
    let text = rune::text::TextSystem::new(crate::FONTS, (super::fonts::CHAT_SLOT, super::fonts::MONO));
    let mut rt = Runtime::with_text(app, strip, (840., 100.), rune::Env::new(true, 2.), text);
    rt.frame(0.);
    (rt, ids)
}

fn refresh(rt: &mut Runtime<App>) {
    rt.invalidate();
    for _ in 0..60 { rt.frame(1. / 60.); }
}

#[test]
#[ignore = "requires a headless GPU; set RUNE_TAB_CAPTURE to save the 2x strip"]
fn profile_pixels_and_fallback() {
    use rune::render::{Gpu, Offscreen, Renderer, OFFSCREEN_FORMAT};
    let (mut rt, [neo, minister, governor, _]) = mixed();
    let gpu = Gpu::headless();
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let size = (1680, (panes::TAB_ROW_H * 2.) as u32);
    let target = Offscreen::with_format(&gpu.device, size.0, size.1, OFFSCREEN_FORMAT);
    let mut paint = |rt: &mut Runtime<App>| {
        refresh(rt);
        renderer.prepare(&gpu.device, &gpu.queue, &mut rt.text.atlas, &rt.instances, size);
        renderer.upload_images(&gpu.device, &gpu.queue, &mut rt.images);
        let mut enc = gpu.device.create_command_encoder(&Default::default());
        renderer.draw(&mut enc, &target.view, [0., 0., 0., 1.]);
        target.copy(&mut enc);
        renderer.submit(&gpu.queue, enc);
        target.read(&gpu.device)
    };
    let initial = paint(&mut rt);
    let capture = |name: &str, pixels: &[u8]| {
        if let Some(path) = std::env::var_os("RUNE_TAB_CAPTURE") {
            let path = std::path::Path::new(&path);
            let output = if name.is_empty() { path.to_owned() } else { path.with_file_name(name) };
            rune::render::write_png(&output, size.0, size.1, pixels).unwrap();
        }
    };
    capture("", &initial);
    let icon = |id| {
        let (x, y) = rt.find(&format!("pane-tab-icon:{id}")).unwrap();
        move |pixels: &[u8]| {
            let start = ((2. * y) as usize - 18) * size.0 as usize + (2. * x) as usize - 18;
            (0..36).flat_map(|i| pixels[(start + i * size.0 as usize) * 4..][..144].iter().copied()).collect::<Vec<_>>()
        }
    };
    let (personal, appointed, local) = (icon(neo), icon(minister), icon(governor));
    rt.state.thread_activity.insert("personal".into(), "running".into());
    let running = paint(&mut rt);
    capture("running.png", &running);
    assert_ne!(personal(&initial), personal(&running));
    rt.state.thread_activity.clear();
    rt.state.catalog.cabinet.governors[0].directory = "/synthetic/nested".into();
    let moved = paint(&mut rt);
    capture("directory-fallback.png", &moved);
    assert!(local(&initial) != local(&moved) && appointed(&initial) == appointed(&moved));
    rt.state.catalog.cabinet.governors[0].directory = rt.state.cwd.clone();
    rt.state.neo_lights.set_paired(Some(NeoAvatar { name: "Neo".into(), look: Look::from_minister_avatar(3).unwrap() }));
    let paired = paint(&mut rt);
    assert!(personal(&initial) != personal(&paired) && appointed(&initial) == appointed(&paired));
    rt.state.catalog.cabinet.items[0].minister.avatar = 0x70_e65136;
    let edited = paint(&mut rt);
    assert!(appointed(&edited) != appointed(&paired));
    rt.state.catalog.cabinet.enabled = false;
    let disabled = paint(&mut rt);
    assert!(appointed(&edited) != appointed(&disabled));
    rt.state.catalog.cabinet.enabled = true;
    rt.state.catalog.cabinet.items.clear();
    assert!(appointed(&paint(&mut rt)) == appointed(&disabled));
}