use super::*;
use super::super::minister_portrait;
use rune::Runtime;

fn app() -> App {
    let mut a = App::new_surface("/demo".into());
    a.neo_lights.reduced = false;
    a.images = Some(rune::ImageCache::new(std::sync::Arc::new(|| {})));
    a
}

#[test]
fn minister_preview_motion() {
    let mut rt = Runtime::new(app(), |a, _| {
        let look = Look { clay: None, follow: true, blink: true, speed: 1, ..Look::default() };
        let fixed = Look { follow: false, blink: false, speed: 0, clay_shapes: 0, ..look };
        let fast = Look { speed: 2, clay: Some(12), ..look };
        if a.neo_lights.open {
            return el().w_full().h_full().child(minister_portrait(a,96.,look,"offscreen").absolute(20.,300.));
        }
        el().w_full().h_full()
            .child(minister_portrait(a, 96., look, "left").absolute(20., 30.))
            .child(minister_portrait(a, 96., fixed, "fixed").absolute(250., 30.))
            .child(minister_portrait(a, 96., fast, "right").absolute(500., 30.))
    }, (640.,180.), rune::Env::default());
    for _ in 0..3 { rt.frame(0.02); }
    rt.state.neo_pointer(320.,78.);
    for i in 1..=77 {
        assert!(rt.state.poll_chat_animation(i as f64 / 50.).0.is_some());
        rt.frame(0.02);
    }
    {
        let cast = rt.state.neo_lights.ministers.0.borrow();
        let rig = |key: &str| &cast[&Identity::Preview(key.into())].motion;
        let pose = |key: &str| rig(key).poses.borrow()[key].upgrade().unwrap();
        assert!(pose("left").eyes.get()[0] > 2.);
        assert!(pose("right").pupils[0].get()[0] < 0.);
        assert_eq!(pose("fixed").eyes.get(), [0.;2]);
        assert_eq!(rig("left").lids[0][0].get(), 1.);
        assert_eq!(rig("fixed").lids[0][0].get(), 0.);
        assert_eq!(rig("right").lids[0][0].get(), 0.);
        assert!(rig("right").elapsed > 2. * rig("fixed").elapsed);
    }
    rt.update(|a,tx| { a.neo_lights.open = true; tx.instant(); });
    for _ in 0..5 { rt.frame(0.02); }
    assert!(!rt.state.tick_ministers(2.));
}

#[test]
#[ignore = "requires a headless GPU"]
fn minister_rendered_controls() {
    use rune::render::{Gpu, Offscreen, Renderer, OFFSCREEN_FORMAT};
    let gpu = Gpu::headless();
    let target = Offscreen::with_format(&gpu.device, 640, 160, OFFSCREEN_FORMAT);
    // Compare at identical times so breathing and body scale cannot fake a blink.
    let render = |right: bool, blink: bool, reduced: bool, work_until: usize| {
        let mut a = app();
        a.load_fixture("build", "Build", "[]");
        a.neo_lights.reduced = reduced;
        a.neo_lights.look.blink = blink;
        let mut rt = Runtime::new(a, |a,_| {
            let mut panel = el().w_full().h_full();
            for (i,key) in ["smooth", "textured", "fixed"].iter().enumerate() {
                let look = Look { shape: 0, clay: None, clay_shapes: if i == 0 {0} else {255},
                    follow: i != 2, blink: i != 2 && a.neo_lights.look.blink, speed: 1, ..Look::default() };
                panel = panel.child(minister_portrait(a,96.,look,key).absolute(32. + i as f32 * 160.,32.));
            }
            panel.child(super::chat_portrait(a,12,96.,"build","header",None).absolute(512.,32.))
        }, (640.,160.), rune::Env::default());
        rt.state.neo_pointer(if right {479.} else {0.},80.);
        for i in 0..=77 {
            rt.state.sessions.get_mut("build").unwrap().streaming = i < work_until;
            rt.state.poll_chat_animation(i as f64 / 50.);
            rt.frame(0.02);
        }
        let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
        renderer.prepare(&gpu.device,&gpu.queue,&mut rt.text.atlas,&rt.instances,(640,160));
        renderer.upload_images(&gpu.device,&gpu.queue,&mut rt.images);
        let mut enc = gpu.device.create_command_encoder(&Default::default());
        renderer.draw(&mut enc,&target.view,[0.,0.,0.,1.]);
        target.copy(&mut enc);
        renderer.submit(&gpu.queue,enc);
        target.read(&gpu.device)
    };
    let left = render(false,false,false,0);
    let right = render(true,false,false,0);
    let closed = render(true,true,false,0);
    for i in 0..3 {
        let changed = |other: &[u8]| (50..110).flat_map(|y| (46..114).map(move |x| 4*(y*640+i*160+x)))
            .filter(|&p| right[p..p+3].iter().zip(&other[p..p+3]).any(|(a,b)| a.abs_diff(*b) > 70)).count();
        let (gaze, blink) = (changed(&left),changed(&closed));
        eprintln!("portrait {i}: {gaze} gaze pixels, {blink} blink pixels");
        if i == 2 { assert_eq!((gaze,blink),(0,0)); }
        else { assert!(gaze > 60 && blink > 60); }
    }
    for until in [78,72] {
        let pixels = render(true,false,false,until);
        let mut changed = [0;4];
        for (i,(a,b)) in right.chunks_exact(4).zip(pixels.chunks_exact(4)).enumerate() {
            if a != b { changed[i%640/160] += 1; }
        }
        eprintln!("work until {until}: {changed:?} changed pixels vs idle");
        assert_eq!(&changed[..3], &[0;3]);
        assert!(changed[3] > 100);
    }
    assert!(render(false,false,true,0) == render(true,true,true,78));
}

#[test]
fn minister_chat_motion() {
    chat_motion(false);
}

#[test]
fn governor_chat_motion() {
    chat_motion(true);
}

fn chat_motion(governor: bool) {
    use neoism_protocol::agent::{AgentServerMessage as M, CabinetCatalog, CabinetEntry, Minister};
    use rune::render::{Gpu, Offscreen, Renderer, OFFSCREEN_FORMAT, write_png};
    let mut a = app();
    a.neo_lights.look.follow = false;
    a.neo_lights.look.blink = false;
    a.sidebar = None;
    a.load_fixture("build", "Kitchen", r#"[{"id":"q","kind":"User","role":"User","text":"Breakfast?"},
        {"id":"a","kind":"Assistant","role":"Assistant","text":"Your toast is ready."}]"#);
    let mut catalog = CabinetCatalog { governors: vec![], enabled: true, items: vec![] };
    let entries = if governor { &mut catalog.governors } else { &mut catalog.items };
    entries.push(CabinetEntry {
        session_id: "build".into(), directory: a.cwd.clone(),
        minister: Minister { name: "Toast".into(), avatar: 12, responsibility: "Breakfast".into() },
    });
    a.apply_agent(M::Cabinet(catalog));
    let text = rune::text::TextSystem::new(crate::FONTS, (crate::ui::fonts::CHAT_SLOT, crate::ui::fonts::MONO));
    let (w,h) = (980,640);
    let mut rt = Runtime::with_text(a, crate::shells::chat_first::root, (w as f32,h as f32), rune::Env::default(), text);
    let mut capture = std::env::var_os(if governor { "RUNE_GOVERNOR_FRAMES" } else { "RUNE_MINISTER_FRAMES" }).map(|dir| {
        let gpu = Gpu::headless();
        let target = Offscreen::with_format(&gpu.device,w,h,OFFSCREEN_FORMAT);
        let renderer = Renderer::new(&gpu.device,OFFSCREEN_FORMAT);
        (std::path::PathBuf::from(dir),gpu,target,renderer)
    });
    for _ in 0..48 { rt.frame(0.02); }
    let id = Identity::Chat("build".into());
    let pose = |key: &str| rt.state.neo_lights.ministers.0.borrow()[&id].motion.poses.borrow()[key].upgrade().unwrap();
    let (header,reply) = (pose("header"), pose("reply:a"));
    assert_ne!(header.rect.get(), reply.rect.get());
    let mut left = [0.;2];
    for i in 0..100 {
        let clock = i as f64 * 0.04 + 0.02;
        rt.pointer_move(if (24..74).contains(&i) { 950. } else { 5. }, 100.);
        let (wait,changed) = rt.state.poll_chat_animation(clock);
        assert!(wait.is_some());
        if changed { rt.invalidate(); }
        rt.frame(0.04);
        let gaze = [header.pupils[0].get()[0],reply.pupils[0].get()[0]];
        if i == 20 { left = gaze; }
        if i == 50 { assert!(left[0] < gaze[0] && left[1] < gaze[1]); }
        if i == 38 || i == 50 {
            assert_eq!(rt.state.neo_lights.ministers.0.borrow()[&id].motion.lids[0][0].get(), if i == 38 {1.} else {0.});
        }
        if let Some((dir,gpu,target,renderer)) = &mut capture {
            renderer.prepare(&gpu.device,&gpu.queue,&mut rt.text.atlas,&rt.instances,(w,h));
            renderer.upload_images(&gpu.device,&gpu.queue,&mut rt.images);
            let mut enc = gpu.device.create_command_encoder(&Default::default());
            renderer.draw(&mut enc,&target.view,[0.,0.,0.,1.]);
            target.copy(&mut enc);
            renderer.submit(&gpu.queue,enc);
            write_png(&dir.join(format!("frame-{i:03}.png")),w,h,&target.read(&gpu.device)).unwrap();
        }
    }
    rt.state.sessions.get_mut("build").unwrap().streaming = true;
    rt.state.poll_chat_animation(4.02);
    assert!(rt.state.neo_lights.ministers.0.borrow()[&id].motion.working);
    rt.state.sessions.get_mut("build").unwrap().streaming = false;
    rt.state.poll_chat_animation(4.06);
    assert!(rt.state.neo_lights.ministers.0.borrow()[&id].motion.did_work);
    assert!(rt.state.neo_lights.motion.last.is_none());
    rt.state.apply_prompt_event(&M::PermissionsUpdated { session_id: "build".into(), requests: vec![serde_json::json!({"id":"p"})] });
    rt.state.poll_chat_animation(4.1);
    assert!(rt.state.neo_lights.ministers.0.borrow()[&id].motion.attention);
    rt.update(|a,tx| {
        a.load_fixture("neo", "Neo", "[]");
        let s = a.sessions.get_mut("neo").unwrap();
        s.selection.get_or_insert_with(Default::default).agent = "neo".into();
        a.hide_neo_session("neo");
        tx.instant();
    });
    for _ in 0..5 { rt.frame(0.02); }
    assert!(rt.state.is_neo());
    rt.state.poll_chat_animation(4.2);
    assert!(!rt.state.neo_lights.motion.attention);
    assert!(!rt.state.tick_ministers(4.21));
    rt.update(|a,tx| {
        a.open_tab(crate::tabs::TabKind::Agent { session: Some("build".into()) });
        tx.instant();
    });
    for _ in 0..5 { rt.frame(0.02); }
    assert!(rt.state.tick_ministers(4.3));
    rt.state.poll_chat_animation(4.31);
    assert_eq!(rt.state.neo_lights.motion.last, Some(4.2));
    rt.state.neo_lights.reduced = true;
    assert!(!rt.state.tick_ministers(4.4));
}