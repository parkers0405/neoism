use super::*;
use rune::{Runtime, WheelEvent, GesturePhase};

fn tick(rt: &mut Runtime<App>, frames: usize) {
    for _ in 0..frames {
        rt.frame(1.0 / 60.0);
    }
}

fn fixture(lines: usize, width: f32) -> (Runtime<App>, String) {
    let mut app = App::new_surface(String::new());
    let script = (1..=lines).map(|i| format!("curl -fsSL https://example.org/releases/{i:03}/manifest.json --retry 3 --connect-timeout 10 --output \"$cache/release-{i:03}.json\"\n")).collect::<String>();
    let tail = if lines < 48 { "\n\n```bash\necho hello\n```\n\n```bash\necho 01234567890123456789012345678901234567890123456789\n```" } else { "" };
    let rows = serde_json::json!([
        {"id":"before","kind":"Assistant","role":"Assistant","text":"Earlier message\n\n".repeat(60)},
        {"id":"reply","kind":"Assistant","role":"Assistant","text":format!("```bash\n{script}```{tail}\n\nReady.")}
    ]);
    app.load_fixture("fences", "Fetch manifests", &rows.to_string());
    let tab = app.active_tab().id;
    let key = if lines >= 48 { format!("code-x:code:{tab}:reply:0:0") } else { format!("code-x:{tab}:reply:0:0:0") };
    let mut rt = Runtime::with_text(app, root, (width, 800.), rune::Env::new(true,1.),
        rune::text::TextSystem::new(crate::FONTS, (crate::ui::fonts::CHAT_SLOT, crate::ui::fonts::MONO)));
    rt.poll = Some(|a,clock,tx| {
        a.scrollers.step(clock, tx);
        a.place_conversations(tx);
        a.timeline_away_tick() | a.table_tick().0
    });
    tick(&mut rt, 90);
    (rt, key)
}

fn wheel(rt: &mut Runtime<App>, key: &str, mut e: WheelEvent) {
    let [x,y,w,h] = rt.presented(key).unwrap().0;
    (e.x,e.y) = (x+w/2., (y+h-24.).min(400.).max(y+10.));
    rt.pointer_move(e.x,e.y);
    rt.wheel_event(e);
}

#[test]
fn fence_notches_glide() {
    for lines in [72, 2] {
        let (mut rt,key) = fixture(lines, 1200.);
        let offset = |rt: &Runtime<App>| rt.state.sessions["fences"].scroll.get().0;
        let start = offset(&rt);
        wheel(&mut rt, &key, WheelEvent::new(0.,40.));
        tick(&mut rt, 2);
        let first = offset(&rt);
        tick(&mut rt, 5);
        assert!(start > first && first > offset(&rt), "{key}: {start} {first} {}", offset(&rt));
        wheel(&mut rt, &key, WheelEvent::new(0.,40.));
        tick(&mut rt, 45);
        let end = offset(&rt);
        assert!((start-end-6.*crate::editor::view::line_height(&rt.state)).abs()<2., "{start} {end}");
        wheel(&mut rt, &key, WheelEvent::new(0.,-40.));
        tick(&mut rt, 7);
        assert!(offset(&rt)>end && offset(&rt)<start,"{key}: {start} {end} {}",offset(&rt));
    }
}

#[test]
#[cfg(target_os = "macos")]
fn mac_fence_finger_and_coast_are_one_to_one() {
    let (mut rt, key) = fixture(72, 1200.);
    let offset = |rt: &Runtime<App>| rt.state.sessions["fences"].scroll.get().0;
    let start = offset(&rt);
    wheel(&mut rt, &key, WheelEvent::new(2., 37.).precise(true).phase(GesturePhase::Began));
    tick(&mut rt, 3);
    assert!((start - offset(&rt) - 37.).abs() < 0.5);
    rt.wheel_ended();
    wheel(&mut rt, &key, WheelEvent::new(0., 17.).precise(true).phase(GesturePhase::Began));
    tick(&mut rt, 45);
    assert!((start - offset(&rt) - 54.).abs() < 0.5);
}

#[test]
fn streaming_fence_gains_a_bar_and_settles() {
    use neoism_protocol::agent::{AgentServerMessage as M, ContentKind};
    let (mut rt, _) = fixture(2, 1200.);
    let delta = |rt: &mut Runtime<App>, text: String| {
        rt.update(|a, _| { a.apply_agent(M::ContentDelta {
            session_id: "fences".into(), message_id: "streaming".into(), text,
            kind: ContentKind::Text, parent_message_id: None,
        }); });
        tick(rt, 30);
    };
    let key = format!("code-x:code:{}:streaming:0:0", rt.state.active_tab().id);
    let bar = format!("{key}:bar");
    delta(&mut rt, format!("```bash\n{}", "echo hello\n".repeat(60)));
    assert!(rt.presented(&key).is_some());
    assert_eq!(rt.presented(&bar).map_or(0., |p| p.0[2]), 0.);
    delta(&mut rt, format!("echo {}", "abc".repeat(80)));
    let width = rt.presented(&bar).unwrap().0[2];
    assert!(width > 0.);
    delta(&mut rt, "\n```".into());
    rt.update(|a, _| { a.apply_agent(M::SessionIdle { session_id: "fences".into() }); });
    tick(&mut rt, 30);
    assert_eq!(rt.presented(&bar).unwrap().0[2], width);
}

#[test]
fn short_fences_resize_and_scroll_independently() {
    let (mut rt, key) = fixture(2,1200.);
    let bars = |rt: &Runtime<App>| rt.elements().into_iter().filter_map(|e| e.key)
        .filter(|k| k.starts_with("code-x:") && k.ends_with(":bar")).collect::<Vec<_>>();
    let ids = bars(&rt);
    assert_eq!(ids.len(),3,"{ids:?}");
    let widths = |rt: &Runtime<App>| ids.iter().map(|id| rt.presented(id).map_or(0.,|p| p.0[2])).collect::<Vec<_>>();
    let wide = widths(&rt);
    assert!(wide[0]>0. && wide[1]==0. && wide[2]==0.,"{wide:?}");
    rt.set_viewport((390.,800.),1.);
    tick(&mut rt,60);
    let narrow = widths(&rt);
    assert!(narrow[0]>0. && narrow[1]==0. && narrow[2]>0.,"{narrow:?}");
    let thumb = format!("{key}:thumb");
    let other = ids[2].replace(":bar",":thumb");
    let start = rt.presented(&thumb).unwrap().0;
    let untouched = rt.presented(&other).unwrap().0;
    let y = rt.state.sessions["fences"].scroll.get().0;
    let code_x = |rt: &Runtime<App>| rt.elements().into_iter()
        .find(|e| e.text.as_deref().is_some_and(|s| s.starts_with("curl"))).unwrap().rect[0];
    let x = code_x(&rt);
    wheel(&mut rt,&key,WheelEvent::new(-85.,6.).precise(true).phase(GesturePhase::Began));
    tick(&mut rt,20);
    let moved = rt.presented(&thumb).unwrap().0;
    assert!(moved[0]>start[0],"{start:?} {moved:?}");
    #[cfg(target_os = "macos")]
    assert!((x - code_x(&rt) - 85.).abs() < 1.);
    let mut shift = WheelEvent::new(0.,-40.).phase(GesturePhase::Began);
    shift.mods.shift = true;
    wheel(&mut rt,&key,shift);
    tick(&mut rt,35);
    assert!(rt.presented(&thumb).unwrap().0[0]>moved[0]);
    assert!(code_x(&rt) < x - 85.);
    assert_eq!(untouched,rt.presented(&other).unwrap().0);
    assert_eq!(y,rt.state.sessions["fences"].scroll.get().0);
    rt.set_viewport((1200.,800.),1.);
    tick(&mut rt,60);
    assert_eq!(wide,widths(&rt));
}

#[test]
fn fence_bar_pins() {
    let mut capture = captures();
    let (mut rt,key) = fixture(72, 1200.);
    // Use wheel notches: precise events add a coast outside macOS and can move
    // the entire fence below the viewport before the pinning check.
    wheel(&mut rt, &key, WheelEvent::new(0., 8. * 40.));
    tick(&mut rt, 60);
    capture(&mut rt,"mid");
    let bar = rt.presented(&format!("{key}:bar")).expect("wide fence scrollbar").0;
    let composer = rt.state.rects[&format!("composer-card:{}",rt.state.active_tab().id)];
    let thumb = format!("{key}:thumb");
    let [x,y,w,_] = rt.presented(&thumb).unwrap().0;
    rt.pointer_move(x+w/2.,y+2.);
    rt.pointer_down(x+w/2.,y+2.);
    rt.pointer_move(x+w/2.+80.,y+2.);
    rt.pointer_up(x+w/2.+80.,y+2.);
    tick(&mut rt,30);
    let moved = rt.presented(&thumb).unwrap().0;
    wheel(&mut rt, &key, WheelEvent::new(0., -12. * 40.));
    tick(&mut rt,60);
    capture(&mut rt,"bottom");
    let bottom = rt.presented(&format!("{key}:bar")).unwrap().0;
    let code = rt.presented(&key).unwrap().0;
    assert!((bar[1]+bar[3]+8.-composer[1]).abs()<1., "{bar:?} {composer:?}");
    assert!((bottom[1]+bottom[3]-code[1]-code[3]).abs()<1., "{bottom:?} {code:?}");
    assert!((moved[0]-x-80.).abs()<1., "{x} {moved:?}");
}

#[test]
fn light_bash_fences() {
    let mut app = App::new_surface(String::new());
    app.pal = crate::ui::theme::palette("neoism_light");
    app.chat_chrome.chat_width_percent = Some(88);
    let reply = r#"**Agent server:**

```bash
d=$(mktemp -d) &&
export CARGO_TARGET_DIR="$d/target"
cargo test --offline -q --message-format short \
  -p neoism-agent-server --lib cabinet -- --test-threads=1
```

**Signed daemon endpoint, persistence and paired restrictions:**

```bash
d=$(mktemp -d) &&
export CARGO_TARGET_DIR="$d/target"
cargo test --offline -q -p neoism-workspace-daemon \
  --lib cabinet -- --test-threads=1 --nocapture
```"#;
    app.load_fixture("light", "Cabinet tests", &serde_json::json!([
        {"id":"bash", "kind":"Assistant", "role":"Assistant", "text":reply}
    ]).to_string());
    let size = (980., 660.);
    let mut rt = chat_runtime(app, size);
    rt.set_viewport(size, 2.);
    tick(&mut rt, 60);
    assert_eq!(rt.elements().iter().filter(|e| e.text.as_deref() == Some("Copy")).count(), 2);
    capture_at(1960, 1320)(&mut rt, "light-bash");
}

fn captures() -> impl FnMut(&mut Runtime<App>, &str) {
    capture_at(1200, 800)
}

fn capture_at(width: u32, height: u32) -> impl FnMut(&mut Runtime<App>, &str) {
    use rune::render::{Gpu, Offscreen, Renderer, OFFSCREEN_FORMAT, write_png};
    let mut output = std::env::var_os("RUNE_FENCE_CAPTURE").map(|dir| {
    let gpu = Gpu::headless();
    let target = Offscreen::with_format(&gpu.device, width, height, OFFSCREEN_FORMAT);
    let renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    (std::path::PathBuf::from(dir),gpu,target,renderer)
    });
    move |rt,name| {
    let Some((dir,gpu,target,renderer)) = &mut output else { return };
    renderer.prepare(&gpu.device, &gpu.queue, &mut rt.text.atlas, &rt.instances, (width,height));
    renderer.upload_images(&gpu.device, &gpu.queue, &mut rt.images);
    let mut enc = gpu.device.create_command_encoder(&Default::default());
    renderer.draw(&mut enc, &target.view, [0.,0.,0.,1.]);
    target.copy(&mut enc);
    renderer.submit(&gpu.queue, enc);
    write_png(&dir.join(format!("{name}.png")),width,height,&target.read(&gpu.device)).unwrap();
    }
}