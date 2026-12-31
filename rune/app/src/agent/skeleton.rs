//! First history only. Mount on the first layout; shimmer changes only live opacity.
use super::Session;
use crate::app::App;
use crate::ui::{neo, theme::rgb};
use rune::{El, Live, col, el, row};
use std::{cell::{Cell, OnceCell}, time::{Duration, Instant}};

#[derive(Default)]
pub(super) struct FirstHistory {
    pub(super) live_fragment: bool,
    requested: Cell<Option<Instant>>,
    bands: OnceCell<[Live<f32>; 6]>,
    timed_out: bool,
}

impl FirstHistory {
    pub(super) fn fail(&mut self) { self.timed_out = true; }

    pub(super) fn request(&self) {
        if self.requested.get().is_none() { self.requested.set(Some(Instant::now())); }
    }

    pub(super) fn continue_from(&mut self, previous: Self) {
        if let Some(start) = previous.requested.get() && self.requested.get().is_none_or(|current| start < current) {
            *self = previous;
        }
    }

    fn bands(&self) -> &[Live<f32>; 6] {
        self.bands.get_or_init(|| std::array::from_fn(|_| Live::new(0.8)))
    }

    fn tick(&self, now: Instant, reduced: bool) -> Option<Duration> {
        let start = self.requested.get()?;
        let elapsed = now.saturating_duration_since(start);
        let bands = self.bands();
        if reduced {
            for band in bands { band.set(0.8); }
            return None;
        }
        let t = elapsed.as_secs_f32();
        for (i, band) in bands.iter().enumerate() {
            let wave = (t * 4.0 - i as f32 * 0.85).sin();
            band.set(0.84 + 0.16 * wave);
        }
        Some(Duration::from_millis(16))
    }
}

fn pending(session: &Session) -> bool {
    !session.loaded && !session.loading_older
        && session.first_history.requested.get().is_some()
        && (unanchored(session) || !session.messages.iter().enumerate().any(|(i, m)| {
            super::tools::visible(m, i, session.live_from.unwrap_or(usize::MAX))
                && (m.kind != neoism_protocol::agent::HistoryMessageKind::Assistant
                    || !m.text.trim().is_empty() || !m.attachments.is_empty())
        }))
}

// A phone joining mid-sentence can receive only a suffix before the first
// page. Don't paint it as a standalone answer, or hide a local user echo.
pub(super) fn unanchored(session: &Session) -> bool {
    session.first_history.live_fragment && !session.messages.iter().any(|m| m.kind == neoism_protocol::agent::HistoryMessageKind::User)
}

pub(super) fn showing(session: &Session, width: f32) -> bool {
    width >= 100.0 && !session.first_history.timed_out && pending(session)
}

impl App {
    pub(crate) fn history_skeleton_tick(&mut self, now: Instant) -> (Option<Duration>, bool) {
        if let Some(load) = self.resolving_neo() {
            return (load.tick(now, reduced_motion()), false);
        }
        let super::TabKind::Agent { session: Some(id) } = &self.tabs[self.active].kind else { return (None, false) };
        let Some(session) = self.sessions.get_mut(id).filter(|s| pending(s)) else { return (None, false) };
        let load = &mut session.first_history;
        if load.timed_out { return (None, false); }
        let remaining = Duration::from_secs(45).saturating_sub(now.saturating_duration_since(load.requested.get().unwrap()));
        if remaining.is_zero() {
            load.timed_out = true;
            return (None, true);
        }
        let wait = load.tick(now, reduced_motion());
        (Some(wait.unwrap_or(remaining).min(remaining)), false)
    }

    pub(super) fn retry_first_history(&mut self) -> bool {
        let Some(id) = self.active_session() else { return false };
        let Some(s) = self.sessions.get_mut(&id) else { return false };
        if !s.first_history.timed_out || !pending(s) { return false; }
        s.first_history = Default::default();
        self.refresh_transcript(&id);
        true
    }

    pub(crate) fn resolving_neo_view(&self, width: f32) -> Option<El> {
        let load = self.resolving_neo()?;
        let custom = if cfg!(target_os = "ios") { None } else { self.chat_chrome.chat_width_percent };
        let pad = super::timeline::chat_side_padding(custom, width);
        Some(col().w_full().h_full().instant_changes().clip_rounded(0.0)
            .child(placeholder(self, load, (width - 2.0 * pad).max(100.0), true)
                .pin(Some(pad), Some(0.0), Some(pad), Some(80.0))))
    }
}

fn reduced_motion() -> bool {
    crate::glass_cursor::reduce_motion() || std::env::var("NEOISM_REDUCED_MOTION").as_deref() == Ok("1")
}

pub(super) fn view(app: &App, session: &Session, width: f32) -> Option<El> {
    if !pending(session) || width < 100.0 { return None; }
    if session.first_history.timed_out {
        return Some(col().center().key("history-timeout").child(rune::text("Chat took too long to load. Retry")
            .font(app.ty.sized(15.0)).color(rgb(app.pal.fg)).py(16.0)
            .on_press(|a: &mut App| { a.retry_first_history(); })));
    }
    Some(placeholder(app, &session.first_history, width, app.is_neo()))
}

fn placeholder(app: &App, load: &FirstHistory, width: f32, personal: bool) -> El {
    let bands = load.bands();
    let s = app.ty.scale();
    let ink = rgb(app.pal.fg);
    let surface = rgb(super::timeline::incoming(app.pal).surface);
    let avatar = |size| el().w(size).h(size).radius(size / 2.0).fill(ink.alpha(0.20));
    let lines = |w: f32, lengths: &[f32], step: f32| {
        let mut stack = col().w(w);
        for fraction in lengths {
            stack = stack.child(row().h(step * s).center_y()
                .child(el().w(w * fraction).h(9.0 * s).radius(4.5 * s).fill(ink.alpha(0.16))));
        }
        stack
    };
    let lane = neo::REPLY_LANE * s;
    // The pinned pane already excludes chrome and the composer. Rune settles this
    // read in the same layout commit, including the first frame and resizes.
    let [width, height] = if personal {
        rune::memo::layout_size("history-skeleton").unwrap_or_default()
    } else { [width, f32::INFINITY] };
    let column = super::user::neo_column(width, s);
    let inset = 12.0;
    let mut stack = col().key("history-skeleton").clip_rounded(0.0).inert().instant_changes()
        .transition(rune::Transition::none()).pt(inset);
    if personal && column < 24.0*s + 1.0 { return stack; }
    let mut remaining = height - inset;
    let (prompt_top, prompt_bottom, prompt_pad, prompt_step) = (26.0, 8.0*s, 11.0*s, 19.0);
    let (reply_top, reply_pad, reply_step) = (10.0*s, 9.0*s, 20.5);
    for (i, fraction) in [0.66, 0.40, 0.80].into_iter().enumerate() {
        let prompt_lines: &[f32] = if i == 2 { &[0.98, 0.58] } else { &[0.94] };
        remaining -= prompt_top + prompt_bottom + 2.0*prompt_pad + prompt_lines.len() as f32 * prompt_step*s;
        if remaining < 0.0 { break; }
        let max = if personal { column } else { super::user::max_width(width, s) };
        let w = (width * fraction).min(max).min(400.0 * s);
        let prompt = col().w(w).px(12.0*s).py(prompt_pad).radius(22.0*s).fill(surface)
            .child(super::user::tail(s, surface).pin(None, None, Some(-3.0*s), Some(-5.0*s)))
            .child(lines((w - 24.0*s).max(1.0), prompt_lines, prompt_step));
        stack = stack.child(row().key(format!("history-prompt:{i}")).w_full().pt(prompt_top).pb(prompt_bottom).items_end().justify_end()
            .live_opacity(&bands[2*i]).child(prompt)
            .child(row().w(if personal { lane } else { 44.0*s }).justify_end().child(avatar(neo::REPLY_AVATAR*s))));
        let reply = if personal {
            let lengths: &[f32] = match i {
                0 => &[0.96, 0.89, 0.64],
                1 => &[0.91, 0.99, 0.83, 0.45],
                _ => &[0.94],
            };
            remaining -= reply_top + 2.0*reply_pad + lengths.len() as f32 * reply_step*s;
            // The reply tail paints below its row, inside the next prompt's gap.
            if remaining < 5.0*s { break; }
            let w = (column * if i == 2 { 0.82 } else { 1.0 }).min(560.0*s);
            row().w_full().items_end().gap(neo::REPLY_GAP*s).pt(reply_top)
                .child(avatar(neo::REPLY_AVATAR*s))
                .child(col().w(w).px(12.0*s).py(reply_pad).radius(20.0*s).fill(surface)
                    .child(super::user::reply_tail(s, surface).key(format!("history-reply-tail:{i}")))
                    .child(lines((w - 24.0*s).max(1.0), lengths, reply_step)))
        } else {
            let lengths: &[f32] = match i {
                0 => &[0.92, 0.78],
                1 => &[0.98, 0.86, 0.39],
                _ => &[0.57],
            };
            col().w_full().pt(21.0*s).child(lines(width, lengths, 22.0))
        };
        stack = stack.child(reply.live_opacity(&bands[2*i+1]));
    }
    stack
}