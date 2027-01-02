//! Offline desktop sidebar switch benchmark. Run with --release --ignored --nocapture.
//! SWITCH_LOOK=toaster (default), shape, smooth or dough (two custom colours).
//! SWITCH_TURNS sets four-message turns. SWITCH_DELAYED injects history after 12 frames.
//! SWITCH_PNG=/tmp/prefix captures settled frames outside the timing interval.
//! SWITCH_SINGLE_SLOT reproduces the former custom plate eviction policy.
//! SWITCH_REPEATS=40 SWITCH_FRAMES=4 for rapid switches; use 60 for idle gaps.
use crate::{app::App, shells::chat_first, ui::neo::Look};
use neoism_protocol::agent::{AgentServerMessage as M, CabinetCatalog, CabinetEntry, Minister};
use rune::render::{Gpu, Offscreen, Renderer, OFFSCREEN_FORMAT};
use serde_json::json;
use std::time::Instant;
use crate::ui::neo::PLATE_COST;

fn history(id: &str, turns: usize) -> String {
    let mut rows = Vec::new();
    for i in 0..turns {
        rows.push(json!({"id":format!("{id}-q{i}"),"kind":"User","role":"User","text":format!("Check the desktop release and report any issues in step {i}.")}));
        rows.push(json!({"id":format!("{id}-intro{i}"),"kind":"Assistant","role":"Assistant","text":"I will check the latest build and compare the two targets."}));
        rows.push(json!({"id":format!("{id}-tool{i}"),"kind":"Tool","role":"Assistant","tool":"bash","title":"Check build","text":"2 tests passed","status":"completed"}));
        rows.push(json!({"id":format!("{id}-a{i}"),"kind":"Assistant","role":"Assistant","text":format!("**Verification {i} passed.** Both builds completed without errors.\n\n- Run `cargo test` to repeat the checks.\n- Review the package before publishing.")}));
    }
    serde_json::to_string(&rows).unwrap()
}

#[test]
#[ignore = "manual headless GPU timing"]
fn sidebar_switch_cost() {
    let turns = std::env::var("SWITCH_TURNS").ok().and_then(|s| s.parse().ok()).unwrap_or(200);
    let delayed = std::env::var_os("SWITCH_DELAYED").is_some();
    let repeats: usize = std::env::var("SWITCH_REPEATS").ok().and_then(|s| s.parse().ok()).unwrap_or(3);
    let frames: usize = std::env::var("SWITCH_FRAMES").ok().and_then(|s| s.parse().ok()).unwrap_or(25);
    assert!(frames >= 2 && repeats > 0 && turns > 0);
    let look = match std::env::var("SWITCH_LOOK").as_deref() {
        Ok("shape") => Look { clay: None, clay_shapes: 255, ..Look::default() },
        Ok("smooth") => Look { clay: None, clay_shapes: 0, ..Look::default() },
        Ok("dough") => Look { clay: Some(0), dough_rgb: Some([64,170,190]), ..Look::default() },
        _ => Look::from_minister_avatar(12).unwrap(),
    };
    let mut app = App::new_surface("/synthetic".into());
    let (daemon, _requests) = crate::daemon::Daemon::capture_requests();
    app.daemon = Some(daemon);
    app.connection = crate::app::Connection::Connected;
    app.workspace_ready = true;
    app.focused_view = true;
    app.images = Some(rune::ImageCache::new(std::sync::Arc::new(|| {})));
    app.neo_lights.reduced = false;
    app.neo_lights.look = look;
    if look.dough_rgb.is_some() { app.neo_lights.look.dough_rgb = Some([210,120,100]); }
    app.neo.id = Some("personal".into());
    for id in ["regular", "minister", "personal", "start"] {
        if delayed && id != "start" {
            if id != "personal" {
                app.threads.push(serde_json::from_value(json!({"session_id":id,"title":id})).unwrap());
            }
            continue;
        }
        app.load_fixture(id, id, &history(id, turns));
    }
    app.sessions.entry("personal".into()).or_default().selection.get_or_insert_with(Default::default).agent = "neo".into();
    app.hide_neo_session("personal");
    app.apply_agent(M::Cabinet(CabinetCatalog { governors: vec![], enabled:true, items:vec![CabinetEntry {
        office_id: None,
        session_id:"minister".into(), directory:app.cwd.clone(),
        minister: Minister { name:"Toast".into(), avatar:look.to_minister_avatar().unwrap(), responsibility:"Build checks".into() },
    }] }));
    app.sidebar = Some(crate::app::Sidebar::Conversations);
    let text = rune::text::TextSystem::new(crate::FONTS, (crate::ui::fonts::CHAT_SLOT, crate::ui::fonts::MONO));
    let size = (1440,900);
    thread_local! { static VIEW: std::cell::Cell<(usize,u128)> = const { std::cell::Cell::new((0,0)) }; }
    thread_local! { static FIRST_VIEW: std::cell::Cell<Option<Instant>> = const { std::cell::Cell::new(None) }; }
    let mut rt = rune::Runtime::with_text(app, |a,cx| {
        let t = Instant::now();
        if FIRST_VIEW.get().is_none() { FIRST_VIEW.set(Some(t)); }
        let root = chat_first::root(a,cx);
        let (count,us) = VIEW.get();
        VIEW.set((count+1,us+t.elapsed().as_micros()));
        root
    }, (1440.,900.), rune::Env::default(), text);
    rt.poll = Some(|a,_,tx| a.conversations_keep_scroll(tx));
    let gpu = Gpu::headless();
    let mut renderer = Renderer::new(&gpu.device,OFFSCREEN_FORMAT);
    let target = Offscreen::with_format(&gpu.device,size.0,size.1,OFFSCREEN_FORMAT);
    let capture = std::env::var_os("SWITCH_PNG");
    let mut clock = 0.;
    let mut frame = |rt: &mut rune::Runtime<App>| {
        clock += 1./60.;
        let t = Instant::now();
        if rt.state.poll_chat_animation(clock).1 || rt.state.history_skeleton_tick(Instant::now()).1 { rt.invalidate(); }
        let poll = t.elapsed().as_micros();
        rt.frame(1./60.);
        let ui = t.elapsed().as_micros();
        renderer.prepare(&gpu.device,&gpu.queue,&mut rt.text.atlas,&rt.instances,size);
        let upload = Instant::now();
        renderer.upload_images(&gpu.device,&gpu.queue,&mut rt.images);
        let images = upload.elapsed().as_micros();
        let mut enc = gpu.device.create_command_encoder(&Default::default());
        renderer.draw(&mut enc,&target.view,[0.,0.,0.,1.]);
        renderer.submit(&gpu.queue,enc);
        (poll,ui-poll,images,t.elapsed().as_micros())
    };
    for _ in 0..40 { frame(&mut rt); }
    eprintln!("sidebar plates (builds,us) {:?}", PLATE_COST.get());
    let mut samples = std::collections::BTreeMap::new();
    // Opening an unloaded conversation can replace the active tab. Measure
    // resident returns separately with all four tabs already loaded.
    for pass in 0..=if delayed { 0 } else { repeats } {
        for id in ["regular","start","minister","start","personal","start"] {
            let key = if id == "personal" { "open-neo".into() } else { format!("thread:{id}") };
            let (x,y) = rt.find(&key).unwrap_or_else(|| panic!("missing {key}"));
            let incoming = (delayed && pass == 0 && id != "start").then(|| M::HistoryChunk {
                session_id: id.into(), next_cursor: None, messages: serde_json::from_str(&history(id, turns)).unwrap(),
            });
            rt.pointer_move(x,y);
            frame(&mut rt);
            rt.pointer_down(x,y);
            frame(&mut rt);
            PLATE_COST.set((0,0));
            VIEW.set((0,0));
            FIRST_VIEW.set(None);
            let t = Instant::now();
            rt.pointer_up(x,y);
            let dispatch = t.elapsed().as_micros();
            let mut first = frame(&mut rt);
            let click = t.elapsed().as_micros();
            let to_view = FIRST_VIEW.get().unwrap().duration_since(t).as_micros();
            assert_eq!(rt.state.active_session().as_deref(),Some(id));
            assert_eq!(rt.state.is_neo(),id == "personal");
            if let Some(event) = incoming {
                let skeleton = rt.find("history-skeleton").is_some();
                assert!(skeleton);
                for _ in 0..11 { frame(&mut rt); }
                let t = Instant::now();
                rt.state.apply_agent(event);
                rt.invalidate();
                eprintln!("arrival {id} first={first:?} skeleton={skeleton} apply_us={}", t.elapsed().as_micros());
                first = frame(&mut rt);
            }
            let reply = format!("msg:{id}-a{}",turns-1);
            let visible = |rt: &rune::Runtime<App>| rt.presented(&reply).is_some_and(|([_,y,_,h],alpha)| alpha > 0. && y < 900. && y+h > 0.);
            let mut shown = visible(&rt).then_some(1);
            let mut later = Vec::new();
            for i in 2..=frames {
                later.push(frame(&mut rt));
                if shown.is_none() && visible(&rt) { shown = Some(i); }
            }
            if id != "start" {
                assert!(shown.is_some(), "latest reply not presented: {reply}");
                assert!(rt.state.sessions[id].loaded);
                assert_eq!(rt.state.sessions[id].messages.len(),turns*4);
                if pass > 0 {
                    if std::env::var_os("SWITCH_SINGLE_SLOT").is_none() {
                        assert_eq!(PLATE_COST.get().0, 0, "warm switch rebuilt clay plates");
                    }
                    let (clicks, peaks) = samples.entry(id).or_insert_with(|| (Vec::new(),Vec::new()));
                    clicks.push(click);
                    peaks.push(later.iter().map(|v|v.3).max().unwrap());
                    if pass > 1 { continue; }
                }
                let elements = rt.elements();
                let portraits = elements.iter().filter(|e| e.key.as_deref().is_some_and(|k| k.starts_with("minister-reply:") || k.starts_with("neo-portrait:"))).count();
                if pass == 0 && let Some(prefix) = &capture {
                    let mut enc = gpu.device.create_command_encoder(&Default::default());
                    target.copy(&mut enc);
                    gpu.queue.submit([enc.finish()]);
                    let path = format!("{}-{id}.png",prefix.to_string_lossy());
                    rune::render::write_png(std::path::Path::new(&path), size.0, size.1, &target.read(&gpu.device)).unwrap();
                }
                eprintln!("nodes={} reply_mounts={portraits} up_to_view_us={to_view} plates={:?}", elements.len(),PLATE_COST.get());
                eprintln!("switch {pass} {id} up={dispatch} shown={shown:?} views={:?} poll/ui/images/submit_us={first:?} second={:?} peak={:?} idle={:?}",VIEW.get(),later[0],later.iter().max_by_key(|v|v.3).unwrap(),later.last().unwrap());
            }
        }
        if pass > 0 {
            assert!(!rt.state.agent_sent.borrow().iter().any(|msg| matches!(serde_json::from_str(msg),
                Ok(neoism_protocol::agent::AgentClientMessage::GetHistory { .. }))));
        }
        rt.state.agent_sent.borrow_mut().clear();
    }
    for (id,(mut clicks,mut peaks)) in samples {
        let summary = |v: &mut Vec<u128>| {
            v.sort_unstable();
            (v[v.len()/2],v[(v.len()*95).div_ceil(100)-1],v[v.len()-1])
        };
        eprintln!("warm {id} n={repeats} frames={frames} median/p95/max_us click={:?} subsequent_peak={:?}",summary(&mut clicks),summary(&mut peaks));
    }
}