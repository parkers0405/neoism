use super::*;
use neoism_protocol::agent::{AgentServerMessage as M, CabinetCatalog, CabinetEntry, Minister};
use serde_json::json;

fn fixture(dir: &str, source: &str) -> App {
    let mut app = App::new_surface(dir.into());
    app.images = Some(rune::ImageCache::new(std::sync::Arc::new(|| {})));
    app.load_fixture("studio", "Cabinet previews", &json!([
        {"id":"request","kind":"User","role":"User","text":"Show the desktop and phone previews."},
        {"id":"result","kind":"Assistant","role":"Assistant","text":source}
    ]).to_string());
    app.apply_agent(M::Cabinet(CabinetCatalog { governors: vec![], enabled:true,items:vec![CabinetEntry {
        office_id: None,
        directory:app.cwd.clone(),session_id:"studio".into(),minister:Minister { name:"Piper".into(),avatar:5,responsibility:"Verify builds".into() }
    }] }));
    app
}

fn update(rt: &mut rune::Runtime<App>, source: &str) {
    rt.update(|a,_| {
        a.sessions.get_mut("studio").unwrap().streaming=true;
        a.apply_agent(M::MessageUpdated { session_id:"studio".into(),parent_message_id:None,
            message:serde_json::from_value(json!({"id":"result","kind":"Assistant","role":"Assistant","text":source})).unwrap() });
    });
}

fn frame(rt: &mut rune::Runtime<App>) {
    rt.update(|a,_| { a.inline_images_changed(); });
    rt.frame(1.0/60.0);
}

#[test]
fn image_tables_restore_relative_and_absolute_files_and_expand() {
    let root=tempfile::tempdir().unwrap();
    let path=root.path().join("sample.png");
    image::RgbImage::new(320,160).save(&path).unwrap();
    // Markdown consumes a Windows separator before punctuation such as the dot in \.tmp.
    let absolute = path.to_str().unwrap();
    let destination = absolute.replace('\\', "\\\\");
    let text=format!("Left | Right\n---|---\n![Local](sample.png) | ![Absolute](<{destination}>)");
    assert!(pulldown_cmark::Parser::new(&text).any(|event| matches!(event,
        pulldown_cmark::Event::Start(pulldown_cmark::Tag::Image { dest_url, .. }) if dest_url.as_ref() == absolute)));
    let mut app=fixture(root.path().to_str().unwrap(),&text);
    app.cwd="/unrelated".into();
    app.catalog.cabinet.enabled=false;
    let mut rt=chat_runtime(app,(1120.0,900.0));
    for _ in 0..60 { frame(&mut rt); }
    let mut keys=rt.elements().iter().filter_map(|e| e.key.clone()).filter(|k| k.contains(":image:1:")).collect::<Vec<_>>();
    keys.sort();
    assert_eq!(keys.len(),2);
    for key in &keys {
        let [_,_,w,h]=rt.presented(key).unwrap().0;
        assert!((w/h - 2.0).abs()<0.05, "{w} x {h}");
    }
    let (x,y)=rt.find(&keys[0]).unwrap();
    rt.pointer_down(x,y); rt.pointer_up(x,y);
    frame(&mut rt);
    assert_eq!(rt.state.attach.preview.as_ref().unwrap().name, "Local");
    let photo = "image-preview-photo";
    let (cx, cy) = rt.find(photo).unwrap();
    let cell = rt.find(&keys[0]);
    let close = rt.find("image-preview-close").unwrap();
    rt.wheel_event(rune::WheelEvent::new(0., 120.).at(cx, cy));
    rt.magnify_event(rune::MagnifyEvent::new(1.).at(cx + 80., cy));
    for _ in 0..4 { frame(&mut rt); }
    assert!((rt.find(photo).unwrap().0 - (cx - 80.)).abs() < 1.);
    assert_eq!(rt.find(&keys[0]), cell);
    assert_eq!(rt.find("image-preview-close"), Some(close));
}

#[test]
#[ignore = "requires the four locally rendered Cabinet screenshots"]
fn capture_image_tables() {
    use rune::render::{Gpu, Offscreen, Renderer, OFFSCREEN_FORMAT, write_png};
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().parent().unwrap();
    let dir = root.join("rune/app/target");
    let gpu = Gpu::headless();
    let intro = "Here are the Cabinet previews.";
    let first = "Desktop idle | Desktop hover\n---|---\n![Desktop idle](rune/app/target/cabinet-idle.png) | ![Desktop hover](rune/app/target/cabinet-hover.png)";
    let second = "Phone tap | Matching profile fields\n---|---\n![Phone tap](rune/app/target/cabinet-tap.png) | ![Matching profile fields](rune/app/target/cabinet-fields-phone.png)";
    let all = format!("{intro}\n\n{first}\n\n{second}");
    for (w,h) in [(1160,1120),(430,1060)] {
        let phone = w == 430;
        let mut rt = chat_runtime(fixture(root.to_str().unwrap(),if phone {&all} else {intro}), (w as f32,h as f32));
        let target = Offscreen::with_format(&gpu.device,w,h,OFFSCREEN_FORMAT);
        let mut renderer = Renderer::new(&gpu.device,OFFSCREEN_FORMAT);
        for _ in 0..40 { frame(&mut rt); }
        for i in 0..100 {
            if !phone {
                match i {
                    10 => update(&mut rt,&format!("{intro}\n\nDesktop first, followed by the phone layout.")),
                    23 => update(&mut rt,&format!("{intro}\n\n{first}")),
                    49 => update(&mut rt,&all),
                    74 => rt.update(|a,_| {a.apply_agent(M::SessionIdle{session_id:"studio".into()});}),
                    81 => {let (x,y)=rt.find("minister-reply:result").unwrap(); rt.pointer_move(x,y);},
                    94 => rt.pointer_move(0.,0.),
                    _ => (),
                }
            }
            for _ in 0..3 { frame(&mut rt); }
            if phone && i<99 {continue;}
            let body = rt.presented("minister-body:result").unwrap().0;
            let face = rt.presented("minister-reply:result").unwrap().0;
            assert!((body[1]+body[3]-face[1]-face[3]).abs()<1.5,"frame {i}: {body:?} {face:?}");
            renderer.prepare(&gpu.device,&gpu.queue,&mut rt.text.atlas,&rt.instances,(w,h));
            renderer.upload_images(&gpu.device,&gpu.queue,&mut rt.images);
            let mut enc=gpu.device.create_command_encoder(&Default::default());
            renderer.draw(&mut enc,&target.view,[0.0,0.0,0.0,1.0]);
            target.copy(&mut enc); renderer.submit(&gpu.queue,enc);
            let pixels=target.read(&gpu.device);
            if !phone {write_png(&dir.join(format!("table-motion-{i:03}.png")),w,h,&pixels).unwrap();}
            if i==99 {
                assert_eq!(rt.elements().iter().filter(|e|e.key.as_deref().is_some_and(|k|k.contains(":image:1:"))).count(),4);
                let label=if phone {"phone"} else {"desktop"};
                write_png(&dir.join(format!("cabinet-tables-{label}.png")),w,h,&pixels).unwrap();
            }
        }
    }
}