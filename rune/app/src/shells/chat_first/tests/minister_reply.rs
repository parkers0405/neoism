use super::{App, chat_runtime};
use neoism_protocol::agent::{AgentServerMessage as M, CabinetCatalog, CabinetEntry, Minister};
use rune::render::{Gpu, Offscreen, Renderer, OFFSCREEN_FORMAT, write_png};
use serde_json::json;

#[test]
fn multipart_minister_reply() {
    let capture = std::env::var("RUNE_MINISTER_CAPTURE").ok().map(|dir| (dir, Gpu::headless()));
    let prompt = json!({"id":"u","kind":"User","role":"User","text":"How is the release going?"});
    let assistant = |id: &str, text: &str| json!({"id":id,"kind":"Assistant","role":"Assistant","text":text});
    let intro = assistant("intro", "I’ll check the release build and see which jobs are still in progress.");
    let tool = json!({"id":"check","kind":"Tool","role":"Assistant","tool":"bash","status":"completed","title":"Check release jobs"});
    let answer = assistant("result", "**The desktop build passed.** The signed package is ready for testing.\n\nBoth update feeds point to the new version.\n\nThe phone tests are still running.");
    let mut done = answer.clone();
    done["status"] = json!("Build · Release Verification Extended Context Model · 1m 12s · 32.5 tok/s");
    for (w, h) in [(1280, 860), (430, 900), (390, 920), (320, 844)] {
        let mut app = App::new_surface("/demo".into());
        app.focused_view = true;
        if w == 430 { app.chat_chrome.chat_width_percent = Some(90); }
        app.load_fixture("build", "Release checks", "[]");
        app.apply_agent(M::Cabinet(CabinetCatalog { governors: vec![], enabled: true, items: vec![CabinetEntry {
            session_id: "build".into(), directory: app.cwd.clone(),
            minister: Minister { name: "Minister of Releases".into(), avatar: 12, responsibility: "Release checks".into() },
        }] }));
        let mut rt = chat_runtime(app, (w as f32, h as f32));
        for stage in 0..5 {
            rt.update(|a, tx| {
                let mut send = |msg: &serde_json::Value| a.apply_agent(M::MessageUpdated {
                    session_id: "build".into(), parent_message_id: None, message: serde_json::from_value(msg.clone()).unwrap(),
                });
                match stage {
                    0 => { send(&prompt); send(&intro); a.sessions.get_mut("build").unwrap().streaming = true; }
                    1 => { send(&tool); send(&answer); }
                    2 => { send(&done); a.apply_agent(M::SessionIdle { session_id: "build".into() }); }
                    3 => { a.apply_agent(M::HistoryChunk { session_id: "build".into(), next_cursor: None,
                        messages: serde_json::from_value(json!([prompt, intro, tool, done])).unwrap() }); }
                    _ => (),
                }
                tx.instant();
            });
            if stage == 4 {
                let (x, y) = rt.find("minister-body:result").unwrap();
                rt.pointer_move(x, y);
            }
            for _ in 0..35 { rt.frame(0.016); }
            if stage == 4 && let Some((dir, gpu)) = &capture {
                let target = Offscreen::with_format(&gpu.device, w, h, OFFSCREEN_FORMAT);
                let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
                renderer.prepare(&gpu.device, &gpu.queue, &mut rt.text.atlas, &rt.instances, (w, h));
                renderer.upload_images(&gpu.device, &gpu.queue, &mut rt.images);
                let mut enc = gpu.device.create_command_encoder(&Default::default());
                renderer.draw(&mut enc, &target.view, [0.0, 0.0, 0.0, 1.0]);
                target.copy(&mut enc);
                renderer.submit(&gpu.queue, enc);
                let pixels = target.read(&gpu.device);
                let dir = std::path::Path::new(dir);
                write_png(&dir.join(format!("minister-{w}.png")), w, h, &pixels).unwrap();
                if w == 1280 {
                    let crop: Vec<_> = pixels.chunks_exact(w as usize * 4).skip(228).take(230)
                        .flat_map(|line| line[232 * 4..1000 * 4].iter().copied()).collect();
                    write_png(&dir.join("reply-close.png"), 768, 230, &crop).unwrap();
                }
            }
            let id = if stage == 0 { "intro" } else { "result" };
            let body = rt.presented(&format!("minister-body:{id}")).unwrap().0;
            let face = rt.presented(&format!("minister-reply:{id}")).map(|p| p.0);
            let visible = w != 1280 || stage >= 2;
            assert_eq!(face.is_some(), visible);
            let elements = rt.elements();
            assert_eq!(elements.iter().filter(|e| e.key.as_deref().is_some_and(|k| k.starts_with("minister-reply:"))).count(), usize::from(visible));
            let width = rt.state.sessions["build"].width;
            let lane = crate::ui::neo::REPLY_LANE * rt.state.ty.scale();
            let near = |a: f32, b: f32| assert!((a-b).abs() < 1.0, "{w} stage {stage}: {a} vs {b}");
            if stage == 4 {
                let rect = |key| rt.presented(key).unwrap().0;
                let profile = rect("minister-profile");
                let title = rect("mobile-chat-title");
                let left = rect("desktop-tab-arrows");
                let right = rect("mobile-new-terminal");
                let start = left[0] + left[2];
                assert!(profile[0] >= start + 5.5 && profile[0] + profile[2] <= right[0] - 5.5,
                    "{w}: {left:?} {profile:?} {right:?}");
                near(profile[0] + profile[2] / 2.0, (start + right[0]) / 2.0);
                near(title[0], profile[0] + 34.0 + 7.0);
                near(title[0] + title[2], profile[0] + profile[2]);
                assert!(title[2] >= 32.0, "name must have room for more than an ellipsis: {title:?}");
                for button in [rect("mobile-history"), right, rect("mobile-new-chat")] {
                    near(button[2], 44.0);
                    near(button[3], 44.0);
                }
            }
            if let Some(face) = face { near(body[0], face[0] + lane); }
            near(body[2], width - lane);
            let paragraph = |start: &str| {
                let rect = elements.iter().find(|e| e.text.as_deref().is_some_and(|t| t.starts_with(start))).unwrap().rect;
                near(rect[0], body[0]);
                near(rect[2], body[2]);
                assert!(rect[3] < if w == 1280 { 30.0 } else { 100.0 }, "{start}: {rect:?}");
                rect
            };
            let intro_rect = paragraph("I’ll check");
            let last = if stage == 0 { intro_rect } else {
                paragraph("The desktop build passed.");
                paragraph("Both update feeds");
                paragraph("The phone tests")
            };
            if stage < 2 {
                if let Some(face) = face { near(face[1] + face[3], last[1] + last[3]); }
            } else {
                let face = face.unwrap();
                let build = elements.iter().find(|e| e.text.as_deref() == Some("Build")).unwrap().rect;
                let model = elements.iter().find(|e| e.text.as_deref().is_some_and(|t| t.contains("Extended Context"))).unwrap().rect;
                let (actions, opacity) = rt.presented("reply-actions:result").unwrap();
                near(build[0], body[0]);
                near(face[1] + face[3] * 0.5, build[1] + build[3] * 0.5);
                near(build[1], model[1]);
                near(build[0] + build[2], model[0]);
                near(actions[0] + 7.0 * rt.state.ty.scale(), body[0]);
                assert!(face[0] + face[2] < build[0] && face[1] > last[1] + last[3]);
                assert_eq!(model[3] > build[3] + 1.0, w < 1280);
                assert!(actions[1] > face[1] + face[3]);
                assert!(actions[1] > model[1] + model[3]);
                let composer = rt.state.rects[&format!("composer-card:{}", rt.state.active_tab().id)];
                assert!(actions[1] + actions[3] < composer[1]);
                assert_eq!(opacity > 0.9, stage == 4);
                for rect in [model, actions] {
                    assert!(rect[0] >= face[0] && rect[0] + rect[2] <= face[0] + width + 1.0, "{rect:?}");
                }
                if stage == 4 {
                    for label in ["Copy", "Fork", "Reply"] {
                        let rect = elements.iter().find(|e| e.text.as_deref() == Some(label)).unwrap().rect;
                        assert!(rect[0] + rect[2] <= face[0] + width);
                    }
                }
            }
        }
    }
}