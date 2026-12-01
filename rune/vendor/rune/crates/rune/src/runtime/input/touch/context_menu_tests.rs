use super::*;
use crate::{ScrollSpec, col, el};

struct State {
    opt_in: bool,
    present: bool,
    inert: bool,
    primary: bool,
    child_kind: Option<usize>,
    taps: usize,
    menus: Vec<(f32, f32)>,
}

fn view(s: &State, _: &mut Cx<State>) -> El {
    let mut row = el().key("row").size(200.0, 100.0)
        .on_secondary_press(|s: &mut State, p, _| s.menus.push((p.x, p.y)));
    if s.opt_in { row = row.touch_context_menu(); }
    if s.primary { row = row.on_press(|s: &mut State| s.taps += 1); }
    if s.inert { row = row.inert(); }
    if let Some(kind) = s.child_kind {
        row = row.child(match kind {
            0 => el().size(200.0, 100.0).on_press(|s: &mut State| s.taps += 1),
            1 => el().size(200.0, 100.0).on_drag(|_: &mut State, _, _| {}),
            _ => crate::text("selectable text").size(200.0, 100.0).selectable(true),
        });
    }
    col().size(200.0, 200.0).scroll(ScrollSpec { stick_bottom: false })
        .child(if s.present { row } else { el().size(200.0, 100.0) })
        .child(el().size(200.0, 600.0))
}

fn rig(opt_in: bool, primary: bool) -> Runtime<State> {
    let s = State { opt_in, primary, child_kind: None, present: true, inert: false, taps: 0, menus: Vec::new() };
    let mut rt = Runtime::new(s, view, (200.0, 200.0), Env::default());
    rt.frame(0.0);
    rt
}

fn down(rt: &mut Runtime<State>) {
    // Touch timestamps may use an entirely different epoch from Runtime's frame clock.
    rt.touch(1, TouchPhase::Started, 50.0, 80.0, 1000.0);
}

#[test]
fn stationary_hold_wakes_and_fires_once_before_release_without_clicking() {
    for primary in [false, true] {
        let mut rt = rig(true, primary);
        down(&mut rt);
        assert_eq!(rt.wake_deadline(), Some(0.5));
        rt.frame(0.49);
        assert!(rt.state.menus.is_empty());
        assert!(rt.resting_wake().is_none(), "the host must draw the due gesture, not just poll");
        rt.touch(1, TouchPhase::Moved, 53.0, 82.0, 1000.49);
        rt.frame(0.01);
        assert!(rt.touching());
        assert!(!rt.pressing());
        assert_eq!(rt.state.menus, [(50.0, 80.0)]);
        assert_eq!(rt.touch_context_deadline(), None);
        rt.frame(1.0);
        rt.touch(1, TouchPhase::Moved, 50.0, 20.0, 1001.5);
        rt.touch(1, TouchPhase::Ended, 50.0, 20.0, 1001.6);
        rt.frame(0.0);
        assert_eq!(rt.state.menus.len(), 1);
        assert_eq!(rt.state.taps, 0);
        assert!(rt.scrolls.values().all(|s| s.offset == 0.0));
        assert!(!rt.touching());
    }
}

#[test]
fn short_tap_and_non_opted_in_hold_keep_primary_behavior() {
    for (opt_in, duration) in [(true, 0.1), (false, 0.6)] {
        let mut rt = rig(opt_in, true);
        down(&mut rt);
        rt.frame(duration);
        rt.touch(1, TouchPhase::Ended, 50.0, 80.0, 1000.0 + duration);
        rt.frame(0.6);
        assert_eq!(rt.state.taps, 1);
        assert!(rt.state.menus.is_empty());
        assert_eq!(rt.touch_context_deadline(), None);
    }
}

#[test]
fn pan_past_existing_slop_cancels_hold_and_preserves_scroll() {
    let mut rt = rig(true, true);
    down(&mut rt);
    rt.touch(1, TouchPhase::Moved, 50.0, 71.0, 1000.01);
    assert_eq!(rt.touch_context_deadline(), None);
    rt.touch(1, TouchPhase::Moved, 50.0, 30.0, 1000.02);
    rt.frame(0.6);
    rt.touch(1, TouchPhase::Ended, 50.0, 30.0, 1000.7);
    rt.frame(0.0);
    assert!(rt.state.menus.is_empty());
    assert_eq!(rt.state.taps, 0);
    assert!(rt.scrolls.values().any(|s| s.offset >= 50.0));
}

#[test]
fn cancelled_touch_or_pointer_cancels_the_deadline() {
    for pointer in [false, true] {
        let mut rt = rig(true, true);
        down(&mut rt);
        if pointer { rt.cancel_pointer(); }
        else { rt.touch(1, TouchPhase::Cancelled, 50.0, 80.0, 1000.1); }
        assert_eq!(rt.touch_context_deadline(), None);
        rt.frame(0.6);
        rt.touch(1, TouchPhase::Ended, 50.0, 80.0, 1000.7);
        rt.frame(0.0);
        assert!(rt.state.menus.is_empty());
        assert_eq!(rt.state.taps, 0);
    }
}

#[test]
fn dispatch_revalidates_model_changes_before_invoking_the_handler() {
    for change in 0..3 {
        let mut rt = rig(true, true);
        down(&mut rt);
        // The hold is due on the next frame, but that frame must rebuild the dirty tree
        // before dispatch, not call the handler retained from the last drawn frame.
        rt.update(move |s, _| match change {
            0 => s.present = false,
            1 => s.opt_in = false,
            _ => s.inert = true,
        });
        rt.frame(0.5);
        assert!(rt.state.menus.is_empty());
        assert_eq!(rt.touch_context_deadline(), None);
    }
}

#[test]
fn nested_controls_drags_and_selection_keep_their_own_gestures() {
    for kind in 0..3 {
        let mut rt = rig(true, true);
        rt.update(move |s, _| s.child_kind = Some(kind));
        rt.frame(0.0);
        rt.touch(1, TouchPhase::Started, 10.0, 10.0, 0.0);
        assert_eq!(rt.touch_context_deadline(), None);
        rt.frame(0.6);
        assert!(rt.state.menus.is_empty());
        rt.touch(1, TouchPhase::Ended, 10.0, 10.0, 0.7);
        rt.frame(0.0);
        if kind == 0 { assert_eq!(rt.state.taps, 1); }
    }
}