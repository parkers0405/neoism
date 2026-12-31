use super::*;
use rune::{Runtime, WheelEvent};

fn tick(rt: &mut Runtime<App>, frames: usize) {
    for _ in 0..frames {
        rt.frame(1.0 / 60.0);
    }
}

fn fixture(lines: usize, width: f32) -> (Runtime<App>, String) {
    let script = (1..=lines).map(|i| format!("curl -fsSL https://example.org/releases/{i:03}/manifest.json --retry 3 --connect-timeout 10 --output \"$cache/release-{i:03}.json\"\n")).collect::<String>();
    let tail = if lines < 48 { "\n\n```bash\necho hello\n```\n\n```bash\necho 01234567890123456789012345678901234567890123456789\n```" } else { "" };
    let rt = reply_fixture(format!("```bash\n{script}```{tail}\n\nReady."), width);
    let tab = rt.state.active_tab().id;
    let key = if lines >= 48 { format!("code-x:code:{tab}:reply:0:0") } else { format!("code-x:{tab}:reply:0:0:0") };
    (rt, key)
}

fn reply_fixture(text: String, width: f32) -> Runtime<App> {
    let mut app = App::new_surface(String::new());
    let rows = serde_json::json!([
        {"id":"before","kind":"Assistant","role":"Assistant","text":"Earlier message\n\n".repeat(60)},
        {"id":"reply","kind":"Assistant","role":"Assistant","text":text}
    ]);
    app.load_fixture("fences", "Fetch manifests", &rows.to_string());
    let mut rt = Runtime::with_text(app, root, (width, 800.), rune::Env::new(true,1.),
        rune::text::TextSystem::new(crate::FONTS, (crate::ui::fonts::CHAT_SLOT, crate::ui::fonts::MONO)));
    rt.poll = Some(|a,clock,tx| {
        a.scrollers.step(clock, tx);
        a.place_conversations(tx);
        a.timeline_away_tick() | a.table_tick().0
    });
    tick(&mut rt, 90);
    rt
}

fn wheel(rt: &mut Runtime<App>, key: &str, mut e: WheelEvent) {
    let [x,y,w,h] = rt.presented(key).unwrap().0;
    (e.x,e.y) = (x+w/2., (y+h-24.).min(400.).max(y+10.));
    rt.pointer_move(e.x,e.y);
    rt.wheel_event(e);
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