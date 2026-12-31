//! One agent tab: the wordmark home before the first prompt, then the transcript with markdown,
//! code frames, tool cards and the pinned composer (`reference/05..08`).

use super::composer::composer;
use super::prose;
use super::task_state;
use super::tools;
use crate::app::App;
use crate::ui::ChildIf;
use crate::ui::theme::{is_dark, rgb};
use neoism_protocol::agent::{HistoryMessage, HistoryMessageKind};
use rune::{Color, Cx, El, ScrollSpec, Tx, WheelEvent, col, el, row, text};
use rune_kit::markdown::{CodeFrame, Markdown, MarkdownStyle};
use rune_kit::syntax::{Syntax, SyntaxTheme};

pub const COLUMN_PAD_X: f32 = 102.0;
const CHAT_COLUMN_PAD: f32 = 14.0;
const CHAT_COLUMN_MAX: f32 = 600.0;

pub(super) fn chat_side_padding(custom: Option<u8>, width: f32) -> f32 {
    custom.map_or_else(|| ((width - CHAT_COLUMN_MAX) / 2.0).max(CHAT_COLUMN_PAD), |n| {
        // Keep some room for the composer even in a narrow split pane.
        let column = (width * f32::from(n.clamp(45, 100)) / 100.0).max(240.0);
        ((width - column) / 2.0).max(0.0)
    })
}

#[test]
fn custom_chat_side_padding_uses_the_full_column_without_crushing_narrow_panes() {
    assert_eq!(chat_side_padding(None, 1000.0), 200.0);
    assert_eq!(chat_side_padding(Some(45), 1000.0), 275.0);
    assert_eq!(chat_side_padding(Some(85), 1000.0), 75.0);
    assert_eq!(chat_side_padding(Some(100), 1000.0), 0.0);
    assert_eq!(chat_side_padding(Some(45), 300.0), 30.0);
}
/// The composer's height over the transcript's foot before its first layout reports it.
const FOOT: f32 = 159.0;

#[cfg(test)]
pub fn pane(app: &App, session: Option<&str>, _cx: &mut Cx<App>) -> El {
    pane_at_width(app, session, None, 0.0)
}

pub(crate) fn mobile_pane(app: &App, session: Option<&str>, width: f32) -> El {
    pane_at_width(app, session, Some(width), 0.0)
}

pub(crate) fn pane_at_width(app: &App, session: Option<&str>, width: Option<f32>, title_inset: f32) -> El {
    let p = app.pal;
    let tab_id = app.active_tab().id;
    let available = width.unwrap_or_else(|| app.rects.get(&format!("agent-area:{tab_id}")).map_or(app.window[0], |r| r[2]));
    let custom = if cfg!(target_os = "ios") { None } else { app.chat_chrome.chat_width_percent };
    let chat_pad = chat_side_padding(custom, available);
    let composer_pad = if custom.is_some() { chat_pad } else { CHAT_COLUMN_PAD };
    let composer_max = if custom.is_some() { available.max(1.0) } else { CHAT_COLUMN_MAX };
    let Some(session_id) = session else {
        let tight = available < 640.0 && app.window[1] < 450.0;
        if let Some(activity) = app.activity.as_ref().filter(|a| a.session.is_empty())
            && app.instant_crafting() && app.active_tab().pending_prompt.is_some() {
            return col().key("agent-pane").w_full().h_full().px(composer_pad).pb(10.0).instant_changes()
                .child(activity.view(app).instant_changes())
                .child(el().grow(1.0))
                .child(composer(app, composer_max).key("agent-composer-shell"));
        }
        return col().key("agent-pane").w_full().h_full().justify_center().items_center().px(composer_pad).pb(if tight { 0.0 } else { 10.0 }).gap(if tight { 0.0 } else { 22.0 })
            .on_layout(move |a: &mut App, r| { a.rects.insert(format!("agent-area:{tab_id}"), r); })
            .child_if(!tight, || crate::shells::chat_first::welcome(app).w_full())
            .child(composer(app, composer_max).key("agent-composer-shell"))
            .child_if(available >= 260.0, || {
                crate::shells::chat_first::splash_links(app, available - 2.0 * composer_pad)
                    .w_full().max_w(composer_max).mt(if tight { 0.0 } else { -12.0 })
            });
    };
    let session = app.sessions.get(session_id);
    let messages = session.map(|s| s.messages.as_slice()).unwrap_or(&[]);
    let live_from = session.and_then(|s| s.live_from).unwrap_or(usize::MAX);
    let pad = chat_pad;
    let rows_pad = pad;
    let width_id = session_id.to_owned();
    // The transcript's rows: only those in the mounted window (the viewport and up to two
    // viewports either side) are built, so a scroll frame or a streamed delta costs the rows on
    // screen, not the whole history (`virtual_rows`; heights are measured as rows mount).
    // The activity line: a running turn, a sub-agent still at work, or background tasks.
    // Reserve the status band with the optimistic bubble, not in a second layout after
    // the server acknowledges the send.
    let activity = (app.activity.is_some() && app.activity_state(session_id).is_some())
        || session.is_some_and(|s| s.activity_reveal.is_some() || s.crafting_wait.is_some());
    // Only replace the inline row once we have enough layout information to draw the overlay.
    // The skeleton isn't a scroll row, so an existing chat can have no scroll range yet.
    let loading_crafting = activity && cfg!(any(target_os = "ios", test))
        && available < 640.0 && !app.is_neo() && !app.families.is_child(session_id)
        && app.activity.as_ref().is_some_and(|a| a.session == session_id && a.state == super::activity::State::Generating)
        && session.is_some_and(|s| super::skeleton::showing(s, available - 2.0 * pad));
    let composer_pin = loading_crafting || (activity && !app.families.is_child(session_id) && app.activity_pinned
        && (app.is_neo() || app.activity.as_ref().is_some_and(|a| a.state.composer_status())));
    let minister = app.cabinet_profile(session_id).is_some();
    // Keep Crafting in the same growth stack as the moving portrait. As the
    // transcript fills, stick_bottom holds both at the composer's edge; an
    // independent overlay would jump there a wrap before the text catches up.
    let follow_reply = minister && !app.is_neo() && !composer_pin && app.session_live(session_id)
        && messages.last().is_some_and(|m| m.kind == HistoryMessageKind::Assistant && !m.status.contains(" · "));
    let activity_pin = composer_top(app, tab_id).zip(app.rects.get(&format!("agent-area:{tab_id}")))
        .filter(|_| activity && app.activity_pinned && !composer_pin && !follow_reply)
        .map(|(card_top, area)| (card_top - area[1] - app.activity_row_height() - 6.0).max(0.0));
    if cfg!(any(target_os = "ios", test)) && app.paired_chat_device() {
        let link = app.daemon.as_ref().map_or(0, |d| d.link_number);
        let connected = app.connection == crate::app::Connection::Connected;
        let state = app.activity.as_ref().filter(|a| a.session == session_id).map(|a| a.state);
        let placement = if !activity { "off" } else if composer_pin { "composer" }
            else if activity_pin.is_some() { "pinned" } else { "inline" };
        let streaming = session.is_some_and(|s| s.streaming);
        let snapshot = (link, connected, app.workspace_ready, app.agent_resync_due, streaming, state, placement);
        thread_local! {
            static LAST: std::cell::Cell<Option<(u32, bool, bool, bool, bool, Option<super::activity::State>, &'static str)>> = const { std::cell::Cell::new(None) };
        }
        if LAST.replace(Some(snapshot)) != Some(snapshot) {
            crate::daemon::pair_trace(link, format_args!("chat connected={connected} ready={} resync={} streaming={streaming} state={state:?} row={placement}", app.workspace_ready, app.agent_resync_due));
        }
    }
    // A sub-agent's conversation is read, not written to: no input bar under it.
    let child = app.families.is_child(session_id);
    // Waiting work can outlast the foreground turn. Keep the queue visible
    // without starting another activity animation or showing typing dots.
    let waiting = session.is_some_and(|s| s.queued_prompts > 0) && app.is_neo_session(session_id);
    let rows_key: RowsKey = (session.map_or(0, |s| s.structure), messages.len(), live_from, activity || waiting, app.focused_view || app.is_neo());
    let items = session.filter(|s| !(super::skeleton::unanchored(s) && super::skeleton::showing(s, available - 2.0 * pad)))
        .map_or_else(Default::default, |s| s.row_items(rows_key));
    let question_rows = session.map_or_else(Default::default, |s| s.question_rows.borrow().clone());
    // Even a full-width chat needs a left gutter when the question rail is present.
    let rail_min = if question_rows.len() >= 2 { CHAT_COLUMN_PAD * app.ty.scale() } else { 0.0 };
    let left_pad = rows_pad.max(rail_min);
    let (key_items, build_items, visible_items) = (items.clone(), items.clone(), items.clone());
    let (key_id, build_id, visible_id) = (session_id.to_owned(), session_id.to_owned(), session_id.to_owned());
    // The scroll view runs on under the pinned composer: the rows end `foot` points above its
    // bottom, level with the composer's top. At rest a breath of room follows the last row;
    // while a turn streams the activity line's row is the last one and sits exactly where the
    // pinned line draws, so the reply ends right above "Crafting" and never runs under it.
    // (With a fixed 200 pt the row sat 41 pt above the pinned line: a band of nothing between
    // the reply and "Crafting".)
    let foot = transcript_foot(app, tab_id);
    // Keep the last bubble and its moving portrait above the composer's fade.
    let rest_gap = if app.is_neo() { 28.0 * app.ty.scale() } else { 12.0 };
    // Card bounds arrive one layout late. On submit the draft has already cleared,
    // so the extra lines must not push the first measured bubble above its target.
    let compact = !child && !items.is_empty();
    let extra = if compact { app.rects.get(&format!("composer-card:{tab_id}")).map_or(0.0, |card|
        (card[3] - super::composer::empty_card_height(app, tab_id)).max(0.0)) } else { 0.0 };
    let gap = if activity { 0.0 } else { rest_gap }
        + if app.active_tab().draft.text.is_empty() { 0.0 } else { extra };
    // Sends grow from zero. Shrink the space they replace on that same
    // spring, not by dropping the padding in full before either row has opened.
    let rows = col().key(format!("timeline:{session_id}")).w_full().pl(left_pad).pr(rows_pad).pt(12.0 + title_inset)
        .pb(foot - extra + if compact { 0.0 } else { gap }).gap(0.0);
    // A just-sent message rests at the top of the view: room for that, whatever the reply
    // under it has come to so far (`turn.rs`). No floor at all otherwise.
    let rows = match session.and_then(|s| s.turn_floor()) { Some(floor) => rows.min_h(floor), None => rows };
    let mut growth = rune::GrowthSpec::default();
    // A side portrait must stay opaque at the painted bottom of a growing reply.
    if app.is_neo() || minister {
        growth.edge = rune::edge::NO_MASK;
        growth.edge.clip = true;
    }
    let rows = rows
        .growth(growth)
        .virtual_rows(items.len() + usize::from(compact), 120.0,
            move |a: &App, i| if i == key_items.len() { "composer-gap".into() } else { row_key(a, &key_id, key_items[i]).into() },
            move |a: &App, i| if i == build_items.len() { el().key("composer-gap").h(gap).w_full() }
                else {
                    let item = build_items[i];
                    let row = build_row(a, &build_id, item, tab_id, composer_pin || activity_pin.is_some());
                    if follow_reply && matches!(item, RowItem::Activity) { row.growth_bottom() } else { row }
                })
        // The keys only change with the row list: a commit that leaves it alone (a reply's
        // text growing, the caret moving) doesn't ask every row for its key again.
        .virtual_rows_version(rows_key)
        .on_visible_rows(move |a: &mut App, range: std::ops::Range<usize>| a.timeline_rows_visible(&visible_id, &visible_items, &question_rows, range))
        // The rows move on every frame of a scroll; only a new width re-runs the views.
        .on_layout_tx(move |a: &mut App, [_, _, w, _]: [f32; 4], tx: &mut Tx| {
            let side = chat_side_padding(custom, w);
            let width = (w - side.max(rail_min) - side).max(0.0);
            match a.sessions.get_mut(&width_id) {
                Some(session) if (session.width - width).abs() > 0.5 => session.width = width,
                _ => tx.live_only(),
            }
        })
        // Press, hold and drag selects across the transcript; letting go copies it.
        .selection_group(true)
        // The composer keeps the keyboard through a press here: refocusing it afterwards
        // would clear the selection being made.
        .preserve_focus_on_press(true)
        .on_selection_change(move |a: &mut App, change: &rune::SelectionChange, tx: &mut Tx| a.timeline_selection_changed(tab_id, change, tx));
    // A transcript coming on screen (opened, or come back to from another tab, a sub-agent or
    // another workspace) is as it stands, at once. Its rows otherwise open on the stack's
    // spring at a limited speed, which is how a reply streams in: everything that arrived
    // while it was away would play back, the view scrolling down after it for seconds. Do this
    // locally: a window-wide settle would repin already visible transcripts to their ends.
    // Don't snap the whole stack during a turn: sends, tools and the activity
    // band all share the spring that drives the pinned viewport.
    // Text already has paint-only easing for wraps. Its measured height and the
    // follow offset must land together, including the final idle reconciliation.
    let final_layout = session.is_some_and(|s| s.neo_final_layout.take());
    let appending = app.stream_pace.live_append.as_ref().is_some_and(|(id,part,_)|
        id == session_id && messages.last().is_some_and(|m| &m.id == part));
    // The growing stack clips even fully opaque status glyphs until the
    // preceding prompt has opened. An ack can clear crafting_wait before first paint.
    let opening = activity && (session.is_some_and(|s| s.crafting_wait.is_some())
        || (messages.last().is_some_and(|m| m.kind == HistoryMessageKind::User)
            && app.desktop_crafting() && !app.is_neo_session(session_id)
            && app.activity.as_ref().is_some_and(|a| a.state == super::activity::State::Generating)));
    let rows = if opening
        || (minister && messages.last().is_some_and(|m| m.kind == HistoryMessageKind::Assistant))
        || (compact && (app.neo_lights.reduced || crate::glass_cursor::reduce_motion()))
        || session.is_none_or(|s| s.arriving() || ((appending || final_layout) && app.is_neo())) {
        rows.instant_changes()
    } else { rows };
    let scroll_key = format!("conversation:{session_id}");
    let mirror = session.map(|s| s.scroll.clone()).unwrap_or_default();
    let touch_scrolled_up = session.map(|s| s.touch_scrolled_up.clone());
    let following_bottom = session.map(|s| s.following_bottom.clone()).unwrap_or_default();
    let wheel_id = session_id.to_owned();
    let view_id = session_id.to_owned();
    // A notch moves the same distance as in a code file (three code lines), on the same spring.
    let line_h = crate::editor::view::line_height(app);
    let timeline = col().key(scroll_key).w_full().grow(1.0).shrink()
        .scroll(ScrollSpec { stick_bottom: true })
        .scroll_anchor()
        .on_scroll_offset(move |pos| {
            if let Some(up) = &touch_scrolled_up {
                let (offset, max) = mirror.get();
                // Ignore geometry changes, including keyboard resize and prepending a page.
                if (max - pos.max[1]).abs() < 0.5 && pos.offset[1].max(0.0) < offset - 0.1 { up.set(true); }
            }
            mirror.set((pos.offset[1], pos.max[1]));
            following_bottom.set(pos.following_bottom);
        })
        .on_layout(move |a: &mut App, r: [f32; 4]| {
            a.rects.insert(format!("timeline-view:{tab_id}"), r);
            if let Some(session) = a.sessions.get_mut(&view_id) { session.viewport_h = r[3]; }
        })
        .on_pointer_move_local(move |a: &mut App, p: rune::PointerEvent, tx: &mut Tx| {
            tx.live_only();
            if tx.pointer_pressed() && a.selection.drag_tab == Some(tab_id) { a.selection.pointer_y = Some(p.window_y); }
        })
        .on_wheel(move |s: &mut App, e: WheelEvent, tx: &mut Tx| s.timeline_wheel(&wheel_id, e, line_h, tx))
        .child(rows);
    let mut pane = col().key("agent-pane").w_full().min_w(0.0).h_full().fill(app.surface(p.bg)).items_center()
        .on_layout(move |a: &mut App, r: [f32; 4]| { a.rects.insert(format!("agent-area:{tab_id}"), r); });
    if activity && app.instant_crafting() && app.activity.as_ref().is_some_and(|a| a.state == super::activity::State::Generating)
        && !app.is_neo() && session.is_some_and(|s| s.arriving()) {
        pane = pane.instant_changes();
    }
    let header = super::header::view(app, session_id);
    let fade_top = if header.is_some() { 28.0 * app.ty.scale() } else { 0.0 };
    if let Some(header) = header {
        pane = pane.child(col().w_full().px(rows_pad).child(header));
    }
    // The question rail sits in the transcript's left padding, over the scroll view.
    let rail = match (app.rects.get(&format!("timeline-view:{tab_id}")), app.rects.get(&format!("agent-area:{tab_id}"))) {
        (Some(view), Some(area)) => {
            // The visible transcript: the scroll view runs on under the pinned composer.
            let mut visible = *view;
            if let Some(top) = composer_top(app, tab_id) {
                visible[3] = (top - 6.0 - view[1]).clamp(0.0, view[3]);
            }
            super::ticks::view(app, session_id, visible, *area, left_pad)
        }
        _ => el(),
    };
    // Following the end, the activity line holds the bottom row just above the composer while
    // the streamed text scrolls up under it (`activity_geometry`).
    let pinned = match (app.activity.as_ref(), activity_pin) {
        (Some(activity), Some(top)) => col().key("activity-pinned").instant_changes()
            .pin(Some(pad), Some(top), Some(pad), None).child(activity.view(app)),
        _ => el(),
    };
    // Away from the end, one press glides back to the newest message (the terminal's
    // `block-jump-latest`), just above the composer's right edge.
    let jump_button = || {
        let s = app.ty.scale();
        let id = session_id.to_owned();
        el().key("jump-latest").radius(4.0 * s).fill(rgb(p.surface))
            .child(crate::home::action_button(app, format!("agent-jump-latest:{tab_id}"), crate::ui::feather::Icon::Down, false, None)
                .label("Scroll to bottom")
                .on_press_tx(move |a: &mut App, tx: &mut Tx| a.jump_to_latest(&id, tx)))
    };
    let jump = match (session.filter(|s| s.away && child), composer_top(app, tab_id), app.rects.get(&format!("agent-area:{tab_id}"))) {
        (Some(_), Some(card_top), Some(area)) => {
            let s = app.ty.scale();
            jump_button()
                .pin(None, None, Some((pad - 16.0).max(12.0)), Some(area[1] + area[3] - card_top + 10.0 * s))
        }
        _ => el(),
    };
    let timeline = timeline.clip_rounded(0.0);
    let skeleton_bottom = if child { 0.0 } else if loading_crafting { foot + app.activity_row_height() } else { foot + rest_gap };
    let welcome = !child && messages.is_empty() && app.is_neo_session(session_id)
        && !app.agent_resync_due && !app.server.link.verifying_reconnect
        && (app.daemon.is_none() || (app.connection == crate::app::Connection::Connected && app.workspace_ready))
        && session.is_some_and(|s| s.loaded && !s.resync && !s.loading_older && s.older_cursor.is_none()
            && !s.streaming && !s.compacting && s.neo_waiting.is_none() && s.queued_prompts == 0)
        && app.activity_state(session_id).is_none();
    let pane = pane.child(timeline)
        .child_if(welcome, || {
            crate::shells::chat_first::neo_welcome(app, available, fade_top, foot)
        })
        // Outside virtual rows and the scroll view: never seed heights, anchors or scroll range.
        .children(session.and_then(|s| super::skeleton::view(app, s, available - 2.0 * pad))
            .map(|loading| loading.pin(Some(pad), Some(fade_top), Some(pad), Some(skeleton_bottom))))
        .child_if(title_inset == 0.0, || {
            let bg = rgb(p.bg);
            el().key("mobile-chat-title-fade").pin(Some(0.0), Some(fade_top), Some(0.0), None).h(14.0)
                .gradient(bg.alpha(if app.wallpaper.active() { 0.5 } else { 1.0 }), bg.alpha(0.0))
        })
        .child(pinned).child(rail).child(jump);
    if child { return pane; }
    // Anchor to the responsive composer's actual column, not cached pane/card rects.
    // Those may be absent after a workspace switch with unchanged geometry. Keep the
    // control outside the card's blur/clip and above its right edge at every width.
    let column = col().w_full().max_w(composer_max).child(composer(app, composer_max))
        // Pin to this layout's composer, not a previous frame's window Y
        // during keyboard animation, safe-area changes or draft collapse.
        .child_if(composer_pin, || col().key("activity-pinned").instant_changes().transition(rune::Transition::none())
            .pin(Some(0.0), Some(-app.activity_row_height() - 6.0), Some(0.0), None)
            .children(app.activity.as_ref().map(|a| a.view(app))))
        .child_if(session.is_some_and(|s| s.away), || el().key("chat-jump-anchor")
            .pin(Some(0.0), Some(0.0), Some(0.0), None).h(0.0)
            .child(jump_button().pin(None, None, Some(0.0), Some(10.0 * app.ty.scale()))));
    let bar = col().key("agent-composer-overlay").w_full().px(composer_pad)
        .pb(if cfg!(target_os = "ios") { 0.0 } else { 10.0 }).items_center()
        .child(column);
    let bar = if composer_pin { bar.instant_changes() } else { bar };
    pane.child(bar.pin(Some(0.0), None, Some(0.0), Some(0.0)))
}

/// The window y the transcript is visible down to: the input bar's top, or (a sub-agent's
/// conversation has no input bar) the pane's bottom.
fn composer_top(app: &App, tab_id: u64) -> Option<f32> {
    let child = app.tabs.iter().find(|t| t.id == tab_id)
        .is_some_and(|t| matches!(&t.kind, crate::tabs::TabKind::Agent { session: Some(id) } if app.families.is_child(id)));
    if child { return app.rects.get(&format!("agent-area:{tab_id}")).map(|area| area[1] + area[3]); }
    app.rects.get(&format!("composer-card:{tab_id}")).map(|card| card[1])
}

/// How far above the transcript viewport's bottom its content ends: the composer floats over
/// that much of it.
fn transcript_foot(app: &App, tab_id: u64) -> f32 {
    let Some(top) = composer_top(app, tab_id) else { return FOOT };
    // Measured from the transcript's own view and from the pane the input bar is pinned to the
    // bottom of, whichever says more: one of the two can be a frame behind the other while the
    // window changes size, and a foot that comes out short lets a table's scroll bar (and the
    // transcript's last row) settle underneath the input bar.
    let below = |key: &str| app.rects.get(&format!("{key}:{tab_id}")).map(|r| r[1] + r[3] - (top - 6.0));
    let Some(foot) = [below("timeline-view"), below("agent-area")].into_iter().flatten().reduce(f32::max) else { return FOOT };
    // And never less than the input bar is tall.
    let card = app.rects.get(&format!("composer-card:{tab_id}")).filter(|card| (card[1] - top).abs() < 0.5).map_or(0.0, |card| card[3]);
    foot.max(card + 6.0).max(0.0)
}

/// One transcript row: a message, a folded run of tool calls starting at a message, or the
/// live turn's activity line.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RowItem {
    Message(usize),
    /// Messages `start..end` folded into one row.
    Group(usize, usize),
    Activity,
    /// The work row of the turn `start..end`, in the focused view (`focus.rs`).
    Work(usize, usize),
    /// A turn's current thought: the reasoning message's newest part only.
    Thought(usize),
}

/// What a session's row list was computed from: its structure revision, message count, live
/// turn start, whether the activity line shows and whether turns are folded (`focus.rs`).
pub type RowsKey = (u64, usize, usize, bool, bool);

impl super::Session {
    /// The transcript's rows, computed again only when `key` changed. Folding runs reads every
    /// tool call's diff, so on a long live turn this is not something to do per commit.
    pub fn row_items(&self, key: RowsKey) -> std::rc::Rc<Vec<RowItem>> {
        if let Some((cached, items)) = &*self.rows.borrow() && *cached == key { return items.clone(); }
        let items = std::rc::Rc::new(if key.4 { super::focus::row_items(&self.messages, key.2, key.3, self.streaming, &self.open_turns) } else { row_items(&self.messages, key.2, key.3) });
        *self.question_rows.borrow_mut() = std::rc::Rc::new(items.iter().enumerate().filter_map(|(row, item)| match item {
            RowItem::Message(i) if self.messages[*i].kind == HistoryMessageKind::User => Some(row),
            _ => None,
        }).collect());
        *self.rows.borrow_mut() = Some((key, items.clone()));
        items
    }
}

/// The transcript's rows in order: visible messages, runs of reads and settled edits folded
/// into one row (`tools::group_at`), then the activity line while a turn streams.
pub fn row_items(messages: &[HistoryMessage], live_from: usize, activity: bool) -> Vec<RowItem> {
    let mut items = Vec::with_capacity(messages.len() + 1);
    rows_in(messages, 0..messages.len(), live_from, &mut items);
    if activity { items.push(RowItem::Activity); }
    items
}

/// The rows of `messages[range]`, each call shown, runs of reads folded.
pub fn rows_in(messages: &[HistoryMessage], range: std::ops::Range<usize>, live_from: usize, items: &mut Vec<RowItem>) {
    let mut index = range.start;
    while index < range.end {
        if !tools::visible(&messages[index], index, live_from) { index += 1; continue; }
        if let Some(end) = tools::group_end(messages, index) {
            items.push(RowItem::Group(index, end));
            index = end;
            continue;
        }
        items.push(RowItem::Message(index));
        index += 1;
    }
}

fn row_key(app: &App, session_id: &str, item: RowItem) -> String {
    let messages = app.sessions.get(session_id).map(|s| s.messages.as_slice()).unwrap_or(&[]);
    match item {
        RowItem::Message(i) => messages.get(i).map_or_else(|| format!("row:{i}"), |m| format!("msg:{}", m.id)),
        RowItem::Group(i, _) => messages.get(i).map_or_else(|| format!("group:{i}"), |m| format!("group:{}", m.id)),
        RowItem::Activity => "activity".into(),
        RowItem::Work(i, _) => messages.get(i).map_or_else(|| format!("work:{i}"), |m| format!("work:{}", m.id)),
        RowItem::Thought(i) => messages.get(i).map_or_else(|| format!("row:{i}"), |m| format!("msg:{}", m.id)),
    }
}

fn build_row(app: &App, session_id: &str, item: RowItem, tab_id: u64, activity_pinned: bool) -> El {
    let Some(session) = app.sessions.get(session_id) else { return el() };
    let messages = session.messages.as_slice();
    match item {
        RowItem::Activity if session.queued_prompts > 0 && app.is_neo_session(session_id)
            && app.activity_state(session_id).is_none() => {
            el().key("activity").w_full().h(app.activity_row_height()).instant_changes()
                .child(super::activity::queued_line(app, session.queued_prompts, false))
        }
        // Pinned above the composer, the line keeps its room here so text never runs under it.
        RowItem::Activity if activity_pinned || app.activity.is_none() =>
            el().key("activity").w_full().h(app.activity_row_height()).instant_changes(),
        RowItem::Activity => app.activity.as_ref().map_or_else(el, |activity| activity.view(app).instant_changes()),
        RowItem::Work(start, end) => {
            let key = messages.get(start).map_or_else(String::new, |m| format!("work:{}", m.id));
            tracked(super::focus::work_row(app, session_id, session, start, end), session_id, &key, tab_id)
        }
        RowItem::Thought(_) if app.is_neo() => el().h(0.0),
        RowItem::Thought(index) => match messages.get(index) {
            Some(message) => tracked(reasoning_row(app, session_id, message, true, true), session_id, &format!("msg:{}", message.id), tab_id),
            None => el(),
        },
        RowItem::Group(start, end) => match messages.get(start..end) {
            Some(members) => tool_row(app, session_id, session, tab_id, members, || match tools::group_at(messages, start) {
                Some((_, group)) => tools::row(app, &group),
                None => el(),
            }),
            None => el(),
        },
        RowItem::Message(index) => {
            let Some(message) = messages.get(index) else { return el() };
            let last = index + 1 == messages.len();
            // A sub-agent at work is streaming too, though no turn of its own is announced: its
            // reply lands as a streaming one does, not eased and faded in word by word.
            let streaming = last && (session.streaming || app.families.working_now(session_id));
            match message.kind {
                HistoryMessageKind::Compaction => {
                    let tail = &messages[index + 1..];
                    let end = tail.iter().position(|m| m.tool == "compaction_boundary").unwrap_or(tail.len());
                    let failed = tail[..end].iter().any(|m| m.kind == HistoryMessageKind::System && m.title == "Agent error");
                    let label = if failed { "Compaction failed" }
                        else if end == tail.len() && session.compacting { "Compacting…" }
                        else { "Compacted" };
                    tracked(compaction_divider(app, message, label), session_id, &format!("msg:{}", message.id), tab_id)
                }
                HistoryMessageKind::User => user_row(app, session_id, session, message, tab_id),
                HistoryMessageKind::Tool | HistoryMessageKind::Subtask =>
                    tool_row(app, session_id, session, tab_id, std::slice::from_ref(message), || tools::row(app, message)),
                // A reply's memo reports itself (under its own key); the plain rows here.
                HistoryMessageKind::Assistant if !(message.text.trim().is_empty() && message.attachments.is_empty()) =>
                    reply_row(app, session_id, message, &messages[index + 1..], streaming, if app.is_neo() { super::focus::linked(session, app, index) } else { Vec::new() }),
                _ => tracked(reply_row(app, session_id, message, &[], streaming, Vec::new()), session_id, &format!("msg:{}", message.id), tab_id),
            }
        }
    }
}

/// A tool call, or a folded run of them, cached until one of its messages or the tool rows'
/// own state (expansion, the selected child, the measured width) changes. Rune keeps five
/// viewports of rows mounted and builds each of them on every commit, so on a long live turn
/// an uncached card was built, and its diff parsed, on every streamed word. Its spinner rides
/// live values, so a running row needs no rebuild either.
fn tool_row(app: &App, session_id: &str, session: &super::Session, tab_id: u64, members: &[HistoryMessage], build: impl FnOnce() -> El) -> El {
    let Some(first) = members.first() else { return el() };
    let revisions: Vec<u64> = members.iter().map(|m| session.message_versions.get(&m.id).copied().unwrap_or(0)).collect();
    let version = (revisions, app.tools.epoch(), app.pal as *const _ as usize, app.ty.size.to_bits(), app.ty.weight.to_bits());
    // The list names the row by its row key, whatever the cached element is keyed.
    let row = if members.len() > 1 { format!("group:{}", first.id) } else { format!("msg:{}", first.id) };
    rune::memo(format!("tool:{tab_id}:{}", first.id), version, || tracked(build(), session_id, &row, tab_id))
}

/// Report where this row is drawn (`Session::row_at`): a moving transcript is held by one of
/// its rows (`anchor.rs`). `key` is the row's key in the list (`row_key`), the name Rune finds
/// it by. Bookkeeping only: it follows every frame of a scroll without committing.
fn tracked(row: El, session_id: &str, key: &str, tab_id: u64) -> El {
    let (sid, key) = (session_id.to_owned(), key.to_owned());
    row.on_layout_tx(move |a: &mut App, r: [f32; 4], tx: &mut Tx| {
        tx.live_only();
        let Some(view) = a.rects.get(&format!("timeline-view:{tab_id}")).copied() else { return };
        if let Some(session) = a.sessions.get_mut(&sid) { session.row_at(&key, r[1] - view[1], r[3]); }
    })
}

/// A question's bubble, cached like a tool row: its text, sender, type and column width are
/// all it is built from (its orb flows on live colours).
fn user_row(app: &App, session_id: &str, session: &super::Session, message: &HistoryMessage, tab_id: u64) -> El {
    let delivery = app.mobile_outbox.failure(session_id, &message.id);
    let sender = app.bubble_sender(session_id, message);
    let build = || {
        let (sid, mid) = (session_id.to_owned(), message.id.clone());
        let bubble = if let Some(failure) = delivery {
            super::user::failed(app, message, timeline_width(app), &sid, failure, sender).pt(26.0).arrives_whole()
        } else {
            super::user::sent(app, message, timeline_width(app), &sid, sender).key(format!("msg:{mid}")).pt(26.0).arrives_whole()
        };
        let bubble = if let Some(sent) = app.neo_lights.sent.as_ref().filter(|s| s.id == mid) {
            bubble.live_offset(&sent.offset).live_opacity(&sent.opacity)
        } else { bubble };
        bubble
            // Questions report where their row sits in the transcript while it is mounted; the
            // rail reveals a row never mounted by its key instead. Bookkeeping only: it
            // follows every frame of a scroll without committing.
            .on_layout_tx(move |a: &mut App, r: [f32; 4], tx: &mut Tx| {
                let Some(view) = a.rects.get(&format!("timeline-view:{tab_id}")).copied() else { tx.live_only(); return };
                // The entire bubble must clear the pinned status band, not just peek out of
                // the composer. Otherwise the line appears through the bubble's send spring.
                let bottom = composer_top(a, tab_id).unwrap_or(view[1] + view[3]) - 6.0 - a.activity_row_height();
                let Some(session) = a.sessions.get_mut(&sid) else { tx.live_only(); return };
                if let Some((id, visible)) = &mut session.activity_reveal && *id == mid {
                    if r[3] > 26.0 && r[1] + r[3] <= bottom + 1.0 {
                        visible.get_or_insert_with(std::time::Instant::now);
                    } else {
                        *visible = None;
                    }
                }
                let top = r[1] - view[1] + session.scroll.get().0;
                session.question_tops.insert(mid.clone(), top.max(0.0));
                session.row_at(&format!("msg:{mid}"), r[1] - view[1], r[3]);
                // Only the room under a just-sent message re-runs the view (`turn.rs`).
                if !session.turn_row_at(&mid, top) { tx.live_only(); }
            })
    };
    // A picture's thumbnail arrives after its row: those rows build every time.
    if !message.attachments.is_empty() { return build(); }
    let revision = session.message_versions.get(&message.id).copied().unwrap_or(0);
    let photo = app.senders.photo.as_ref().filter(|_| sender.own).map(|(_, key)| key);
    let version = (revision, delivery, session_id, app.is_neo(), sender, photo, app.ty.size.to_bits(), app.ty.weight.to_bits(), timeline_width(app).to_bits());
    // Keyed as the row is, so the question rail still finds it by `msg:<id>`.
    let images = (!message.attachments.is_empty()).then(|| app.inline_images_version());
    rune::memo(format!("msg:{}", message.id), (version, images), build)
}

impl App {
    /// Glide a conversation back to its newest message (the jump-to-latest button, Ctrl+D).
    pub fn jump_to_latest(&mut self, session_id: &str, tx: &mut Tx) {
        let key = format!("conversation:{session_id}");
        // Whatever glide or coast was running ends; Rune glides to the end and the view
        // follows it again once it lands.
        self.scrollers.stop(&key);
        // The glide cuts to two viewports from the end: rows leave unreported.
        if let Some(session) = self.sessions.get_mut(session_id) {
            session.cancel_neo_restore();
            session.forget_rows();
        }
        tx.scroll_to_bottom(key);
    }

    /// Ctrl+D in a conversation is the jump-to-latest button. Returns whether the key was taken.
    pub fn timeline_jump_key(&mut self, event: &rune::KeyEvent, tx: &mut Tx) -> bool {
        if crate::keys::ctrl_letter(event) != Some('d') || event.mods.shift || event.mods.alt { return false; }
        let crate::tabs::TabKind::Agent { session: Some(id) } = self.active_tab().kind.clone() else { return false };
        // The composer is a text field: its commits land at once unless told otherwise.
        tx.animated();
        self.jump_to_latest(&id, tx);
        true
    }

    /// A wheel or trackpad delta over a conversation's transcript.
    pub fn timeline_wheel(&mut self, session_id: &str, mut e: WheelEvent, line_h: f32, tx: &mut Tx) -> bool {
        // Keep native macOS finger/momentum distances 1:1; retain GPUiX's reading gain elsewhere.
        if !cfg!(target_os = "macos") && e.precise && !e.mods.shift && e.dx.abs() <= e.dy.abs() { e.dy *= 2.0; }
        if std::env::var_os("NEOISM_RUNE_TRACE_WHEEL").is_some() { eprintln!("wheel timeline dy={} precise={} phase={:?}", e.dy, e.precise, e.phase); }
        // Shift turns a wheel sideways: a wide table under the pointer takes it (`table.rs`).
        if e.mods.shift && !e.precise { return false; }
        let Some(session) = self.sessions.get_mut(session_id) else { return false };
        if e.dy != 0.0 { session.cancel_neo_restore(); }
        let up = e.dy > 0.0;
        if up { session.scrolled_up_at = Some(std::time::Instant::now()); }
        if e.dy != 0.0 { session.turn_released(); }
        let mirror = session.scroll.clone();
        let key = format!("conversation:{session_id}");
        // The transcript places the scroller's steps itself, by a row (`anchor.rs`).
        self.scrollers.own(&key);
        let taken = crate::ui::scroll::handle(&mut self.scrollers, &key, &e, 3.0 * line_h, std::rc::Rc::new(move || mirror.get()), tx);
        // Heading up: the page above is asked for well before the reader gets there.
        if up { self.request_older(session_id); }
        taken
    }

    /// The rows in view changed: load the older page when the first row shows, and light the
    /// question rail's tick for the question in view. Returns whether the view must re-run.
    fn timeline_rows_visible(&mut self, session_id: &str, items: &[RowItem], rows: &[usize], range: std::ops::Range<usize>) -> bool {
        // Only while someone scrolls up toward it (`request_older` checks): parked at the top,
        // nothing loads by itself.
        if range.start == 0 { self.request_older(session_id); }
        let remember = self.is_neo_session(session_id);
        let Some(session) = self.sessions.get_mut(session_id) else { return false };
        let (offset, max) = session.scroll.get();
        let first = rows.partition_point(|r| *r < range.start);
        session.visible_rows = if remember { range.clone() } else { 0..0 };
        session.visible_questions = rows[first..].iter().take_while(|r| **r < range.end).filter_map(|r| match items[*r] {
            RowItem::Message(i) => session.messages.get(i).map(|m| m.id.clone()),
            _ => None,
        }).collect();
        let active = super::ticks::active_index(rows, range, max - offset <= 1.0);
        session.set_rail_active(active, rgb(self.pal.fg).alpha(0.9));
        false
    }
}

/// How far from the end the transcript must be for the jump-to-latest button to show, and how
/// close for it to go: following a streaming reply the view trails its end by a few points.
const AWAY_SHOW: f32 = 24.0;
const AWAY_HIDE: f32 = 2.0;

impl App {
    /// Track whether the open conversation is scrolled away from its end. Returns whether the
    /// jump-to-latest button appears or goes (the views re-run for that alone).
    pub fn timeline_away_tick(&mut self) -> bool {
        let crate::tabs::TabKind::Agent { session: Some(id) } = self.active_tab().kind.clone() else { return false };
        let Some(session) = self.sessions.get_mut(&id) else { return false };
        let (offset, max) = session.scroll.get();
        let away = away_from_end(session.away, max - offset);
        std::mem::replace(&mut session.away, away) != away
    }
}

/// Whether the button shows `distance` points from the end, given whether it shows now.
fn away_from_end(showing: bool, distance: f32) -> bool {
    if showing { distance > AWAY_HIDE } else { distance > AWAY_SHOW }
}

/// The transcript's selection highlight.
pub(super) fn selection_color(app: &App) -> Color { crate::ui::selection::highlight(rgb(app.pal.accent)) }

/// A selecting drag carried past the transcript's top or bottom edge scrolls it, up to 22 pt a
/// frame, faster the further out (reaching full speed 32 pt beyond the edge).
const EDGE_ZONE: f32 = 32.0;
const EDGE_STEP: f32 = 22.0;

/// The transcript selection as it is being made (`state/selection.rs`).
#[derive(Default)]
pub struct Selecting {
    pub copy: crate::ui::selection::CopyOnRelease,
    drag_tab: Option<u64>,
    /// Where the pointer is during a selecting drag, in window points.
    pointer_y: Option<f32>,
}

impl App {
    /// A drag selecting in the transcript: remember it while it runs, and copy the selection
    /// when the press lets go (`end_selection`), as the original does.
    fn timeline_selection_changed(&mut self, tab: u64, change: &rune::SelectionChange, tx: &mut Tx) {
        // Rune stops notifying this watcher if the drag collapses back to its anchor.
        if change.selection().is_none() {
            self.selection = Selecting::default();
            return;
        }
        if let Some(text) = self.selection.copy.change(change, tx) { self.copied_selection = Some(text); }
        let owner = (change.dragging() && tx.pointer_pressed()).then_some(tab);
        if self.selection.drag_tab != owner { self.selection.pointer_y = None; }
        self.selection.drag_tab = owner;
    }

    /// Keep scrolling while a selecting drag rests near the transcript's top or bottom edge.
    /// Returns whether it moved (the frame clock keeps running then).
    pub fn timeline_edge_scroll(&mut self, tx: &mut Tx) -> bool {
        let Some(tab) = self.selection.drag_tab else { return false };
        // A release or unmount can happen without another local pointer move.
        if !tx.pointer_pressed() || tab != self.active_tab().id || tx.text_selection().is_none() {
            self.selection.drag_tab = None;
            self.selection.pointer_y = None;
            return false;
        }
        let Some(y) = self.selection.pointer_y else { return false };
        let crate::tabs::TabKind::Agent { session: Some(id) } = &self.active_tab().kind else { return false };
        let Some([_, top, _, h]) = self.rects.get(&format!("timeline-view:{tab}")).copied() else { return false };
        let Some(session) = self.sessions.get(id) else { return false };
        let (offset, max) = session.scroll.get();
        // The composer floats over the transcript's foot: the visible bottom is its top.
        let bottom = composer_top(self, tab).map_or(top + h, |card_top| (card_top - 6.0).min(top + h));
        // Only a drag carried past the visible transcript scrolls it (as a browser does); a
        // press resting inside, however near an edge, never moves the page.
        let above = top - y;
        let below = y - bottom;
        let delta = if above > 0.0 { -(above / EDGE_ZONE).clamp(0.1, 1.0) * EDGE_STEP }
            else if below > 0.0 { (below / EDGE_ZONE).clamp(0.1, 1.0) * EDGE_STEP }
            else { return false };
        let next = (offset + delta).clamp(0.0, max);
        if (next - offset).abs() < 0.5 { return false; }
        tx.scroll_to_y(format!("conversation:{id}"), next);
        true
    }
}

fn timeline_width(app: &App) -> f32 {
    if let crate::tabs::TabKind::Agent { session: Some(id) } = &app.active_tab().kind {
        if let Some(session) = app.sessions.get(id).filter(|s| s.width > 0.0) { return session.width; }
    }
    let width = app.rects.get(&format!("agent-area:{}", app.active_tab().id)).map_or(app.window[0], |rect| rect[2]);
    let custom = if cfg!(target_os = "ios") { None } else { app.chat_chrome.chat_width_percent };
    (width - 2.0 * chat_side_padding(custom, width)).max(1.0)
}

// Rune reports marker offsets in its input. Keep those separate from the stable
// reply offsets: expanding [] adds a byte, and each memo renders a subslice.
fn reply_tasks<'a>(source: &'a str, base: usize, overrides: Option<&std::collections::BTreeMap<usize, bool>>)
    -> (std::borrow::Cow<'a, str>, Vec<(usize, usize)>) {
    use pulldown_cmark::{Event, Options, Parser, Tag};
    let mut offsets = Vec::new();
    if !source.contains('[') { return (source.into(), offsets); }
    let mut rendered = String::new();
    let mut cursor = 0;
    let options = Options::ENABLE_TASKLISTS | Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH;
    for (event, range) in Parser::new_ext(source, options).into_offset_iter() {
        let (at, len, checked) = match event {
            Event::TaskListMarker(checked) => (range.start, 3, checked),
            Event::Start(Tag::Item) => {
                let item = &source[range.clone()];
                let Some(prefix) = item.find([' ', '\t']) else { continue };
                let rest = item[prefix..].trim_start_matches([' ', '\t']);
                let Some(label) = rest.strip_prefix("[]") else { continue };
                if !label.is_empty() && !label.as_bytes()[0].is_ascii_whitespace() { continue; }
                (range.end - rest.len(), 2, false)
            }
            _ => continue,
        };
        rendered.push_str(&source[cursor..at]);
        offsets.push((rendered.len(), base + at));
        let checked = overrides.and_then(|m| m.get(&(base + at))).copied().unwrap_or(checked);
        rendered.push_str(if checked { "[x]" } else { "[ ]" });
        cursor = at + len;
    }
    if offsets.is_empty() { return (source.into(), offsets); }
    rendered.push_str(&source[cursor..]);
    (rendered.into(), offsets)
}

#[test]
fn reply_tasks_offsets_survive_streaming() {
    let source = "- [] same\n- [ ] same\n  - [X] [link](url)\n- [x] `code`\n";
    let extra = "\n```md\n- [] fenced\n- [ ] literal\n```\n\n    - [] example\n\n- [](url)\n- `[]`\n- []invalid";
    let (_, markers) = reply_tasks(source, 50, None);
    assert_eq!(markers.len(), 4);
    let overrides = [(52, true), (markers[2].1, false)].into();
    let full = format!("{source}{extra}");
    let (display, after) = reply_tasks(&full, 50, Some(&overrides));
    assert_eq!(after, markers);
    assert_eq!(display, format!("- [x] same\n- [ ] same\n  - [ ] [link](url)\n- [x] `code`\n{extra}"));
}

pub(crate) fn markdown_style(app: &App) -> MarkdownStyle {
    let p = app.pal;
    MarkdownStyle::neutral(is_dark(p.bg))
        .text(rgb(p.fg))
        .selection(selection_color(app))
        // List markers and level 4+ headings take `muted`; the original draws bullets blue.
        .muted(rgb(p.blue))
        .link(rgb(p.blue))
        .inline_code_bg(Color::TRANSPARENT)
        // `code_frame` draws the card; the kit's own block is bare so numbers line up with rows.
        .code_block(Color::TRANSPARENT, Color::TRANSPARENT)
        .code_block_padding(0.0, 0.0)
        .body_font(app.ty.chat_body())
        .heading_font(1, app.ty.chat_heading(1))
        .heading_font(2, app.ty.chat_heading(2))
        .heading_font(3, app.ty.chat_heading(3))
        // Preserve Geist Mono's existing weight, advance and line boxes for code.
        .code_block_font(app.ty.body())
        .inline_code_font(1.0, app.ty.weight)
        .inline_code_pad(0.0)
        .code_block_text(code_ink(p, p.fg))
        .syntax_theme(syntax_theme(p))
        .rule(rgb(p.border))
        .list(18.0, 6.0)
}

fn luminance(c: Color) -> f32 { 0.2126 * c.r + 0.7152 * c.g + 0.0722 * c.b }

/// The light card is darker than the page. Keep the palette's hue, but cap the
/// linear luminance for 4.5:1 contrast even over dark wallpaper (90% fill).
fn code_ink(p: &crate::ui::theme::Palette, hex: u32) -> Color {
    let c = rgb(hex);
    if is_dark(p.surface) { return c; }
    // Keep ordinary code a step darker than comments and line numbers.
    let ratio = if hex == p.fg { 7.0 } else { 4.6 };
    let limit = ((0.90 * luminance(rgb(p.surface)) + 0.05) / ratio - 0.05).max(0.);
    let y = luminance(c);
    if y <= limit { return c; }
    let scale = limit / y;
    Color { r: c.r * scale, g: c.g * scale, b: c.b * scale, ..c }
}

/// Use the same syntax colors in Markdown and streamed slabs. Even the kit's
/// light default for variables (including Bash arguments) is pale on this card.
fn syntax_theme(p: &crate::ui::theme::Palette) -> SyntaxTheme {
    let ink = |hex| code_ink(p, hex);
    let theme = SyntaxTheme::neutral(is_dark(p.surface))
        .with(Syntax::Keyword, ink(p.syn_keyword))
        .with(Syntax::String, ink(p.syn_string))
        .with(Syntax::Number, ink(p.syn_number))
        .with(Syntax::Comment, ink(p.syn_comment))
        .with(Syntax::Type, ink(p.syn_type))
        .with(Syntax::Function, ink(p.syn_func))
        .with(Syntax::Property, ink(p.syn_property))
        .with(Syntax::Punctuation, ink(p.syn_special));
    if is_dark(p.surface) { return theme; }
    let text = ink(p.fg);
    theme.with(Syntax::Variable, text)
        .with(Syntax::Parameter, text)
        .with(Syntax::Operator, text)
        .with(Syntax::Inserted, ink(p.green))
        .with(Syntax::Deleted, ink(p.red))
        .with(Syntax::Heading, ink(p.syn_keyword))
        .with(Syntax::Link, ink(p.blue))
        .with(Syntax::Regex, ink(p.syn_string))
        .with(Syntax::Attribute, ink(p.syn_property))
}

/// Lines per slab of a long code block.
const SLAB_LINES: usize = 32;

/// A long fenced code block (`prose::Cut::Code`: the fence's own lines, closed or still
/// arriving), drawn as the kit and `code_frame` draw one, in slabs of `SLAB_LINES` lines.
///
/// As one text a block is shaped whole each time it changes: a 900 line file streaming in
/// was 20 ms of every update by its end, a third of the frames it should have shown. Each
/// slab is a text of its own, cached by what it draws, so an update shapes the last slab only.
/// The lexer runs over the whole block (0.1 to 0.6 ms per thousand lines, cached by the kit
/// until the text changes), so a comment or string that crosses slabs keeps its colour; a line
/// still arriving draws plain until it ends, as the kit draws it.
fn code_slabs(app: &App, session: &str, id: &str, source: &str, arriving: bool, revision: impl std::hash::Hash + Copy) -> El {
    let p = *app.pal;
    let ty = app.ty;
    let mut lines = source.split_inclusive('\n');
    let opening = lines.next().unwrap_or_default();
    let language = prose::line_language(opening);
    let marker = { let t = opening.trim_start(); &t[..t.len() - t.trim_start_matches(['`', '~']).len()] };
    let body = &source[opening.len()..];
    // The closing fence, if it has arrived, is the last line.
    let closed = body.rfind('\n').map(|end| body[..end].rfind('\n').map_or(0, |start| start + 1)).filter(|start| !marker.is_empty() && body[*start..].trim().starts_with(marker) && body[*start..].trim().trim_start_matches(['`', '~']).is_empty());
    let last_line = body.rfind('\n').map_or(0, |end| end + 1);
    let closed = closed.or_else(|| (!marker.is_empty() && body[last_line..].trim().starts_with(marker) && body[last_line..].trim().trim_start_matches(['`', '~']).is_empty() && !body[last_line..].trim().is_empty()).then_some(last_line));
    let code = match closed { Some(end) => body[..end].strip_suffix('\n').unwrap_or(&body[..end]), None => body };
    let open = closed.is_none() && arriving;
    // Colour runs up to the last complete line while the block is still arriving.
    let coloured = if open { code.rfind('\n').map_or(0, |end| end + 1) } else { code.len() };
    let highlights = match language {
        Some(lang) if rune_kit::syntax::known(lang) => rune_kit::syntax::highlight(Some(lang), &code[..coloured]),
        _ => std::rc::Rc::from(Vec::new()),
    };
    let theme = syntax_theme(&p);
    // Blank lines that end the block are drawn, as the kit draws them, but not numbered.
    let shown = code;
    let numbered = code.trim_end_matches('\n').lines().count().max(1);
    let total = shown.split('\n').count();
    let digits = numbered.to_string().len();
    let look = (app.pal as *const _ as usize, ty.size.to_bits(), ty.weight.to_bits(), timeline_width(app).to_bits());
    let selection = selection_color(app);
    let mut slabs = col().w_full();
    let (mut at, mut line, mut first_highlight) = (0, 1, 0);
    let slab_count = total.div_ceil(SLAB_LINES);
    for index in 0..slab_count {
        // This slab's lines, without the newline that ends its last one.
        let rest = &shown[at..];
        let end = rest.match_indices('\n').nth(SLAB_LINES - 1).map_or(rest.len(), |(i, _)| i);
        let slab = &rest[..end];
        let range = at..at + end;
        let count = slab.split('\n').count();
        while highlights.get(first_highlight).is_some_and(|(r, _)| r.end <= range.start) { first_highlight += 1; }
        let settled = !open || index + 1 < slab_count;
        let (first_line, from) = (line, first_highlight);
        let (highlights, theme) = (highlights.clone(), &theme);
        let key = (slab, look, first_line, digits, numbered.min(first_line + count), settled, coloured.clamp(range.start, range.end) - range.start, revision);
        slabs = slabs.child(rune::memo(format!("{id}:{index}"), key, move || {
            let numbers: String = (first_line..(first_line + count).min(numbered + 1)).map(|n| format!("{n:>digits$}")).collect::<Vec<_>>().join("\n");
            let within: Vec<_> = highlights[from..].iter().take_while(|(r, _)| r.start < range.end)
                .map(|(r, paint)| (r.start.max(range.start) - range.start..r.end.min(range.end) - range.start, *paint)).collect();
            let mut code = rune::rich(slab.to_owned(), theme.spans(&within, 0)).font(ty.body()).color(code_ink(&p, p.fg)).reveal(0.0)
                .selectable(true).selection_color(selection).w_full();
            // A copy across the block's edges leaves a blank line, as the kit's block does.
            if index == 0 || index + 1 == slab_count {
                code = code.copy_breaks(if index == 0 { 2 } else { 1 }, if index + 1 == slab_count { 2 } else { 1 });
            }
            row().w_full()
                .child(el().pr(18.0).child(text(numbers).font(ty.body()).color(code_ink(&p, p.muted))))
                .child(col().grow(1.0).child(code))
        }));
        at = (range.end + 1).min(shown.len());
        line += count;
    }
    code_surface(&p)
        .child(code_header(&p, ty, language.unwrap_or("text"), code.to_owned()))
        .child(code_viewport(id, slabs, app.window[0] < 600.0, Some(&super::table::Horizontal::new(app, session))))
}

fn code_viewport(id: &str, body: El, compact: bool, chat: Option<&super::table::Horizontal>) -> El {
    let key = format!("code-x:{id}");
    let content = row().w_full().px(if compact { 10.0 } else { 22.0 }).py(12.0).child(body);
    match chat {
        Some(chat) => chat.code(key, content),
        None => el().key(key).w_full().scroll_x().child(content),
    }
}

/// Code blocks: a header with the language and Copy, then numbered lines (`reference/06`).
pub(crate) fn code_frame(app: &App, scope: String) -> impl Fn(El, &CodeFrame<'_>) -> El + 'static {
    framed_code(app, scope, None)
}

fn framed_code(app: &App, scope: String, chat: Option<super::table::Horizontal>) -> impl Fn(El, &CodeFrame<'_>) -> El + 'static {
    let p = *app.pal;
    let ty = app.ty;
    let compact = app.window[0] < 600.0;
    move |code: El, frame: &CodeFrame<'_>| {
        let lines = frame.source.trim_end_matches('\n').lines().count().max(1);
        let mut numbers = col().pr(if compact { 8.0 } else { 18.0 }).items_end();
        let gutter = code_ink(&p, p.muted);
        for n in 1..=lines {
            numbers = numbers.child(text(n.to_string()).font(ty.body()).color(gutter));
        }
        let source = frame.source.to_owned();
        code_surface(&p)
            .child(code_header(&p, ty, frame.language.unwrap_or("text"), source))
            .child(code_viewport(&format!("{scope}:{}", frame.index), row().child(numbers).child(code), compact, chat.as_ref()))
    }
}

fn diagram_frame(app: &App, session: &str, frames: std::collections::HashMap<usize, El>, scope: String) -> impl Fn(El, &CodeFrame<'_>) -> El + 'static {
    let code = framed_code(app, scope, Some(super::table::Horizontal::new(app, session)));
    move |body, frame| {
        if let Some(diagram) = frames.get(&frame.index) { return diagram.clone(); }
        code(body, frame)
    }
}

/// Shared with editable Markdown. Keep the card chrome and native Copy feedback identical.
pub(crate) fn code_surface(p: &crate::ui::theme::Palette) -> El {
    col().w_full().radius(14.0).fill(rgb(p.surface).alpha(0.9)).border(1.0, rgb(p.border)).clip_rounded(14.0)
}

pub(crate) fn code_header(p: &crate::ui::theme::Palette, ty: crate::ui::theme::Type, language: &str, source: String) -> El {
    code_header_with_action(p, ty, language, source, None)
}

pub(crate) fn code_header_with_action(p: &crate::ui::theme::Palette, ty: crate::ui::theme::Type, language: &str, source: String, action: Option<El>) -> El {
    let mut controls = row().center_y().gap(4.0);
    if let Some(action) = action { controls = controls.child(action); }
    row().w_full().h(38.0).pl(22.0).pr(12.0).center_y().justify_between().fill(rgb(p.surface).alpha(0.55))
        .child(text(language.to_owned()).font(ty.small()).color(code_ink(p, p.yellow)))
        .child(controls.child(copy_button(p, ty, source)))
}

fn compaction_divider(app: &App, message: &HistoryMessage, label: &str) -> El {
    row().key(format!("msg:{}", message.id)).w_full().py(20.0).gap(14.0).center_y()
        .child(el().grow(1.0).h(1.0).fill(rgb(app.pal.border)))
        .child(text(label.to_owned()).font(app.ty.small()).color(rgb(app.pal.muted)))
        .child(el().grow(1.0).h(1.0).fill(rgb(app.pal.border)))
}

/// A workflow's start or finish in the chat it reports to (`normalize_workflow_notice`): a quiet
/// notice like the others, a failure in red, and the run's own chat a press away.
fn workflow_notice(app: &App, message: &HistoryMessage) -> El {
    let p = app.pal;
    let s = app.ty.scale();
    let key = format!("msg:{}", message.id);
    if message.text.is_empty() { return el().key(key).w_full().h(0.0); }
    let ink = if message.status == "failed" { p.red } else { p.muted };
    let mut notice = col().key(key).w_full().pt(16.0)
        .child(text(message.text.clone()).font(app.ty.small()).color(rgb(ink)).w_full().wrap()
            .selectable(true).selection_color(selection_color(app)));
    if !message.detail.is_empty() {
        let run = message.detail.clone();
        // Under the line, inset like a reply's actions, so a narrow column keeps the text whole.
        notice = notice.child(row().key(format!("workflow-run-chat:{}", message.id)).mt(2.0 * s).ml(-7.0 * s)
            .h(24.0 * s).px(7.0 * s).gap(5.0 * s).radius(6.0 * s).center_y()
            .hover(rgb(p.fg).alpha(0.08)).cursor(rune::Cursor::Pointer)
            .child(text("Open run chat").font(app.ty.sans(12.0, 500.0)).color(rgb(p.muted)))
            .child(text("\u{f054}").font(app.ty.icon_sized(10.0)).color(rgb(p.muted)))
            .on_press(move |a: &mut App| a.open_conversation(&run)));
    }
    notice
}

/// A thought: its title over its text. `newest_only` draws just the part being written
/// (a folded turn's current thought, `focus.rs`).
fn reasoning_row(app: &App, session_id: &str, message: &HistoryMessage, streaming: bool, newest_only: bool) -> El {
    let p = app.pal;
    let key = format!("msg:{}", message.id);
    let diagrams = if crate::ui::mermaid::contains_fence(&message.text) { (app.mermaid_cache.epoch(), app.mermaid_view_version) } else { (0, 0) };
    let font = app.ty.chat_sized(13.0);
    let style = markdown_style(app).text(rgb(p.dim)).muted(rgb(p.dim)).body_font(font)
        .heading_font(1, font).heading_font(2, font).heading_font(3, font).heading_font(4, font)
        .code_block_font(app.ty.sized(13.0));
    let mut body = col().key(key).w_full().pt(24.0).gap(10.0);
    if streaming { body = body.instant_changes(); }
    let (title, reasoning) = reasoning_parts(message);
    body = body.child(text(title.to_owned())
        .w_full().wrap().font(app.ty.chat_body().italic()).color(rgb(p.yellow).alpha(0.85))
        .selectable(true).selection_color(selection_color(app)));
    let pieces = prose::chunks(reasoning);
    let last = pieces.len().saturating_sub(1);
    // A folded turn shows the thought being had, not the ones before it.
    let newest = pieces.iter().rposition(|piece| !piece.text.trim().is_empty()).unwrap_or(0);
    let look = (p as *const _ as usize, app.ty.size.to_bits(), app.ty.weight.to_bits(), timeline_width(app).to_bits(), diagrams);
    // The pieces stack as one text: 10 above a heading's (this column's gap, as before),
    // the kit's own block margin above one cut at a paragraph.
    let mut thought = col().w_full();
    let mut first = true;
    for (index, piece) in pieces.into_iter().enumerate() {
        let (piece, space) = (piece.text, if piece.cut == prose::Cut::Heading { 10.0 } else { piece.space });
        if piece.trim().is_empty() || (newest_only && index != newest) { continue; }
        let arriving = streaming && index == last;
        let block = rune::memo(format!("reasoning:{}:{index}", message.id), (piece, look, arriving), || {
            let (rendered, diagrams) = crate::ui::mermaid::prepare(app, piece, &format!("reasoning:{}:{index}", message.id), timeline_width(app));
            Markdown::new(rendered.into_owned()).streaming(arriving).reveal(0.0)
                .code_frame(diagram_frame(app, session_id, diagrams, format!("reasoning:{}:{index}", message.id))).selectable(true)
                .on_link_tx(|a: &mut App, url: &str, _: &mut Tx| a.open_link(url))
                .render(&style).selection_group(false)
        });
        thought = thought.child(if first { block } else { col().w_full().pt(space).child(block) });
        first = false;
    }
    body = body.child(thought);
    body
}

#[cfg(test)]
fn message_row(app: &App, message: &HistoryMessage, streaming: bool) -> El {
    reply_row(app, &app.active_session().unwrap_or_default(), message, &[], streaming, Vec::new())
}

pub(super) struct Incoming {
    pub surface: u32,
    pub ink: u32,
    pub link: u32,
}

pub(super) fn incoming(p: &crate::ui::theme::Palette) -> Incoming {
    if crate::ui::theme::is_dark(p.bg) {
        Incoming { surface: 0x262628, ink: 0xffffff, link: 0x85c4ff }
    } else {
        Incoming { surface: 0xe9e9eb, ink: 0x151517, link: 0x0056b3 }
    }
}

fn build_reply(app: &App, session: &str, message: &HistoryMessage, minister: Option<(&str, u32, bool)>, body: El) -> El {
    let id = message.id.as_str();
    let key = format!("msg:{id}");
    let Some((name, avatar, continues)) = minister else { return body.pt(24.0).key(key).child_meta(app, message, None) };
    let scale = app.ty.scale();
    let gutter = crate::ui::neo::REPLY_LANE * scale;
    // Keep the footer out of the horizontal flex calculation, including when its actions are hidden.
    let mut column = col().key(key).w_full();
    let body = body.key(format!("minister-body:{id}"));
    if continues { return column.pt(24.0).pl(gutter).child(body); }
    let size = crate::ui::neo::REPLY_AVATAR * scale;
    let target = (session.to_owned(), id.to_owned());
    let tap = target.clone();
    let icon = el().key(format!("minister-reply:{id}")).label(name.to_owned()).w(size).h(size)
        .child(crate::ui::neo::chat_portrait(app, avatar, size, session, &format!("reply:{id}"), None))
        .on_hover_change(move |a: &mut App, inside, _: &mut rune::Tx| {
            if cfg!(target_os = "ios") || a.window[0] < 640.0 { return; }
            if inside { a.minister_tip = Some(target.clone()); }
            else if a.minister_tip.as_ref() == Some(&target) { a.minister_tip = None; }
        })
        .on_press(move |a: &mut App| {
            if cfg!(target_os = "ios") || a.window[0] < 640.0 {
                a.minister_tip = (a.minister_tip.as_ref() != Some(&tap)).then(|| tap.clone());
            }
        });
    if message.status.contains(" · ") {
        return column.pt(24.0).child(col().w_full().pl(gutter).child(body))
            .child_meta(app, message, Some(icon));
    }
    let reply = row().w_full().pt(24.0).items_end().gap(crate::ui::neo::REPLY_GAP * scale);
    let mut body = body.w(0.0).grow(1.0).min_w(0.0);
    // Rune tracks growth on the virtual row. A new footer isn't appended prose:
    // easing its height would lift the avatar and clip already visible lines.
    if !app.neo_lights.reduced && !crate::glass_cursor::reduce_motion()
        && app.sessions.get(session).and_then(|s| s.messages.last()).is_some_and(|m| m.id == id) {
        column = column.ease_appends(0.18).append_limit(app.window[1]);
        body = body.growth_fill().clip_rounded(0.0);
    }
    column.child(reply.child(icon.growth_bottom()).child(body))
}


fn reply_row(app: &App, session_id: &str, message: &HistoryMessage, after: &[HistoryMessage], streaming: bool, tasks: Vec<super::focus::Handoff>) -> El {
    use crate::shells::chat_first::NeoPlacement;
    let p = app.pal;
    let key = format!("msg:{}", message.id);
    let minister = if message.kind == HistoryMessageKind::Assistant && !app.is_neo() && !app.is_neo_session(session_id) {
        app.cabinet_profile(session_id).map(|m| (m.name.as_str(), m.avatar, super::focus::reply_continues(after)))
    } else { None };
    // Some providers project code parts as raw text plus a language, not a fence.
    // Their completion boundary is the stream state, rather than Markdown syntax.
    if matches!(message.kind, HistoryMessageKind::Assistant | HistoryMessageKind::Reasoning)
        && message.output_kind == Some(neoism_protocol::agent::HistoryOutputKind::Code)
        && message.lang.trim().eq_ignore_ascii_case("mermaid") {
        let chart = if streaming {
            // Keep growing code parts in the existing bounded shaping slabs until done.
            let revision = app.active_session().and_then(|id| app.sessions.get(&id))
                .and_then(|s| s.message_versions.get(&message.id)).copied().unwrap_or(0);
            code_slabs(app, session_id, &key, &format!("```mermaid\n{}", message.text), true, revision)
        } else {
            crate::ui::mermaid::card(app, &key, &message.text, timeline_width(app))
        };
        let row = build_reply(app, session_id, message, minister, col().w_full().child(chart));
        // Assistant rows normally report from their memo; this specialized frame bypasses it.
        return if message.kind == HistoryMessageKind::Assistant {
            let session = app.active_session().unwrap_or_default();
            tracked(row, &session, &format!("msg:{}", message.id), app.active_tab().id)
        } else { row };
    }
    let diagrams = if crate::ui::mermaid::contains_fence(&message.text) { (app.mermaid_cache.epoch(), app.mermaid_view_version) } else { (0, 0) };
    if super::neo_message(message) {
        return super::user::view(app, message, timeline_width(app)).key(key).pt(26.0).arrives_whole();
    }
    match message.kind {
        HistoryMessageKind::User => super::user::view(app, message, timeline_width(app))
            .key(key).pt(26.0).arrives_whole(),
        HistoryMessageKind::Reasoning => reasoning_row(app, session_id, message, streaming, false),
        HistoryMessageKind::Tool | HistoryMessageKind::Subtask => tools::row(app, message),
        HistoryMessageKind::Compaction => compaction_divider(app, message, "Compacted"),
        HistoryMessageKind::System if message.title == "Goal Started" => {
            let mut label = text("Goal Started").font(app.ty.small()).color(rgb(p.green));
            if let Some(notice) = app.active_session().and_then(|id| app.sessions.get(&id))
                .and_then(|session| session.goal_notice.as_ref()).filter(|notice| notice.id == message.id) {
                label = label.live_text(&notice.label);
            }
            row().key(key).w_full().py(20.0).gap(14.0).center_y()
                .child(el().grow(1.0).h(1.0).fill(rgb(p.border)))
                .child(label)
                .child(el().grow(1.0).h(1.0).fill(rgb(p.border)))
        },
        HistoryMessageKind::System if message.tool == super::WORKFLOW_NOTICE => workflow_notice(app, message),
        HistoryMessageKind::System if super::outcome::is_notice(message) => {
            let failed = message.title == "Agent error";
            let body = super::outcome::summary(&message.text);
            text(if failed { format!("Agent error: {body}") } else { body }).key(key)
                .font(app.ty.sans(14.0, 500.0)).color(rgb(if failed { p.red } else { p.yellow }))
                .pt(16.0).w_full().wrap().max_lines(6)
                .selectable(true).selection_color(selection_color(app))
        }
        // Bound notices to six source lines before layout: `max_lines`
        // alone leaves a many-paragraph text its full height, which breaks narrow transcripts.
        HistoryMessageKind::System => text(message.text.lines().take(6).collect::<Vec<_>>().join("\n")).key(key)
            .font(app.ty.small()).color(rgb(p.muted)).pt(16.0).w_full().wrap().max_lines(6).truncate()
            .selectable(true).selection_color(selection_color(app)),
        // A reply that hasn't streamed any text yet takes no room: no padded empty paragraph
        // (a blank line) above where the text will start.
        HistoryMessageKind::Assistant if message.text.trim().is_empty() && message.attachments.is_empty() => el().key(key).w_full().h(0.0),
        HistoryMessageKind::Assistant => {
            let revision = (app.inline_images_version(), app.sessions.get(session_id).and_then(|s| s.message_versions.get(&message.id)).copied().unwrap_or(0));
            // A wide table's scroll bar holds above the composer: only a reply with a table is
            // built from where that is.
            let foot = if message.text.contains('|') { transcript_foot(app, app.active_tab().id) } else { 0.0 };
            let pdf_links = !streaming && super::pdf::may_have_link(&message.text);
            let pdf_version = (pdf_links || message.attachments.iter().any(super::pdf::is_pdf)).then_some(app.attach.pdf.version);
            let version = (revision, app.pal as *const _ as usize, app.ty.size.to_bits(), app.ty.weight.to_bits(), timeline_width(app).to_bits(), streaming, foot.to_bits(), diagrams, pdf_version);
            let tab_id = app.active_tab().id;
            let memo_key = format!("assistant:{tab_id}:{}", message.id);
            let session_id = session_id.to_owned();
            let portrait = app.is_neo().then_some(app.neo_lights.look);
            let arriving = app.neo_lights.arriving.as_deref() == Some(message.id.as_str());
            let source = message.text.as_str();
            // Keep the same text nodes on idle so their last few words finish painting.
            let fade = (portrait.is_some() || minister.is_some()) && !app.neo_lights.reduced
                && app.stream_pace.live_append.as_ref().is_some_and(|(s, m, v)| s == &session_id && m == &message.id && *v == revision.1)
                && !crate::glass_cursor::reduce_motion();
            let placement = (!tasks.is_empty()).then_some(app.chat_chrome.neo_placement);
            let host = task_state::host(app);
            let checks = app.reply_tasks.get(&host, &session_id, &message.id);
            let scope = (&host, &session_id, checks);
            rune::memo(memo_key.clone(), (version, portrait, minister, arriving, fade, placement, &tasks, scope), || tracked({
            // Pipe tables render as the original's data grid; everything else as markdown.
            let neo = portrait.is_some();
            let incoming = incoming(app.pal);
            let ink = rgb(incoming.ink);
            let selection = rgb(incoming.link).alpha(0.25);
            let style = if neo {
                markdown_style(app).text(ink).muted(ink).link(rgb(incoming.link))
                    .selection(selection).inline_code_bg(ink.alpha(0.08))
            } else { markdown_style(app) };
            // Padding, not margin: a virtual row's top margin is dropped from its measured height.
            let scale = app.ty.scale();
            let task_style = style.clone().list(19.0 * scale, 6.0).task_checkbox(12.0 * scale, 2.0 * scale, scale, None,
                rgb(p.green), rgb(p.bg), Color::TRANSPARENT, rgb(p.dim));
            let pad = 12.0 * scale;
            let available = timeline_width(app);
            let width = if neo { (super::user::neo_column(available, scale) - 2.0 * pad).max(1.0) }
                else if minister.is_some() { (available - crate::ui::neo::REPLY_LANE * scale).max(1.0) }
                else { available };
            let mut strip = super::attach::message_strip(app, &session_id, &message.id, &message.attachments, width);
            let (mut text, photos) = if neo && source.contains("![") {
                super::gallery::separate_photos(source)
            } else { (std::borrow::Cow::Borrowed(source), Vec::new()) };
            if neo && strip.is_some() {
                text = super::attach::display_attachment_text(&text, message.attachments.iter().any(|a| a.mime.starts_with("image/")), message.attachments.iter().any(super::pdf::is_pdf)).into();
            }
            let text = text.as_ref();
            let plain = text.trim();
            // A live append can stay marked for fading through idle. Size plain replies
            // from their content just as we do when loading them from history.
            let footer = placement == Some(NeoPlacement::Footer);
            let simple = neo && !footer && !pdf_links && text.len() < 256
                && !plain.contains(['\n', '`', '|', '[', '*', '_', '~', '<', '>', '\\', ':', '#'])
                && !plain.starts_with(['-', '+']) && !plain.contains("www.")
                && !plain.starts_with(|c: char| c.is_ascii_digit());
            let compact = simple && !streaming && !fade;
            let mut body = if neo {
                let bubble = col().key("neo-reply-body").px(pad).py(9.0 * scale).radius(20.0 * scale).fill(rgb(incoming.surface));
                if compact {
                    let bubble = if rune::text::measure(plain, &[], app.ty.chat_body(), None).0 > width {
                        bubble.w(width + 2.0 * pad)
                    } else { bubble.max_w(width + 2.0 * pad) };
                    bubble.child(rune::text(plain.to_owned()).max_w(width)
                        .font(app.ty.chat_body()).color(ink).wrap_anywhere()
                        .selectable(true).selection_color(selection))
                } else if simple {
                    // Keep the Markdown nodes for append fades, including through idle.
                    let measured = rune::text::measure(plain, &[], app.ty.chat_body(), None).0;
                    bubble.w(measured.ceil().min(width) + 2.0 * pad)
                } else { bubble.w(width + 2.0 * pad) }
            } else { col().w_full() }.gap(BLOCK_GAP);
            // The row opens at once. Fade only appended glyphs, never the block or its layout.
            if streaming { body = body.instant_changes(); }
            // Leading newlines from the stream would open the reply with blank lines.
            let segments = if compact { Vec::new() } else { super::table::segments(text.trim_start_matches(['\n', '\r'])) };
            let last_segment = segments.len().saturating_sub(1);
            let look = (app.pal as *const _ as usize, app.ty.size.to_bits(), app.ty.weight.to_bits(), timeline_width(app).to_bits());
            for (n, segment) in segments.into_iter().enumerate() {
                match segment {
                    super::table::Segment::Table(rows) => body = body.child(super::table::view(app, &rows, width, &style, format!("table-x:{tab_id}:{}:{n}", message.id), foot, &session_id, &message.id)),
                    // Prose is drawn a heading's worth at a time, each piece cached by its own
                    // text: a reply still arriving builds its last piece only (`prose::chunks`).
                    super::table::Segment::Text(text) => {
                        let pieces = prose::chunks(text);
                        let last_piece = pieces.len() - 1;
                        // The pieces stack as the one document they are, each owed its own space.
                        let mut prose_column = col().w_full();
                        for (k, prose::Piece { text: piece, space, cut }) in pieces.into_iter().enumerate() {
                            let arriving = streaming && n == last_segment && k == last_piece;
                            let block = if cut == prose::Cut::Code {
                                // Its slabs are memos of their own, keyed by what each draws.
                                code_slabs(app, &session_id, &format!("code:{tab_id}:{}:{n}:{k}", message.id), piece, arriving, revision.0)
                            } else {
                              let diagram_version = if crate::ui::mermaid::contains_fence(piece) { diagrams } else { (0, 0) };
                              let base = piece.as_ptr() as usize - text.as_ptr() as usize;
                              rune::memo(format!("md:{n}:{k}"), (piece, look, arriving, revision.0, diagram_version, scope, base), || {
                                 let images = app.session_images(&session_id, &message.id, piece);
                                 let mut content = col().w_full();
                                 for part in super::gallery::parts(piece) {
                                 let piece = match part {
                                     super::gallery::Part::Photos { range, photos } => {
                                         let gallery_key = format!("markdown-gallery:{tab_id}:{}:{n}:{k}:{}", message.id, range.start);
                                         content = content.child(super::gallery::view(app, &gallery_key, &photos, &images, width));
                                         continue;
                                     }
                                     super::gallery::Part::Text(text) => text,
                                 };
                                 let offset = piece.as_ptr() as usize - text.as_ptr() as usize;
                                 let (display, markers) = reply_tasks(piece, offset, checks);
                                 let (rendered, diagrams) = crate::ui::mermaid::prepare(app, &display, &format!("message:{}:{n}:{k}", message.id), width);
                                 let images = images.clone();
                                 let message_id = message.id.clone();
                                 let mut md = Markdown::new(rendered.into_owned());
                                 let interactive = !markers.is_empty() && !session_id.is_empty();
                                 if interactive {
                                     let (host, session, id) = (host.clone(), session_id.clone(), message_id.clone());
                                     md = md.on_task(move |app: &mut App, _, at, checked| {
                                         if let Ok(i) = markers.binary_search_by_key(&at, |m| m.0)
                                             && task_state::host(app) == host {
                                             app.reply_tasks.set(&host, &session, &id, markers[i].1, checked);
                                         }
                                     });
                                 }
                                 let image_session = session_id.clone();
                                 let block = md
                                 .images(move |src| images.get(src).cloned())
                                 .image_frame(move |image, frame| {
                                     let message_id = message_id.clone();
                                     let src = frame.src.to_owned();
                                      let name = if frame.alt.is_empty() { "Image preview" } else { frame.alt }.to_owned();
                                      let session = image_session.clone();
                                      let image = image.on_press(move |app: &mut App| app.preview_session_image(&session, &message_id, &src, &name));
                                      // Constrain the column before measuring the image's aspect ratio.
                                      if let Some([w, _]) = frame.image.size() { col().w_full().max_w(w as f32).child(image) } else { image }
                                 })
                                .streaming(arriving)
                                .reveal(0.0)
                                 .code_frame(diagram_frame(app, &session_id, diagrams, format!("{tab_id}:{}:{n}:{k}", message.id)))
                                .selectable(true)
                                // Links show a hand and open on click: web links in the browser, file
                                // links (`path`, `path:12`, `path#L12`, `file://…`) in the editor.
                                .on_link_tx(|a: &mut App, url: &str, _: &mut Tx| a.open_link(url))
                                .render(if interactive { &task_style } else { &style })
                                // One selection spans the whole transcript, not just this block.
                                 .selection_group(false);
                                 content = content.child(if interactive { block.press_on_child("control") } else { block });
                                 }
                                 content
                              })
                            };
                            prose_column = prose_column.child(if k > 0 && space > 0.0 { col().w_full().pt(space).child(block) } else { block });
                        }
                        body = body.child(prose_column);
                    }
                }
            }
            if pdf_links {
                for card in super::pdf::link_cards(app, &message.id, &message.text, width) { body = body.child(card); }
            }
            if fade { body = body.fade_appends(0.30); }
            if portrait.is_some() {
                let ease = fade && placement.is_none() && photos.is_empty() && message.attachments.is_empty() && !pdf_links;
                if ease { body = body.growth_fill().clip_rounded(0.0); }
                let bubble_width = width + 2.0 * pad;
                let activity = |choice| super::focus::activity(app, &tasks, choice, bubble_width);
                if footer {
                    let radius = 20.0 * scale;
                    body = col().w(bubble_width).child(body.corners([radius, radius, 0.0, 0.0]))
                        .child(el().w_full().h(0.5 * scale).fill(ink.alpha(0.22)))
                        .child(activity(NeoPlacement::Footer));
                }
                body = col().max_w(bubble_width)
                    .child(super::user::reply_tail(scale, rgb(incoming.surface)).key("neo-reply-tail").growth_bottom())
                    .child(body);
                if strip.is_some() || !photos.is_empty() {
                    let mut stack = col().items_start().gap(8.0 * scale);
                    if let Some(media) = strip.take() { stack = stack.child(media); }
                    if !photos.is_empty() {
                        let images = app.session_images(&session_id, &message.id, &message.text);
                        stack = stack.child(super::gallery::view(app, &format!("neo-gallery:{tab_id}:{}", message.id), &photos, &images, width));
                    }
                    if !plain.is_empty() || footer { stack = stack.child(body); }
                    body = stack;
                }
                let mut reply = row().w_full().items_end().gap(crate::ui::neo::REPLY_GAP * scale)
                    .child(crate::ui::neo::reply_avatar(app, &message.id, arriving, streaming).growth_bottom()).child(body);
                if let Some(choice @ (NeoPlacement::Above | NeoPlacement::Below)) = placement {
                    let line = row().w_full().pl(crate::ui::neo::REPLY_LANE * scale).child(col().w(bubble_width).child(activity(choice)));
                    reply = if choice == NeoPlacement::Above { col().w_full().child(line).child(reply) }
                        else { col().w_full().child(reply).child(line) };
                }
                let reply = reply.key(key).pt(10.0 * scale);
                let reply = if ease { reply.ease_appends(0.18) } else { reply };
                if placement.is_some() { reply.instant_changes().transition(rune::Transition::none()) }
                else if streaming { reply.instant_changes() } else { reply }
            } else {
                if let Some(strip) = strip { body = body.child(row().w_full().child(strip.justify_start())); }
                build_reply(app, &session_id, message, minister, body)
            }
            }, &session_id, &format!("msg:{}", message.id), tab_id))
        }
    }
}

fn reasoning_parts(message: &HistoryMessage) -> (&str, &str) {
    let title = message.title.trim();
    (if title.is_empty() { "Thinking" } else { title }, message.text.as_str())
}

/// The space between a reply's blocks (prose, tables, images).
const BLOCK_GAP: f32 = 14.0;

/// How long a pressed Copy button reads "Copied".
const COPIED_FOR: std::time::Duration = std::time::Duration::from_millis(1400);

/// A code block's Copy button: a press puts `source` on the clipboard and the label
/// cross-fades to a green "Copied" for a moment. The two labels ride live opacities, so the
/// feedback repaints the button alone (the block sits inside its reply's cached row).
pub(crate) fn copy_button(p: &crate::ui::theme::Palette, ty: crate::ui::theme::Type, source: String) -> El {
    let fade = rune::Spring::new(0.18, 0.0);
    let (idle, done) = (rune::Live::new(1.0_f32), rune::Live::new(0.0_f32));
    let label = |word: &str, color: Color, shown: &rune::Live<f32>| text(word.to_owned()).font(ty.small()).color(color)
        .live_opacity(shown.smooth(fade));
    let (pressed_idle, pressed_done) = (idle.clone(), done.clone());
    // As wide as the longer word, so nothing around it moves; both words end at its right edge.
    row().w(ty.small().size * 0.6 * 6.0 + 20.0).h(26.0).radius(6.0).center_y().hover(rgb(p.fg).alpha(0.085))
        .child(row().center_y().justify_end().pr(10.0).pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0)).child(label("Copy", code_ink(p, p.muted), &idle)))
        .child(row().center_y().justify_end().pr(10.0).pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0)).child(label("Copied", code_ink(p, p.green), &done)))
        .on_press_tx(move |a: &mut App, tx: &mut Tx| {
            tx.copy(source.clone());
            if std::env::var_os("NEOISM_RUNE_TRACE_COPY").is_some() { eprintln!("copied code block ({} bytes)", source.len()); }
            pressed_idle.set(0.0);
            pressed_done.set(1.0);
            a.copy_feedback.push((pressed_idle.clone(), pressed_done.clone(), std::time::Instant::now() + COPIED_FOR));
            // Nothing a view reads changed; `poll` puts the label back.
            tx.live_only();
            tx.wake_after(COPIED_FOR);
        })
}

impl App {
    /// Put Copy buttons whose moment is over back to "Copy". Returns when to look again.
    pub fn copy_feedback_tick(&mut self) -> Option<std::time::Duration> {
        let now = std::time::Instant::now();
        self.copy_feedback.retain(|(idle, done, until)| {
            if *until > now { return true; }
            idle.set(1.0);
            done.set(0.0);
            false
        });
        self.copy_feedback.iter().map(|(_, _, until)| until.saturating_duration_since(now)).min()
    }
}

trait Meta {
    fn child_meta(self, app: &App, message: &HistoryMessage, portrait: Option<El>) -> Self;
}

impl Meta for El {
    /// `Build · model · time · tok/s` under a finished answer (`reference/08`).
    fn child_meta(self, app: &App, message: &HistoryMessage, portrait: Option<El>) -> El {
        // The daemon sends the finished footer in `status`: `Build · GPT-6.1 Sol · 1m 1s · 33.1 tok/s`.
        let Some((agent, rest)) = message.status.split_once(" · ") else { return self };
        let p = app.pal;
        let s = app.ty.scale();
        // Copy, Fork and Reply under the line, quiet until the pointer is on them.
        let action = |key: &'static str, glyph: &'static str, label: &'static str| row().key(key).h(24.0 * s).px(7.0 * s).gap(5.0 * s).radius(6.0 * s).center_y()
            .hover(rgb(p.fg).alpha(0.08)).cursor(rune::Cursor::Pointer)
            .child(text(glyph).font(app.ty.icon_sized(12.5)).color(rgb(p.muted)))
            .child(text(label).font(app.ty.sans(12.0, 500.0)).color(rgb(p.muted)));
        let session = match &app.active_tab().kind { crate::tabs::TabKind::Agent { session: Some(id) } => id.clone(), _ => String::new() };
        let (copied, replied, fork_session, fork_message, reply_session) = (message.text.clone(), message.text.clone(), session.clone(), message.id.clone(), session);
        // The actions show only while the pointer is on the answer.
        let details = text(format!(" · {rest}")).font(app.ty.body()).color(rgb(p.muted));
        let label = text(agent.to_owned()).font(app.ty.body()).color(rgb(p.blue));
        let meta = row().gap(0.0).mt(4.0);
        let (meta, gutter) = if let Some(icon) = portrait {
            // Only the first line owns the portrait, regardless of how far the model wraps.
            let first = row().center_y().gap(crate::ui::neo::REPLY_GAP * s).child(icon).child(label);
            let inset = (crate::ui::neo::REPLY_AVATAR * s - app.ty.body().line_height) * 0.5;
            let details = details.mt(inset).w(0.0).grow(1.0).min_w(0.0).wrap_anywhere();
            (meta.items_start().child(first).child(details), crate::ui::neo::REPLY_LANE * s)
        } else { (meta.child(label).child(details), 0.0) };
        self.hover_group().child(meta)
            .child(row().key(format!("reply-actions:{}", message.id)).gap(2.0 * s).mt(6.0 * s).ml(gutter - 7.0 * s).group_opacity(0.0, 1.0)
                .child(action("copy", "\u{f018f}", "Copy").on_press_tx(move |_: &mut App, tx: &mut rune::Tx| tx.copy(copied.clone())))
                .child(action("fork", "\u{f062c}", "Fork").on_press(move |a: &mut App| a.fork_at(&fork_session, &fork_message)))
                .child(action("reply", crate::ui::theme::glyph::REPLY, "Reply").on_press(move |a: &mut App| a.reply_to_message(&reply_session, &replied))))
    }
}

impl App {
    /// Web links use the platform opener (in-app Safari on iOS). Desktop also supports mail
    /// and workspace files, with an optional line or Markdown section.
    pub fn open_link(&mut self, url: &str) {
        let url = url.trim();
        // Tests: report the link instead of opening it.
        if std::env::var_os("NEOISM_RUNE_TRACE_LINK").is_some() { eprintln!("open link (target redacted)"); return; }
        if super::pdf::open_link(self, url) { return; }
        if crate::link_dispatch::is_external(url) {
            if let Err(error) = crate::cli::open_external(url) {
                self.modal = Some(crate::ui::modal::Modal::notice("Could not open link", &error.to_string()));
            }
            return;
        }
        if cfg!(target_os = "ios") { return; }
        let Some((path, line, anchor)) = file_link(url) else { return };
        use crate::editor::markdown::links::{editor_link_path, normalize};
        let path = editor_link_path(self, &normalize(&std::path::Path::new(&self.cwd).join(path)));
        if let Some(anchor) = anchor {
            self.open_file_anchor(&path, Some(&anchor));
        } else {
            self.open_file(&path, line);
        }
    }
}

/// Local links carry a line reference or a decoded Markdown section, never a literal `#` suffix.
fn file_link(url: &str) -> Option<(String, Option<u32>, Option<String>)> {
    let url = url.strip_prefix("file://").unwrap_or(url);
    if url.is_empty() || url.contains("://") || url.starts_with('#') { return None; }
    // Split before decoding: `%23` belongs to the filename, not the fragment.
    let (url, anchor) = url.split_once('#').map_or((url, None), |(p, a)| (p, Some(crate::editor::markdown::links::decode(a))));
    let url = crate::editor::markdown::links::decode(url);
    let line = anchor.as_deref().and_then(|a| a.strip_prefix('L')).and_then(|a| {
        let (start, end) = a.split_once("-L").map_or((a, None), |(s, e)| (s, Some(e)));
        if end.is_some_and(|e| e.is_empty() || !e.chars().all(|c| c.is_ascii_digit())) { return None; }
        start.parse::<u32>().ok()
    });
    if line.is_some() { return Some((url, line, None)); }
    let mut parts = url.rsplitn(3, ':').collect::<Vec<_>>();
    parts.reverse();
    let numeric = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_digit());
    let (path, line) = match parts.as_slice() {
        [path, line, col] if numeric(line) && numeric(col) => ((*path).to_owned(), line.parse().ok()),
        [head, a, b] if numeric(b) => (format!("{head}:{a}"), b.parse().ok()),
        [path, line] if numeric(line) => ((*path).to_owned(), line.parse().ok()),
        _ => (url.clone(), None),
    };
    Some((path, line, anchor.filter(|a| !a.is_empty())))
}

#[cfg(test)]
mod send_tests {
    use super::*;

    #[test]
    fn acknowledging_a_visible_send_does_not_move_the_bubble() {
        for flames in [false, true] {
            for size in [14.0, 20.0] {
                acknowledging_send(flames, size);
            }
        }
    }

    #[test]
    fn light_fence_text_and_controls_contrast_with_the_card() {
        let p = crate::ui::theme::palette("neoism_light");
        let theme = syntax_theme(p);
        let bg = 0.90 * luminance(rgb(p.surface));
        let contrast = |c: Color| (bg + 0.05) / (luminance(c) + 0.05);
        use Syntax::*;
        for kind in [Variable, Operator, Parameter, Keyword, String, Number, Comment, Type, Function,
                     Property, Punctuation, Inserted, Deleted, Heading, Link, Regex, Attribute] {
            let ratio = contrast(theme.color(kind));
            assert!(ratio >= 4.5, "{kind:?}: {ratio}");
        }
        for color in [p.fg, p.muted, p.yellow, p.green] {
            assert!(contrast(code_ink(p, color)) >= 4.5);
        }
        let dark = crate::ui::theme::palette("neoism_dark");
        assert_eq!(syntax_theme(dark).color(Variable), SyntaxTheme::neutral(true).color(Variable));
        assert_eq!(syntax_theme(dark).color(Function), rgb(dark.syn_func));
    }

    #[test]
    fn neo_incoming_contrast_tracks_theme_switches() {
        let mut app = App::new();
        let luma = |hex| { let c = rgb(hex); 0.2126*c.r + 0.7152*c.g + 0.0722*c.b };
        for (theme, expected) in [("neoism_light", 0xe9e9eb), ("neoism_dark", 0x262628), ("neoism_light", 0xe9e9eb)] {
            app.pal = crate::ui::theme::palette(theme);
            let colors = incoming(app.pal);
            assert_eq!(colors.surface, expected);
            let bg = luma(colors.surface);
            for hex in [colors.ink, colors.link] {
                let fg = luma(hex);
                assert!((fg.max(bg) + 0.05) / (fg.min(bg) + 0.05) >= 4.5, "{theme}: {hex:x}");
            }
        }
    }

    #[test]
    fn only_neo_replies_point_toward_the_avatar() {
        for neo in [false, true] {
            let mut app = App::new_surface(String::new());
            app.load_fixture("s", "Chat", r#"[{"id":"a","kind":"Assistant","role":"Assistant","text":"Hi"}]"#);
            if neo { app.sessions.get_mut("s").unwrap().selection.get_or_insert_with(Default::default).agent = "neo".into(); }
            let mut rt = rune::Runtime::new(app, |a: &App, _: &mut Cx<App>| {
                let s = &a.sessions["s"];
                message_row(a, &s.messages[0], s.streaming)
            }, (390.0, 844.0), rune::Env::new(true, 1.0));
            for streaming in [true, false] {
                rt.update(|a, tx| { a.sessions.get_mut("s").unwrap().streaming = streaming; tx.instant(); });
                rt.frame(0.016);
                assert_eq!(rt.find("neo-reply-tail").is_some(), neo);
                if neo {
                    let (x, _) = rt.find("neo-reply-tail").unwrap();
                    assert!(x > rt.find("neo-portrait:a").unwrap().0);
                }
            }
        }
    }

    #[test]
    fn neo_first_reply_hugs_live_text_and_wraps_in_a_narrow_column() {
        use neoism_protocol::agent::{AgentServerMessage as M, ContentKind};
        let mut app = App::new_surface(String::new());
        app.load_fixture("s", "Neo", "[]");
        let session = app.sessions.get_mut("s").unwrap();
        session.selection.get_or_insert_with(Default::default).agent = "neo".into();
        session.width = 780.0;
        session.streaming = true;
        let greeting = "Hey! 👋 What's on your mind?";
        let expected = rune::text::measure(greeting, &[], app.ty.chat_body(), None).0 + 24.0 * app.ty.scale();
        app.apply_agent(M::ContentDelta { session_id: "s".into(), message_id: "a".into(),
            kind: ContentKind::Text, parent_message_id: None, text: greeting.into() });
        let mut rt = rune::Runtime::new(app, |a: &App, _: &mut Cx<App>| {
            let s = &a.sessions["s"];
            message_row(a, &s.messages[0], s.streaming)
        }, (780.0, 460.0), rune::Env::new(true, 1.0));
        rt.frame(0.016);
        let rect = |rt: &rune::Runtime<App>| rt.elements().into_iter()
            .find(|e| e.key.as_deref() == Some("neo-reply-body")).unwrap().rect;
        let [_, _, w, h] = rect(&rt);
        assert!((w - expected).abs() < 2.0, "live width {w}, expected {expected}");
        rt.update(|a, tx| { a.apply_agent(M::SessionIdle { session_id: "s".into() }); tx.instant(); });
        rt.frame(0.016);
        assert_eq!(rect(&rt)[2], w);
        rt.update(|a, tx| { a.sessions.get_mut("s").unwrap().width = 220.0; tx.instant(); });
        rt.frame(0.016);
        let [_, _, narrow, wrapped] = rect(&rt);
        assert!(narrow < w && wrapped > h);
    }

    #[test]
    fn neo_markdown_finishes_its_fade_through_metadata_and_idle() {
        use neoism_protocol::agent::{AgentServerMessage as M, ContentKind};
        let mut app = App::new_surface(String::new());
        app.load_fixture("s", "Neo", "[]");
        let session = app.sessions.get_mut("s").unwrap();
        session.selection.get_or_insert_with(Default::default).agent = "neo".into();
        session.streaming = true;
        let delta = |text: &str| M::ContentDelta { session_id: "s".into(), message_id: "a".into(),
            kind: ContentKind::Text, parent_message_id: None, text: text.into() };
        app.apply_agent(delta("Checking the"));
        let mut rt = rune::Runtime::new(app, |a: &App, _: &mut Cx<App>| {
            let session = &a.sessions["s"];
            message_row(a, &session.messages[0], session.streaming)
        }, (780.0, 460.0), rune::Env::new(true, 1.0));
        rt.frame(0.0);
        rt.update(|a, tx| { a.apply_agent(delta(" startup sequence now.")); tx.instant(); });
        for _ in 0..5 { rt.frame(0.02); }
        assert!(rt.elements().iter().any(|e| e.revealing));
        rt.update(|a, tx| {
            let mut message = a.sessions["s"].messages[0].clone();
            message.status = "completed".into();
            a.apply_agent(M::MessageUpdated { session_id: "s".into(), message, parent_message_id: None });
            a.apply_agent(M::SessionIdle { session_id: "s".into() });
            tx.instant();
        });
        rt.frame(0.02);
        assert!(rt.elements().iter().any(|e| e.revealing), "idle must not flash the trailing words");
        for _ in 0..20 { rt.frame(0.02); }
        assert!(!rt.elements().iter().any(|e| e.revealing));
        assert_eq!(rt.state.sessions["s"].messages[0].text, "Checking the startup sequence now.");
    }

    fn acknowledging_send(flames: bool, size: f32) {
        use neoism_protocol::agent::AgentServerMessage as M;
        let mut app = App::new();
        app.wordmark.fire_enabled = flames;
        app.ty.size = size;
        app.load_fixture("send", "Send", include_str!("../../fixtures/tools-timeline.json"));
        let mut rt = rune::Runtime::new(app, |a: &App, cx: &mut rune::Cx<App>| {
            pane(a, Some("send"), cx)
        }, (1252.0, 674.0), rune::Env::new(true, 1.0));
        for _ in 0..120 { rt.frame(1.0 / 120.0); }
        rt.update(|a, _| {
            a.sessions.get_mut("send").unwrap().shown = true;
            a.submit_prompt("send", "A smoothly sent message".into());
        });
        for _ in 0..120 { rt.frame(1.0 / 120.0); }
        let before = rt.elements().iter().find(|e| e.text.as_deref() == Some("A smoothly sent message")).unwrap().rect;
        rt.update(|a, _| {
            let reserved = a.activity_row_height();
            a.apply_agent(M::CatalogActivity { neo_completed: false, session_id: "send".into(), activity: "running".into() });
            a.tick_activity();
            assert!((a.activity_row_height() - reserved).abs() < 0.001, "acknowledgement must use the optimistic status reservation");
        });
        for _ in 0..120 {
            rt.frame(1.0 / 120.0);
            let rect = rt.elements().iter().find(|e| e.text.as_deref() == Some("A smoothly sent message")).unwrap().rect;
            assert!((rect[1] - before[1]).abs() < 1.0, "status acknowledgement moved the bubble (flames={flames}, size={size}): {before:?} -> {rect:?}");
        }
    }
}

#[cfg(test)]
mod reasoning_tests {
    use super::*;

    #[test]
    fn tool_output_before_its_card_does_not_push_down_folded_activity() {
        use neoism_protocol::agent::{AgentServerMessage as M, ContentKind};
        let mut app = App::new();
        app.focused_view = true;
        app.load_fixture("work", "Work", r#"[{"id":"ask","kind":"User","role":"User","text":"Check it"}]"#);
        app.set_streaming("work", true);
        let snapshot = |id| M::MessageUpdated { session_id: "work".into(), parent_message_id: None,
            message: serde_json::from_value(serde_json::json!({"id":id,"kind":"Tool","role":"Assistant","tool":"bash","status":"completed"})).unwrap() };
        app.apply_agent(snapshot("first"));
        app.tick_activity();
        let mut rt = rune::Runtime::new(app, |a: &App, cx: &mut Cx<App>| pane(a, Some("work"), cx), (1000.0, 674.0), rune::Env::new(true, 1.0));
        for _ in 0..120 { rt.frame(1.0 / 120.0); }
        let start = rt.presented("activity").unwrap().0[1];
        let mut peak = start;
        for event in [M::ContentDelta { session_id: "work".into(), message_id: "next".into(), parent_message_id: None,
            kind: ContentKind::Tool { name: "bash".into() }, text: "one\n\ntwo\n\nthree\n\nfour".into() }, snapshot("next")] {
            rt.update(|a, _| { a.apply_agent(event); a.tick_activity(); });
            for _ in 0..120 {
                rt.frame(1.0 / 120.0);
                peak = peak.max(rt.presented("activity").unwrap().0[1]);
            }
        }
        let end = rt.presented("activity").unwrap().0[1];
        assert!((peak - start).abs() < 0.5 && (end - start).abs() < 0.5, "hidden tool displaced activity: {start} -> {peak} -> {end}");
    }

    #[test]
    fn folded_activity_follows_streaming_content_without_jumping_on_hidden_calls() {
        use neoism_protocol::agent::AgentServerMessage as M;
        let mut app = App::new();
        // This fixture's overflow thresholds must not depend on the user's saved zoom.
        app.ty.size = crate::config::DEFAULT_FONT_SIZE;
        app.focused_view = true;
        app.load_fixture("work", "Work", r#"[{"id":"ask","kind":"User","role":"User","text":"Check it"}]"#);
        app.set_streaming("work", true);
        app.tick_activity();
        let mut rt = rune::Runtime::new(app, |a: &App, cx: &mut Cx<App>| pane(a, Some("work"), cx), (1000.0, 674.0), rune::Env::new(true, 1.0));
        let frame = |rt: &mut rune::Runtime<App>| {
            rt.update(|a, tx| { if !a.tick_activity().1 { tx.live_only(); } });
            rt.frame(1.0 / 120.0);
        };
        for _ in 0..120 { frame(&mut rt); }
        let start = rt.presented("activity").expect("short conversation starts with inline activity").0[1];
        let update = |message| M::MessageUpdated { session_id: "work".into(), parent_message_id: None,
            message: serde_json::from_value(message).unwrap() };
        let folded_call = |id| update(serde_json::json!({"id":id,"kind":"Tool","role":"Assistant","tool":"bash","status":"running"}));
        let thought = |id, lines| update(serde_json::json!({"id":id,"kind":"Reasoning","role":"Assistant","title":"Thinking",
            "text":"A thought with enough words to take several lines where it is displayed. ".repeat(lines)}));
        // Leave room for differences in font metrics on Linux and macOS.
        for (id, lines, call, activity) in [("short", 1, "first", "activity"), ("long", 40, "next", "activity-pinned")] {
            rt.update(|a, _| { a.apply_agent(thought(id, lines)); a.tick_activity(); });
            for _ in 0..120 { frame(&mut rt); }
            let thought_key = format!("msg:{id}");
            let y = rt.presented(activity).unwrap_or_else(|| panic!("{id} thought should show {activity}")).0[1];
            if lines == 1 {
                assert!(rt.presented("activity-pinned").is_none(), "short thought stays inline");
                let rect = rt.presented(&thought_key).unwrap().0;
                assert!(y > start && (y - (rect[1] + rect[3])).abs() < 1.0, "activity sits just below the thought");
            }
            rt.update(|a, _| { a.apply_agent(folded_call(call)); a.tick_activity(); });
            for _ in 0..120 {
                frame(&mut rt);
                let current = rt.presented(activity).expect("no inline/pinned handoff during hidden tool use").0[1];
                assert!((current - y).abs() < 0.5, "activity moved: {y} -> {current}");
            }
            assert!(rt.presented(&thought_key).is_some(), "hidden calls don't remove the thought");
        }
        let pinned_y = rt.presented("activity-pinned").unwrap().0[1];
        // The final snapshot can shorten the live thought while its tool runs. The shrinking
        // stack can temporarily report a distance from the end while following it.
        rt.update(|a, _| { a.apply_agent(thought("long", 25)); a.tick_activity(); });
        for i in 0..120 {
            frame(&mut rt);
            let y = rt.presented("activity-pinned").unwrap_or_else(|| {
                panic!("activity went inline during thought replacement on frame {i}: {:?}", rt.state.sessions["work"].scroll.get())
            }).0[1];
            assert!((y - pinned_y).abs() < 0.5, "replacing a thought moved activity: {pinned_y} -> {y}");
        }
    }

    #[test]
    fn thinking_label_stays_above_the_reasoning_heading() {
        let mut app = App::new();
        app.load_fixture("thinking", "Thinking", "[]");
        let m: HistoryMessage = serde_json::from_value(serde_json::json!({
            "id":"reasoning", "role":"Assistant", "kind":"Reasoning", "title":"Thinking",
            "text":"Updating fixture live state"
        })).unwrap();
        app.sessions.get_mut("thinking").unwrap().messages.push(m);
        let mut rt = rune::Runtime::new(app, |a: &App, _: &mut rune::Cx<App>| {
            col().w_full().child(message_row(a, &a.sessions["thinking"].messages[0], false))
        }, (720.0, 300.0), rune::Env::new(true, 1.0));
        for _ in 0..60 { rt.frame(1.0 / 60.0); }
        let elements = rt.elements();
        let label = elements.iter().find(|e| e.text.as_deref() == Some("Thinking")).unwrap();
        let heading = elements.iter().find(|e| e.text.as_deref() == Some("Updating fixture live state")).unwrap();
        assert!(heading.rect[1] >= label.rect[1] + label.rect[3] + 7.0, "the heading stays below its Thinking label");
    }

    #[test]
    fn portrait_image_reserves_only_its_displayed_height() {
        for width in [390.0_f32, 660.0] {
            check_portrait_spacing(width);
        }
    }

    fn check_portrait_spacing(width: f32) {
        let mut app = App::new();
        app.images = Some(rune::ImageCache::new(std::sync::Arc::new(|| {})));
        let mut png = std::io::Cursor::new(Vec::new());
        image::RgbImage::from_pixel(480, 960, image::Rgb([50, 90, 140])).write_to(&mut png, image::ImageFormat::Png).unwrap();
        use base64::Engine;
        let data = base64::engine::general_purpose::STANDARD.encode(png.into_inner());
        let source = format!("**Phone**\n\n![Phone](data:image/png;base64,{data})\n\n**Desktop**\n\n![Desktop]({}/assets/splash/neoism-wordmark.png)\n\nAll tests passed.", env!("CARGO_MANIFEST_DIR"));
        let images = app.message_images("pictures", &source);
        assert_eq!(images.len(), 2);
        for image in images.values() { image.wait().unwrap(); }
        app.load_fixture("portrait", "Screenshots", &serde_json::json!([{
            "id":"pictures", "role":"Assistant", "kind":"Assistant", "text":source, "status":"Build · Model"
        }]).to_string());
        let mut rt = rune::Runtime::new(app, |a: &App, _: &mut rune::Cx<App>| {
            col().w_full().child(message_row(a, &a.sessions["portrait"].messages[0], false))
        }, (width, 1900.0), rune::Env::new(true, 1.0));
        rt.frame(1.0 / 60.0);
        let elements = rt.elements();
        let rect = |s: &str| elements.iter().find(|e| e.text.as_deref() == Some(s)).unwrap().rect;
        let line = rect("All tests passed.");
        let w = width.min(480.0);
        let phone = elements.iter().find(|e| e.rect[2..] == [w, w * 2.0]).unwrap().rect;
        let space = rect("Desktop")[1] - phone[1] - phone[3];
        assert!((0.0..=26.0).contains(&space), "image gap: {space}");
        let gap = rect("Build")[1] - line[1] - line[3];
        assert!((0.0..=BLOCK_GAP + 6.0).contains(&gap), "footer gap: {gap}");
    }

    #[test]
    fn standalone_phone_images_replace_broken_icons_after_host_reply() {
        let mut app = App::new();
        let source = "/tmp/neoism-aligned-outlined-send-below.png";
        app.load_fixture("phone-images", "Preview Neoism’s Context Percentage", &serde_json::json!([{
            "id":"styles", "role":"Assistant", "kind":"Assistant",
            "text":format!("## 6. Outlined: Send below\n\n![Outlined: Send below]({source})")
        }]).to_string());
        app.connection = crate::app::Connection::Connected;
        app.images = Some(rune::ImageCache::new(std::sync::Arc::new(|| {})));
        let (daemon, requests) = crate::daemon::Daemon::capture_requests();
        daemon.retarget(crate::daemon::Target { url:"wss://desktop.invalid/mobile-device/session".into(), ..Default::default() });
        app.daemon = Some(daemon);
        let mut rt = rune::Runtime::new(app, |a: &App, _: &mut rune::Cx<App>| {
            col().w_full().child(message_row(a, &a.sessions["phone-images"].messages[0], false))
        }, (390.0, 844.0), rune::Env::new(true, 1.0));
        let mut output = std::env::var_os("NEOISM_RUNE_IMAGE_PNG").map(|prefix| {
            use rune::render::{Gpu, Offscreen, Renderer, OFFSCREEN_FORMAT};
            let gpu = Gpu::headless();
            let target = Offscreen::with_format(&gpu.device, 390, 844, OFFSCREEN_FORMAT);
            let renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
            (prefix, gpu, target, renderer)
        });
        let mut capture = |rt: &mut rune::Runtime<App>, suffix: &str| {
            if let Some((prefix, gpu, target, renderer)) = output.as_mut() {
                renderer.prepare(&gpu.device, &gpu.queue, &mut rt.text.atlas, &rt.instances, (390, 844));
                renderer.upload_images(&gpu.device, &gpu.queue, &mut rt.images);
                let mut enc = gpu.device.create_command_encoder(&Default::default());
                renderer.draw(&mut enc, &target.view, [0.04, 0.04, 0.04, 1.0]);
                target.copy(&mut enc); renderer.submit(&gpu.queue, enc);
                rune::render::write_png(std::path::Path::new(&format!("{}{suffix}.png", prefix.to_string_lossy())), 390, 844, &target.read(&gpu.device)).unwrap();
            }
        };
        rt.frame(1.0 / 60.0);
        let sent = requests();
        assert_eq!(sent.len(), 1);
        let requested = sent[0].1["GetChatImage"]["source"].as_str().unwrap();
        assert!(rt.elements().iter().any(|e| e.text.as_deref() == Some("Outlined: Send below")));
        capture(&mut rt, "-before");
        let bytes = std::env::var_os("NEOISM_RUNE_IMAGE_BYTES").map(|path| std::fs::read(path).unwrap())
            .unwrap_or_else(|| include_bytes!("../../assets/splash/neoism-wordmark.png").to_vec());
        rt.state.apply_chat_image("phone-images", requested, bytes);
        rt.state.message_images("styles", &format!("![Outlined: Send below]({source})"))[source].wait().unwrap();
        rt.state.inline_images_changed();
        rt.update(|_, _| {});
        for _ in 0..60 { rt.frame(1.0 / 60.0); }
        assert!(!rt.elements().iter().any(|e| e.text.as_deref() == Some("Outlined: Send below")), "standalone image must replace the broken-icon alt text, not stay memoized");
        assert!(requests().is_empty());
        capture(&mut rt, "-after");
    }

    #[test]
    fn reasoning_wraps_to_the_available_width_without_overlapping() {
        let mut wide_height = 0.0;
        for width in [720.0, 320.0] {
            let mut app = App::new();
            app.load_fixture("thinking", "Thinking", include_str!("../../fixtures/thinking-timeline.json"));
            app.sessions.get_mut("thinking").unwrap().messages[0].text.push_str("\n\nThe second paragraph remains visible after the reasoning preview.");
            let message = &app.sessions["thinking"].messages[0];
            let (title, body) = (message.title.clone(), message.text.lines().next().unwrap().to_owned());
            let mut rt = rune::Runtime::new(app, |a: &App, _: &mut rune::Cx<App>| {
                col().w_full().h_full().instant_changes()
                    .child(message_row(a, &a.sessions["thinking"].messages[0], true))
            }, (width, 1200.0), rune::Env::new(true, 1.0));
            for _ in 0..3 { rt.frame(1.0 / 120.0); }
            let elements = rt.elements();
            assert!(elements.iter().any(|e| e.text.as_deref() == Some("The second paragraph remains visible after the reasoning preview.")),
                "reasoning must retain paragraphs beyond the old first-line preview");
            let title = elements.iter().find(|e| e.text.as_deref() == Some(&title)).unwrap();
            let body = elements.iter().find(|e| e.text.as_deref() == Some(&body)).unwrap();
            for element in [title, body] {
                assert!(element.rect[0] >= -0.5 && element.rect[0] + element.rect[2] <= width + 0.5,
                    "reasoning must stay within {width}px: {:?}", element.rect);
                assert!(element.rect[3] > 30.0, "long reasoning must occupy multiple visual lines");
            }
            assert!(body.rect[1] >= title.rect[1] + title.rect[3], "wrapped title must not overlap its preview");
            if width == 720.0 { wide_height = body.rect[3]; }
            else { assert!(body.rect[3] > wide_height, "narrow panes must reflow reasoning onto more lines"); }
        }
    }
}

#[cfg(test)]
#[test]
fn older_page_and_background_history_keep_the_transcript_in_place() {
    use neoism_protocol::agent::AgentServerMessage::HistoryChunk;

    let workspace = tempfile::tempdir().unwrap();
    let mut app = App::new_at(workspace.path().to_string_lossy().into_owned());
    let page = |prefix: &str, count: usize| serde_json::Value::Array((0..count).map(|i| serde_json::json!({
        "id": format!("{prefix}-{i}"), "role": "User", "kind": "User",
        "text": format!("Message {i}: {}", "some text ".repeat(i % 7 + 1)),
    })).collect());
    app.load_fixture("reader", "History", &page("recent", 40).to_string());
    let mut rt = rune::Runtime::with_text(app, crate::shells::chat_first::root, (1000.0, 600.0), rune::Env::new(true, 1.0),
        rune::text::TextSystem::new(crate::FONTS, (crate::ui::fonts::CHAT_SLOT, crate::ui::fonts::MONO)));
    rt.poll = Some(crate::poll);
    for _ in 0..30 { rt.frame(1.0 / 60.0); }
    rt.update(|_, tx| tx.scroll_to_instant("conversation:reader", 0.0, 100.0));
    for _ in 0..30 { rt.frame(1.0 / 60.0); }
    let visible = |rt: &rune::Runtime<App>| rt.elements().into_iter().filter(|e| {
        e.key.as_deref().is_some_and(|key| key.starts_with("msg:recent-")) && e.visible[3] > 0.0
    }).map(|e| (e.key.unwrap(), e.rect[1])).collect::<Vec<_>>();
    let (anchor, top) = visible(&rt).into_iter().find(|(_, top)| *top > 100.0).expect("visible recent message");
    let capture = |rt: &mut rune::Runtime<App>, suffix: &str| {
        let Some(prefix) = std::env::var_os("NEOISM_RUNE_PAGINATION_PNG") else { return };
        use rune::render::{Gpu, Offscreen, Renderer, OFFSCREEN_FORMAT, write_png};
        let gpu = Gpu::headless();
        let target = Offscreen::with_format(&gpu.device, 1000, 600, OFFSCREEN_FORMAT);
        let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
        renderer.prepare(&gpu.device, &gpu.queue, &mut rt.text.atlas, &rt.instances, (1000, 600));
        renderer.upload_images(&gpu.device, &gpu.queue, &mut rt.images);
        let mut enc = gpu.device.create_command_encoder(&Default::default());
        renderer.draw(&mut enc, &target.view, [0.0, 0.0, 0.0, 1.0]);
        target.copy(&mut enc);
        renderer.submit(&gpu.queue, enc);
        let path = format!("{}-{suffix}.png", prefix.to_string_lossy());
        write_png(std::path::Path::new(&path), 1000, 600, &target.read(&gpu.device)).unwrap();
    };
    capture(&mut rt, "before");

    rt.state.sessions.get_mut("reader").unwrap().loading_older = true;
    rt.state.apply_agent(HistoryChunk { session_id: "reader".into(),
        messages: serde_json::from_value(page("older", 24)).unwrap(), next_cursor: None });
    // An older page can discover a sub-agent whose first history page arrives in the background.
    rt.state.sessions.entry("background".into()).or_default();
    rt.state.apply_agent(HistoryChunk { session_id: "background".into(),
        messages: serde_json::from_value(page("child", 1)).unwrap(), next_cursor: None });
    rt.invalidate();
    for _ in 0..30 {
        rt.frame(1.0 / 60.0);
        let y = visible(&rt).into_iter().find(|(key, _)| key == &anchor).map(|(_, y)| y);
        assert!(y.is_some_and(|y| (y - top).abs() < 1.0), "{anchor} moved from {top} to {y:?}");
    }
    assert_eq!(rt.state.sessions["reader"].messages.len(), 64);
    assert!(!rt.state.sessions["reader"].following_bottom.get());
    capture(&mut rt, "after");
}

#[cfg(test)]
mod link_tests {
    use super::file_link;
    use crate::app::App;

    #[test]
    fn native_agent_links_open_sections_in_prose_and_tables_without_losing_edits() {
        let workspace = tempfile::tempdir().unwrap();
        for (table, loaded) in [(false, false), (true, true)] {
            let mut app = App::new_at(workspace.path().to_string_lossy().into_owned());
            let raw = format!("# Start\n\n{}\n## **Hé 世界**\n\n## Repeat\n\n## Repeat\n", "paragraph\n\n".repeat(45));
            if loaded {
                app.open_file("notes/a#b.md", None);
                app.apply_opened_file("notes/a#b.md", raw.as_bytes());
                let buffer = app.buffers.get_mut("notes/a#b.md").unwrap();
                buffer.doc.lines.push("unsaved note".into());
                buffer.doc.mark_edited();
                buffer.kept_scroll = 300.0;
            }
            let expected_text = if loaded { app.buffers["notes/a#b.md"].doc.text_for_disk() } else { raw.clone() };
            let body = if table {
                "| Reference |\n| --- |\n| [Section](notes/a%23b.md#H%C3%A9%20%E4%B8%96%E7%95%8C) |"
            } else { "See [Section](notes/a%23b.md#H%C3%A9%20%E4%B8%96%E7%95%8C)." };
            let fixture = serde_json::json!([{"id":"reference", "role":"Assistant", "kind":"Assistant", "text":body}]);
            app.load_fixture("references", "References", &fixture.to_string());
            let mut rt = rune::Runtime::with_text(app, crate::shells::chat_first::root, (900.0, 600.0), rune::Env::new(true, 1.0),
                rune::text::TextSystem::new(crate::FONTS, ("Geist", "Geist Mono")));
            rt.on_key = Some(crate::on_key);
            rt.poll = Some(crate::poll);
            for _ in 0..60 { rt.frame(1.0 / 60.0); }
            let link = rt.elements().into_iter().find(|e| e.role == "link" && e.text.as_deref() == Some("Section")).expect("agent link");
            let x = link.rect[0] + link.rect[2] * 0.5;
            let y = link.rect[1] + link.rect[3] * 0.5;
            rt.pointer_down(x, y); rt.pointer_up(x, y);
            for _ in 0..4 { rt.frame(1.0 / 60.0); }
            let buffer = rt.state.active_buffer().unwrap_or_else(|| panic!("native agent link opens an editor: table={table}, link={link:?}"));
            assert_eq!(buffer.path, "notes/a#b.md");
            assert_eq!(buffer.loaded, loaded);
            if !loaded {
                rt.update(|a, _| a.apply_opened_file("notes/a#b.md", raw.as_bytes()));
            }
            for _ in 0..90 { rt.frame(1.0 / 60.0); }
            let buffer = rt.state.active_buffer().unwrap();
            let expected = buffer.doc.lines.iter().position(|s| s == "## **Hé 世界**").unwrap();
            assert_eq!(buffer.doc.cursor_line, expected);
            assert_eq!(buffer.dirty(), loaded);
            assert_eq!(buffer.doc.text_for_disk(), expected_text);
            assert!(buffer.scroll.get().0 > 0.0, "section is revealed below the initial viewport");
            if let Some(path) = std::env::var_os("NEOISM_RUNE_SECTION_PNG").filter(|_| !table) {
                use rune::render::{Gpu, Offscreen, Renderer, OFFSCREEN_FORMAT};
                let gpu = Gpu::headless();
                let target = Offscreen::with_format(&gpu.device, 900, 600, OFFSCREEN_FORMAT);
                let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
                renderer.prepare(&gpu.device, &gpu.queue, &mut rt.text.atlas, &rt.instances, (900, 600));
                renderer.upload_images(&gpu.device, &gpu.queue, &mut rt.images);
                let mut enc = gpu.device.create_command_encoder(&Default::default());
                renderer.draw(&mut enc, &target.view, [0.0, 0.0, 0.0, 1.0]);
                target.copy(&mut enc); renderer.submit(&gpu.queue, enc);
                rune::render::write_png(std::path::Path::new(&path), 900, 600, &target.read(&gpu.device)).unwrap();
            }
        }
    }

    #[test]
    fn the_jump_button_shows_past_a_line_and_stays_until_the_end() {
        use super::away_from_end;
        assert!(!away_from_end(false, 0.0));
        assert!(!away_from_end(false, 12.0), "trailing a streaming reply is not away");
        assert!(away_from_end(false, 30.0));
        assert!(away_from_end(true, 12.0), "once shown it stays until the end is reached");
        assert!(!away_from_end(true, 1.0));
    }

    #[test]
    fn file_links_carry_their_line() {
        assert_eq!(file_link("src/main.rs"), Some(("src/main.rs".into(), None, None)));
        assert_eq!(file_link("src/main.rs:42"), Some(("src/main.rs".into(), Some(42), None)));
        assert_eq!(file_link("src/main.rs:42:7"), Some(("src/main.rs".into(), Some(42), None)));
        assert_eq!(file_link("/abs/a.rs#L9-L12"), Some(("/abs/a.rs".into(), Some(9), None)));
        assert_eq!(file_link("file:///abs/a.rs"), Some(("/abs/a.rs".into(), None, None)));
        assert_eq!(file_link("notes/a%23b.md#H%C3%A9%20%E4%B8%96%E7%95%8C"), Some(("notes/a#b.md".into(), None, Some("Hé 世界".into()))));
        assert_eq!(file_link("guide.md#Limits"), Some(("guide.md".into(), None, Some("Limits".into()))));
        assert_eq!(file_link("guide.md#L2-install"), Some(("guide.md".into(), None, Some("L2-install".into()))));
        assert_eq!(file_link("ftp://x"), None);
    }
}

impl App {
    /// Per frame: the table whose bar the wheel is showing lets go a moment after the wheel
    /// stops (hover has resolved by then and takes over). Returns whether the views need
    /// building for a change, and whether to look again.
    pub(crate) fn table_tick(&mut self) -> (bool, bool) {
        const LINGER: std::time::Duration = std::time::Duration::from_millis(900);
        if self.table_active.as_ref().is_some_and(|(_, at)| at.elapsed() > LINGER) { self.table_active = None; }
        let now = self.table_active.as_ref().map(|(key, _)| key.clone());
        let changed = now != self.table_seen;
        if changed {
            if let Some(key) = &self.table_seen { self.show_bar(key); }
            if let Some(key) = &now { self.show_bar(key); }
        }
        self.table_seen = now;
        (changed, self.table_active.is_some())
    }
}
