//! The state used to display Neo's spinner also determines whether a send
//! gets an immediate bubble. Exercise both decisions through the composer.
use crate::app::{App, Connection};
use neoism_protocol::agent::{AgentServerMessage as M, StreamingState};
use serde_json::json;

#[derive(Clone, Copy, PartialEq)]
enum Turn {
    Finished,
    Busy,
    EmptyThenReplay,
    WaitingWithoutPreview,
    LateEmpty,
}

#[test]
fn desktop_follow_up_after_delegation() { check(false, Turn::Finished); }

#[test]
fn paired_follow_up_after_delegation() { check(true, Turn::Finished); }

#[test]
fn busy_send_waits_for_promotion() { check(false, Turn::Busy); }

#[test]
fn old_hydration_does_not_refill_an_empty_queue() { check(false, Turn::EmptyThenReplay); }

#[test]
fn desktop_waiting_queue_survives_idle_without_preview() { check(false, Turn::WaitingWithoutPreview); }

#[test]
fn paired_waiting_queue_survives_idle_without_preview() { check(true, Turn::WaitingWithoutPreview); }

#[test]
fn final_empty_snapshot_does_not_resurrect_the_finished_run() { check(false, Turn::LateEmpty); }

fn check(paired: bool, turn: Turn) {
    let mut app = App::new_surface(String::new());
    let size = if paired { (390., 844.) } else { (1160., 760.) };
    app.window = [size.0, size.1];
    let (daemon, requests) = crate::daemon::Daemon::capture_requests();
    if paired {
        let endpoint = "wss://fixture.invalid/mobile-device/session#test".to_string();
        let auth_token = Some("fixture".into());
        daemon.retarget(crate::daemon::Target { url: endpoint.clone(), auth_token: auth_token.clone(), ..Default::default() });
        app.server.link.current = Some(crate::servers::Selection { endpoint, auth_token, ..Default::default() });
    }
    app.daemon = Some(daemon);
    app.connection = Connection::Connected;
    app.workspace_ready = true;
    if paired { app.apply_agent(M::MobilePromptReady); }
    app.load_fixture("root", "Neo", r#"[
        {"id":"first","kind":"User","role":"User","text":"delegate"},
        {"id":"answer","kind":"Assistant","role":"Assistant","text":"Done"}
    ]"#);
    app.sessions.get_mut("root").unwrap().selection.get_or_insert_with(Default::default).agent = "neo".into();
    app.hide_neo_session("root");
    app.composer.selection.model = "mock/model".into();
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as u64;
    let old = Some(now - 1);
    let queue = |count, started_at| M::QueueUpdate { session_id: "root".into(), count, started_at, preview: None };
    let running = || M::CatalogActivity { session_id: "root".into(), activity: "running".into(), neo_completed: false };
    app.apply_agent(queue(0, old));
    app.apply_agent(running());
    app.apply_agent(M::CatalogFamily { session_id: "root".into(), snapshot: json!({
        "rootSessionId":"root", "familyRevision":1, "branches":[
            {"sessionId":"child", "parentSessionId":"root", "status":"running", "title":"Child", "agent":"explore"}
        ]
    }) });
    if matches!(turn, Turn::WaitingWithoutPreview | Turn::LateEmpty) { app.apply_agent(queue(1, old)); }
    let late = |app: &mut App| {
        app.apply_agent(M::StreamingState { session_id: "root".into(), state: StreamingState::Working, label: None });
        app.apply_agent(running());
        app.apply_agent(M::ThreadList {
            threads: vec![serde_json::from_value(json!({
                "session_id":"root", "title":"Neo", "agent":"neo", "catalog_activity":"running"
            })).unwrap()], requested_cursor: None, next_cursor: None,
        });
        app.apply_agent(queue(1, old));
    };
    if turn != Turn::Busy {
        app.apply_agent(M::SessionIdle { session_id: "root".into() });
        if turn == Turn::EmptyThenReplay { app.apply_agent(queue(0, None)); }
        late(&mut app);
        assert!(!app.session_live("root"));
        assert!(app.session_live("child"));
    }
    if turn == Turn::LateEmpty {
        app.apply_agent(queue(0, old));
        late(&mut app);
    }

    let mut rt = rune::Runtime::new(app, crate::shells::chat_first::root, size, rune::Env::default());
    rt.poll = Some(|app, clock, tx| {
        let changed = app.poll_mobile_outbox(tx, std::time::Instant::now()) | app.conversations_keep_scroll(tx);
        let (wait, anim) = app.poll_chat_animation(clock);
        if let Some(wait) = wait { tx.wake_after(wait); }
        changed || anim
    });
    let frames = |rt: &mut rune::Runtime<App>, n| {
        for _ in 0..n { rt.frame(1. / 60.); }
    };
    frames(&mut rt, 24);
    requests();
    rt.update(|app, _| {
        app.tabs[app.active].draft.paste("follow up");
        app.submit();
    });
    let prompt = rt.state.sessions["root"].pending_prompts.values().next().unwrap().clone();
    assert_eq!(prompt.text, "follow up");
    let id = prompt.id.clone();
    let key = format!("msg:{id}");
    let rows = |app: &App| app.sessions["root"].messages.iter().filter(|m| m.id == id).count();
    let sends = || requests().into_iter().filter_map(|(_, request)| {
        assert!(request.get("CancelInflight").is_none());
        request.get("SubmitPrompt").cloned()
    }).collect::<Vec<_>>();
    let event = |action: &str, count| M::SessionEvent {
        session_id: "root".into(), kind: "session.queue.updated".into(),
        properties: json!({"action":action, "queue":{"count":count}, "request":{"messageId":id}}),
    };
    let echo = || M::MessageUpdated { session_id: "root".into(), message: prompt.clone(), parent_message_id: None };
    let before = rows(&rt.state);
    frames(&mut rt, 1);
    let first = rt.find(&key).is_some();
    frames(&mut rt, 20);
    let sent = sends();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0]["message_id"], id);
    match turn {
        Turn::Busy => {
            assert_eq!(before, 0);
            rt.update(|app, _| { app.apply_agent(event("enqueue", 1)); });
            frames(&mut rt, 12);
            assert!(rt.find("activity-queued").is_some());
            assert_eq!(rows(&rt.state), 0);
            rt.update(|app, _| { app.apply_agent(event("dequeue", 0)); });
        }
        Turn::WaitingWithoutPreview => {
            assert_eq!(before, 0);
            assert_eq!(rt.state.sessions["root"].queued_prompts, 1);
            assert!(rt.presented("activity-queued").is_some());
            assert!(rt.presented("neo-typing").is_none());
            assert!(rt.find(&key).is_none());
            rt.update(|app, _| {
                app.apply_agent(event("enqueue", 1));
                app.apply_agent(M::SessionIdle { session_id: "root".into() });
                // An old run's final count must not erase a pending local send.
                app.apply_agent(queue(0, old));
            });
            frames(&mut rt, 1);
            assert_eq!(rows(&rt.state), 0);
            assert!(rt.presented("activity-queued").is_some());
            rt.update(|app, _| { app.apply_agent(event("dequeue", 0)); });
        }
        _ => {
            assert_eq!(before, 1);
            assert!(first && rt.presented(&key).is_some());
            assert!(rt.presented("neo-typing").is_some());
            assert!(rt.find("activity-queued").is_none());
        }
    }
    rt.update(|app, _| {
        if paired {
            app.apply_agent(M::MobilePromptReceipt {
                session_id: "root".into(), message_id: id.clone(), accepted: true, retryable: false, error: None,
            });
        }
        app.apply_agent(echo());
        app.apply_agent(echo());
        app.apply_agent(queue(0, Some(now)));
        late(app);
    });
    frames(&mut rt, 20);
    assert_eq!(rows(&rt.state), 1);
    assert!(rt.presented(&key).is_some());
    assert!(rt.state.session_live("root"));
    assert!(sends().is_empty());
    assert_eq!(rt.state.sessions["root"].queued_prompts, 0);
}