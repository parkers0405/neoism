use super::*;
use rune::Key;

type Rt = rune::Runtime<App>;

fn desktop() -> Rt {
    let mut app = App::new_surface("/test".into());
    fixture(&mut app);
    open_history(&mut app);
    app.mobile_pairing.local_name = Some("Test computer".into());
    app.chat_chrome.show_skills = true;
    app.chat_chrome.show_automations = true;
    let mut rt = chat_runtime(app, (1280.0, 900.0));
    rt.on_key = Some(super::super::navigation::on_key);
    rt.poll = Some(|a, _, tx| {
        a.conversation_follow(tx);
        let changed = a.sync_field_focus();
        a.cursor.tick(a.cursor_target(), std::time::Instant::now());
        a.cursor.place(a.cursor_clip()) || changed
    });
    settle(&mut rt);
    rt
}

fn settle(rt: &mut Rt) { for _ in 0..40 { rt.frame(0.016); } }

fn capture(rt: &mut Rt, name: &str) {
    rt.update(|a, _| a.cursor.trail.snap());
    for _ in 0..3 { rt.frame(0.016); }
    let actual = rect(rt, "window-cursor");
    let target = rt.state.cursor_target().unwrap();
    assert!((actual[1] - target[1]).abs() < 1.0, "{actual:?} vs {target:?}");
    cabinet_renderer()(rt, name);
}

fn rect(rt: &Rt, key: &str) -> [f32; 4] {
    rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).unwrap_or_else(|| panic!("missing {key}")).rect
}

fn focused(rt: &Rt, key: &str) {
    let [_, y, _, h] = rect(rt, key);
    let cursor = rt.state.cursor_target().unwrap_or_else(|| panic!("no cursor for {key}"));
    assert!((y..y+h).contains(&(cursor[1] + cursor[3]/2.0)), "{key} at {y} vs {cursor:?}");
}

#[test]
fn walk_sidebar() {
    let mut rt = desktop();
    let tab = rt.state.active_tab().id;
    rt.key(rune::KeyEvent { key: Key::Left, mods: rune::Mods { alt: true, ..Default::default() } });
    rt.key(Key::Home.into());
    let order = ["open-neo", "sidebar-automations", "sidebar-skills", "new-chat", "add-project", "project-directory", "conversation-search", "mobile-systems"];
    for (i, key) in order.iter().enumerate() {
        rt.key(if i % 2 == 0 { Key::Up } else { Key::Text("k".into()) }.into());
        settle(&mut rt);
        focused(&rt, key);
        if i == 0 { capture(&mut rt, "sidebar-neo.png"); }
    }
    rt.key(Key::Enter.into());
    settle(&mut rt);
    focused(&rt, "device-local");
    rt.key(Key::Escape.into());
    settle(&mut rt);
    focused(&rt, "mobile-systems");
    for key in order.iter().rev().skip(1) {
        rt.key(Key::Text("j".into()).into());
        settle(&mut rt);
        focused(&rt, key);
    }
    rt.key(Key::Down.into());
    settle(&mut rt);
    assert_eq!(rt.state.conv_header, None);
    assert_eq!(rt.state.conv_selected, 0);
    assert_eq!(rt.state.active_tab().id, tab);
}

#[test]
fn mouse_open_keyboard_accept() {
    let mut rt = desktop();
    click_selector(&mut rt);
    capture(&mut rt, "sidebar-pointer.png");
    rt.key(Key::Down.into());
    settle(&mut rt);
    focused(&rt, "mobile-pair-another");
    rt.key(Key::Enter.into());
    settle(&mut rt);
    assert!(rt.state.mobile_pairing.adding, "Down Enter should open Pair");
}

fn click(rt: &mut Rt, key: &str) {
    let [x,y,w,h] = rect(rt, key);
    let (x,y) = (x+w/2.0,y+h/2.0);
    rt.pointer_move(x,y);
    rt.pointer_down(x,y);
    rt.pointer_up(x,y);
    settle(rt);
}

fn click_selector(rt: &mut Rt) {
    click(rt, "mobile-systems");
    assert!(rt.state.mobile_pairing.devices);
}

#[test]
fn pointer_picker_preserves_keyboard_target() {
    let mut rt = desktop();
    rt.update(|a, _| a.chat_chrome.workspace_tabs = false);
    rt.key(Key::Text("draft".into()).into());
    rt.key(Key::Left.into());
    settle(&mut rt);
    let before = (rt.state.cursor_target(), rt.state.cursor_clip());
    for key in ["mobile-systems", "device-local", "mobile-devices-scrim"] {
        click_selector(&mut rt);
        if key == "mobile-systems" { capture(&mut rt, "sidebar-draft.png"); }
        assert_eq!(rt.state.focus, crate::app::Focus::Content);
        assert_eq!(rt.state.conv_header, None);
        assert_eq!((rt.state.cursor_target(), rt.state.cursor_clip()), before);
        click(&mut rt, key);
        assert!(!rt.state.mobile_pairing.devices);
        assert_eq!(rt.state.focus, crate::app::Focus::Content);
        assert_eq!(rt.state.conv_header, None);
        assert_eq!((rt.state.cursor_target(), rt.state.cursor_clip()), before);
    }
    rt.key(Key::Text("!".into()).into());
    settle(&mut rt);
    assert_eq!(rt.state.active_tab().draft.text, "draf!t");
}

#[test]
fn mouse_open_escape_cancels_picker_not_running_chat() {
    let mut rt = desktop();
    rt.update(|a, _| a.sessions.get_mut("mobile-preview").unwrap().streaming = true);
    click_selector(&mut rt);
    rt.key(Key::Escape.into());
    settle(&mut rt);
    assert!(!rt.state.mobile_pairing.devices);
    assert!(rt.state.esc_at.is_none());
    assert!(rt.state.active_tab().draft.focused);
}

#[test]
fn pointer_dismissal_preserves_search_then_allows_composer_click() {
    let mut rt = desktop();
    click(&mut rt, "conversation-search");
    rt.key(Key::Text("a".into()).into());
    settle(&mut rt);
    click_selector(&mut rt);
    assert!(rt.state.conv_query.focused);
    assert_eq!(rt.state.cursor_target(), None);
    rt.key(Key::Down.into());
    settle(&mut rt);
    focused(&rt, "mobile-pair-another");
    click(&mut rt, "mobile-devices-scrim");
    rt.key(Key::Text("j".into()).into());
    settle(&mut rt);
    assert_eq!(rt.state.conv_query.text, "aj");
    let composer = format!("composer:{}", rt.state.active_tab().id);
    click(&mut rt, &composer);
    assert_eq!(rt.state.focus, crate::app::Focus::Content);
    assert!(rt.state.active_tab().draft.focused);
    click(&mut rt, "project-directory");
    assert!(rt.state.project_menu.is_some());
    click(&mut rt, "project-menu-scrim");
    assert!(rt.state.project_menu.is_none());
    assert_eq!(rt.state.focus, crate::app::Focus::Content);
    assert_eq!(rt.state.conv_header, None);
}

#[test]
fn mouse_open_browse_scroll_cancel_and_choose() {
    let mut rt = desktop();
    rt.update(|a, _| {
        a.mobile_pairing.fixture_computers();
        a.tabs[a.active].draft = rune::TextEdit::new("unsent");
    });
    let tab = rt.state.active_tab().id;
    click_selector(&mut rt);
    for _ in 0..10 { rt.key(Key::Text("j".into()).into()); }
    rt.key(Key::Up.into());
    settle(&mut rt);
    let [_, y, _, h] = rt.state.cursor_clip().unwrap();
    let [_, cy, _, ch] = rt.state.cursor_target().unwrap();
    assert!(cy >= y && cy + ch <= y+h, "{y} {h} vs {cy} {ch}");
    assert_eq!(rt.state.workspaces.len(), 1);
    assert!(rt.state.server.link.current.is_none());
    capture(&mut rt, "sidebar-picker.png");
    rt.key(Key::Escape.into());
    settle(&mut rt);
    assert_eq!(rt.state.focus, crate::app::Focus::Content);
    assert_eq!(rt.state.conv_header, None);
    assert_eq!(rt.state.active_tab().id, tab);
    assert_eq!(rt.state.active_tab().draft.text, "unsent");
    assert!(!rt.state.mobile_pairing.devices && rt.state.server.link.current.is_none());
    click_selector(&mut rt);
    for key in [Key::Down, Key::Down, Key::Text("k".into())] { rt.key(key.into()); }
    settle(&mut rt);
    assert_eq!(rt.state.workspaces.len(), 1);
    rt.key(Key::Enter.into());
    settle(&mut rt);
    assert!(!rt.state.mobile_pairing.devices);
    assert_eq!(rt.state.server.link.current.as_ref().unwrap().name, "Studio 1");
}

#[test]
fn filtered_empty_skips_hidden_actions_and_keeps_search_editable() {
    let mut rt = desktop();
    rt.update(|a, _| {
        a.chat_chrome.show_skills = false;
        a.chat_chrome.show_automations = false;
    });
    rt.key(rune::KeyEvent { key: Key::Left, mods: rune::Mods { alt: true, ..Default::default() } });
    rt.key(Key::Text("/".into()).into());
    settle(&mut rt);
    for c in ["j", "k", "j", "k"] { rt.key(Key::Text(c.into()).into()); }
    settle(&mut rt);
    assert_eq!(rt.state.conv_query.text, "jkjk");
    assert!(rt.state.conversation_rows().is_empty());
    rt.key(Key::Tab.into());
    settle(&mut rt);
    focused(&rt, "project-directory");
    for key in ["add-project", "new-chat", "mobile-settings"] {
        rt.key(Key::Down.into());
        settle(&mut rt);
        focused(&rt, key);
    }
    for _ in 0..3 { rt.key(Key::Up.into()); }
    rt.key(Key::Enter.into());
    settle(&mut rt);
    assert!(rt.state.project_menu.is_some());
}