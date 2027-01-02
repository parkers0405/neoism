use super::{App, chat_runtime};
use neoism_protocol::agent::{AgentServerMessage as M, CabinetCatalog, CabinetEntry, ContentKind, Minister};
use rune::Runtime;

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
            office_id: None,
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

fn portrait_frame(rt: &mut Runtime<App>, owner: Option<&str>, footer: bool) {
    rt.frame(DT);
    let elements = rt.elements();
    let mut replies = elements.iter().filter_map(|e| e.key.as_deref()?.strip_prefix("minister-reply:"));
    assert_eq!(replies.next(), owner);
    assert_eq!(replies.next(), None);
    if let Some(id) = owner {
        let face = rt.presented(&format!("minister-reply:{id}")).unwrap().0;
        let body = rt.presented(&format!("minister-body:{id}")).unwrap().0;
        assert!(face[0] + face[2] < body[0]);
        if footer {
            assert!(rt.find("reply-actions:route").is_some());
            assert!(face[1] >= body[1] + body[3], "{face:?} {body:?}");
        } else {
            assert!((face[1] + face[3] - body[1] - body[3]).abs() < 1.5, "{face:?} {body:?}");
        }
    }
}

fn route(rt: &mut Runtime<App>, mut paint: impl FnMut(&mut Runtime<App>)) {
    // Small deltas at a steady 15 Hz, including inside words at line breaks.
    let mut first = None;
    for chunk in ANSWER.as_bytes().chunks(3) {
        delta(rt, "route", std::str::from_utf8(chunk).unwrap());
        for _ in 0..4 {
            portrait_frame(rt, Some("route"), false);
            first.get_or_insert(rt.presented("minister-body:route").unwrap().0);
            paint(rt);
        }
    }
    let first = first.unwrap();
    let wrapped = rt.presented("minister-body:route").unwrap().0;
    assert!(wrapped[3] > first[3] && wrapped[2] == first[2]);
    let mut message = rt.state.sessions[ID].messages.last().unwrap().clone();
    assert_eq!(message.text, ANSWER);
    message.status = "Build · Atlas · 6s".into();
    send(rt, M::MessageUpdated { session_id:ID.into(), parent_message_id:None, message });
    for frame in 0..108 {
        if frame == 18 { send(rt, M::SessionIdle { session_id:ID.into() }); }
        portrait_frame(rt, Some("route"), true);
        assert_eq!(rt.state.session_live(ID), frame < 18);
        paint(rt);
    }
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
    let mut frame = 0;
    let mut paint = |rt: &mut Runtime<App>| {
        renderer.prepare(&gpu.device, &gpu.queue, &mut rt.text.atlas, &rt.instances, size);
        renderer.upload_images(&gpu.device, &gpu.queue, &mut rt.images);
        let mut enc = gpu.device.create_command_encoder(&Default::default());
        renderer.draw(&mut enc, &target.view, [0.,0.,0.,1.]);
        target.copy(&mut enc);
        renderer.submit(&gpu.queue, enc);
        encoder.stdin.as_mut().unwrap().write_all(&target.read(&gpu.device)).unwrap();
        frame += 1;
        // Keep Crafting's wall clock in sync with the next offscreen frame.
        if rt.state.session_live(ID) {
            let elapsed = std::time::Duration::from_secs_f64(frame as f64 * DT);
            rt.state.sessions.get_mut(ID).unwrap().turn_started = Some(std::time::Instant::now() - elapsed);
        }
    };
    start(&mut rt);
    for _ in 0..96 {
        portrait_frame(&mut rt, None, false);
        paint(&mut rt);
    }
    route(&mut rt, paint);
    assert!(encoder.wait().unwrap().success());
}