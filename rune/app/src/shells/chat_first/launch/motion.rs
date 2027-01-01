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