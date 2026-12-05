//! Integration tests for chat-first navigation and gestures.

use super::{launch::fixture, new_chat_tab, open_history, view::root};
use crate::app::{App, Focus};
use crate::tabs::TabKind;
use crate::ui::theme::rgb;

#[test]
fn new_chat_tab_keeps_existing_unsent_drafts() {
    let mut app = App::new_surface(String::new(), true);
    new_chat_tab(&mut app);
    let first = app.active;
    app.tabs[first].draft.replace_text("Unsent draft");
    new_chat_tab(&mut app);
    assert_ne!(app.active, first);
    assert_eq!(app.tabs[first].draft.text, "Unsent draft");
    assert!(app.active_tab().draft.text.is_empty());
    assert!(matches!(app.active_tab().kind, TabKind::Agent { session: None }));
}

#[test]
fn history_highlights_only_the_open_chat_on_mobile() {
    for mobile in [true, false] {
        let mut app = App::new_surface(String::new(), true);
        fixture(&mut app);
        open_history(&mut app);
        app.chat_first = mobile;
        if !mobile { app.focus = Focus::Sidebar; }
        let active_fill = rgb(app.pal.surface).alpha(0.45);
        let first_fill = if mobile { rune::Color::TRANSPARENT } else { rgb(app.pal.hover) };
        let mut rt = rune::Runtime::new(app, |a, _| crate::agent::sidebar::conversations(a), (340.0, 844.0), rune::Env::default());
        rt.frame(0.0);
        let elements = rt.elements();
        let first = elements.iter().find(|e| e.key.as_deref() == Some("thread:preview-history-3")).unwrap();
        let active = elements.iter().find(|e| e.key.as_deref() == Some("thread:mobile-preview")).unwrap();
        assert_eq!(first.fill, first_fill, "only desktop should paint the default keyboard row");
        assert_eq!(active.fill, active_fill, "the open chat must retain its highlight");
    }
}

#[test]
fn mobile_project_filter_taps_request_the_selected_project() {
    fn tap(rt: &mut rune::Runtime<App>, key: &str) {
        let [x, y, w, h] = rt.elements().iter().find(|e| e.key.as_deref() == Some(key)).unwrap().rect;
        rt.touch(1, rune::TouchPhase::Started, x + w / 2.0, y + h / 2.0, 0.0);
        rt.touch(1, rune::TouchPhase::Ended, x + w / 2.0, y + h / 2.0, 0.05);
        rt.frame(0.016);
    }
    let mut app = App::new_surface(String::new(), true);
    fixture(&mut app);
    app.server.link.current = Some(crate::servers::Selection {
        endpoint: "wss://desk.example.ts.net/mobile-device/session".into(), ..Default::default()
    });
    open_history(&mut app);
    let mut rt = rune::Runtime::new(app, root, (390.0, 844.0), rune::Env::default());
    rt.frame(0.0);
    for directory in ["/projects/studio", "/projects/neoism"] {
        tap(&mut rt, "project-directory");
        assert!(rt.elements().iter().any(|e| e.key.as_deref() == Some("project-menu")));
        tap(&mut rt, &format!("project-row:project:{directory}"));
        assert!(rt.state.project_menu.is_none());
        assert!(!rt.state.conv_all);
        assert_eq!(rt.state.cwd, directory);
        assert!(rt.state.agent_sent.borrow().iter().filter_map(|m| serde_json::from_str::<serde_json::Value>(m).ok())
            .any(|m| m["ListThreads"]["directory"] == directory));
        tap(&mut rt, "project-directory");
        tap(&mut rt, "project-row:all-projects");
        assert!(rt.state.conv_all);
    }
}

#[test]
fn mobile_history_tap_scroll_and_cancel_do_not_open_the_hold_menu() {
    for gesture in ["tap", "scroll", "cancel"] {
        let mut app = App::new_surface(String::new(), true);
        fixture(&mut app);
        open_history(&mut app);
        let mut rt = rune::Runtime::new(app, root, (390.0, 844.0), rune::Env::default());
        rt.frame(0.0);
        let [x, y, w, h] = rt.elements().iter().find(|e| e.key.as_deref() == Some("thread:preview-history-3")).unwrap().rect;
        let (x, y) = (x + w / 2.0, y + h / 2.0);
        rt.touch(1, rune::TouchPhase::Started, x, y, 0.0);
        if gesture == "scroll" {
            rt.touch(1, rune::TouchPhase::Moved, x, y - 30.0, 0.05);
            rt.frame(0.55);
        }
        rt.touch(1, if gesture == "cancel" { rune::TouchPhase::Cancelled } else { rune::TouchPhase::Ended }, x, y, 0.1);
        rt.frame(0.6);
        assert!(rt.state.context.is_none(), "{gesture} must not open the menu");
        let expected = if gesture == "tap" { "preview-history-3" } else { "mobile-preview" };
        assert!(matches!(&rt.state.active_tab().kind, TabKind::Agent { session: Some(id) } if id == expected));
    }
}

#[test]
fn mobile_history_long_press_menu_pins_and_confirms_deletion() {
    fn press(rt: &mut rune::Runtime<App>, key: &str, hold: bool) {
        let [x, y, w, h] = rt.elements().iter().find(|e| e.key.as_deref() == Some(key)).unwrap().rect;
        rt.touch(1, rune::TouchPhase::Started, x + w / 2.0, y + h / 2.0, 0.0);
        if hold {
            rt.frame(0.55);
            assert!(rt.state.context.is_some(), "the menu opens before lifting the finger");
        }
        rt.touch(1, rune::TouchPhase::Ended, x + w / 2.0, y + h / 2.0, if hold { 0.6 } else { 0.05 });
        rt.frame(0.016);
    }
    let mut app = App::new_surface(String::new(), true);
    fixture(&mut app);
    open_history(&mut app);
    let mut rt = rune::Runtime::new(app, root, (390.0, 844.0), rune::Env::default());
    rt.frame(0.0);
    let thread = "thread:preview-history-3";
    press(&mut rt, thread, true);
    assert!(matches!(&rt.state.active_tab().kind, TabKind::Agent { session: Some(id) } if id == "mobile-preview"));
    assert!(rt.elements().iter().any(|e| e.text.as_deref() == Some("Unpin Chat")));
    press(&mut rt, "context-row:0", false);
    assert!(!rt.state.threads.iter().find(|t| t.session_id == "preview-history-3").unwrap().pinned);
    press(&mut rt, thread, true);
    assert!(rt.elements().iter().any(|e| e.text.as_deref() == Some("Pin Chat")));
    press(&mut rt, "context-row:0", false);
    assert!(rt.state.threads.iter().find(|t| t.session_id == "preview-history-3").unwrap().pinned);
    press(&mut rt, thread, true);
    press(&mut rt, "context-row:2", false);
    assert!(rt.state.prompt.is_some());
    assert!(rt.state.threads.iter().any(|t| t.session_id == "preview-history-3"));
    press(&mut rt, "context-prompt-cancel", false);
    assert!(rt.state.prompt.is_none());
    assert!(rt.state.threads.iter().any(|t| t.session_id == "preview-history-3"));
    press(&mut rt, thread, true);
    press(&mut rt, "context-row:2", false);
    press(&mut rt, "context-prompt-accept", false);
    assert!(!rt.state.threads.iter().any(|t| t.session_id == "preview-history-3"));
    assert!(rt.state.agent_sent.borrow().iter().any(|m| m.contains("DeleteThread") && m.contains("preview-history-3")));
}