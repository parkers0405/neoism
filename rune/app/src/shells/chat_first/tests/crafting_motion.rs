use super::{App, chat_runtime};
use neoism_protocol::agent::{AgentServerMessage as M, CabinetCatalog, CabinetEntry, ContentKind, Minister};
use rune::Runtime;

const DT: f64 = 1. / 60.;

fn conversation(governor: bool, height: f32) -> Runtime<App> {
    let mut app = App::new_surface("/demo".into());
    app.load_fixture("live", "Camera framing", r#"[{"id":"ask","kind":"User","role":"User","text":"Can you check why the orcs look tilted?"}]"#);
    let mut cabinet = CabinetCatalog { enabled:true, governors:vec![], items:vec![CabinetEntry {
        session_id:"live".into(), directory:app.cwd.clone(),
        minister:Minister {name:if governor {"Governor of Oob"} else {"Minister of Art"}.into(), avatar:12, responsibility:"Camera framing".into()},
    }] };
    if governor { std::mem::swap(&mut cabinet.items, &mut cabinet.governors); }
    app.apply_agent(M::Cabinet(cabinet));
    super::super::close_history(&mut app);
    app.connection = crate::app::Connection::Connected;
    app.workspace_ready = true;
    app.tabs[app.active].draft.focused = false;
    app.ty.size = 18.;
    let mut rt = chat_runtime(app, (960., height));
    rt.poll = Some(|a, t, tx| {
        let scroll = a.conversations_keep_scroll(tx);
        let (wait, changed) = a.poll_chat_animation(t);
        if let Some(d) = wait { tx.wake_after(d); }
        scroll || changed
    });
    for _ in 0..24 { rt.frame(DT); }
    rt.update(|a,_| { a.apply_agent(M::CatalogActivity {session_id:"live".into(), activity:"running".into(), neo_completed:false}); });
    for _ in 0..20 { rt.frame(DT); }
    rt
}

fn append(rt: &mut Runtime<App>, text: &str) {
    rt.update(|a,_| { a.apply_agent(M::ContentDelta {
        session_id:"live".into(), message_id:"answer".into(), text:text.into(), kind:ContentKind::Text, parent_message_id:None,
    }); });
}

fn sample(rt: &Runtime<App>) -> (f32, f32) {
    let [_,y,_,h] = rt.presented("minister-body:answer").unwrap().0;
    let status = rt.presented("activity-pinned").or_else(|| rt.presented("activity")).unwrap().0;
    (y+h, status[1])
}

#[test]
fn crafting_follows_through_the_scroll_boundary() {
    let mut rt = conversation(true, 550.);
    append(&mut rt, "First line");
    for _ in 0..24 { rt.frame(DT); }
    let (body,line) = sample(&rt);
    let mut previous = line;
    let mut peak = 0.0_f32;
    for _ in 0..16 {
        append(&mut rt, "\n\nAnother paragraph.");
        for _ in 0..15 {
            rt.frame(DT);
            let (b,l) = sample(&rt);
            peak = peak.max((l - previous).abs());
            assert!(((l-b)-(line-body)).abs() < 1.5, "gap changed: {body},{line} -> {b},{l}");
            previous = l;
        }
    }
    let (offset,max) = rt.state.sessions["live"].scroll.get();
    assert!(previous>line+12. && max>40. && (max-offset).abs()<1.0, "{line} -> {previous}, {offset} {max}");
    assert!(peak < 10.0, "peak step {peak}");
}

#[test]
#[ignore = "native capture; set RUNE_CRAFTING_VIDEO"]
fn record_crafting() {
    use rune::render::{Gpu, Offscreen, Renderer, OFFSCREEN_FORMAT};
    use std::{io::Write, process::{Command, Stdio}};
    let output = std::env::var_os("RUNE_CRAFTING_VIDEO").unwrap();
    let mut rt = conversation(false, 606.);
    rt.env.scale = 2.;
    let image = rune::ImageCache::new(std::sync::Arc::new(|| {})).load(include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"),
        "/../../neoism-frontend/shared/assets/illuminated/public-domain/reusable-art/A.jpeg")).as_slice());
    image.wait().unwrap();
    rt.update(|app, _| {
        let path = "chat-wallpaper/A.jpeg";
        app.reload_wallpaper_from(Some(serde_json::json!({"ui":{"window":{"background-image":{"path":path,"opacity":0.075}}}})));
        app.background_previews.get_mut().entries.insert((path.into(),app.wallpaper.effects),Some(image));
        app.background_jobs.insert("live".into(), 2);
    });
    for _ in 0..22 { rt.frame(DT); }
    let gpu = Gpu::headless();
    let size = (1920,1212);
    let target = Offscreen::with_format(&gpu.device, size.0, size.1, OFFSCREEN_FORMAT);
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let mut encoder = Command::new("ffmpeg").args(["-v","error","-n","-f","rawvideo","-pix_fmt","rgba",
        "-s","1920x1212","-framerate","60","-i","pipe:0","-vf","crop=1560:1040:180:172","-an","-c:v","libx264","-preset","veryfast",
        "-crf","14","-pix_fmt","yuv420p","-movflags","+faststart"]).arg(output).stdin(Stdio::piped()).spawn().unwrap();
    let text = "The first native capture showed that the wide camera makes the orcs at the edges look tilted. I'll use a level camera for the final comparison so perspective doesn't exaggerate their lean.\n\nI'll keep the same distance, lighting, and pose for each character. Then we can compare the silhouettes side by side without the lens changing their proportions.\n\nThe next check is the floor line. If the boots line up and both shoulders are level, the pose is fine. Otherwise I'll check the rig before changing the mesh.\n\nI'll repeat the shot from the side, then move the same orc from the center of the frame to the edge. If the tilt follows the camera, we'll know where to fix it.";
    let mut chunks = text.as_bytes().chunks(5);
    for frame in 0..840 {
        if frame >= 54 && (frame-54)%4 == 0 && let Some(s) = chunks.next() {
            append(&mut rt, std::str::from_utf8(s).unwrap());
        }
        if frame == 596 {
            assert!(chunks.next().is_none());
            rt.update(|a,_| { a.apply_agent(M::MessageUpdated {session_id:"live".into(),parent_message_id:None,
                message:serde_json::from_value(serde_json::json!({"id":"step","role":"Assistant","kind":"Reasoning","title":"Thinking",
                    "text":"Checking the camera angle and floor line"})).unwrap()}); });
        }
        if frame == 772 {
            rt.update(|a,_| { a.background_jobs.remove("live"); a.apply_agent(M::SessionIdle {session_id:"live".into()}); });
        }
        if frame < 772 { rt.state.sessions.get_mut("live").unwrap().turn_started = Some(std::time::Instant::now()-std::time::Duration::from_secs_f64(frame as f64*DT)); }
        if (632..752).contains(&frame) {
            let dy = (std::f32::consts::TAU*(frame-632) as f32/120.).sin()*4.6;
            rt.pointer_move(727., 220.);
            rt.wheel_event(rune::WheelEvent::new(0.,dy).precise(true).at(727.,220.));
        }
        rt.frame(DT);
        if frame >= 54 && frame<570 { assert!(rt.find("minister-reply:answer").is_some()); }
        renderer.prepare(&gpu.device, &gpu.queue, &mut rt.text.atlas, &rt.instances, size);
        renderer.upload_images(&gpu.device, &gpu.queue, &mut rt.images);
        let mut enc = gpu.device.create_command_encoder(&Default::default());
        renderer.draw(&mut enc, &target.view, [0.,0.,0.,1.]);
        target.copy(&mut enc);
        renderer.submit(&gpu.queue, enc);
        encoder.stdin.as_mut().unwrap().write_all(&target.read(&gpu.device)).unwrap();
    }
    assert!(encoder.wait().unwrap().success());
}

#[test]
fn crafting_tracks_the_painted_reply_not_its_future_height() {
    for governor in [false, true] {
        let mut rt = conversation(governor, 960.);
        append(&mut rt, "First we review the plan and check the details before we start.");
        for _ in 0..30 { rt.frame(DT); }
        for extra in ["\n\nNext we check the changes.", " And then we confirm the longer paragraph wraps smoothly without a jump."] {
            let (body, line) = sample(&rt);
            append(&mut rt, extra);
            let mut path = vec![(body, line)];
            for _ in 0..18 { rt.frame(DT); path.push(sample(&rt)); }
            let end = path.last().unwrap().1;
            assert!(end-line > 12., "append must move Crafting: {path:?}");
            assert!(path.iter().all(|(b,l)| ((l-b)-(line-body)).abs()<1.5), "Crafting jumped ahead: {path:?}");
            assert!(path.windows(2).all(|w| (-0.75..0.33*(end-line)).contains(&(w[1].1-w[0].1))), "uneven Crafting: {path:?}");
        }
    }
}