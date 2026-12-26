use super::App;
use neoism_protocol::agent::{AgentServerMessage as M, ContentKind};
use serde_json::json;

thread_local! { static STEP: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) }; }

pub(super) fn start(app: &mut App) {
    assert!(std::env::var_os("NEOISM_RUNE_OFFLINE").is_some());
    super::neo_wrap(app);
    super::super::close_history(app);
    app.ty.size = 17.0;
    app.neo_lights.look.color = 3;
    app.neo_lights.look.shape_rgb = None;
    app.sessions.get_mut("wrap").unwrap().messages.last_mut().unwrap().text = "Can you check the frame timings?".into();
    STEP.set(Some(0));
}

pub(super) fn advance(app: &mut App, clock: f64) -> bool {
    let Some(step) = STEP.get() else { return false };
    let Some(at) = [0.4, 1.3, 1.8, 2.4, 2.9, 3.6, 4.0, 4.6, 5.2, 5.9, 6.1, 7.3, 7.6].get(step) else { return false };
    if clock < *at { return false; }
    STEP.set(Some(step + 1));
    event(app, step);
    true
}

pub(crate) fn event(app: &mut App, step: usize) {
    let id = || "wrap".to_string();
    let text = |part: &str, text: &str| M::ContentDelta { session_id:id(), message_id:part.into(), text:text.into(), kind:ContentKind::Text, parent_message_id:None };
    let update = |message| M::MessageUpdated { session_id:id(), message, parent_message_id:None };
    let msg = match step {
        0 => M::CatalogActivity { session_id:id(), activity:"running".into(), neo_completed:false },
        1 => text("checking", "I’ll compare the latest capture"),
        2 => text("checking", " with the previous run."),
        3 | 4 | 7 | 8 => update(serde_json::from_value(json!({"id":if step < 7 {"tool1"} else {"tool2"},"kind":"Tool","role":"Assistant","tool":"read","title":"Read timings", "status":if step == 3 || step == 7 {"running"} else {"completed"}})).unwrap()),
        5 => M::RuntimeSnapshot { session_id:id(), snapshot:neoism_protocol::agent::AgentRuntimeSnapshot {
            execution:Some(neoism_protocol::agent::ExecutionActivity {root_session_id:id(), ..Default::default()}), ..Default::default() } },
        6 | 9 => {
            if step == 6 { app.submit_prompt("wrap", "Include the slowest frame too.".into()); }
            let prompt = app.sessions["wrap"].pending_prompts.values().next().unwrap();
            M::SessionEvent { session_id:id(), kind:"session.queue.updated".into(), properties:json!({"action":if step==6 {"enqueue"} else {"dequeue"}, "queue":{"count":if step==6 {1} else {0}}, "request":{"messageId":prompt.id}}) }
        }
        10 => update(app.sessions["wrap"].messages.last().unwrap().clone()),
        11 => text("done", "The slowest frame took 14 ms, down from 21 ms."),
        _ => M::SessionIdle { session_id:id() },
    };
    app.apply_agent(msg);
}

#[test]
fn desktop_neo_frames_continue_through_queue_and_tools() {
    for reduced in [false, true] {
        let mut app = App::new_surface(String::new(), true);
        app.window = [1060.0, 660.0];
        super::neo_wrap(&mut app);
        super::super::close_history(&mut app);
        app.neo_lights.reduced = reduced;
        app.connection = crate::app::Connection::Connected;
        app.workspace_ready = true;
        app.daemon = Some(crate::daemon::Daemon::capture_requests().0);
        let mut rt = rune::Runtime::new(app, super::super::view::root, (1060.0,660.0), rune::Env::default());
        rt.text = rune::text::TextSystem::new(crate::FONTS, (crate::ui::fonts::CHAT_SLOT,crate::ui::fonts::MONO));
        rt.poll = Some(|a,t,tx| {
            let scroll = a.conversations_keep_scroll(tx);
            // Cross the avatar clock wrap mid-turn, with deltas and tool updates.
            let (wait,changed) = a.poll_chat_animation(t + 118.0);
            if let Some(delay) = wait { tx.wake_after(delay); }
            if a.neo_typing() { assert_eq!(wait, Some(std::time::Duration::ZERO)); }
            scroll || changed
        });
        for _ in 0..30 { rt.frame(1.0/60.0); }
        let mut anchor = None;
        let mut previous: Option<[f32; 3]> = None;
        let mut key = String::new();
        for step in 0..=12 {
            rt.update(|a,_| event(a,step));
            if step == 6 {
                key = format!("msg:{}", rt.state.sessions["wrap"].pending_prompts.keys().next().unwrap());
            }
            let mut alpha = vec![];
            for frame in 0..30 {
                if step == 9 && matches!(frame, 3 | 15) { rt.update(|a,_| event(a,10)); }
                if step == 10 && frame == 3 {
                    rt.update(|a,_| { a.apply_agent(M::HistoryChunk { session_id:"wrap".into(), messages:a.sessions["wrap"].messages.clone(), next_cursor:None }); });
                }
                rt.frame(1.0/60.0);
                if step == 12 { assert!(rt.find("neo-typing").is_none()); continue; }
                let (r,opacity) = rt.presented("neo-typing").unwrap_or_else(|| panic!("missing dots {step}:{frame}"));
                let queue_height = if (6..9).contains(&step) { r[3] } else { 0.0 };
                let gap = rt.state.rects[&format!("composer-card:{}", rt.state.active_tab().id)][1] - r[1] - queue_height;
                assert!((gap - *anchor.get_or_insert(gap)).abs() < 1.0 && opacity > 0.99, "{step}:{frame} gap={gap} expected={anchor:?}, alpha={opacity}");
                let wave = ["neo-dot-1", "neo-dot-2", "neo-dot-3"].map(|key| {
                    let (dot, ink) = rt.presented(key).unwrap();
                    assert!(ink > 0.99, "{step}:{frame} dot alpha={ink}");
                    dot[1] - r[1]
                });
                if let Some(last) = previous.replace(wave) {
                    let delta = wave.iter().zip(last).map(|(y, old)| (y - old).abs()).fold(0.0, f32::max);
                    // Queue insertion can round the row-relative origin by one layout unit.
                    assert!(if reduced { delta <= 1.0 / 64.0 } else { (0.05..0.23).contains(&delta) },
                        "{step}:{frame} stalled or jumped: {last:?} -> {wave:?}");
                }
                if (6..9).contains(&step) { assert!(rt.find(&key).is_none()); }
                if step == 6 || step >= 9 {
                    alpha.push(rt.presented(if step == 6 {"activity-queued"} else {&key}).unwrap().1);
                }
            }
            if !alpha.is_empty() {
                if !reduced && step <= 9 && !crate::glass_cursor::reduce_motion() {
                    assert!(alpha[0] < alpha[4] && alpha.windows(2).all(|w| w[0] <= w[1]), "{step} {alpha:?}");
                } else { assert!(alpha.iter().all(|a| *a == 1.0), "{step} {alpha:?}"); }
                assert_eq!(alpha[12], 1.0);
            }
        }
    }
}