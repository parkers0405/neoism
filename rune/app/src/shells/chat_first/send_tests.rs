use super::{App, root};
use neoism_protocol::agent::AgentServerMessage as M;

#[test]
fn sends_and_promotions_never_reverse_at_the_composer() {
    for size in [(390., 844.), (1160., 760.)] {
        for neo in [true, false] {
            for long in [true, false] {
                for multiline in [true, false] {
                    check_send(size, neo, long, multiline);
                }
            }
        }
    }
}

fn check_send(size: (f32, f32), neo: bool, long: bool, multiline: bool) {
    let mut app = App::new_surface(String::new(), true);
    app.window = [size.0, size.1];
    app.ty.size = 17.;
    app.focused_view = true;
    let rows: Vec<_> = (0..if long { 40 } else { 1 }).map(|i| serde_json::json!({
        "id":format!("old{i}"), "kind":"Assistant", "role":"Assistant", "text":format!("Review note {i}")
    })).collect();
    app.load_fixture("s", "Test", &serde_json::to_string(&rows).unwrap());
    if neo { app.sessions.get_mut("s").unwrap().selection.get_or_insert_with(Default::default).agent = "neo".into(); }
    app.daemon = Some(crate::daemon::Daemon::capture_requests().0);
    app.connection = crate::app::Connection::Connected;
    app.workspace_ready = true;
    app.composer.selection.model = "fixture".into();
    app.tabs[app.active].draft.replace_text(if multiline { "Check\nthe timeline\nagain" } else { "Check" });
    let card = format!("composer-card:{}", app.active_tab().id);
    let old = format!("msg:{}", app.sessions["s"].messages.last().unwrap().id);
    let mut rt = rune::Runtime::new(app, root, size, rune::Env::default());
    rt.text = rune::text::TextSystem::new(crate::FONTS, (crate::ui::fonts::CHAT_SLOT, crate::ui::fonts::MONO));
    rt.poll = Some(|a, clock, tx| {
        a.turn_tick(tx);
        a.place_conversations(tx);
        let scroll = a.conversations_keep_scroll(tx);
        let (delay, changed) = a.poll_chat_animation(clock);
        if let Some(delay) = delay { tx.wake_after(delay); }
        // Isolate layout from the intentional 9 pt lift, without disabling springs.
        if let Some(sent) = &a.neo_lights.sent { sent.offset.set([0., 0.]); }
        changed || scroll
    });
    for _ in 0..60 { rt.frame(1./60.); }
    let before = rt.state.rects[&card];
    let mut previous = rt.presented(&old).unwrap().0[1];
    rt.update(|a, _| a.submit());
    let mut prompt = rt.state.sessions["s"].messages.last().unwrap().clone();
    let mut target = 0.;
    for frame in 0..90 {
        rt.update(|a, _| {
            let queue = |action: &str, count| M::SessionEvent { session_id:"s".into(), kind:"session.queue.updated".into(),
                properties:serde_json::json!({"action":action,"queue":{"count":count},"request":{"messageId":prompt.id}}) };
            match frame {
                15 | 60 | 63 => {
                    prompt.created_at = 123;
                    a.apply_agent(M::MessageUpdated { session_id:"s".into(), message:prompt.clone(), parent_message_id:None });
                }
                18 => { a.apply_agent(M::CatalogActivity { session_id:"s".into(), activity:"running".into(), neo_completed:false }); }
                32 | 36 => {
                    a.apply_agent(M::MessageUpdated { session_id:"s".into(), parent_message_id:None,
                        message:serde_json::from_value(serde_json::json!({"id":"tool","kind":"Tool","role":"Assistant",
                            "tool":"read","status":"running","title":format!("Read {frame}")})).unwrap() });
                }
                40 => {
                    a.submit_prompt("s", "And this".into());
                    prompt = a.sessions["s"].pending_prompts.values().next().unwrap().clone();
                }
                42 => { a.apply_agent(queue("enqueue", 1)); }
                72 => { a.apply_agent(queue("dequeue", 0)); }
                _ => ()
            }
        });
        rt.frame(1./60.);
        let context = format!("{size:?} neo={neo} long={long} multiline={multiline} frame={frame}");
        let c = rt.state.rects[&card];
        assert!((c[1]+c[3]-before[1]-before[3]).abs() < 0.1, "{context}");
        let (offset, max) = rt.state.sessions["s"].scroll.get();
        assert!((offset-max).abs() < 0.1 && (max > 0.) == long, "{context}: {offset}/{max}");
        let y = rt.presented(&old).unwrap().0[1];
        assert!(y <= previous + 0.1, "{context}: {previous} -> {y}");
        let movement = previous - y;
        previous = y;
        if neo { assert!(rt.find("neo-typing").is_some(), "{context}"); }
        if frame >= 42 { assert_eq!(rt.find("activity-queued").is_some(), frame < 60, "{context}"); }
        let bubble = rt.presented(&format!("msg:{}", prompt.id));
        if (40..60).contains(&frame) { assert!(bubble.is_none()); continue; }
        let rect = bubble.unwrap().0;
        if frame == 0 || frame == 60 { target = rect[1]; }
        if neo && !rt.state.neo_lights.reduced && !crate::glass_cursor::reduce_motion() {
            assert!(movement < 20., "{context}: transcript snapped {movement}");
            if !(32..60).contains(&frame) {
                // While the row opens, the bubble and history travel together.
                // An ack must not restart the lift or move either row backward.
                assert!(rect[1] <= target + 0.1 && target - rect[1] < 20., "{context}: {target} -> {rect:?}");
                target = rect[1];
            }
        }
    }
}