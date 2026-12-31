//! Pairing persistence, invite parsing, and chat identity tests.

use super::{
    App, ChatProfile, accept_scanned_invite, ask_forget, claim_body, forget_at, pair_device,
    restore_devices_at, save_devices_at, select_device, select_local_device,
};

#[test]
fn instance_restores_reselects_and_forgets_without_adopt_or_pairing_token() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("mobile-devices.json");
    let mut device = super::parse_instance("https://example.invalid", "test", " Studio ").unwrap();
    device.token = super::instance_credential("test");
    save_devices_at(std::slice::from_ref(&device), &path).unwrap();
    let mut app = App::new_surface(String::new());
    app.mobile_pairing.local_name = None;
    restore_devices_at(&mut app, &path);
    assert!(app.agent_instance());
    let current = app.server.link.current.as_ref().unwrap();
    assert_eq!(current.name, "Studio");
    assert_eq!(current.endpoint, device.endpoint);
    assert_eq!(current.auth_token.as_deref(), Some(device.token.as_str()));
    assert!(current.pairing_token.is_none());
    assert!(app.server.link.adopt.is_none());
    assert_eq!(app.cwd, "/workspace");
    select_local_device(&mut app);
    assert!(!app.agent_instance());
    select_device(&mut app, device.clone());
    assert!(app.agent_instance());
    ask_forget(&mut app, &device.endpoint);
    forget_at(&mut app, &path);
    assert!(!app.agent_instance());
    assert_eq!(std::fs::read(path).unwrap(), b"[]");
}

const DEVICES: [&str;3] = ["phone", "mac", "desktop"];
const SID: &str = "test-session";

fn sender_fixture(root: &std::path::Path, device: &str) -> (App, impl Fn() -> Vec<(crate::daemon::Family, serde_json::Value)>) {
    let home = root.join(device);
    let phone = device == "phone";
    let senders = crate::agent::sender::Senders::load(&home,None);
    if phone { senders.save_phone_profile(&ChatProfile { author:"Alex".into(),gold:false }).unwrap(); }
    let mut app = App::surface_with_senders(String::new(),senders,phone);
    app.window = if phone { [390.,844.] } else { [1100.,740.] };
    app.ty.size = 17.;
    if !phone {
        app.local_name = if device == "mac" { "River" } else { "Alex" }.into();
        app.orbs = crate::ui::orb::Orbs::new((device == "mac").then(|| app.local_name.clone()));
    }
    let url = if phone { "wss://test.invalid/mobile-device/session#pin" } else { "wss://test.invalid/mobile-device/workspace#pin" };
    let (daemon,sent) = crate::daemon::Daemon::capture_requests();
    daemon.retarget(crate::daemon::Target {url:url.into(),auth_token:Some(device.into()),..Default::default()});
    app.server.link.current = Some(crate::servers::Selection {endpoint:url.into(),auth_token:Some(device.into()),..Default::default()});
    app.daemon = Some(daemon);
    app.mobile_outbox.bind(url,device,&home);
    app.connection = crate::app::Connection::Connected;
    app.workspace_ready = true;
    app.apply_agent(neoism_protocol::agent::AgentServerMessage::MobilePromptReady);
    app.load_fixture(SID,"Fixture","[]");
    app.composer.selection.model = "mock/model".into();
    (app,sent)
}

#[test]
fn titlebar_matches_chat_for_same_name_devices() {
    use neoism_protocol::crdt::CrdtClientMessage;
    let home = tempfile::tempdir().unwrap();
    let mut peers = Vec::new();
    let mut expected = Vec::new();
    let seeds = ["31".repeat(16), "ce".repeat(16)];
    for (index, source) in ["desktop", "mac"].into_iter().enumerate() {
        let (mut app, requests) = sender_fixture(home.path(), source);
        app.senders.seed = seeds[index].clone();
        app.local_name = "Alex".into();
        app.orbs.set_gold_seed((source == "mac").then(|| app.local_name.clone()));
        app.submit_prompt(SID, "Test".into());
        let chat = app.sessions[SID].messages[0].sender.clone().unwrap();
        expected.push((chat.seed.clone(), chat.gold));
        for reconnect in [false, true] {
            if reconnect { app.collab_reconnect(); }
            app.presence_tick();
            let mut peer = requests().into_iter().find_map(|(_, value)| match serde_json::from_value(value) {
                Ok(CrdtClientMessage::PublishPresence { presence }) => Some(presence),
                _ => None,
            }).unwrap();
            assert_eq!(peer.sender.as_ref(), Some(&chat));
            assert_eq!(peer.display_name, chat.name);
            peer.peer_id = source.into(); // Both fixtures run on the same host.
            if reconnect { peers.push(peer); }
        }
    }
    assert_ne!(expected[0].0, expected[1].0);
    assert_ne!(expected[0].1, expected[1].1);
    let mut samples = Vec::new();
    for (i, viewer) in ["desktop", "mac"].into_iter().enumerate() {
        let (mut app, _) = sender_fixture(home.path(), viewer);
        app.senders.seed = seeds[i].clone();
        app.local_name = "Alex".into();
        app.orbs.set_gold_seed((viewer == "mac").then(|| app.local_name.clone()));
        app.orbs.fixture_time = Some(8.0);
        app.collab.stage(vec![peers[1-i].clone()]);
        assert!(crate::collab::view::titlebar_peers(&app).is_some());
        let rendered = app.orbs.rendered_at(19.0);
        assert_eq!(rendered.len(), 2);
        assert!(expected.iter().all(|p| rendered.contains(p)));
        if let Some(dir) = std::env::var_os("NEOISM_TITLEBAR_FIXTURE") {
            app.submit_prompt(SID, "Alex".into());
            let id = app.sessions[SID].messages[0].id.clone();
            let mut rt = rune::Runtime::new(app, super::super::view::root, (1100., 740.), rune::Env::default());
            for _ in 0..36 { rt.frame(1./60.); }
            let (chat, _) = rt.presented(&format!("sender:{id}")).unwrap();
            let ([x,y,width,d], _) = rt.presented("titlebar-orbs").unwrap();
            let frame = sender_frame(&rune::render::Gpu::headless(), &mut rt);
            frame.save(std::path::Path::new(&dir).join(format!("{viewer}.png"))).unwrap();
            // Compare the same interior region, avoiding the ring and overlap.
            let sample = |[x,y,w,h]: [f32;4]| {
                let region = image::imageops::crop_imm(&frame, (x+w*0.25).round() as u32, (y+h*0.25).round() as u32,
                    (w*0.5).round() as u32, (h*0.5).round() as u32);
                image::imageops::resize(&*region, 8, 8, image::imageops::FilterType::Triangle)
            };
            samples.push((sample(chat), sample([x,y,d,d]), sample([x+width-d,y,d,d])));
        }
    }
    // The smaller orbs quantize cell edges differently. Each must be closer
    // to the corresponding chat portrait than to its namesake's portrait.
    for (i, (chat, local, remote)) in samples.iter().enumerate() {
        let error = |orb: &image::RgbaImage| chat.iter().zip(orb.iter()).map(|(a,b)| a.abs_diff(*b) as u32).sum::<u32>();
        assert!(error(local) < error(remote));
        assert!(error(&samples[1-i].2) < error(&samples[1-i].1));
    }
}

#[test]
fn three_sender_submissions() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = std::env::var_os("NEOISM_SENDER_FIXTURE").map(std::path::PathBuf::from);
    let home = dir.as_deref().unwrap_or(tmp.path());
    let mut seeds = std::collections::HashSet::new();
    for device in DEVICES {
        let (mut app,sent) = sender_fixture(home,device);
        app.submit_prompt(SID,format!("From {device}"));
        app.poll_mobile_outbox(&mut rune::Tx::default(),std::time::Instant::now());
        let (_,prompt) = sent().into_iter().find(|(_,p)| p.get("SubmitPrompt").is_some()).unwrap();
        let row = &app.sessions[SID].messages[0];
        let profile = row.sender.as_ref().unwrap();
        assert!(profile.valid() && seeds.insert(profile.seed.clone()));
        assert_eq!(profile.seed, sender_fixture(home,device).0.senders.seed);
        assert_eq!(serde_json::to_value(profile).unwrap(),prompt["SubmitPrompt"]["sender"]);
        if dir.is_some() {
            std::fs::write(home.join(format!("prompt-{device}.json")),serde_json::to_vec(&prompt).unwrap()).unwrap();
            std::fs::write(home.join(format!("first-{device}.json")),serde_json::to_vec(row).unwrap()).unwrap();
        }
    }
}

fn sender_frame(gpu: &rune::render::Gpu, rt: &mut rune::Runtime<App>) -> image::RgbaImage {
    use rune::render::{Offscreen, Renderer, OFFSCREEN_FORMAT};
    let (w,h) = (rt.state.window[0] as u32, rt.state.window[1] as u32);
    let target = Offscreen::with_format(&gpu.device,w,h,OFFSCREEN_FORMAT);
    let mut renderer = Renderer::new(&gpu.device,OFFSCREEN_FORMAT);
    renderer.prepare(&gpu.device,&gpu.queue,&mut rt.text.atlas,&rt.instances,(w,h));
    renderer.upload_images(&gpu.device,&gpu.queue,&mut rt.images);
    let mut enc = gpu.device.create_command_encoder(&Default::default());
    renderer.draw(&mut enc,&target.view,[0.,0.,0.,1.]);
    target.copy(&mut enc); renderer.submit(&gpu.queue,enc);
    image::RgbaImage::from_raw(w,h,target.read(&gpu.device)).unwrap()
}

#[test]
#[ignore = "native GPU; set NEOISM_SENDER_FIXTURE for daemon/server exchange"]
fn three_sender_replay() {
    use neoism_protocol::agent::{AgentServerMessage as M, HistoryMessage};
    use rune::render::Gpu;
    let temp = tempfile::tempdir().unwrap();
    let exchange = std::env::var_os("NEOISM_SENDER_FIXTURE");
    let dir = exchange.as_ref().map(std::path::PathBuf::from).unwrap_or_else(|| temp.path().into());
    let gpu = Gpu::headless();
    let mut sheet = image::RgbaImage::new(4*270,3*126);
    let mut patterns = Vec::new();
    for (i,source) in DEVICES.into_iter().enumerate() {
        let read = |key| std::fs::read(dir.join(format!("{key}-{source}.json"))).unwrap();
        let (first,row) = if exchange.is_some() {
            let first: HistoryMessage = serde_json::from_slice(&read("first")).unwrap();
            let history: Vec<HistoryMessage> = serde_json::from_slice(&read("rows")).unwrap();
            let row = history.into_iter().find(|m| m.id == first.id).unwrap();
            (first,row)
        } else {
            let (mut app,_) = sender_fixture(&dir,source);
            app.submit_prompt(SID,format!("From {source}"));
            let first = app.sessions[SID].messages[0].clone();
            (first.clone(),first)
        };
        assert_eq!(row.sender, first.sender);
        assert_eq!(row.text, first.text);
        let live: HistoryMessage = if exchange.is_some() { serde_json::from_slice(&read("live")).unwrap() } else { row.clone() };
        assert_eq!(live.id, first.id);
        assert_eq!(live.sender, first.sender);
        let profile = row.sender.as_ref().unwrap();
        assert_eq!(profile.name, if source == "mac" { "River" } else { "Alex" });
        assert_eq!(profile.gold, source == "mac");
        let mut sample = None;
        for (j,viewer) in DEVICES.into_iter().enumerate() {
            let setup = || {
                let (mut app,_) = sender_fixture(&dir,viewer);
                app.orbs.fixture_time = Some(8.0);
                let window = (app.window[0],app.window[1]);
                rune::Runtime::new(app,super::super::view::root,window,rune::Env::default())
            };
            let mut rt = setup();
            let mut capture = |rt: &mut rune::Runtime<App>, stage: &str| {
                for _ in 0..36 { rt.frame(1./60.); }
                let ([x,y,width,height],_) = rt.presented(&format!("sender:{}",row.id)).unwrap();
                assert!(rt.accessibility_json().to_string().contains(&format!("\"{}\"",profile.name)),"{viewer} {stage}");
                rt.pointer_move(x+width/2.,y+height/2.);
                for _ in 0..16 { rt.frame(1./60.); }
                let frame = sender_frame(&gpu, rt);
                frame.save(dir.join(format!("{source}-on-{viewer}-{stage}.png"))).unwrap();
                let orb = image::imageops::crop_imm(&frame,x.round() as u32,y.round() as u32,width.round() as u32,height.round() as u32).to_image();
                assert!(orb.pixels().filter(|p| p[0].max(p[1]).max(p[2])>100).count()>40);
                if let Some(old) = &sample { assert!(old == &orb,"{source} on {viewer} {stage}: orb mismatch"); }
                else { sample = Some(orb); }
                if stage == "initial" || stage == "restart" {
                    let col = if stage == "initial" { 0 } else { j+1 };
                    let crop = image::imageops::crop_imm(&frame,x.round() as u32-210,y.round() as u32-53,270,126);
                    image::imageops::replace(&mut sheet,&crop.to_image(),col as i64*270,i as i64*126);
                }
            };
            if viewer == source {
                rt.update(|a,_| {a.sessions.get_mut(SID).unwrap().messages.push(first.clone());});
                capture(&mut rt,"initial");
                rt = setup();
                rt.update(|a,_| {
                    a.sessions.get_mut(SID).unwrap().pending_prompts.insert(first.id.clone(),first.clone());
                    a.apply_agent(M::SessionEvent {session_id:SID.into(),kind:"session.queue.updated".into(),
                        properties:serde_json::json!({"action":"enqueue","queue":{"count":1},"messageID":row.id})});
                });
                rt.frame(1./60.);
                assert!(rt.state.sessions[SID].messages.is_empty());
                rt.update(|a,_| {a.apply_agent(M::SessionEvent {session_id:SID.into(),kind:"session.queue.updated".into(),
                    properties:serde_json::json!({"action":"dequeue","queue":{"count":0},"messageID":row.id})});});
                capture(&mut rt,"promotion");
            }
            rt.update(|a,_| {a.apply_agent(M::MessageUpdated {session_id:SID.into(),message:live.clone(),parent_message_id:None});});
            assert_eq!(rt.state.sessions[SID].messages.len(),1);
            capture(&mut rt,"echo");
            rt = setup();
            rt.update(|a,_| {
                a.local_name = "Renamed viewer".into();
                a.apply_agent(M::HistoryChunk {session_id:SID.into(),messages:vec![row.clone()],next_cursor:None});
            });
            capture(&mut rt,"restart");
        }
        let orb = sample.unwrap();
        assert!(!patterns.contains(&orb));
        patterns.push(orb);
    }
    sheet.save(dir.join("comparison.png")).unwrap();
    if let Some(path) = std::env::var_os("NEOISM_SENDER_SHEET") { sheet.save(path).unwrap(); }
}

#[test]
#[ignore = "requires a native GPU for offscreen readback"]
fn paired_sender_pixels() {
    use crate::agent::sender::Senders;
    use neoism_protocol::agent::AgentServerMessage as M;
    use rune::render::{Gpu, Offscreen, Renderer, OFFSCREEN_FORMAT, write_png};
    let dir = tempfile::tempdir().unwrap();
    for (name, color) in [("Phone", [0u8,255,0]), ("Mac", [255,0,0]), ("Remote", [255,0,255]), ("Neo", [0,255,255])] {
        image::RgbImage::from_pixel(32,32,image::Rgb(color)).save(dir.path().join(format!("{name}.png"))).unwrap();
    }
    let gpu = Gpu::headless();
    // The pre-41 mobile path had no ownership records. Replay the same device
    // label for that control and for the tracked phone, with and without a PNG.
    for (name, tracked, photo) in [("old",false,None),("bare",true,None),("phone",true,Some("Phone.png")),("mac",true,Some("Mac.png"))] {
        let desktop = name == "mac";
        let senders = Senders::load(dir.path(),photo);
        if !desktop { senders.save_phone_profile(&ChatProfile { author: "Phone".into(), gold: name == "bare" }).unwrap(); }
        let mut app = App::surface_with_senders(String::new(),senders,!desktop);
        let (w,h) = if desktop { (1120,740) } else { (390,844) };
        app.window = [w as f32,h as f32];
        if desktop { app.local_name = "Mac".into(); app.orbs = crate::ui::orb::Orbs::new(None); }
        app.orbs.fixture_time = Some(8.0);
        let url = if desktop { "wss://desk.invalid/mobile-device/workspace#pin" } else { "wss://desk.invalid/mobile-device/session#pin" };
        app.mobile_pairing.saved = serde_json::from_value(serde_json::json!([{"name":"Desk","endpoint":url,"token":"test"}])).unwrap();
        app.server.link.current = Some(app.mobile_pairing.saved[0].selection());
        let (daemon, _) = crate::daemon::Daemon::capture_requests();
        daemon.retarget(crate::daemon::Target {url:url.into(),auth_token:Some("test".into()),..Default::default()});
        app.daemon = Some(daemon);
        app.mobile_outbox.bind(url,"test",dir.path());
        app.connection = crate::app::Connection::Connected;
        app.workspace_ready = true;
        app.apply_agent(M::MobilePromptReady);
        app.load_fixture("s","Fixture",r#"[{"id":"mac","kind":"User","role":"User","author":"Mac","text":"Mac"},{"id":"r","kind":"User","role":"User","author":"Remote","text":"Remote"},{"id":"n","kind":"System","role":"Assistant","tool":"neo_message","text":"Neo"}]"#);
        let mut rt = rune::Runtime::new(app, super::super::view::root, (w as f32,h as f32), rune::Env::default());
        let target = Offscreen::with_format(&gpu.device,w,h,OFFSCREEN_FORMAT);
        let mut renderer = Renderer::new(&gpu.device,OFFSCREEN_FORMAT);
        let mut draw = |rt: &mut rune::Runtime<App>,stage: &str| {
            for _ in 0..if stage == "first" { 1 } else { 40 } { rt.frame(1./60.); }
            renderer.prepare(&gpu.device,&gpu.queue,&mut rt.text.atlas,&rt.instances,(w,h));
            renderer.upload_images(&gpu.device,&gpu.queue,&mut rt.images);
            let mut enc = gpu.device.create_command_encoder(&Default::default());
            renderer.draw(&mut enc,&target.view,[0.,0.,0.,1.]);
            target.copy(&mut enc); renderer.submit(&gpu.queue,enc);
            let bytes = target.read(&gpu.device);
            if let Ok(prefix) = std::env::var("NEOISM_SENDER_CAPTURE") {
                write_png(std::path::Path::new(&format!("{prefix}-{name}-{stage}.png")),w,h,&bytes).unwrap();
            }
            let count = |rgb: [u8;3]| bytes.chunks_exact(4).filter(|p| p[..3]==rgb).count();
            let colors = [count([0,255,0]),count([255,0,0]),count([255,0,255]),count([0,255,255])];
            // Fixture avatar column only. Don't compare animated chrome or text.
            let portrait = |i: usize| {
                let Some(message) = rt.state.sessions["s"].messages.get(i) else { return Vec::new() };
                let Some(([x,y,width,height],_)) = rt.presented(&format!("sender:{}",message.id)) else { return Vec::new() };
                let left = (x+width/2.).round() as usize - 9;
                let top = (y+height/2.).round() as usize - 9;
                (top..top+18).flat_map(|line| {
                    let start = (line * w as usize + left) * 4;
                    bytes[start..start+72].iter().copied()
                }).collect::<Vec<_>>()
            };
            let expected = match (name,stage) {
                (_,"other" | "settings" | "saved") => None,
                ("bare","Phone.png") | ("phone",_) => Some(0),
                ("mac",_) => Some(1),
                ("bare","Remote.png") => Some(2),
                ("bare","Neo.png") => Some(3),
                _ => None,
            };
            for (i,n) in colors.iter().enumerate() {
                assert_eq!(*n>100,expected==Some(i),"{name}-{stage}: {colors:?}");
            }
            (portrait(0),portrait(1),portrait(3),colors[0],portrait(4))
        };
        for _ in 0..40 { rt.frame(1./60.); }
        rt.update(|a,tx| {
            a.submit_prompt("s","Outgoing".into());
            a.poll_mobile_outbox(tx,std::time::Instant::now());
            // Explicitly simulate legacy rows without a shared presentation.
            a.sessions.get_mut("s").unwrap().messages.last_mut().unwrap().sender = None;
            if !tracked { a.senders = Default::default(); }
        });
        let mut row = rt.state.sessions["s"].messages.last().unwrap().clone();
        let first = draw(&mut rt,"first");
        let initial = draw(&mut rt,"initial");
        assert!(!initial.2.is_empty(), "{name}: missing outgoing portrait");
        if !desktop { assert!(first.2 == initial.2, "{name} first frame"); }
        rt.update(|a,_| {a.apply_agent(M::MobilePromptReceipt {session_id:"s".into(),message_id:row.id.clone(),accepted:true,retryable:false,error:None});});
        assert!(draw(&mut rt,"receipt").2 == initial.2, "{name} receipt");
        row.author = Some("Neoism Mobile".into());
        rt.update(|a,_| {a.apply_agent(M::MessageUpdated {session_id:"s".into(),message:row.clone(),parent_message_id:None});});
        let echo = draw(&mut rt,"echo");
        if !desktop { assert_eq!(initial.2==echo.2,tracked,"{name} echo"); }
        rt.update(|a,_| {
            a.mobile_pairing.saved[0].profile = Some(ChatProfile {author:"Mac".into(),gold:true});
        });
        let profile = draw(&mut rt,"profile");
        if !desktop {
            assert!(profile.0 != echo.0, "Mac palette should refresh");
            assert!(profile.1 == echo.1 && profile.2 == echo.2, "unrelated portraits changed");
        }
        if name == "bare" {
            for file in ["Phone.png","Remote.png","Neo.png"] {
                // Substitute the local file, never a path from a remote user.
                let replacement = Senders::load(dir.path(),Some(file));
                rt.update(|a,_| a.senders = replacement);
                draw(&mut rt,file);
            }
        }
        let reloaded = if tracked { Senders::load(dir.path(),photo) } else { Default::default() };
        rt.update(|a,_| {
            a.senders = reloaded;
            a.agent_resync(true);
            let mut messages = a.sessions["s"].messages.clone();
            *messages.last_mut().unwrap() = row.clone();
            a.apply_agent(M::HistoryChunk { session_id:"s".into(),messages,next_cursor:None });
        });
        assert!(draw(&mut rt,"history").2 == echo.2, "{name} history");
        if matches!(name, "bare" | "phone") {
            // Keep the first bubble visible as a pixel reference for promotion.
            rt.update(|a,_| {
                a.apply_agent(M::CatalogActivity {session_id:"s".into(),activity:"running".into(),neo_completed:false});
                a.submit_prompt("s","Later".into());
                for pending in a.sessions.get_mut("s").unwrap().pending_prompts.values_mut() { pending.sender = None; }
            });
            let next = rt.state.sessions["s"].pending_prompts.values().next().unwrap().clone();
            let event = |action,count| M::SessionEvent {session_id:"s".into(),kind:"session.queue.updated".into(),
                properties:serde_json::json!({"action":action,"messageID":next.id,"queue":{"count":count}})};
            rt.update(|a,_| {a.apply_agent(event("enqueue",1));});
            let waiting = draw(&mut rt,"waiting");
            assert_eq!(waiting.3, initial.3);
            assert!(waiting.4 != initial.2);
            rt.update(|a,_| {a.apply_agent(event("dequeue",0));});
            let promoted = draw(&mut rt,"promoted");
            assert_eq!(promoted.3, 2 * initial.3);
            assert!(promoted.4 == initial.2, "{name} promoted sender");
        }
        if name == "bare" {
            rt.update(|a,_| {
                let mut settings = crate::settings::Settings::default();
                settings.loading = false;
                settings.phone_sender = Some(crate::settings::phone_sender::Draft::new(a));
                a.settings = Some(settings);
            });
            draw(&mut rt,"settings");
            for key in ["phone-sender-name","phone-sender-color","phone-sender-save"] {
                let (x,y) = rt.find(key).unwrap();
                rt.pointer_move(x,y);
                rt.pointer_down(x,y);
                rt.pointer_up(x,y);
                if key == "phone-sender-name" { rt.paste("Ari"); }
                rt.frame(1./60.);
            }
            draw(&mut rt,"saved");
            let saved = Senders::load(dir.path(),None).phone_profile();
            assert!(!saved.gold && saved.author.contains("Ari"), "{saved:?}");
            rt.update(|a,_| a.settings = None);
            let changed = draw(&mut rt,"edited");
            assert!(changed.2 != echo.2, "saved selection must refresh the existing bubble");
            assert!(changed.0 == profile.0 && changed.1 == echo.1, "host and remote pixels must stay unchanged");
        }
        rt.update(|a,_| a.server.link.current.as_mut().unwrap().endpoint="wss://other.invalid/mobile-device/session#pin".into());
        draw(&mut rt,"other");
    }
}

#[test]
fn scan_only_starts_claim_immediately_and_never_sends_stale_password() {
    let mut app = App::new_surface(String::new());
    app.mobile_pairing.gate = true;
    // Reserve a local port; never contact a real host or save a credential.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let legacy = format!("neoism://device?origin=https://{}&code=sample", listener.local_addr().unwrap());
    accept_scanned_invite(&mut app, &legacy);
    pair_device(&mut app);
    assert!(app.mobile_pairing.claim.is_none());
    assert_eq!(claim_body(&crate::device_pair::parse(&legacy).unwrap(), "secret", true)["password"], "secret");
    let scan = format!("{legacy}&v=2");
    app.mobile_pairing.password.replace_text("stale");
    accept_scanned_invite(&mut app, &scan);
    assert!(app.mobile_pairing.claim.is_some());
    assert_eq!(claim_body(&crate::device_pair::parse(&scan).unwrap(), "stale", false), serde_json::json!({"code":"sample", "device_label":"Neoism Mobile"}));
}