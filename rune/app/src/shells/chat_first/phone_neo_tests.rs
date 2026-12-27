use super::{App, chat_runtime};
use crate::daemon::{Daemon, Target};
use neoism_protocol::agent::{AgentServerMessage as M, ContentKind};

fn phone(w: f32, h: f32) -> (rune::Runtime<App>, impl Fn() -> Vec<(crate::daemon::Family, serde_json::Value)>) {
    let mut app = App::new_surface(String::new());
    app.window = [w,h];
    app.ty.size = 17.0;
    app.chat_chrome.chat_width_percent = None;
    app.images = Some(rune::ImageCache::new(std::sync::Arc::new(|| {})));
    app.pal = crate::ui::theme::palette("neoism_dark");
    app.reload_wallpaper_from(Some(serde_json::json!({})));
    let endpoint = "wss://fixture.invalid/mobile-device/session#test".to_string();
    let auth_token = Some("fixture".to_string());
    let (daemon, requests) = Daemon::capture_requests();
    daemon.retarget(Target { url:endpoint.clone(), auth_token:auth_token.clone(), ..Default::default() });
    app.server.link.current = Some(crate::servers::Selection { endpoint, auth_token, ..Default::default() });
    app.daemon = Some(daemon);
    app.connection = crate::app::Connection::Connected;
    app.workspace_ready = true;
    app.apply_agent(M::MobilePromptReady);
    app.set_focused_view(true);
    let mut rt = chat_runtime(app, (w,h));
    rt.poll=Some(|a,clock,tx| {
        let changed = a.poll_mobile_outbox(tx,std::time::Instant::now()) | a.conversations_keep_scroll(tx);
        let (wait,animation)=a.poll_chat_animation(clock);
        if let Some(delay)=wait { tx.wake_after(delay); }
        if a.running_tools() { a.tools.spinner.tick(clock,a.ty.scale()); }
        changed || animation
    });
    for _ in 0..15 { rt.frame(1./60.); }
    (rt, requests)
}

#[test]
fn splash_touch_and_empty_neo() {
    // Both targets' geometry and the welcome portrait at every size; tap settings
    // once compact and once full-height, covering both widths.
    for (w,h,tap_settings) in [(320.,568.,false),(390.,844.,true),(320.,310.,true),(390.,470.,false)] {
        for settings in [false,true] {
            if settings && !tap_settings { continue; }
            let (mut rt, requests) = phone(w,h);
            let left = rt.presented("switch-to-neo").unwrap().0;
            let right = rt.presented("splash-settings").unwrap().0;
            let input = rt.presented("agent-composer-shell").unwrap().0;
            assert!(left[3] >= 44. && right[3] >= 44. && left[0]+left[2] <= right[0] && left[1] == right[1]
                && left[1]>=input[1]+input[3] && right[1]+right[3] <= h && right[0]+right[2] <= w,
                "{w}x{h}: {input:?} {left:?} {right:?}");
            let (x,y) = rt.find(if settings {"splash-settings"} else {"switch-to-neo"}).unwrap();
            rt.touch(1,rune::TouchPhase::Started,x,y,1.0);
            rt.touch(1,rune::TouchPhase::Ended,x,y,1.04);
            rt.update(|a,tx| { a.poll_neo(tx); });
            rt.frame(1./60.);
            if settings { assert!(rt.state.settings.is_some()); continue; }
            let request_id = requests().iter().find_map(|(_,m)| m["OpenNeo"]["request_id"].as_u64()).unwrap();
            rt.update(|a,_| { a.apply_agent(M::NeoOpened {request_id,session_id:Some("neo".into())}); });
            rt.frame(1./60.);
            assert!(rt.state.is_neo() && rt.find("neo-welcome").is_none());
            rt.update(|a,_| { a.apply_agent(M::HistoryChunk {session_id:"neo".into(),messages:vec![],next_cursor:None}); });
            for _ in 0..40 { rt.frame(1./60.); }
            let portrait = rt.presented("neo-welcome-avatar").unwrap().0;
            assert!(portrait[1]>0. && portrait[1]+portrait[3]<rt.presented("agent-composer-overlay").unwrap().0[1]);
        }
    }
}

#[test]
fn desktop_turn_on_paired_phone() {
    use crate::daemon::Inbound;
    use neoism_protocol::agent::{AgentRuntimeSnapshot, ExecutionActivity, HistoryMessage, StreamingState};
    use std::time::{Instant, Duration};
    let sid = || "personal".to_string();
    let row = |id: &str, kind: &str, text: &str| -> HistoryMessage {
        serde_json::from_value(serde_json::json!({"id":id,"kind":kind,"role":if kind=="User" {"User"} else {"Assistant"},"text":text})).unwrap()
    };
    let snapshot = || M::RuntimeSnapshot {session_id:sid(),snapshot:AgentRuntimeSnapshot {
        execution:Some(ExecutionActivity {root_session_id:sid(),root_message_id:"desktop".into(),execution_id:"run".into(),
            session_activities:[(sid(),Default::default())].into(),..Default::default()}),..Default::default()
    }};
    let history = |messages| M::HistoryChunk {session_id:sid(),messages,next_cursor:None};
    let update = |message| M::MessageUpdated {session_id:sid(),message,parent_message_id:None};
    let delta = |text: &str| M::ContentDelta {session_id:sid(),message_id:"reply".into(),text:text.into(),kind:ContentKind::Text,parent_message_id:None};
    let send = |a: &mut App, m| { a.apply_inbound(Inbound::Agent(Box::new(m))); };
    let mut failures = Vec::new();
    for mode in ["open", "cold", "tool", "text", "resume"] {
        let (mut rt, requests) = phone(390.,844.);
        rt.update(|a,tx| {a.open_neo(); a.poll_neo(tx);});
        let request_id = requests().iter().find_map(|(_,m)| m["OpenNeo"]["request_id"].as_u64()).unwrap();
        rt.update(|a,_| send(a, M::NeoOpened {request_id,session_id:Some(sid())}));
        let mut page: Vec<_> = (0..32).map(|i| row(&format!("old{i}"),"Assistant","Previous conversation.")).collect();
        if matches!(mode,"open"|"resume") {
            rt.update(|a,_| send(a,history(page.clone())));
            for _ in 0..15 {rt.frame(1./60.);}
        }
        page.push(row("desktop","User","Where should I walk?"));
        let mut expected = if mode=="text" {"Start from the bridge beside the canal. ".repeat(4)} else {String::new()};
        if mode=="tool" {
            let mut tool = row("work","Tool","");
            tool.tool="read".into(); tool.status="running".into(); tool.title="Read guide".into();
            page.push(tool);
        }
        page.push(row("reply","Assistant",&expected));
        if mode=="text" {
            rt.update(|a,_| send(a,delta("beside the canal. ")));
            rt.frame(1./60.);
            if rt.find("msg:reply").is_some() { failures.push((mode,"fragment before history")); }
        }
        rt.update(|a,_| {
            if mode=="open" {
                send(a,update(page[32].clone()));
                send(a,M::StreamingState {session_id:sid(),state:StreamingState::Thinking,label:None});
                send(a,update(page.last().unwrap().clone()));
            } else {
                if mode=="resume" {
                    a.apply_inbound(Inbound::Disconnected("lost".into()));
                    a.apply_inbound(Inbound::Connected {again:true});
                }
                if mode!="tool" {send(a,snapshot());}
                send(a,history(page.clone()));
                if mode=="tool" {
                    for case in ["child", "finished", "previous"] {
                        let mut m = snapshot();
                        let M::RuntimeSnapshot {snapshot, ..} = &mut m else { unreachable!() };
                        let run = snapshot.execution.as_mut().unwrap();
                        match case {
                            "child" => { run.active_segments.insert("child-segment".into(), 1); }
                            "finished" => run.finished = true,
                            _ => run.root_message_id = "previous".into(),
                        }
                        send(a, m);
                        assert!(!a.sessions["personal"].streaming, "{case}");
                    }
                    send(a,snapshot());
                }
            }
        });
        rt.frame(1./60.);
        if mode=="resume" {
            assert!(rt.find("neo-typing").is_none());
            rt.update(|a,_| {a.apply_inbound(Inbound::PairedRecovered);});
        }
        let clock = Instant::now();
        for frame in 0..80 {
            let now = clock+Duration::from_millis(frame*16);
            if frame>=20 {
                let chunk = if frame%2==0 {"walk "} else {"slowly. "};
                expected.push_str(chunk);
                rt.update(|a,_| {
                    if frame==20 && mode=="tool" {let mut tool=page[33].clone(); tool.status="completed".into(); send(a,update(tool));}
                    send(a,delta(chunk));
                    if frame==35 {send(a,history(page.clone()));}
                    if mode=="text" && frame==45 {send(a,update(page.last().unwrap().clone()));}
                });
                if frame==21 && !rt.state.stream_pace.due(now).0 {failures.push((mode,"late append"));}
                rt.state.stream_pace.ran(now);
            }
            rt.frame(1./60.);
            let dots = rt.presented("neo-dot-1").is_some_and(|(r,alpha)| alpha>0.95 && r[1]>0. && r[1]<rt.presented("agent-composer-overlay").unwrap().0[1]);
            if frame==15 && dots!=expected.is_empty() {failures.push((mode,"waiting dots"));}
            if !expected.is_empty() {
                assert!(!dots,"{mode} {frame}");
                let mut rows=rt.state.sessions["personal"].messages.iter().filter(|m| m.id=="reply");
                assert_eq!(rows.next().unwrap().text, expected, "{mode} {frame}");
                assert!(rows.next().is_none());
                assert!(rt.find("msg:reply").is_some(),"{mode} {frame}");
            }
        }
        rt.update(|a,_| {send(a,M::SessionIdle {session_id:sid()}); send(a,snapshot());});
        rt.frame(1./60.);
        assert!(!rt.state.sessions["personal"].streaming);
    }
    assert!(failures.is_empty(),"{failures:?}");
}

#[test]
fn paired_reconnect_between_receipt_and_running() {
    use crate::daemon::Inbound;
    use neoism_protocol::agent::{AgentRuntimeSnapshot, ExecutionActivity};
    let (mut rt, _) = phone(390.,844.);
    rt.update(|a,_| {
        a.load_fixture("personal", "Neo", "[]");
        a.sessions.get_mut("personal").unwrap().selection.get_or_insert_with(Default::default).agent="neo".into();
        a.submit_prompt("personal", "Testing".into());
    });
    rt.frame(1./60.);
    assert!(rt.find("neo-typing").is_some());
    rt.update(|a,_| {
        let message_id=a.sessions["personal"].messages[0].id.clone();
        a.apply_agent(M::MobilePromptReceipt {session_id:"personal".into(),message_id,accepted:true,retryable:false,error:None});
        a.apply_inbound(Inbound::Disconnected("lost".into()));
    });
    rt.frame(1./60.);
    assert!(rt.find("neo-typing").is_none());
    for _ in 0..2 {
        rt.update(|a,_| {a.apply_inbound(Inbound::Connected {again:true});});
        rt.frame(1./60.);
        assert!(rt.find("neo-typing").is_none());
        rt.update(|a,_| {a.apply_inbound(Inbound::Disconnected("lost".into()));});
    }
    rt.update(|a,_| {
        a.apply_inbound(Inbound::Connected {again:true});
        a.apply_agent(M::RuntimeSnapshot {session_id:"personal".into(),snapshot:AgentRuntimeSnapshot {
            execution:Some(ExecutionActivity {root_session_id:"personal".into(),..Default::default()}),..Default::default()
        }});
    });
    rt.frame(1./60.);
    assert!(rt.find("neo-typing").is_none());
    rt.update(|a,_| {a.apply_inbound(Inbound::PairedRecovered);});
    rt.frame(1./60.);
    assert!(rt.find("neo-typing").is_some(),"fresh root execution and verified socket");
    rt.update(|a,_| {a.apply_agent(M::SessionIdle {session_id:"personal".into()});});
    rt.frame(1./60.);
    assert!(rt.find("neo-typing").is_none());
}

#[test]
fn testing_after_pending_send_in_returning_neo() {
    for rejected in [false,true] {
        let (mut rt, requests) = phone(390.,844.);
        let sid = || "personal".to_string();
        rt.update(|a,_| {
            let rows:Vec<_>=(0..80).map(|i|serde_json::json!({"id":format!("old{i}"),"kind":"Assistant","role":"Assistant","text":"Earlier answer"})).collect();
            a.load_fixture("personal","Neo",&serde_json::to_string(&rows).unwrap());
            a.sessions.get_mut("personal").unwrap().selection.get_or_insert_with(Default::default).agent="neo".into();
            a.hide_neo_session("personal");
            a.composer.selection.model="mock/model".into();
        });
        for _ in 0..30 {rt.frame(1./60.);}
        let receipt=|id:String,accepted| M::MobilePromptReceipt {session_id:sid(),message_id:id,accepted,retryable:false,error:None};
        rt.update(|a,_|{a.tabs[a.active].draft.paste("Earlier");a.submit();});
        rt.frame(1./60.);
        let first=rt.state.sessions["personal"].messages.last().unwrap().id.clone();
        assert!(rt.find("neo-typing").is_some());
        if rejected {
            rt.update(|a,_|{a.apply_agent(receipt(first.clone(),false));});
            rt.frame(1./60.);
            assert!(rt.find("neo-typing").is_none());
        }
        requests();
        rt.update(|a,_|{a.tabs[a.active].draft.paste("Testing");a.submit();});
        rt.frame(1./60.);
        let second=rt.state.sessions["personal"].messages.last().unwrap().id.clone();
        let dispatched = |events:Vec<(crate::daemon::Family,serde_json::Value)>| events.iter().any(|(f,_)| *f==crate::daemon::Family::MobilePrompt);
        if !dispatched(requests()) {
            assert_eq!(rt.find("neo-typing").is_some(), !rejected,"pending first request, rejected={rejected}");
            rt.update(|a,_|{a.apply_agent(receipt(first,true));});
            rt.frame(1./60.);
            assert!(dispatched(requests()));
        }
        for i in 0..20 {
            if i==4 {rt.update(|a,_|{a.apply_agent(receipt(second.clone(),true));});}
            rt.frame(1./60.);
            let (dot,alpha)=rt.presented("neo-dot-1").unwrap();
            let card=rt.presented("agent-composer-overlay").unwrap().0;
            assert!(alpha>0.95 && dot[1]+dot[3]<card[1] && dot[1]>card[1]-80.,"{dot:?} {card:?}");
        }
        rt.update(|a,_| {a.apply_agent(M::ContentDelta {session_id:sid(),message_id:"short".into(),text:"Hello!".into(),kind:ContentKind::Text,parent_message_id:None});});
        rt.frame(1./60.);
        assert!(rt.find("neo-typing").is_none() && rt.find("msg:short").is_some());
    }
}

#[test]
fn paired_neo_answer_handoff() {
    use neoism_protocol::agent::StreamingState;
    for research in [false, true] {
        let (mut rt, _) = phone(390.,844.);
        rt.update(|a,_| {
            a.load_fixture("neo", "Neo", r#"[{"id":"old","kind":"User","role":"User","text":"Which city?"},{"id":"previous","kind":"Assistant","role":"Assistant","text":"Kyoto."}]"#);
            a.sessions.get_mut("neo").unwrap().selection.get_or_insert_with(Default::default).agent="neo".into();
            a.hide_neo_session("neo");
            a.composer.selection.model="mock/model".into();
            a.tabs[a.active].draft.focused=false;
        });
        let sid = || "neo".to_string();
        let delta = |id: &str, text: &str| M::ContentDelta {session_id:sid(),message_id:id.into(),text:text.into(),kind:ContentKind::Text,parent_message_id:None};
        let tool = |status: &str| M::MessageUpdated {session_id:sid(),parent_message_id:None,message:serde_json::from_value(serde_json::json!({
            "id":"research","kind":"Tool","role":"Assistant","tool":"read","title":"Check the walking guide","status":status
        })).unwrap()};
        let mut chunks = "**A quiet walk in Kyoto**\n\nStart at the stone bridge beside the temple. Walk south along the canal, past the little tea houses.\n\n**Stop for tea**\n\nThe garden at the end of the lane is a lovely spot to watch the light change.".as_bytes().chunks(5);
        let mut prompt = String::new();
        for frame in 0..330 {
            rt.update(|a,tx| {
                match frame {
                    25 => {
                        a.tabs[a.active].draft.paste("Plan a quiet afternoon walk"); a.submit();
                        prompt = a.sessions["neo"].messages.last().unwrap().id.clone();
                    }
                    39 if !research => {a.apply_agent(delta("hidden", "Subagent finished."));}
                    44 => {
                        let messages=a.sessions["neo"].messages[..2].to_vec();
                        a.apply_agent(M::HistoryChunk{session_id:sid(),messages,next_cursor:None});
                    }
                    53 => {a.apply_agent(M::MobilePromptReceipt {session_id:sid(),message_id:prompt.clone(),accepted:true,retryable:false,error:None});}
                    60 => {a.apply_agent(M::CatalogActivity{session_id:sid(),activity:"running".into(),neo_completed:false});}
                    65 if research => {a.apply_agent(delta("note","I’ll check the walking guide."));}
                    90 if research => {a.apply_agent(M::StreamingState{session_id:sid(),state:StreamingState::Thinking,label:None});}
                    105 if research => {a.apply_agent(tool("running"));}
                    126 if research => {a.apply_agent(tool("completed"));}
                    135 => {a.apply_agent(delta("answer","\n"));}
                    183 => {
                        let mut messages=a.sessions["neo"].messages.clone();
                        messages.last_mut().unwrap().text.clear();
                        a.apply_agent(M::HistoryChunk{session_id:sid(),messages,next_cursor:None});
                    }
                    300 => {a.apply_agent(M::SessionIdle{session_id:sid()});}
                    _ => {}
                }
                if frame>=150 && frame%3==0 && let Some(bytes)=chunks.next() {
                    a.apply_agent(delta("answer",std::str::from_utf8(bytes).unwrap()));
                }
                a.turn_tick(tx); a.place_conversations(tx);
            });
            rt.frame(1./60.);
            let expected = (25..150).contains(&frame) && !(research && (65..90).contains(&frame));
            let shown = rt.presented("neo-dot-1").is_some_and(|(_,alpha)| alpha>0.95);
            assert_eq!(shown, expected, "research={research}, frame={frame}");
            if frame>=150 { assert!(rt.find("msg:answer").is_some()); }
        }
    }
}

#[test]
fn first_frame_through_work_and_promotion() {
    for (w,h) in [(320.,568.),(390.,844.)] {
        let (mut rt,requests) = phone(w,h);
        rt.update(|a,_| {
            a.load_fixture("neo", "Neo", "[]");
            a.sessions.get_mut("neo").unwrap().selection.get_or_insert_with(Default::default).agent="neo".into();
            a.hide_neo_session("neo");
            a.composer.selection.model="mock/model".into();
            a.tabs[a.active].draft.focused=false;
        });
        for _ in 0..20 {rt.frame(1./60.);}
        let mut first=String::new();
        let mut second=String::new();
        let mut dot_y=Vec::new();
        let mut card_y=Vec::new();
        let mut opacities=Vec::new();
        let receipt=|id:&str| M::MobilePromptReceipt {session_id:"neo".into(),message_id:id.into(),accepted:true,retryable:false,error:None};
        let reply="Start at the little stone bridge near the temple. Follow the canal until you reach the trees.\n\nStop for tea here.\n\nThen follow the path to the garden.";
        let mut chunks=reply.as_bytes().chunks(3);
        for frame in 0..420 {
            rt.update(|a,tx| {
                match frame {
                    20 => {a.tabs[a.active].draft.paste("Plan a walk in Kyoto");a.submit();first=a.sessions["neo"].messages[0].id.clone();}
                    64 => {a.apply_agent(receipt(&first));}
                    88 if w>320. => {a.apply_agent(M::CatalogActivity{session_id:"neo".into(),activity:"running".into(),neo_completed:false});}
                    132 if w==320. => {a.apply_agent(M::CatalogActivity{session_id:"neo".into(),activity:"running".into(),neo_completed:false});}
                    95 | 187 => {a.apply_agent(M::MessageUpdated {session_id:"neo".into(),parent_message_id:None,message:serde_json::from_value(serde_json::json!({"id":"step","kind":"Tool","role":"Assistant","tool":"read","title":"Check the walking guide","status":if frame==95 {"running"} else {"completed"}})).unwrap()});}
                    127 => {a.apply_agent(M::ContentDelta{session_id:"neo".into(),message_id:"note".into(),text:"I’m checking the route.".into(),kind:ContentKind::Text,parent_message_id:None});}
                    137 => {a.apply_agent(M::StreamingState{session_id:"neo".into(),state:neoism_protocol::agent::StreamingState::Working,label:None});}
                    153 => {
                        let follow_up = "Add a tea stop";
                        a.tabs[a.active].draft.paste(follow_up);
                        a.submit();
                        second = a.sessions["neo"].pending_prompts.values()
                            .find(|prompt| prompt.text == follow_up).unwrap().id.clone();
                        assert_ne!(second, first);
                    }
                    155 | 209 => {
                        a.apply_agent(receipt(&second));
                        a.apply_agent(M::SessionEvent{session_id:"neo".into(),kind:"session.queue.updated".into(),properties:serde_json::json!({"action":if frame==155 {"enqueue"} else {"dequeue"},"messageID":second,"queue":{"count":if frame==155 {1} else {0}}})});
                    }
                    213 | 225 => {let message=a.sessions["neo"].messages.iter().find(|m|m.id==second).unwrap().clone();a.apply_agent(M::MessageUpdated{session_id:"neo".into(),message,parent_message_id:None});}
                    380 => {a.apply_agent(M::SessionIdle{session_id:"neo".into()});}
                    _ => {}
                }
                if frame>=228 && frame%3==0 && let Some(chunk)=chunks.next() {
                    a.apply_agent(M::ContentDelta{session_id:"neo".into(),message_id:"answer".into(),text:String::from_utf8(chunk.to_vec()).unwrap(),kind:ContentKind::Text,parent_message_id:None});
                }
                a.turn_tick(tx);a.place_conversations(tx);
            });
            rt.frame(1./60.);
            if frame<20 {continue;}
            if frame==20 {assert!(requests().iter().any(|(f,_)| *f == crate::daemon::Family::MobilePrompt));}
            assert!(rt.find("neo-welcome").is_none());
            let card=rt.presented("agent-composer-overlay").unwrap().0[1];
            card_y.push(card);
            assert_eq!(rt.find("activity-queued").is_some(), (155..209).contains(&frame), "{w} frame {frame}");
            if frame == 180 {
                let dots = rt.presented("neo-typing").unwrap().0;
                let queue = rt.presented("activity-queued").unwrap().0;
                assert!((queue[1] - dots[1] - dots[3]).abs() < 1.0 && queue[1] + queue[3] <= card);
            }
            if (127..137).contains(&frame) || frame>=228 {
                assert!(rt.find("neo-typing").is_none(), "duplicate dots at {frame}");
            } else if (20..228).contains(&frame) {
                let (dot,alpha)=rt.presented("neo-dot-1").unwrap_or_else(||panic!("{w} missing dots at {frame}"));
                assert!(alpha>0.95 && dot[1]<card && card-dot[1]<80.,"{w} {frame} {dot:?} {alpha} {card}");
                dot_y.push(dot[1]);
                if (140..185).contains(&frame) {assert!(rt.find("work-line").is_some(),"{frame}");}
            }
            if (153..209).contains(&frame) {assert!(rt.find(&format!("msg:{second}")).is_none());}
            if (209..228).contains(&frame) {opacities.push(rt.presented(&format!("msg:{second}")).unwrap().1);}
            if frame>=380 {assert!(rt.find("neo-typing").is_none());}
        }
        assert!(card_y.iter().all(|y|(*y-card_y[0]).abs()<0.5));
        assert!(dot_y.windows(2).any(|pair|pair[0]!=pair[1]));
        assert!(opacities[0]<opacities[4] && opacities.windows(2).all(|p|p[0]<=p[1]) && opacities[12]==1.0,"{opacities:?}");
    }
}