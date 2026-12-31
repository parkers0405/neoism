use super::{App, chat_runtime};
use neoism_protocol::agent::{AgentServerMessage as M, CabinetCatalog, CabinetEntry, ContentKind, Minister};
use rune::Runtime;
use serde_json::json;

const ID: &str = "atlas";
const DT: f64 = 1.0 / 60.0;
const ANSWER: &str = "The new route takes 24 minutes, including a short stop by the lake. Follow the blue trail past the old mill, then turn left at the footbridge. The last stretch runs through the pines and ends at the north gate.";

fn desktop(governor: bool, neo: bool) -> Runtime<App> {
    let mut a = App::new_surface("/projects/trails".into());
    a.load_fixture(ID, "Trail guide", r#"[
        {"id":"prompt","kind":"User","role":"User","text":"How long is the new trail? What’s the route?"}
    ]"#);
    if neo {
        a.sessions.get_mut(ID).unwrap().selection.get_or_insert_with(Default::default).agent = "neo".into();
        a.restore_composer_selection();
    } else {
        let mut catalog = CabinetCatalog { enabled:true, governors:vec![], items:vec![CabinetEntry {
            session_id:ID.into(), directory:a.cwd.clone(), minister:Minister {
                name:if governor { "Governor of Trails" } else { "Minister of Maps" }.into(),
                avatar:12, responsibility:"Trail guide".into(),
            },
        }] };
        if governor { catalog.governors = std::mem::take(&mut catalog.items); }
        a.apply_agent(M::Cabinet(catalog));
    }
    super::super::close_history(&mut a);
    a.connection = crate::app::Connection::Connected;
    a.workspace_ready = true;
    a.tabs[a.active].draft.focused = false;
    a.ty.size = 18.0;
    let mut rt = chat_runtime(a, (960.0, 560.0));
    rt.env.scale = 2.0;
    rt.poll = Some(|a,t,tx| {
        let scroll = a.conversations_keep_scroll(tx);
        let (wait, changed) = a.poll_chat_animation(t);
        if let Some(delay) = wait { tx.wake_after(delay); }
        scroll || changed
    });
    for _ in 0..30 { rt.frame(DT); }
    rt
}

fn send(rt: &mut Runtime<App>, msg: M) {
    rt.update(|a,_| { a.apply_agent(msg); });
}

fn start(rt: &mut Runtime<App>) {
    send(rt, M::CatalogActivity { session_id:ID.into(), activity:"running".into(), neo_completed:false });
}

fn delta(rt: &mut Runtime<App>, id: &str, text: &str) {
    send(rt, M::ContentDelta { session_id:ID.into(), message_id:id.into(), text:text.into(),
        kind:ContentKind::Text, parent_message_id:None });
}

fn pending(rt: &mut Runtime<App>, frames: usize) {
    for _ in 0..frames {
        rt.frame(DT);
        assert!(rt.state.session_live(ID));
        assert!(!rt.elements().iter().any(|e| e.key.as_deref().is_some_and(|k|
            k.starts_with("minister-reply:") || (k.starts_with("minister-rig:") && k.contains(":reply:")))));
    }
}

#[test]
fn governor_and_minister_wait_through_tools_and_wrap() {
    for governor in [true, false] {
        let mut rt = desktop(governor, false);
        start(&mut rt);
        pending(&mut rt, 20);
        assert!(rt.find("activity").is_some() || rt.find("activity-pinned").is_some());
        assert!(rt.find("minister-profile").is_some());
        delta(&mut rt, "intro", "Checking the map.");
        pending(&mut rt, 15);
        for status in ["running", "completed"] {
            send(&mut rt, M::MessageUpdated { session_id:ID.into(), parent_message_id:None,
                message:serde_json::from_value(json!({"id":"map","kind":"Tool","role":"Assistant",
                    "tool":"read","title":"Read map","status":status})).unwrap() });
            pending(&mut rt, 15);
        }
        delta(&mut rt, "route", &ANSWER[..24]);
        pending(&mut rt, 20);
        let first = rt.presented("minister-body:route").unwrap().0;
        delta(&mut rt, "route", &ANSWER[24..]);
        pending(&mut rt, 30);
        let wrapped = rt.presented("minister-body:route").unwrap().0;
        assert!(wrapped[3] > first[3] && wrapped[2] == first[2]);
        if governor {
            let mut message = rt.state.sessions[ID].messages.last().unwrap().clone();
            message.status = "Build · Atlas · 4s".into();
            send(&mut rt, M::MessageUpdated { session_id:ID.into(), parent_message_id:None, message });
            pending(&mut rt, 30);
        }
        // Removing Crafting can scroll the whole transcript, not the reply within it.
        let layout = |rt: &Runtime<App>| {
            let mut rect = rt.presented("minister-body:route").unwrap().0;
            rect[1] -= rt.presented("minister-body:intro").unwrap().0[1];
            rect
        };
        let before = layout(&rt);
        send(&mut rt, M::SessionIdle { session_id:ID.into() });
        for _ in 0..24 {
            rt.frame(DT);
            assert!(rt.find("minister-reply:intro").is_none());
            assert!(rt.find("minister-reply:route").is_some());
            let after = layout(&rt);
            assert!(before.iter().zip(after).all(|(x,y)| (x-y).abs() < 0.5), "{before:?} -> {after:?}");
        }
    }
}

#[test]
fn neo_keeps_typing_and_streaming_portrait() {
    let mut rt = desktop(false, true);
    start(&mut rt);
    for _ in 0..20 { rt.frame(DT); }
    assert!(rt.find("neo-typing").is_some());
    delta(&mut rt, "route", ANSWER);
    for _ in 0..20 { rt.frame(DT); }
    assert!(rt.state.session_live(ID));
    assert!(rt.find("neo-portrait:route").is_some());
}

#[test]
#[ignore = "native offscreen capture; set RUNE_CABINET_MP4"]
fn capture_governor_route() {
    use rune::render::{Gpu, Offscreen, Renderer, OFFSCREEN_FORMAT};
    use std::{io::Write, process::{Command, Stdio}};
    let path = std::env::var_os("RUNE_CABINET_MP4").unwrap();
    let mut rt = desktop(true, false);
    let gpu = Gpu::headless();
    let size = (1920, 1120);
    let target = Offscreen::with_format(&gpu.device, size.0, size.1, OFFSCREEN_FORMAT);
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let mut encoder = Command::new("ffmpeg").args(["-v","error","-n","-f","rawvideo","-pix_fmt","rgba",
        "-s","1920x1120","-framerate","60","-i","pipe:0","-vf","crop=1440:1120","-an","-c:v","libx264","-crf","14",
        "-pix_fmt","yuv420p","-movflags","+faststart"]).arg(path).stdin(Stdio::piped()).spawn().unwrap();
    let mut words = ANSWER.split_inclusive(' ');
    let mut next = 96;
    for frame in 0..480 {
        if frame == 0 { start(&mut rt); }
        // Crafting reads elapsed wall time; offscreen rendering runs faster than playback.
        if frame < 382 {
            let elapsed = std::time::Duration::from_secs_f64(frame as f64 * DT);
            rt.state.sessions.get_mut(ID).unwrap().turn_started = Some(std::time::Instant::now() - elapsed);
        }
        if frame == next && let Some(word) = words.next() {
            delta(&mut rt, "route", word);
            next += if word.trim().ends_with('.') { 15 } else { 4 + word.len() / 2 };
        }
        if frame == 382 {
            assert!(words.next().is_none());
            send(&mut rt, M::SessionIdle { session_id:ID.into() });
        }
        rt.frame(DT);
        assert_eq!(rt.find("minister-reply:route").is_some(), frame >= 382);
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