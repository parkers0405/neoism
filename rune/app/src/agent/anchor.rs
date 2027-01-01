//! Row-anchored scrolling of a transcript.
//!
//! The shared scroller (`ui/scroll.rs`) steps a wheel glide or a trackpad coast and says how
//! far the view should move this frame. Placing that as an absolute offset is wrong for a
//! transcript: older pages land above the reader and their rows are measured as they mount,
//! Rune moves the offset to keep the reader's row where it is, and an absolute offset placed
//! in the same frame is applied again after that correction (`Runtime::scroll_to_offsets`),
//! so the view jumped by the difference between a page's estimated and real height.
//!
//! A placement that holds a row instead (`Tx::scroll_key_to`) is worked out again from the
//! new layout. So each mounted row reports where it is drawn, one of them is the anchor, and
//! a step of `delta` points moves the anchor's top by `-delta`. Nothing is paused or stopped
//! when a page lands; the reader cannot tell that it did.

use crate::app::App;
use rune::Tx;
use std::time::{Duration, Instant};

/// How long after its last placement an anchor still says where its row is. Past it (the view
/// rested, or moved some other way) the rows' own reports are current and a fresh one is taken.
const FRESH: Duration = Duration::from_millis(100);
/// Older history is asked for this many viewports before the reader reaches its start, and
/// only while they are heading up (a wheel or trackpad delta, or a coast, this recently).
const AHEAD_VIEWPORTS: f32 = 3.0;
const HEADING_UP: Duration = Duration::from_millis(1500);

/// The row a moving transcript is held by: its top sits `at` points below the viewport's top.
pub struct Anchor {
    row: String,
    at: f32,
    used: Instant,
}

/// The last step placed by an anchor: the offset the view reported then, to tell a
/// placement that found no row (the view never moved) from one that did.
pub struct Placed {
    offset: f32,
    delta: f32,
}

impl super::Session {
    pub(super) fn cancel_neo_restore(&mut self) {
        if self.return_row.take().is_some() || !self.visible_rows.is_empty() { self.restoring = 0; }
    }

    pub(super) fn remember_neo_position(&mut self) {
        if self.return_row.is_some() { return; }
        let (offset, max) = self.scroll.get();
        self.kept_scroll = (!self.following_bottom.get() && max - offset > 2.0).then_some(offset);
        if self.kept_scroll.is_some() {
            // row_tops also contains rows that left without a final layout callback.
            // Only consider messages in the last visible range, near the reading area.
            let rows = self.rows.borrow();
            let middle = self.viewport_h * 0.4;
            self.return_row = rows.as_ref().into_iter().flat_map(|(_, items)| items.get(self.visible_rows.clone()).unwrap_or_default())
                .filter_map(|item| {
                    let super::timeline::RowItem::Message(i) = item else { return None };
                    let key = format!("msg:{}", self.messages.get(*i)?.id);
                    let &(at, h) = self.row_tops.get(&key)?;
                    (at < self.viewport_h && at + h > 0.0).then_some((key, at))
                }).min_by(|a, b| (a.1 - middle).abs().total_cmp(&(b.1 - middle).abs()));
        }
        self.forget_rows();
    }

    pub(super) fn restore_neo_position(&mut self, id: &str, tx: &mut Tx) -> bool {
        let Some((key, at)) = self.return_row.take() else { return false };
        // A history response will wake the view. Don't spend frames placing an absent row.
        if self.restoring == 0 { return false; }
        if self.row_tops.is_empty() || self.message_position(key.strip_prefix("msg:").unwrap_or(&key)).is_none() {
            self.return_row = Some((key, at));
            return false;
        }
        // The offset updates before mounted rows report the resulting layout. Never
        // apply a second correction using the previous frame's row coordinates.
        if self.restoring % 2 == 0 {
            self.restoring -= 1;
            self.return_row = Some((key, at));
            return true;
        }
        let view = format!("conversation:{id}");
        self.restoring -= 1;
        if let Some(&(top, _)) = self.row_tops.get(&key) {
            // The virtual key and the mounted memo's key can differ. Use measured geometry.
            if (top - at).abs() < 0.5 { self.restoring = 0; return false; }
            let y = self.scroll.get().0 + top - at;
            tx.scroll_to_instant(view, 0.0, y.max(0.0));
        } else {
            tx.scroll_center_in_instant(view, &key);
        }
        if self.restoring > 0 { self.return_row = Some((key, at)); }
        true
    }

    /// A mounted row reported where it is drawn: its top `at` points below the viewport's
    /// top, `h` points tall.
    pub fn row_at(&mut self, key: &str, at: f32, h: f32) {
        match self.row_tops.get_mut(key) {
            Some(place) => *place = (at, h),
            None => { self.row_tops.insert(key.to_owned(), (at, h)); }
        }
    }

    /// The row to hold, and where, for the view to end `delta` points further down the
    /// transcript. `None` when no row in view has reported yet.
    pub fn anchor(&mut self, delta: f32, now: Instant) -> Option<(String, f32)> {
        let view = self.viewport_h.max(1.0);
        let fresh = |a: &Anchor| now.duration_since(a.used) < FRESH;
        // Kept while it is surely mounted (rows stay built two viewports either side).
        let keep = self.anchor.as_ref().is_some_and(|a| fresh(a) && a.at.abs() <= 1.5 * view && self.row_tops.contains_key(&a.row));
        if !keep {
            let (row, top) = self.row_tops.iter()
                .filter(|(_, (at, h))| *at < view && at + h > 0.0)
                .min_by(|a, b| a.1.0.abs().total_cmp(&b.1.0.abs()))
                .map(|(row, (at, _))| (row.clone(), *at))?;
            // Mid-motion the reports trail the placements by a frame; the distance between
            // two rows in one report does not.
            let at = match self.anchor.as_ref().filter(|a| fresh(a)).and_then(|a| Some((a.at, self.row_tops.get(&a.row)?.0))) {
                Some((held, reported)) => held + (top - reported),
                None => top,
            };
            self.anchor = Some(Anchor { row, at, used: now });
        }
        let anchor = self.anchor.as_mut()?;
        anchor.at -= delta;
        anchor.used = now;
        Some((anchor.row.clone(), anchor.at))
    }

    /// Forget where rows were drawn (the view jumped: rows left without reporting).
    pub fn forget_rows(&mut self) {
        self.row_tops.clear();
        self.anchor = None;
        self.placed = None;
    }
}

impl App {
    /// Place this frame's steps of the transcripts the scroller moves (`Scrollers::take_moves`).
    pub fn place_conversations(&mut self, tx: &mut Tx) {
        let now = Instant::now();
        for step in self.scrollers.take_moves() {
            if crate::editor::markdown::place_table_scroll(self, &step) { continue; }
            let Some(id) = step.key.strip_prefix("conversation:").map(str::to_owned) else {
                tx.scroll_to_instant(step.key, 0.0, step.to);
                continue;
            };
            let delta = step.to - step.from;
            let held = self.sessions.get_mut(&id).and_then(|session| {
                let offset = session.scroll.get().0;
                // The last anchor's row was gone (a jump unmounted it): the view never moved.
                if session.placed.take().is_some_and(|last| last.delta.abs() > 0.5 && (last.offset - offset).abs() < 0.01) {
                    if std::env::var_os("NEOISM_RUNE_TRACE_SCROLL").is_some() { eprintln!("[anchor] lost {:?}", session.anchor.as_ref().map(|a| (&a.row, a.at))); }
                    session.forget_rows();
                }
                if delta < 0.0 { session.scrolled_up_at = Some(now); }
                let held = session.anchor(delta, now)?;
                session.placed = Some(Placed { offset, delta });
                Some(held)
            });
            match held {
                Some((row, at)) => tx.scroll_key_to(row, at),
                None => tx.scroll_to_instant(step.key, 0.0, step.to),
            }
            if delta < 0.0 { self.request_older(&id); }
        }
    }

    /// Ask for the page of history above the loaded one, ahead of the reader: while they head
    /// up and are within `AHEAD_VIEWPORTS` of the start, one request at a time. The page lands
    /// above the view without moving it (see the module docs), so it is asked for early
    /// enough to be there before the reader is.
    pub fn request_older(&mut self, session_id: &str) {
        let Some(session) = self.sessions.get_mut(session_id) else { return };
        let Some(cursor) = session.older_cursor.clone() else { return };
        if session.loading_older || self.prefetching.contains(session_id) { return; }
        // Parked near the start, nothing loads by itself.
        if !session.scrolled_up_at.is_some_and(|at| at.elapsed() < HEADING_UP) { return; }
        if session.scroll.get().0 > AHEAD_VIEWPORTS * session.viewport_h.max(1.0) { return; }
        session.loading_older = true;
        let limit = session.older_limit.max(8);
        self.send_agent(neoism_protocol::agent::AgentClientMessage::GetHistory { session_id: session_id.into(), cursor: Some(cursor), limit: Some(limit) });
    }

    pub(crate) fn touch_history_tick(&mut self) {
        let crate::tabs::TabKind::Agent { session: Some(id) } = &self.active_tab().kind else { return };
        let id = id.clone();
        if let Some(session) = self.sessions.get_mut(&id) && session.touch_scrolled_up.replace(false) {
            session.scrolled_up_at = Some(Instant::now());
            session.turn_released();
            self.request_older(&id);
        }
    }
}
