use super::{App, chat_runtime};
use crate::daemon::{Inbound, Inbox};
use neoism_protocol::agent::{AgentClientMessage as Write, AgentServerMessage as Event};
use rune::Runtime;

fn settle(rt: &mut Runtime<App>) {
    for _ in 0..15 { rt.frame(0.016); }
}

fn click(rt: &mut Runtime<App>, key: &str) {
    let (x, y) = rt.find(key).unwrap_or_else(|| panic!("missing {key}"));
    rt.pointer_move(x, y);
    rt.pointer_down(x, y);
    rt.frame(0.016);
    rt.pointer_up(x, y);
    settle(rt);
}

fn exercise(governor: bool) {
    let office = if governor { "governor" } else { "minister" };
    let mut app = App::new_surface("/projects/studio".into());
    let parked = Inbox::default();
    app.inbox = Some(parked.clone());
    app.new_workspace();
    let foreground = Inbox::default();
    app.inbox = Some(foreground.clone());
    super::super::launch::minister_chat(&mut app, false);
    if governor { app.catalog.cabinet.governors = std::mem::take(&mut app.catalog.cabinet.items); }
    let owner = app.active_tab().id;
    let mut rt = chat_runtime(app, (1280., 900.));
    let mut capture = super::cabinet_renderer();
    settle(&mut rt);
    click(&mut rt, "minister-profile");
    let mut catalog = rt.state.catalog.cabinet.clone();
    let mut count = 0;
    let mut confirm = |rt: &mut Runtime<App>, stage: &str| {
        let writes = rt.state.agent_sent.borrow().iter().filter_map(|raw| match serde_json::from_str(raw).ok()? {
            Write::SetGovernor { session_id, directory, governor: Some(m) } if governor => Some((session_id,directory,m)),
            Write::SetMinister { session_id, directory, minister: Some(m) } if !governor => Some((session_id,directory,m)),
            _ => None,
        }).collect::<Vec<_>>();
        count += 1;
        assert_eq!(writes.len(), count, "{office} {stage}");
        let (id, dir, profile) = writes.last().unwrap();
        let entry = if governor { &mut catalog.governors[0] } else { &mut catalog.items[0] };
        assert_eq!((&entry.session_id, &entry.directory), (id, dir));
        assert_ne!(entry.minister, *profile);
        entry.minister = profile.clone();
        // The header shrinks when the customization sheet opens. Measure within the scroller.
        let offset = |rt: &Runtime<App>| rt.presented("minister-name").unwrap().0[1]
            - rt.presented("neo-look").unwrap().0[1];
        let before = offset(rt);
        let selection = |rt: &Runtime<App>| {
            let d = rt.state.minister_studio().unwrap();
            (d.name.focused, d.name.anchor, d.name.focus, d.responsibility.focused)
        };
        let focused = selection(rt);
        // The other connection's cabinet.changed GET can even beat the POST reply.
        let mut deliveries = [("reply", &foreground), ("parked", &parked), ("echo", &foreground)];
        if stage == "avatar" { deliveries.swap(0, 1); }
        for (source, inbox) in deliveries {
            let bytes = serde_json::to_vec(&Event::Cabinet(catalog.clone())).unwrap();
            inbox.lock().unwrap().push_back(Inbound::Agent(Box::new(serde_json::from_slice(&bytes).unwrap())));
            rt.update(|a,_| { a.drain_budgeted(std::time::Instant::now(), 1); });
            settle(rt);
            if source != "echo" { capture(rt, &format!("{office}-{stage}-{source}.png")); }
            assert_eq!(rt.state.active_tab().id, owner);
            assert!(rt.find("minister-name").is_some(), "{office} closed after {stage} {source}");
            assert_eq!(selection(rt), focused);
            assert!((offset(rt) - before).abs() < 1., "{stage} {source}: {before} -> {}", offset(rt));
        }
        assert_eq!(rt.state.cabinet_profile(id), Some(profile));
    };
    click(&mut rt, "minister-responsibility");
    rt.key(rune::Key::Text(" later".into()).into());
    settle(&mut rt);
    let draft = rt.state.minister_studio().unwrap().responsibility.text.clone();
    for artwork in [governor, !governor] {
        if artwork {
            rt.update(|_,tx| tx.scroll_to_instant("neo-look", 0., 32.));
            settle(&mut rt);
            click(&mut rt, "neo-option-Cloud");
            confirm(&mut rt, "avatar");
            click(&mut rt, "neo-style-Smooth");
            confirm(&mut rt, "style");
            click(&mut rt, "neo-done");
            rt.update(|_,tx| tx.scroll_to_instant("neo-look", 0., 0.));
            settle(&mut rt);
        } else {
            click(&mut rt, "minister-name");
            rt.key(rune::Key::Text(" X".into()).into());
            settle(&mut rt);
            click(&mut rt, "minister-name-save");
            confirm(&mut rt, "name");
        }
    }
    assert_eq!(rt.state.minister_studio().unwrap().responsibility.text, draft);
    click(&mut rt, "minister-responsibility-save");
    confirm(&mut rt, "description");
    click(&mut rt, "minister-name");
    rt.key(rune::Key::Text(" Y".into()).into());
    rt.key(rune::Key::Enter.into());
    settle(&mut rt);
    confirm(&mut rt, "enter");
    click(&mut rt, "neo-close");
    assert!(rt.state.minister_draft.is_none());
}

#[test]
fn minister_broadcast() { exercise(false); }

#[test]
fn governor_broadcast() { exercise(true); }