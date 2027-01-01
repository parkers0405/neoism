//! A sent message opens its turn at the top of the view (t3code's new-turn anchor,
//! `useTimelineFollow.ts`): the transcript slides until the message rests just under the
//! viewport's top, and the reply streams into the room below it instead of pushing the
//! message up a line at a time.
//!
//! The room is a floor under the rows' height (`Session::turn_floor`), not padding that
//! shrinks as the reply grows: the content's height does not change until the turn has
//! filled the view, so nothing moves while it streams. The view is on its end when the
//! message is sent, so `stick_bottom` slides it into that room on Rune's own spring, with no
//! commit per frame. Past that:
//!
//! - a turn that runs tools or reasons is followed as before, once it has filled the view
//!   (t3code releases its anchor for tool activity);
//! - a reply of text alone stays where it is, its start in view, and runs on under the
//!   composer: the view is taken a point off its end so it is not followed, and the
//!   jump-to-latest button goes to the end.
//!
//! Wheel or trackpad input takes over at once; nothing here moves the view afterwards.

use crate::app::App;
use neoism_protocol::agent::HistoryMessageKind;
use rune::Tx;
use std::time::{Duration, Instant};

/// How far under the viewport's top the sent message rests (t3code's `CHAT_LIST_ANCHOR_OFFSET`).
const TOP: f32 = 16.0;
/// Room past the resting place: a view on its end slides this far past it, and stepping back
/// by it leaves a `stick_bottom` view off its end, where it is not followed.
const SLACK: f32 = 1.0;
/// How long after a send the slide is watched for on every frame.
const WATCH: Duration = Duration::from_secs(2);

/// The turn a sent message opened.
pub struct Turn {
    message: String,
    /// The message's row top in the transcript, from its last layout.
    top: Option<f32>,
    opened: Instant,
    /// Not yet seen by a frame.
    fresh: bool,
    /// The view rested at the top and was taken off its end.
    held: bool,
    /// Nothing more to decide: the turn runs tools, it ended, or the reader took over.
    settled: bool,
    /// The transcript structure tool activity was last looked for at.
    looked: Option<u64>,
    /// Where the view was at the last frame.
    last: f32,
}

impl super::Session {
    /// A message was sent into an idle conversation: it opens a turn at the top of the view.
    pub fn open_turn(&mut self, message_id: &str) {
        self.turn = Some(Turn {
            message: message_id.to_owned(), top: None, opened: Instant::now(),
            fresh: true, held: false, settled: false, looked: None, last: 0.0,
        });
    }

    /// The sent message's row was laid out with its top `top` points into the transcript.
    /// Returns whether the turn's room changes with it (the view re-runs for that alone).
    pub fn turn_row_at(&mut self, message_id: &str, top: f32) -> bool {
        let Some(turn) = self.turn.as_mut().filter(|t| t.message == message_id) else { return false };
        if turn.top.is_some_and(|was| (was - top).abs() <= 0.5) { return false; }
        turn.top = Some(top);
        true
    }

    /// The least the transcript's rows may be tall: enough for the open turn's message to rest
    /// `TOP` under the viewport's top. `None` once another message leads the newest turn.
    pub fn turn_floor(&self) -> Option<f32> {
        let turn = self.turn.as_ref()?;
        let top = turn.top.filter(|_| self.viewport_h > 0.0)?;
        let newest = self.messages.iter().rev().find(|m| m.kind == HistoryMessageKind::User)?;
        (newest.id == turn.message).then_some(top + self.viewport_h - TOP + SLACK)
    }

    /// The reader moved the transcript: the turn's view is theirs.
    pub fn turn_released(&mut self) {
        if let Some(turn) = &mut self.turn { turn.settled = true; }
    }

    /// Whether the open turn has run a tool or reasoned (looked for once per structure change).
    fn turn_works(&mut self) -> bool {
        let Some(turn) = self.turn.as_mut().filter(|t| t.looked != Some(self.structure)) else { return false };
        turn.looked = Some(self.structure);
        self.messages.iter().rev().take_while(|m| m.id != turn.message)
            .any(|m| matches!(m.kind, HistoryMessageKind::Tool | HistoryMessageKind::Subtask | HistoryMessageKind::Reasoning))
    }
}

impl App {
    /// Per frame, for a turn still open: take a reply of text alone off the view's end once
    /// its message rests at the top, and put a turn that runs tools back on it. Returns
    /// whether the slide to the top is still being watched for.
    pub fn turn_tick(&mut self, tx: &mut Tx) -> bool {
        let mut busy = false;
        let open = |s: &super::Session| s.shown && s.turn.as_ref().is_some_and(|t| !t.settled);
        let ids: Vec<String> = self.sessions.iter().filter(|(_, s)| open(s)).map(|(id, _)| id.clone()).collect();
        let desktop = self.desktop_crafting();
        for id in ids {
            let key = format!("conversation:{id}");
            let Some(session) = self.sessions.get_mut(&id) else { continue };
            let (offset, max) = session.scroll.get();
            let works = session.turn_works();
            let live = session.streaming || session.activity_reveal.is_some() || (desktop && session.crafting_wait.is_some());
            let Some(turn) = session.turn.as_mut() else { continue };
            let rested = (offset - turn.last).abs() < 0.01;
            turn.last = offset;
            // On its end, the message where the floor puts it.
            let at_top = max - offset <= 2.0 * SLACK && turn.top.is_some_and(|top| (top - TOP - offset).abs() <= 2.0 * SLACK);
            if std::mem::take(&mut turn.fresh) {
                busy = true;
                // Sent from up in the history: the turn opens at the end, as any other.
                if max - offset > 2.0 { self.jump_to_latest(&id, tx); }
            } else if works {
                turn.settled = true;
                if turn.held && at_top { tx.scroll_to_bottom(key); }
            } else if !turn.held && rested && at_top && max - offset <= 0.5 {
                turn.held = true;
                tx.scroll_to_instant(key, 0.0, max - SLACK);
            } else if !live {
                turn.settled = true;
            } else {
                busy |= !turn.held && turn.opened.elapsed() < WATCH;
            }
        }
        busy
    }
}
