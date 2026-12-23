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
            .on_press(|a: &mut App| {
                let Some(id) = a.active_session() else { return };
                let Some(s) = a.sessions.get_mut(&id) else { return };
                if s.first_history.timed_out && pending(s) {
                    s.first_history = Default::default();
                    a.refresh_transcript(&id);
                }
            })));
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
    let column = super::user::neo_column(width, s);
    let mut stack = col().key("history-skeleton").clip_rounded(0.0).inert().instant_changes()
        .transition(rune::Transition::none()).pt(12.0);
    for (i, fraction) in [0.66, 0.40, 0.80].into_iter().enumerate() {
        let max = if personal { column } else { super::user::max_width(width, s) };
        let w = (width * fraction).min(max).min(400.0 * s);
        let prompt = col().w(w).px(12.0*s).py(11.0*s).radius(22.0*s).fill(surface)
            .child(super::user::tail(s, surface).pin(None, None, Some(-3.0*s), Some(-5.0*s)))
            .child(lines((w - 24.0*s).max(1.0), if i == 2 { &[0.98, 0.58] } else { &[0.94] }, 19.0));
        stack = stack.child(row().w_full().pt(26.0).pb(8.0*s).items_end().justify_end()
            .live_opacity(&bands[2*i]).child(prompt)
            .child(row().w(if personal { lane } else { 44.0*s }).justify_end().child(avatar(neo::REPLY_AVATAR*s))));
        let reply = if personal {
            let lengths: &[f32] = match i {
                0 => &[0.96, 0.89, 0.64],
                1 => &[0.91, 0.99, 0.83, 0.45],
                _ => &[0.94],
            };
            let w = (column * if i == 2 { 0.82 } else { 1.0 }).min(560.0*s);
            row().w_full().items_end().gap(neo::REPLY_GAP*s).pt(10.0*s)
                .child(avatar(neo::REPLY_AVATAR*s))
                .child(col().w(w).px(12.0*s).py(9.0*s).radius(20.0*s).fill(surface)
                    .child(super::user::reply_tail(s, surface).key(format!("history-reply-tail:{i}")))
                    .child(lines((w - 24.0*s).max(1.0), lengths, 20.5)))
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::Connection;
    use neoism_protocol::agent::AgentServerMessage;

    fn connected() -> App {
        let mut app = App::new();
        app.chat_first = true;
        app.daemon = Some(crate::daemon::Daemon::capture_requests().0);
        app.connection = Connection::Connected;
        app
    }

    fn empty(app: &mut App) {
        app.apply_agent(AgentServerMessage::HistoryChunk {
            session_id: "chat".into(), messages: vec![], next_cursor: None,
        });
    }

    #[test]
    fn first_page_only_and_no_flash_for_fast_or_cached_empty() {
        let mut app = connected();
        assert!(!pending(&Session::default()));
        app.open_conversation("chat");
        let start = app.sessions["chat"].first_history.requested.get().unwrap();
        assert!(!app.history_skeleton_tick(start).1);
        assert!(view(&app, &app.sessions["chat"], 350.0).is_some());
        empty(&mut app);
        app.refresh_transcript("chat");
        assert!(app.sessions["chat"].loaded);
        assert_eq!(app.history_skeleton_tick(start), (None, false));
        assert!(!pending(&app.sessions["chat"]));
    }

    #[test]
    fn slow_page_mounts_once_then_retires_without_scroll_or_rows() {
        let mut app = connected();
        app.open_conversation("chat");
        let before = app.sessions["chat"].scroll.get();
        let at = Instant::now();
        for ms in 0..120 {
            assert!(!app.history_skeleton_tick(at + Duration::from_millis(ms * 16)).1);
            assert!(app.sessions["chat"].first_history.bands().iter().all(|band| band.get() >= 0.67));
        }
        for width in [350.0, 880.0] {
            assert!(view(&app, &app.sessions["chat"], width).is_some());
        }
        assert!(app.sessions["chat"].messages.is_empty());
        assert_eq!(before, app.sessions["chat"].scroll.get());
        app.connection = Connection::Disconnected(String::new());
        assert!(view(&app, &app.sessions["chat"], 350.0).is_some());
        assert!(app.history_skeleton_tick(at + Duration::from_secs(2)).0.is_some());
        app.connection = Connection::Connected;
        empty(&mut app);
        assert!(view(&app, &app.sessions["chat"], 350.0).is_none());
    }

    #[test]
    fn pane_keeps_the_transcript_in_place_and_only_neo_has_incoming_bubbles() {
        for neo in [false, true] {
            for width in [390.0, 1200.0] {
                let mut app = connected();
                app.open_conversation("chat");
                if neo {
                    app.sessions.get_mut("chat").unwrap().selection.get_or_insert_with(Default::default).agent = "neo".into();
                    app.restore_composer_selection();
                }
                app.window = [width, 844.0];
                let mut rt = rune::Runtime::new(app, |a: &App, _: &mut rune::Cx<App>| {
                    super::super::timeline::mobile_pane(a, Some("chat"), a.window[0])
                }, (width, 844.0), rune::Env::new(true, 1.0));
                rt.frame(0.016);
                let before = rt.find("conversation:chat").unwrap();
                assert!(rt.find("history-skeleton").is_some());
                rt.update(|a, tx| { a.history_skeleton_tick(Instant::now()); tx.instant(); });
                rt.frame(0.016);
                assert!(rt.find("history-skeleton").is_some());
                assert_eq!(rt.find("history-reply-tail:0").is_some(), neo);
                assert_eq!(rt.find("conversation:chat").unwrap(), before);
                rt.update(|a, tx| { empty(a); tx.instant(); });
                rt.frame(0.016);
                assert!(rt.find("history-skeleton").is_none());
                assert_eq!(rt.find("conversation:chat").unwrap(), before);
            }
        }
    }

    #[test]
    fn reduced_motion_is_static_and_existing_text_wins() {
        let mut s = Session::default();
        s.first_history.request();
        let at = Instant::now();
        assert_eq!(s.first_history.tick(at, false), Some(Duration::from_millis(16)));
        assert_eq!(s.first_history.tick(at, true), None);
        assert_eq!(s.first_history.bands()[0].get(), 0.8);
        s.messages.push(serde_json::from_str(r#"{"id":"echo","kind":"User","role":"User","text":"hi"}"#).unwrap());
        assert!(!pending(&s));
    }
}