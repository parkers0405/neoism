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

fn mixed() -> (Runtime<App>, [u64; 3]) {
    let mut app = App::new_surface("/synthetic".into());
    app.images = Some(rune::ImageCache::new(std::sync::Arc::new(|| {})));
    app.neo_lights.name = "Neo".into();
    app.neo_lights.look = Look::from_minister_avatar(0x64_62c8ff).unwrap();
    let ids = [("personal", "Neo"), ("minister", "Minister of Builds"), ("regular", "Ordinary chat")].map(|(id, title)| {
        app.load_fixture(id, title, "[]");
        app.active_tab().id
    });
    app.sessions.get_mut("personal").unwrap().selection.get_or_insert_with(Default::default).agent = "neo".into();
    app.catalog.cabinet.enabled = true;
    app.catalog.cabinet.items.push(CabinetEntry {
        session_id: "minister".into(), directory: app.cwd.clone(),
        minister: Minister { name: "Toast".into(), avatar: 12, responsibility: "Builds".into() },
    });
    app.layout.focused_mut().tabs = ids.to_vec();
    app.layout.focused_mut().active = 0;
    let text = rune::text::TextSystem::new(crate::FONTS, (super::fonts::CHAT_SLOT, super::fonts::MONO));
    let mut rt = Runtime::with_text(app, strip, (600., 100.), rune::Env::new(true, 2.), text);
    rt.frame(0.);
    (rt, ids)
}

fn refresh(rt: &mut Runtime<App>) {
    rt.invalidate();
    for _ in 0..60 { rt.frame(1. / 60.); }
}

#[test]
fn mixed_tabs_split_and_status_priority() {
    let (mut rt, [neo, minister, ordinary]) = mixed();
    let face = |rt: &Runtime<App>, id| rt.find(&format!("pane-tab-icon:{id}:portrait")).is_some();
    assert!(face(&rt, neo) && face(&rt, minister) && !face(&rt, ordinary));
    rt.state.layout.remove(ordinary);
    rt.state.layout.split(panes::Axis::Horizontal, ordinary);
    rt.state.neo_lights.reduced = true;
    refresh(&mut rt);
    assert!(face(&rt, neo) && face(&rt, minister) && !face(&rt, ordinary));
    for activity in ["running", "background", "permission", "idle"] {
        rt.state.thread_activity.insert("minister".into(), activity.into());
        if activity == "idle" { rt.state.finished.insert("minister".into()); }
        refresh(&mut rt);
        assert!(face(&rt, neo) && !face(&rt, minister));
        assert!(rt.find(&format!("pane-tab-icon:{minister}")).is_some());
    }
    rt.state.finished.clear();
    refresh(&mut rt);
    assert!(face(&rt, minister));
}

#[test]
fn drag_preview_follows_its_source() {
    let (mut rt, [_, minister, ordinary]) = mixed();
    let (x, y) = rt.find(&format!("pane-tab:{minister}")).unwrap();
    rt.pointer_down(x, y);
    rt.pointer_move(x, y + 48.);
    rt.state.select_tab(ordinary);
    refresh(&mut rt);
    assert!(rt.find("tab-drag-agent-icon:portrait").is_some());
    rt.state.thread_activity.insert("minister".into(), "permission".into());
    refresh(&mut rt);
    assert!(rt.find("tab-drag-agent-icon").is_some() && rt.find("tab-drag-agent-icon:portrait").is_none());
}

#[test]
#[ignore = "requires a headless GPU; set RUNE_TAB_CAPTURE to save the 2x strip"]
fn profile_pixels_and_fallback() {
    use rune::render::{Gpu, Offscreen, Renderer, OFFSCREEN_FORMAT};
    let (mut rt, [neo, minister, _]) = mixed();
    let gpu = Gpu::headless();
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let size = (1200, (panes::TAB_ROW_H * 2.) as u32);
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
    if let Some(path) = std::env::var_os("RUNE_TAB_CAPTURE") {
        rune::render::write_png(std::path::Path::new(&path), size.0, size.1, &initial).unwrap();
    }
    let icon = |id| {
        let (x, y) = rt.find(&format!("pane-tab-icon:{id}")).unwrap();
        move |pixels: &[u8]| {
            let start = ((2. * y) as usize - 18) * 1200 + (2. * x) as usize - 18;
            (0..36).flat_map(|i| pixels[(start + i * 1200) * 4..][..144].iter().copied()).collect::<Vec<_>>()
        }
    };
    let (personal, appointed) = (icon(neo), icon(minister));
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