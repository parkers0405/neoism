//! The live turn's status line (`view/user_input.rs`, `render_streaming_status_row`):
//! "Crafting . . . · 4.2s model". The word is Press Start 2P; each letter scrambles through
//! punctuation until it locks in turn, then rides a travelling wave, pulsing between the state's
//! accent and the text colour over two depth copies; three dots bob like a swell; an italic
//! timer follows, and in the focused view the step the turn is on (`focus.rs`).
//! Every glyph is a live binding, so the animation never re-runs a view.

use crate::app::App;
use crate::ui::fire;
use crate::ui::theme::{Palette, rgb};
use neoism_protocol::agent::HistoryMessageKind;
use rune::{Color, El, Live, LiveText, Pixels, el, row, text};
use std::cell::Cell;
use std::time::Instant;

pub(crate) mod flames;

const SCRAMBLE: &[u8] = b"|/-\\+!?>?<%#=@*~&^$";
const LINE_H: f32 = 26.0;

pub(super) fn queued_line(app: &App, count: u32, has_background: bool) -> El {
    let label = if count == 1 { "Queued".into() } else { format!("Queued x{count}") };
    let branch = if has_background { "├─" } else { "╰─" };
    text(format!("{branch} {label}")).key("activity-queued").font(app.ty.sized(13.0).italic())
        .color(rgb(app.pal.accent)).h(LINE_H * app.ty.scale()).pl(3.3 * app.ty.scale())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Compacting,
    Thinking,
    Working,
    Generating,
    WaitingSubagents,
    /// No turn is running, but background tasks of the conversation are.
    Background,
}

impl State {
    pub(super) fn composer_status(self) -> bool {
        matches!(self, Self::Background | Self::Compacting)
    }

    pub fn label(self) -> &'static str {
        match self {
            State::Compacting => "Compacting",
            State::Thinking => "Pondering",
            State::Working => "Tinkering",
            State::Generating => "Crafting",
            State::WaitingSubagents => "Sub-agents working",
            State::Background => "Background",
        }
    }

    fn detail(self) -> Option<&'static str> {
        match self {
            State::Thinking => Some("thinking"),
            State::Working => Some("tools"),
            State::Compacting | State::Generating | State::Background => None,
            State::WaitingSubagents => Some("subagents"),
        }
    }

    /// The state's accent (`streaming_status_accent`).
    fn accent(self, p: &Palette) -> u32 {
        match self {
            State::Compacting => p.green,
            State::Thinking => p.magenta,
            State::Working | State::WaitingSubagents => p.yellow,
            State::Generating => crate::wordmark::tint_for(p),
            State::Background => p.red,
        }
    }
}

struct Glyph {
    target: char,
    shown: LiveText,
    offset: Live<[f32; 2]>,
    color: Live<Color>,
    flames: Pixels,
    fire_frame: Cell<Option<(char, u32, [u32; 5])>>,
}

struct Dot {
    offset: Live<[f32; 2]>,
    color: Live<Color>,
}

/// One running status line. Rebuilt when the state changes; ticked every frame.
pub struct Activity {
    /// The conversation the line is for: a clock of its own is never carried to another.
    pub(super) session: String,
    pub state: State,
    /// Background tasks running when the line was built (it is rebuilt when this changes).
    pub background: usize,
    reserve_job_line: bool,
    pub queued: u32,
    pub(crate) retry_warning: Option<std::rc::Rc<str>>,
    glyphs: Vec<Glyph>,
    dots: Vec<Dot>,
    time: LiveText,
    /// The step the turn is on, named after the timer (the focused view; `focus::current_step`).
    pub step: std::cell::RefCell<Option<String>>,
    opacity: Live<f32>,
    work_reveal: WorkReveal,
    changed: Instant,
    turn: Instant,
}

/// The live Working label can arrive long after Crafting. It owns neither the
/// activity band's send reveal nor the static Worked summary.
#[derive(Default)]
struct WorkReveal {
    anchor: Option<String>,
    started: Option<Instant>,
}

impl WorkReveal {
    fn opacity(&mut self, session: &super::Session, now: Instant) -> f32 {
        // Snapshots can correct the turn clock; tool updates don't change the prompt.
        let from = session.live_from.unwrap_or(0).min(session.messages.len());
        let live = &session.messages[from..];
        let Some(first) = live.first() else { return 1.0 };
        if self.anchor.as_ref() != Some(&first.id) {
            let answered = live.iter().any(|m| m.kind == HistoryMessageKind::Assistant
                && (!m.text.trim().is_empty() || !m.attachments.is_empty()));
            if !answered && !live.iter().enumerate().any(|(i, m)| super::focus::step(m, from + i)
                || (m.kind == HistoryMessageKind::Reasoning && super::tools::visible(m, from + i, 0))) {
                return 1.0;
            }
            self.anchor = Some(first.id.clone());
            self.started = (!answered).then_some(now);
        }
        let Some(start) = self.started else { return 1.0 };
        let t = (now.duration_since(start).as_secs_f32() / 0.12).min(1.0);
        if t >= 1.0 { self.started = None; }
        t * t * (3.0 - 2.0 * t)
    }
}

fn mix(a: Color, b: Color, t: f32) -> Color {
    let t = t.clamp(0.0, 1.0);
    Color { r: a.r + (b.r - a.r) * t, g: a.g + (b.g - a.g) * t, b: a.b + (b.b - a.b) * t, a: a.a + (b.a - a.a) * t }
}

fn letter_wave(time: f32, i: usize, scale: f32) -> [f32; 2] {
    let phase = time * 5.6 + i as f32 * 0.82;
    let motion = time * 3.0;
    [(motion.sin() * 1.8 + phase.cos() * 1.5) * scale,
     -(phase.sin() * 2.4 + (motion * 0.72).cos() * 0.8) * scale]
}

const SCRIPT_LABEL: &str = "Silly Script";
pub(crate) struct ScriptLetters([(Live<[f32; 2]>, Live<Color>); SCRIPT_LABEL.len()]);

fn script_ink(p: &Palette, phase: f32) -> Color {
    let inks = [p.magenta, p.blue, p.cyan, p.green, p.yellow, p.red];
    let n = phase.floor() as usize % inks.len();
    mix(rgb(inks[n]), rgb(inks[(n + 1) % inks.len()]), phase.fract())
}

impl ScriptLetters {
    pub(crate) fn new(p: &Palette) -> Self {
        Self(std::array::from_fn(|i| (Live::new([0.0, 0.0]), Live::new(script_ink(p, i as f32 * 0.8)))))
    }

    pub(crate) fn tick(&self, time: f32, scale: f32, p: &Palette) {
        for (i, (offset, color)) in self.0.iter().enumerate() {
            offset.set(letter_wave(time, i, scale));
            color.set(script_ink(p, time * 1.5 + i as f32 * 0.8));
        }
    }

    pub(crate) fn view(p: &Palette, ty: crate::ui::theme::Type, max_width: f32, live: Option<&Self>) -> (El, f32) {
        let font = ty.sans(14.0, 900.0);
        let shadow = ty.scale();
        let mut width = 0.0;
        let mut letters = row();
        for (i, ch) in SCRIPT_LABEL.char_indices() {
            let glyph = &SCRIPT_LABEL[i..i + ch.len_utf8()];
            let advance = rune::text::advance(glyph, font);
            if width + advance + shadow > max_width { break; }
            width += advance;
            let mut cell = el().w(advance);
            if ch == ' ' {
                letters = letters.child(cell);
                continue;
            }
            let layer = |dx, ink| text(glyph).font(font).absolute(dx, dx).color(ink);
            let mut face = layer(0.0, script_ink(p, i as f32 * 0.8));
            if let Some(bindings) = live {
                cell = cell.live_offset(&bindings.0[i].0);
                face = face.live_text_color(&bindings.0[i].1);
            }
            letters = letters.child(cell.child(layer(shadow, mix(rgb(p.bg), rgb(p.dim), 0.38))).child(face));
        }
        (letters.w(width).h(18.0 * ty.scale()), width)
    }
}

/// The instant a server timestamp (milliseconds since the epoch) stands for on this clock.
/// `None` for a timestamp that is not a plausible start of running work.
pub fn instant_from_epoch_millis(epoch_millis: u64) -> Option<Instant> {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).ok()?.as_millis() as u64;
    let elapsed = std::time::Duration::from_millis(now.saturating_sub(epoch_millis));
    if epoch_millis == 0 || elapsed > std::time::Duration::from_secs(30 * 24 * 3600) { return None; }
    Instant::now().checked_sub(elapsed)
}

pub fn format_elapsed(seconds: f32) -> String {
    let seconds = seconds.max(0.0);
    if seconds < 60.0 { format!("{seconds:.1}s") }
    else if seconds < 3600.0 { format!("{}m {:.0}s", (seconds / 60.0).floor() as u32, seconds % 60.0) }
    else { format!("{}h {}m", (seconds / 3600.0).floor() as u32, ((seconds % 3600.0) / 60.0).floor() as u32) }
}

impl Activity {
    pub fn new(session: &str, state: State, turn: Instant) -> Activity {
        let glyphs = state.label().chars().map(|target| Glyph {
            target, shown: LiveText::new(target.to_string()), offset: Live::new([0.0, 0.0]), color: Live::new(Color::WHITE),
            flames: Pixels::new(), fire_frame: Cell::new(None),
        }).collect();
        let dots = (0..3).map(|_| Dot { offset: Live::new([0.0, 0.0]), color: Live::new(Color::WHITE) }).collect();
        Activity { session: session.to_owned(), state, background: 0, reserve_job_line: false, queued: 0, retry_warning: None, glyphs, dots, time: LiveText::new(""), step: Default::default(), opacity: Live::new(1.0), work_reveal: WorkReveal::default(), changed: Instant::now(), turn }
    }

    /// Advance every glyph, dot and the timer to `now` (seconds on the frame clock).
    pub fn tick(&self, p: &Palette, scale: f32, flames: bool, immediate: bool) {
        let now = Instant::now();
        let time = self.turn.elapsed().as_secs_f32() + 1000.0;
        let transition = now.duration_since(self.changed).as_secs_f32();
        let accent = rgb(self.state.accent(p));
        // The word's ink is the wordmark's: the theme's on dark themes, black on light ones.
        let fg = rgb(crate::wordmark::tint_for(p));
        let count = self.glyphs.len().max(1);
        let motion = time * 3.0;
        let drift_x = motion.sin() * 1.8 * scale;
        let mut trailing = accent;
        let colors = fire::colors(p);
        for (i, glyph) in self.glyphs.iter().enumerate() {
            let locked = immediate || self.state.composer_status() || transition >= (i as f32 + 1.0) * (0.7 / count as f32);
            let shown = if locked || glyph.target == ' ' { glyph.target } else { SCRAMBLE[((time * 44.0) as usize + i * 5) % SCRAMBLE.len()] as char };
            glyph.shown.set(shown.to_string());
            let frame = (shown, (time * 16.0) as u32, colors);
            // One tiny live texture per letter: flames follow its wave without rebuilding views.
            if flames && glyph.fire_frame.get() != Some(frame) && let Some(fire) = flames::glyph(shown) {
                glyph.fire_frame.set(Some(frame));
                // Supersample whole cells so texture filtering keeps the small pixel edges crisp.
                glyph.flames.set(40, 88, flames::rgba(fire, time, colors));
            }
            // Colour: a wave and a pulse between the accent and the text colour.
            let (speed, spread) = if locked { (3.4, 0.62) } else { (8.2, 0.91) };
            let wave = (time * speed + i as f32 * spread).sin() * 0.5 + 0.5;
            let pulse = (time * 6.2 + i as f32 * 0.9).sin() * 0.5 + 0.5;
            let amount = if locked { 0.06 + wave * 0.18 + pulse * 0.08 } else { 0.12 + wave * 0.34 };
            let color = mix(accent, fg, amount);
            glyph.color.set(color);
            trailing = color;
            // Motion: locked letters sway on a travelling wave; scrambling ones shake.
            let phase = time * 5.6 + i as f32 * 0.82;
            glyph.offset.set(if locked {
                letter_wave(time, i, scale)
            } else {
                [drift_x + (phase * 1.7).sin() * 0.8 * scale, -(phase * 1.9).cos() * 0.9 * scale]
            });
        }
        for (i, dot) in self.dots.iter().enumerate() {
            let phase = time * 4.0 + i as f32 * 0.95;
            let swell = phase.sin();
            let lift = (swell * 0.5 + 0.5) * 1.7 * scale;
            let drift = (phase * 0.55 + 1.2).cos() * scale;
            dot.offset.set([drift_x + drift, -lift]);
            dot.color.set(if self.state == State::Generating { fg } else { trailing.alpha(0.40 + (swell * 0.5 + 0.5) * 0.45) });
        }
        let elapsed = format_elapsed(self.turn.elapsed().as_secs_f32());
        self.time.set(match (self.step.borrow().as_deref(), self.state.detail()) {
            (Some(_), _) => format!("\u{b7} {elapsed}"),
            _ if self.state.composer_status() => format!("\u{b7} {elapsed}"),
            (None, Some(detail)) => format!("\u{b7} {elapsed} model \u{b7} {detail}"),
            (None, None) => format!("\u{b7} {elapsed} model"),
        });
    }

    pub fn view(&self, app: &App) -> El {
        let s = app.ty.scale();
        let line = if self.state == State::Compacting {
            self.work_line(app).key("activity-compacting")
        } else if app.is_neo() && self.state != State::Background {
            let dots = crate::ui::neo::typing(app, LINE_H * s);
            if self.state == State::Thinking {
                dots.label(format!("{} thinking", app.neo_lights.name))
                    .child(text(self.state.label()).key("neo-thinking").pl(8.0 * s)
                        .font(app.ty.sans(13.0, 400.0)).color(rgb(app.pal.dim)))
            } else { dots }
        } else { self.work_line(app) };
        self.status_rows(app, line)
    }

    fn work_line(&self, app: &App) -> El {
        let p = app.pal;
        let s = app.ty.scale();
        let size = 12.0 * s;
        // Match the font's one-em ascent so outline rows and visible ink share an origin.
        let word = flames::font(size);
        let flames = app.wordmark.fire_enabled && std::env::var("NEOISM_REDUCED_MOTION").as_deref() != Ok("1");
        let layer = |glyph: &Glyph, dx: f32, ink: Option<Color>| {
            let mut t = text(glyph.target.to_string()).font(word).live_text(&glyph.shown).absolute(dx, dx);
            t = match ink { Some(ink) => t.color(ink), None => t.live_text_color(&glyph.color) };
            t
        };
        let mut letters = row().h(LINE_H * s).center_y().pl(3.3 * s);
        for glyph in &self.glyphs {
            // The glyph box keeps the font's one-em advance; the layers move inside it.
            letters = letters.child(el().w(size).h(size).live_offset(&glyph.offset)
                .child(layer(glyph, 3.5 * s, Some(rgb(p.bg).alpha(210.0 / 255.0))))
                .child(layer(glyph, 1.75 * s, Some(rgb(p.dim).alpha(240.0 / 255.0))))
                .children((flames && glyph.target != ' ').then(|| {
                    // Overlap the hot root by half a pixel cell, rather than leaving a seam.
                    el().pixels(&glyph.flames).absolute(-size / 8.0, -12.5 * size / 8.0)
                        .w(size * 10.0 / 8.0).h(size * 22.0 / 8.0)
                }))
                .child(layer(glyph, 0.0, None)));
        }
        let dot_font = app.ty.sized_bold(14.0);
        let mut dots = row().ml(7.0 * s).gap(2.0 * s).items_end();
        for dot in &self.dots {
            let ink = |dx: f32, color: Color| text(".").font(dot_font).color(color).absolute(dx, dx);
            dots = dots.child(el().w(8.4 * s).h(size).live_offset(&dot.offset)
                .child(ink(3.0 * s, rgb(p.bg).alpha(0.8)))
                .child(ink(1.5 * s, rgb(p.dim)))
                .child(text(".").font(dot_font).live_text_color(&dot.color)));
        }
        // A live text keeps the room its authored text measures: the step, of any length, is
        // an element of its own after a timer that needs less.
        let step = self.step.borrow().clone();
        let time = text(if step.is_some() || self.state.composer_status() { "\u{b7} 00m 00s" } else { "\u{b7} 00.0s model \u{b7} subagents" }).font(app.ty.sized(13.0).italic()).color(rgb(p.muted))
            .live_text(&self.time).ml(8.0 * s);
        let step = step.map(|step| text(format!("\u{b7} {step}")).key("activity-step").font(app.ty.sans(13.0, 400.0)).color(rgb(p.muted))
            .ml(6.0 * s).grow(1.0).shrink().truncate());
        // Padding, not margin: a virtual row drops its top margin, which slid this line (and its
        // dark glyph shadows) up over the reply's last line.
        row().w_full().center_y().child(letters).child(dots).child(time).children(step)
    }

    fn status_rows(&self, app: &App, line: El) -> El {
        let p = app.pal;
        let s = app.ty.scale();
        let warning = self.retry_warning.as_deref().map(|warning| {
            text(warning.to_owned()).key("activity-retry-warning").font(app.ty.sans(13.0, 400.0)).color(rgb(p.red))
                .w_full().h(LINE_H * s).pl(3.3 * s).truncate()
        });
        let neo_typing = !self.state.composer_status() && app.is_neo_session(&self.session);
        let queued = (self.queued > 0).then(|| {
            let label = queued_line(app, self.queued, self.has_background_line());
            if let Some(entry) = app.neo_lights.queued.as_ref().filter(|q| q.id == self.session && neo_typing) {
                label.live_offset(&entry.offset).live_opacity(&entry.opacity)
            } else { label }
        });
        // Under it, how many background tasks are still running (`╰─ 2 background tasks running`).
        let background = self.has_background_line().then(|| {
            if self.state == State::Compacting { return el().h(LINE_H * s); }
            let noun = if self.background == 1 { "task" } else { "tasks" };
            let label = if self.background == 0 { "\u{2570}\u{2500} Background work running".into() }
                else { format!("\u{2570}\u{2500} {} background {noun} running", self.background) };
            text(label).key("activity-background").font(app.ty.sized(13.0)).color(rgb(p.muted))
                .h(LINE_H * s).pl(3.3 * s).truncate()
        });
        let rows = rune::col().key("activity").w_full().pt(app.activity_top_padding(&self.session)).live_opacity(&self.opacity);
        if neo_typing {
            return rows.children(warning).child(line).children(queued)
                .instant_changes().transition(rune::Transition::none());
        }
        let rows = rows.child(line).children(warning).children(queued).children(background);
        if self.state.composer_status() || (self.state == State::Generating && app.instant_crafting()) {
            rows.instant_changes().transition(rune::Transition::none())
        } else { rows }
    }

    // The catalog and the task list arrive independently. Reserve the same line for both.
    fn has_background_line(&self) -> bool {
        self.state == State::Background || self.background > 0 || self.reserve_job_line
    }
}

impl super::Session {
    // Use the same visibility rules as the transcript. Empty parts and internal
    // notices are not a handoff, and an older tool cannot outrank newer prose.
    fn paired_reply(&self) -> Option<&neoism_protocol::agent::HistoryMessage> {
        use HistoryMessageKind as K;
        for (i, m) in self.messages.iter().enumerate().rev() {
            if m.kind == K::User { break; }
            if !super::tools::visible(m, i, 0) { continue; }
            match m.kind {
                K::Assistant if !m.text.trim().is_empty() || !m.attachments.is_empty() => return Some(m),
                K::Tool if matches!(m.tool.as_str(), "task" | "neo_task") => continue,
                K::Reasoning | K::Tool => break,
                _ => {}
            }
        }
        None
    }

    pub(super) fn paired_work_resumed(&mut self) {
        // Thinking can start before a new timeline part. Remember exactly which
        // commentary was on screen, not a sticky flag for the entire turn.
        self.neo_work_after = self.paired_reply().map(|m| (m.id.clone(), m.text.len()));
    }

    fn showing_paired_reply(&self) -> bool {
        self.paired_reply().is_some_and(|m| !self.neo_work_after.as_ref()
            .is_some_and(|(id, len)| id == &m.id && *len == m.text.len()))
    }
}

impl App {
    pub(super) fn desktop_neo(&self, id: &str) -> bool {
        crate::shells::chat_first::desktop_chat(self) && !self.paired_chat_device() && self.is_neo_session(id)
    }

    pub(crate) fn neo_typing(&self) -> bool {
        self.activity.as_ref().is_some_and(|a| !a.state.composer_status())
    }

    /// The live turn's state from its newest rows: reasoning → Pondering, a running tool →
    /// Tinkering (sub-agent tasks → Sub-agents working), otherwise Crafting.
    pub fn activity_state(&self, session_id: &str) -> Option<State> {
        if let Some(s) = self.sessions.get(session_id) {
            if self.paired_chat_device()
                && (self.connection != crate::app::Connection::Connected || self.agent_resync_due
                    || self.server.link.verifying_reconnect || s.awaiting_turn_status) { return None; }
            if s.compacting { return Some(State::Compacting); }
            if s.neo_stopped { return None; }
            if !s.streaming && let Some((id, at)) = &s.crafting_wait
                && self.connection == crate::app::Connection::Connected && !self.agent_resync_due && !self.server.link.verifying_reconnect
                && at.elapsed().as_secs() < 30 && self.mobile_outbox.failure(session_id, id).is_none()
                && s.messages.last().is_some_and(|m| m.id == *id) {
                return Some(State::Generating);
            }
            if !s.streaming && let Some((id, at)) = &s.neo_waiting
                && self.connection == crate::app::Connection::Connected && !self.agent_resync_due
                && self.mobile_outbox.failure(session_id, id).is_none() {
                // A promoted prompt can have other prompts queued behind it.
                let waiting = if self.paired_chat_device() {
                    !s.showing_paired_reply() && s.messages.iter().rev().any(|m| m.kind == HistoryMessageKind::User && m.id == *id)
                } else {
                    at.elapsed().as_secs() < 30 && s.queued_prompts == 0 && s.messages.last().is_some_and(|m| m.id == *id)
                };
                if waiting { return Some(State::Generating); }
            }
        }
        // A new window sees catalog activity before the per-family task snapshot. Show the
        // confirmed work immediately, but leave the exact count to that snapshot.
        let root = self.families.root_of(session_id);
        let catalog_background = self.thread_activity.get(root).map(|activity| activity == "background")
            .unwrap_or_else(|| self.threads.iter().find(|t| t.session_id == root).is_some_and(|t| self.activity_of(t) == "background"));
        let background = self.background_jobs.get(root).map_or(catalog_background, |count| *count > 0)
            .then_some(State::Background);
        let Some(session) = self.sessions.get(session_id).filter(|_| self.session_live(session_id)) else { return background };
        if session.retry_warning.is_some() { return Some(State::Generating); }
        let phase = if session.thinking_phase { State::Thinking } else { State::Generating };
        let from = session.live_from.unwrap_or(0);
        let running = |s: &str| matches!(s, "" | "running" | "pending");
        let live = &session.messages[from.min(session.messages.len())..];
        if self.is_neo_session(session_id) {
            // A refresh can leave an empty part, hidden notice or handoff after the
            // answer. A new prompt, not the last stored row, starts another turn.
            let prompt = live.iter().rposition(|m| m.kind == HistoryMessageKind::User);
            // Commentary, tool completion and a gap between calls are not turn boundaries.
            // A late snapshot for an already settled prompt must not revive the indicator.
            let turn = &live[prompt.map_or(0, |i| i + 1)..];
            if session.streaming && self.paired_chat_device() {
                if prompt.is_some_and(|i| session.neo_settled_prompt.as_ref() == Some(&live[i].id))
                    || session.showing_paired_reply() { return background; }
                if turn.last().is_some_and(|m| super::tools::live_subagent(m) || m.tool == "neo_task") { return background; }
                return Some(phase);
            }
            if session.streaming && self.desktop_neo(session_id) {
                if prompt.is_some_and(|i| session.neo_settled_prompt.as_ref() == Some(&live[i].id)) { return background; }
                return Some(phase);
            }
            if let Some(reply) = turn.iter().rev().find(|m| m.kind == HistoryMessageKind::Assistant
                && (!m.text.trim().is_empty() || !m.attachments.is_empty())) {
                let settled = prompt.is_some_and(|i| session.neo_settled_prompt.as_ref() == Some(&live[i].id));
                if !settled && reply.status.is_empty() && session.streaming && turn.iter().any(|m|
                    m.kind == HistoryMessageKind::Tool && !matches!(m.tool.as_str(), "task" | "neo_task")
                        && matches!(m.status.as_str(), "running" | "pending" | "streaming")) {
                    return Some(State::Working);
                }
                return background;
            }
        }
        if session.thinking_phase { return Some(State::Thinking); }
        match live.last() {
            Some(m) if m.kind == HistoryMessageKind::Reasoning => Some(State::Thinking),
            // Waiting on sub-agents says nothing here: their rows in the sidebar and their
            // task cards already do.
            Some(m) if matches!(m.kind, HistoryMessageKind::Tool | HistoryMessageKind::Subtask) && running(&m.status) && m.tool == "task" => background,
            // The folded header already says Working. Keep the activity word and its motion
            // phase steady instead of replaying the Crafting entrance after every hidden call.
            Some(m) if self.focused_view && super::focus::step(m, session.messages.len() - 1)
                && super::focus::last_turn_folded(session, session.messages.len() - 1) => Some(State::Generating),
            Some(m) if matches!(m.kind, HistoryMessageKind::Tool | HistoryMessageKind::Subtask) && running(&m.status) => Some(State::Working),
            _ => Some(State::Generating),
        }
    }

    /// A turn is running in this conversation: its own, or (a sub-agent being viewed) the work
    /// its family says it is still doing (`viewed_subagent_outstanding`). A sub-agent's turn
    /// is reported through its family, not always as a streaming state of its own.
    pub fn session_live(&self, session_id: &str) -> bool {
        self.sessions.get(session_id).is_some_and(|s| s.streaming)
            || (self.families.working_now(session_id) && self.families.member(session_id).is_some_and(|m| m.status == "running"))
    }

    /// When the conversation's running turn began: its own turn's start, or (a sub-agent whose
    /// turn is reported through its family) the start its family gives.
    fn turn_started(&self, session_id: &str) -> Option<Instant> {
        self.sessions.get(session_id).and_then(|s| s.turn_started).or_else(|| {
            self.families.member(session_id).filter(|m| m.working()).and_then(|m| m.started_at).and_then(instant_from_epoch_millis)
        })
    }

    /// Background tasks still running in the conversation's family (`RuntimeSnapshot`).
    pub fn background_count(&self, session_id: &str) -> usize {
        let root = self.families.root_of(session_id);
        self.background_jobs.get(root).copied().unwrap_or(0)
    }

    /// The activity line pins only while following an overflowing transcript.
    pub fn activity_follows_end(&self, session_id: &str) -> bool {
        let Some(session) = self.sessions.get(session_id).filter(|_| self.activity_state(session_id).is_some()) else { return false };
        let (offset, max) = session.scroll.get();
        // A shrinking transcript can be logically pinned while its drawn bottom is still
        // moving. Do not switch to the inline row just because the spring is in flight.
        max > 1.0 && (session.following_bottom.get() || max - offset <= 2.0)
            && crate::ui::follow::wheel_base(session.wheel_target, offset) == offset
    }

    fn activity_top_padding(&self, session_id: &str) -> f32 {
        // An optimistic send must reserve the flame clearance before streaming is acknowledged.
        // Otherwise replacing the empty status band with Crafting moves the preceding bubble.
        let foreground = self.sessions.get(session_id).is_some_and(|s| s.streaming || s.activity_reveal.is_some() || s.neo_waiting.is_some() || s.crafting_wait.is_some());
        let flames = self.wordmark.fire_enabled && std::env::var("NEOISM_REDUCED_MOTION").as_deref() != Ok("1");
        18.0 + if foreground && flames { 4.0 * self.ty.scale() } else { 0.0 }
    }

    /// The row the activity line takes (its top margin and line), including an optimistic send's reservation.
    pub fn activity_row_height(&self) -> f32 {
        let lines = self.activity.as_ref().map_or(1, |a| {
            1 + usize::from(a.retry_warning.is_some()) + usize::from(a.queued > 0) + usize::from(a.has_background_line())
        });
        let session = self.activity.as_ref().map(|a| a.session.as_str()).or_else(|| match &self.active_tab().kind {
            crate::tabs::TabKind::Agent { session } => session.as_deref(),
            _ => None,
        });
        session.map_or(18.0, |id| self.activity_top_padding(id)) + LINE_H * self.ty.scale() * lines as f32
    }

    pub(crate) fn poll_chat_animation(&mut self, clock: f64) -> (Option<std::time::Duration>, bool) {
        let (busy, changed) = self.tick_activity();
        if self.neo_lights.queued.is_some() || self.neo_lights.sent.is_some() {
            let current = self.active_session();
            if let Some(entry) = &self.neo_lights.queued
                && (current.as_deref() != Some(entry.id.as_str()) || !self.is_neo_session(&entry.id)) {
                self.neo_lights.finish_queue_entry();
            }
            if let Some(sent) = &self.neo_lights.sent
                && (!self.is_neo() || !current.as_ref().and_then(|id| self.sessions.get_mut(id))
                    .is_some_and(|s| s.message_position(&sent.id).is_some())) {
                self.neo_lights.finish_send();
            }
        }
        let lights = self.is_neo() && self.tick_neo_lights(clock, self.neo_typing());
        let ministers = self.tick_ministers(clock);
        let (greeting, redraw) = self.neo.greeting.tick(clock, self.neo_lights.look, self.neo_lights.reduced);
        let wait = if busy { Some(std::time::Duration::ZERO) }
            else if lights || ministers || greeting { Some(std::time::Duration::from_millis(16)) } else { None };
        (wait, changed || redraw)
    }

    pub(super) fn phone_crafting(&self) -> bool {
        cfg!(any(target_os = "ios", test)) && self.paired_chat_device()
    }

    pub(super) fn desktop_crafting(&self) -> bool {
        crate::shells::chat_first::desktop_chat(self) && !self.paired_chat_device()
    }

    pub(super) fn instant_crafting(&self) -> bool {
        self.phone_crafting() || self.desktop_crafting()
    }

    /// Move glyphs every frame; the flame textures have their own 16 Hz cache.
    pub fn tick_activity(&mut self) -> (bool, bool) {
        let session = match &self.active_tab().kind { crate::tabs::TabKind::Agent { session: Some(id) } => Some(id.clone()), _ => None };
        let immediate = self.instant_crafting() && !self.is_neo();
        let creating = immediate && self.connection == crate::app::Connection::Connected
            && !self.agent_resync_due && !self.server.link.verifying_reconnect
            && matches!(self.active_tab().kind, crate::tabs::TabKind::Agent {session:None})
            && self.active_tab().creating_since.is_some_and(|at| at.elapsed().as_secs() < 30);
        let state = if creating { Some(State::Generating) } else { session.as_deref().and_then(|id| self.activity_state(id)) };
        let mut background = session.as_deref().map_or(0, |id| self.background_count(id));
        let queued = session.as_deref().and_then(|id| self.sessions.get(id)).map_or(0, |s| s.queued_prompts);
        let id = session.as_deref().unwrap_or_default();
        let warning = self.sessions.get(id).filter(|_| state != Some(State::Compacting) && self.session_live(id)).and_then(|s| s.retry_warning.as_ref());
        if state == Some(State::Compacting) {
            background = 0;
        } else if self.is_neo() {
            // A new prompt takes the slot until the reply starts. Never render a second
            // status under the dots, or treat a background count as a reason to type.
            if state != Some(State::Background) { background = 0; }
        }
        // Keep the background clock by family, not in the disposable on-screen activity line.
        // A server snapshot replaces this fallback with the oldest running job's real start.
        let start = if state == Some(State::Background) {
            let root = self.families.root_of(id).to_owned();
            Some(*self.background_started.entry(root).or_insert_with(Instant::now))
        } else if state == Some(State::Compacting) {
            self.sessions.get(id).and_then(|s| s.compaction_started)
        } else { self.turn_started(id) };
        let turn = start
            .or_else(|| self.activity.as_ref().filter(|a| a.session == id && (Some(a.state) == state || !a.state.composer_status())).map(|a| a.turn))
            .unwrap_or_else(Instant::now);
        let structure = match (state, &mut self.activity) {
            (None, None) => false,
            (None, Some(_)) => { self.activity = None; true }
            (Some(state), Some(current)) if current.session == id && current.state == state => {
                current.turn = turn;
                let changed = current.retry_warning.as_ref() != warning || current.background != background || current.queued != queued;
                if changed {
                    current.retry_warning = warning.cloned();
                    current.background = background;
                    current.queued = queued;
                }
                changed
            }
            (Some(state), current) => {
                let mut activity = Activity::new(id, state, turn);
                if let Some(previous) = current.as_mut().filter(|a| a.session == id) {
                    activity.work_reveal = std::mem::take(&mut previous.work_reveal);
                }
                // Changes to the job list must not resize the slot mid-compaction.
                activity.reserve_job_line = state == State::Compacting && current.as_ref()
                    .is_some_and(|a| a.session == id && a.has_background_line());
                activity.background = background;
                activity.queued = queued;
                activity.retry_warning = warning.cloned();
                self.activity = Some(activity);
                true
            }
        };
        let mut opacity = 1.0;
        if let Some(session) = self.sessions.get_mut(id)
            && let Some((_, visible)) = &session.activity_reveal
        {
            // Keep the row's space while the send spring clears its band, then fade the
            // indicator in. A fast reply must not expose it through the moving bubble either.
            opacity = visible.map_or(0.0, |at| (at.elapsed().as_secs_f32() / 0.06).clamp(0.0, 1.0));
            if opacity >= 1.0 && self.activity.is_some() { session.activity_reveal = None; }
        }
        let mut step_changed = false;
        let ease_work = self.focused_view && !self.neo_lights.reduced && !self.is_neo_session(id) && !crate::glass_cursor::reduce_motion();
        if let Some(activity) = &mut self.activity {
            // The focused view has no row per call: the line says which one the turn is on.
            let step = self.sessions.get(id).filter(|_| self.focused_view && matches!(activity.state, State::Working | State::Generating))
                .and_then(|s| super::focus::current_step(&s.messages[s.live_from.unwrap_or(0).min(s.messages.len())..]));
            if *activity.step.borrow() != step { *activity.step.borrow_mut() = step; step_changed = true; }
            activity.opacity.set(opacity);
            // The work row above the turn breathes with it: a slow shimmer and counting dots.
            let t = activity.turn.elapsed().as_secs_f32();
            self.work_dots.set(".".repeat((t * 2.2) as usize % 4));
            let mut ink = mix(rgb(self.pal.muted), rgb(self.pal.fg), (t * 2.4).sin() * 0.5 + 0.5);
            if ease_work && let Some(session) = self.sessions.get(id).filter(|s| s.streaming) {
                ink.a *= activity.work_reveal.opacity(session, Instant::now());
            }
            self.work_ink.set(ink);
            activity.tick(self.pal, self.ty.scale(), self.wordmark.fire_enabled && std::env::var("NEOISM_REDUCED_MOTION").as_deref() != Ok("1"),
                immediate && activity.state == State::Generating);
        }
        // Following the end of an overflowing transcript, the line pins above the composer.
        let pinned = self.activity.is_some() && (self.activity_follows_end(id)
            || (self.neo_typing() && self.is_neo_session(id)
                && self.sessions.get(id).is_some_and(|s| s.scroll.get().1 <= 1.0)));
        let flipped = pinned != self.activity_pinned;
        self.activity_pinned = pinned;
        (self.activity.is_some(), structure || flipped || step_changed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xai_status_only_thinking_tracks_regular_and_neo_without_timeline_parts() {
        use neoism_protocol::agent::{AgentServerMessage as M, ContentKind, StreamingState};
        for agent in ["build", "neo"] {
            let mut app = App::new();
            app.load_fixture("chat", "Chat", "[]");
            let selection = app.sessions.get_mut("chat").unwrap().selection.get_or_insert_with(Default::default);
            selection.agent = agent.into();
            selection.model = "xai/grok-4.7".into();
            let phase = |state| M::StreamingState { session_id: "chat".into(), state, label: None };
            app.apply_agent(phase(StreamingState::Thinking));
            assert_eq!(app.activity_state("chat"), Some(State::Thinking));
            assert!(app.sessions["chat"].messages.is_empty());
            app.apply_agent(M::ContentDelta { session_id: "chat".into(), message_id: "answer".into(),
                parent_message_id: None, kind: ContentKind::Text, text: "Hello".into() });
            assert_ne!(app.activity_state("chat"), Some(State::Thinking));
            app.apply_agent(phase(StreamingState::Idle));
            assert_eq!(app.activity_state("chat"), None);
        }
    }

    #[test]
    fn repeated_provider_errors_warn_until_recovery_or_idle() {
        use neoism_protocol::agent::AgentServerMessage as M;
        use serde_json::json;
        let mut app = App::new();
        app.load_fixture("retry", "Retry", "[]");
        let retry = |attempt| M::SessionEvent {
            session_id: "retry".into(), kind: "session.status".into(),
            properties: json!({"status": {"type": "retry", "attempt": attempt, "message": "Provider is overloaded"}}),
        };
        let warning = |app: &App| app.activity.as_ref().and_then(|a| a.retry_warning.clone());
        app.apply_agent(M::CatalogActivity { neo_completed: false, session_id: "retry".into(), activity: "running".into() });
        app.apply_agent(retry(2));
        app.tick_activity();
        let normal_height = app.activity_row_height();
        assert!(warning(&app).is_none());

        app.apply_agent(retry(3));
        app.tick_activity();
        assert_eq!(warning(&app).as_deref(), Some("Retrying (3): Provider is overloaded"));
        assert_eq!(app.activity_state("retry"), Some(State::Generating));
        assert!(app.activity_row_height() > normal_height);

        // The server publishes busy/queue metadata when backoff ends, before it knows the outcome.
        app.apply_agent(M::QueueUpdate { session_id: "retry".into(), count: 0, preview: None, started_at: None });
        app.tick_activity();
        assert!(warning(&app).is_some());
        app.apply_agent(M::SessionEvent { session_id: "retry".into(), kind: "message.part.updated".into(),
            properties: json!({"part": {"type": "step-finish"}}) });
        app.tick_activity();
        assert!(warning(&app).is_none());
        assert_eq!(app.activity_row_height(), normal_height);

        app.apply_agent(retry(3));
        app.tick_activity();
        assert!(warning(&app).is_some());
        app.apply_agent(M::SessionIdle { session_id: "retry".into() });
        app.apply_agent(retry(4)); // A late retry cannot resurrect a cancelled turn.
        app.apply_agent(M::CatalogActivity { neo_completed: false, session_id: "retry".into(), activity: "running".into() });
        app.tick_activity();
        assert!(warning(&app).is_none());
    }

    #[test]
    fn attaching_to_a_catalogued_run_restores_activity_before_history_arrives() {
        use neoism_protocol::agent::{AgentServerMessage as M, ContentKind, HistoryMessage, ThreadSummary};
        use serde_json::json;
        // Both initial sidebar snapshots and later catalog events can precede opening the tab.
        for catalog_event in [false, true] {
            let mut app = App::new();
            let thread: ThreadSummary = serde_json::from_value(json!({
                "session_id": "remote", "title": "Remote run", "catalog_activity": "running", "busy": true
            })).unwrap();
            if catalog_event { app.apply_agent(M::CatalogActivity { neo_completed: false, session_id: "remote".into(), activity: "running".into() }); }
            else { app.apply_agent(M::ThreadList { threads: vec![thread], requested_cursor: None, next_cursor: None }); }
            assert!(!app.sessions.contains_key("remote"));
            app.open_conversation("remote");
            app.tick_activity();
            assert_eq!(app.activity.as_ref().map(|a| a.state), Some(State::Generating));
            let message = |id: &str, kind: &str, role: &str| -> HistoryMessage {
                serde_json::from_value(json!({"id": id, "kind": kind, "role": role, "text": id})).unwrap()
            };
            app.apply_agent(M::HistoryChunk { session_id: "remote".into(), next_cursor: None,
                messages: vec![message("old-prompt", "User", "User"), message("old-tool", "Tool", "Assistant"),
                    message("old-reply", "Assistant", "Assistant"), message("prompt", "User", "User"), message("thought", "Reasoning", "Assistant")] });
            assert_eq!(app.sessions["remote"].live_from, Some(3), "only the current turn's trace is live");
            app.tick_activity();
            assert_eq!(app.activity.as_ref().map(|a| a.state), Some(State::Thinking));
            app.apply_agent(M::ContentDelta { session_id: "remote".into(), message_id: "reply".into(),
                parent_message_id: None, kind: ContentKind::Text, text: "Still writing".into() });
            app.tick_activity();
            assert_eq!(app.activity.as_ref().map(|a| a.state), Some(State::Generating));
            app.apply_agent(M::CatalogActivity { neo_completed: false, session_id: "remote".into(), activity: "idle".into() });
            // A late semantic event must not resurrect a turn the catalog ended.
            app.apply_agent(M::StreamingState { session_id: "remote".into(), state: neoism_protocol::agent::StreamingState::Thinking, label: None });
            app.tick_activity();
            assert!(app.activity.is_none());
        }
    }

    #[test]
    fn an_attach_snapshot_starts_activity_but_a_waiting_queue_does_not() {
        use neoism_protocol::agent::AgentServerMessage as M;
        let mut app = App::new();
        app.open_conversation("remote");
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as u64;
        app.apply_agent(M::QueueUpdate { session_id: "remote".into(), count: 0, preview: None, started_at: Some(now - 60_000) });
        app.tick_activity();
        assert_eq!(app.activity.as_ref().map(|a| a.state), Some(State::Generating));
        assert!((60..62).contains(&app.activity.as_ref().unwrap().turn.elapsed().as_secs()));
        app.apply_agent(M::SessionIdle { session_id: "remote".into() });
        app.apply_agent(M::QueueUpdate { session_id: "remote".into(), count: 1, preview: None, started_at: None });
        app.tick_activity();
        assert!(app.activity.is_none());
    }

    #[test]
    fn background_timer_survives_tab_switches_with_or_without_a_snapshot() {
        use neoism_protocol::agent::{AgentServerMessage as M, BackgroundJobRuntime};
        for snapshot in [false, true] {
            let mut app = App::new();
            app.apply_agent(M::CatalogActivity { neo_completed: false, session_id: "background".into(), activity: "background".into() });
            app.open_conversation("background");
            if snapshot {
                let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as u64;
                app.apply_agent(M::BackgroundTasksUpdated { session_id: "background".into(), epoch: "jobs".into(), revision: 1,
                    tasks: vec![BackgroundJobRuntime { job_id: "job".into(), session_id: "background".into(), started_at: now - 90_000 }] });
            }
            app.tick_activity();
            let started = app.activity.as_ref().unwrap().turn;
            if snapshot { assert!((90..92).contains(&started.elapsed().as_secs()), "use job age, not time on screen"); }
            app.open_conversation("other");
            app.tick_activity();
            assert!(app.activity.is_none());
            app.view_session("background");
            app.tick_activity();
            assert_eq!(app.activity.as_ref().unwrap().turn, started, "switching tabs must not restart the timer");
        }
    }

    #[test]
    fn task_list_can_lead_catalog_without_replaying_old_counts() {
        use neoism_protocol::agent::{AgentRuntimeSnapshot, AgentServerMessage as M, BackgroundJobRuntime};
        let mut app = App::new();
        app.load_fixture("jobs", "Tasks", "[]");
        let jobs = |revision, count| M::BackgroundTasksUpdated { session_id:"jobs".into(), epoch:"host".into(), revision,
            tasks:(0..count).map(|i| BackgroundJobRuntime { job_id:i.to_string(), session_id:"jobs".into(), started_at:1 }).collect() };
        app.note_activity("jobs", "idle", false);
        app.apply_agent(jobs(3,2));
        assert_eq!(app.activity_state("jobs"), Some(State::Background));
        app.note_activity("jobs", "background", false);
        app.apply_agent(M::RuntimeSnapshot {session_id:"jobs".into(), snapshot:AgentRuntimeSnapshot {
            root_session_id:"jobs".into(), running_background_tasks:Some(Vec::new()), ..Default::default()
        }});
        assert_eq!(app.background_count("jobs"), 2);
        app.apply_agent(jobs(4,0));
        assert_eq!(app.activity_state("jobs"), None);
        app.apply_agent(jobs(3,2));
        assert_eq!(app.activity_state("jobs"), None);
        app.note_activity("jobs", "idle", false);
        app.note_activity("jobs", "background", false);
        assert_eq!(app.activity_state("jobs"), Some(State::Background));
        assert_eq!(app.background_count("jobs"), 0);
    }

    #[test]
    fn background_timer_follows_current_jobs_and_ignores_stale_snapshots() {
        use neoism_protocol::agent::{AgentServerMessage as M, BackgroundJobRuntime};
        let mut app = App::new();
        app.apply_agent(M::CatalogActivity { neo_completed: false, session_id: "background".into(), activity: "background".into() });
        app.open_conversation("background");
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as u64;
        let update = |revision, age| M::BackgroundTasksUpdated { session_id: "background".into(), epoch: "jobs".into(), revision,
            tasks: vec![BackgroundJobRuntime { job_id: format!("job-{revision}"), session_id: "background".into(), started_at: now - age }] };
        app.apply_agent(update(1, 120_000));
        app.tick_activity();
        assert!((120..122).contains(&app.activity.as_ref().unwrap().turn.elapsed().as_secs()));
        app.apply_agent(update(2, 30_000));
        app.tick_activity();
        let current = app.activity.as_ref().unwrap().turn;
        assert!((30..32).contains(&current.elapsed().as_secs()), "finished older jobs no longer own the clock");
        app.apply_agent(update(1, 120_000));
        app.tick_activity();
        assert_eq!(app.activity.as_ref().unwrap().turn, current);
        app.apply_agent(M::BackgroundTasksUpdated { session_id: "background".into(), epoch: "jobs".into(), revision: 3, tasks: vec![] });
        app.apply_agent(M::CatalogActivity { neo_completed: false, session_id: "background".into(), activity: "idle".into() });
        app.tick_activity();
        assert!(app.activity.is_none());
        app.apply_agent(M::CatalogActivity { neo_completed: false, session_id: "background".into(), activity: "background".into() });
        app.tick_activity();
        assert!(app.activity.as_ref().unwrap().turn > current, "a later run gets a fresh fallback clock");
    }

    #[test]
    fn a_new_window_shows_catalog_background_before_the_task_snapshot() {
        use neoism_protocol::agent::{AgentRuntimeSnapshot, AgentServerMessage as M, BackgroundJobRuntime};
        for catalog_event in [false, true] {
            let mut app = App::new();
            if catalog_event {
                app.apply_agent(M::CatalogActivity { neo_completed: false, session_id: "restored".into(), activity: "background".into() });
            } else {
                app.apply_agent(M::ThreadList { threads: vec![serde_json::from_value(serde_json::json!({
                    "session_id": "restored", "title": "Background work", "catalog_activity": "background"
                })).unwrap()], requested_cursor: None, next_cursor: None });
            }
            app.open_conversation("restored");
            app.tick_activity();
            assert_eq!(app.activity.as_ref().unwrap().state, State::Background);
            assert_eq!(app.activity.as_ref().unwrap().background, 0, "do not guess a task count from the catalog");
            assert!(!app.session_live("restored"), "background work is not a foreground turn");

            app.apply_agent(M::RuntimeSnapshot { session_id: "restored".into(), snapshot: AgentRuntimeSnapshot {
                root_session_id: "restored".into(), running_background_tasks: Some(vec![BackgroundJobRuntime {
                    job_id: "job".into(), session_id: "restored".into(), started_at: 1,
                }]), background_jobs_epoch: Some("jobs".into()), background_jobs_revision: Some(1), ..Default::default()
            } });
            assert!(app.tick_activity().1, "landing the count remeasures the activity row");
            assert_eq!(app.activity.as_ref().unwrap().state, State::Background);
            assert_eq!(app.activity.as_ref().unwrap().background, 1);
            app.apply_agent(M::BackgroundTasksUpdated { session_id: "restored".into(), epoch: "jobs".into(), revision: 2, tasks: vec![] });
            app.apply_agent(M::CatalogActivity { neo_completed: false, session_id: "restored".into(), activity: "idle".into() });
            app.tick_activity();
            assert!(app.activity.is_none(), "finished work clears the restored indicator");
        }
    }

    #[test]
    fn restored_background_work_pins_without_a_foreground_turn() {
        use neoism_protocol::agent::{AgentRuntimeSnapshot, AgentServerMessage as M, BackgroundJobRuntime};
        let mut app = App::new();
        app.load_fixture("restored", "Restored conversation", "[]");
        app.apply_agent(M::CatalogActivity { neo_completed: false, session_id: "restored".into(), activity: "background".into() });
        app.apply_agent(M::RuntimeSnapshot {
            session_id: "restored".into(),
            snapshot: AgentRuntimeSnapshot {
                root_session_id: "restored".into(),
                running_background_tasks: Some(vec![BackgroundJobRuntime {
                    job_id: "job".into(), session_id: "restored".into(), started_at: 1,
                }]),
                ..Default::default()
            },
        });
        assert!(!app.session_live("restored"));
        app.sessions["restored"].scroll.set((500.0, 500.0));
        app.tick_activity();
        assert_eq!(app.activity.as_ref().unwrap().state, State::Background);
        assert!(app.activity_pinned, "hydrated background work pins just like a live turn");

        app.sessions["restored"].following_bottom.set(true);
        app.sessions["restored"].scroll.set((500.0, 520.0));
        assert!(!app.tick_activity().1, "a layout spring must not swap the activity view");
        assert!(app.activity_pinned);

        app.sessions["restored"].following_bottom.set(false);
        app.sessions["restored"].scroll.set((250.0, 500.0));
        app.tick_activity();
        assert!(!app.activity_pinned, "reading older messages keeps the indicator in the transcript");
        app.sessions["restored"].scroll.set((500.0, 500.0));
        app.tick_activity();
        assert!(app.activity_pinned);

        app.apply_agent(M::CatalogActivity { neo_completed: false, session_id: "restored".into(), activity: "idle".into() });
        app.tick_activity();
        assert!(app.activity.is_none());
        assert!(!app.activity_pinned, "completed work cannot leave a pinned indicator behind");
    }

    #[test]
    fn desktop_crafting_is_readable_before_and_after_a_late_acknowledgement() {
        let mut app = App::new();
        app.connection = crate::app::Connection::Connected;
        app.load_fixture("send", "Send", "[]");
        app.submit_prompt("send", "Hello".into());
        let check = |app: &mut App| {
            app.tick_activity();
            let a = app.activity.as_ref().unwrap();
            assert_eq!(a.opacity.get(), 1.0);
            assert_eq!(a.glyphs.iter().map(|g| g.shown.get().to_string()).collect::<String>(), "Crafting");
            a.changed
        };
        let start = check(&mut app);
        assert!(!app.session_live("send"));
        app.sessions.get_mut("send").unwrap().crafting_wait.as_mut().unwrap().1 -= std::time::Duration::from_secs(12);
        assert_eq!(check(&mut app), start);
        app.set_streaming("send", true);
        assert_eq!(check(&mut app), start);
        assert!(app.sessions["send"].crafting_wait.is_none());
    }

    #[test]
    fn desktop_crafting_reconnect_cancel_and_echo_promotion() {
        use neoism_protocol::agent::AgentServerMessage as M;
        use crate::app::Connection;
        let mut app = App::new_surface(String::new());
        app.daemon = Some(crate::daemon::Daemon::capture_requests().0);
        app.load_fixture("send", "Send", "[]");
        app.connection = Connection::Reconnecting { since: Instant::now(), visible: true };
        app.agent_resync_due = true;
        app.submit_prompt("send", "Hello".into());
        assert!(!app.tick_activity().0);
        app.connection = Connection::Connected;
        assert!(!app.tick_activity().0);
        app.workspace_chat_ready();
        assert!(app.tick_activity().0);
        app.stop("send");
        let echo = |message| M::MessageUpdated { session_id: "send".into(), message, parent_message_id: None };
        app.apply_agent(echo(app.sessions["send"].messages[0].clone()));
        assert!(!app.tick_activity().0, "a late echo must not undo stop");

        app.set_streaming("send", true);
        app.submit_prompt("send", "Follow up".into());
        let next = app.sessions["send"].pending_prompts.values().next().unwrap().clone();
        app.set_streaming("send", false);
        assert!(!app.tick_activity().0, "pending work is not running");
        app.apply_agent(echo(next.clone()));
        assert!(app.tick_activity().0, "the user echo promotes the queued turn");
        app.apply_agent(M::SessionEvent { session_id: "send".into(), kind: "session.error".into(), properties: serde_json::json!({}) });
        app.apply_agent(echo(next));
        assert!(!app.tick_activity().0);
    }

    #[test]
    fn compact_unpaired_send_reveals_activity_just_after_its_bubble_without_relayout() {
        use std::time::Duration;
        let mut app = App::new();
        app.window = [390., 844.];
        app.load_fixture("send", "Send", "[]");
        app.submit_prompt("send", "Hello".into());
        assert_eq!(app.sessions["send"].messages.last().unwrap().text, "Hello");
        app.set_streaming("send", true);
        app.tick_activity();
        assert_eq!(app.activity.as_ref().unwrap().opacity.get(), 0.0);
        let height = app.activity_row_height();
        // No layout yet: even an additional poll must not reveal the status first.
        assert!(!app.tick_activity().1);
        assert_eq!(app.activity.as_ref().unwrap().opacity.get(), 0.0);
        let visible = &mut app.sessions.get_mut("send").unwrap().activity_reveal.as_mut().unwrap().1;
        *visible = Some(Instant::now() + Duration::from_secs(1));
        app.tick_activity();
        assert_eq!(app.activity.as_ref().unwrap().opacity.get(), 0.0);
        app.sessions.get_mut("send").unwrap().activity_reveal.as_mut().unwrap().1 = Some(Instant::now() - Duration::from_millis(20));
        assert!(!app.tick_activity().1, "reveal only repaints the live opacity");
        let opacity = app.activity.as_ref().unwrap().opacity.get();
        assert!(opacity > 0.0 && opacity < 1.0);
        app.sessions.get_mut("send").unwrap().activity_reveal.as_mut().unwrap().1 = Some(Instant::now() - Duration::from_millis(70));
        assert!(!app.tick_activity().1);
        assert_eq!(app.activity.as_ref().unwrap().opacity.get(), 1.0);
        assert_eq!(app.activity_row_height(), height);
        assert!(app.sessions["send"].activity_reveal.is_none());
        // Steering a running turn must not hide an already visible indicator.
        app.submit_prompt("send", "Follow up".into());
        app.tick_activity();
        assert_eq!(app.activity.as_ref().unwrap().opacity.get(), 1.0);
    }

    #[test]
    fn compact_unpaired_fast_reply_waits_for_the_bubble_but_idle_cancels_the_reveal() {
        use neoism_protocol::agent::{AgentServerMessage as M, ContentKind};
        let mut app = App::new();
        app.window = [390., 844.];
        app.load_fixture("send", "Send", "[]");
        app.submit_prompt("send", "Hello".into());
        app.set_streaming("send", true);
        app.apply_agent(M::ContentDelta { session_id: "send".into(), message_id: "reply".into(),
            text: "Hi".into(), kind: ContentKind::Text, parent_message_id: None });
        app.tick_activity();
        assert_eq!(app.activity.as_ref().unwrap().opacity.get(), 0.0);
        assert!(app.sessions["send"].activity_reveal.is_some());
        app.set_streaming("send", false);
        app.submit_prompt("send", "Again".into());
        app.apply_agent(M::SessionIdle { session_id: "send".into() });
        app.tick_activity();
        assert!(app.sessions["send"].activity_reveal.is_none());
        assert!(app.activity.is_none());
    }

    #[test]
    fn desktop_crafting_keeps_the_acknowledged_height() {
        for flames in [false, true] {
            for size in [14.0, 20.0] {
                let mut app = App::new();
                app.connection = crate::app::Connection::Connected;
                app.wordmark.fire_enabled = flames;
                app.ty.size = size;
                app.load_fixture("send", "Send", "[]");
                app.submit_prompt("send", "Hello".into());
                app.tick_activity();
                assert!(app.activity.is_some());
                let reserved = app.activity_row_height();
                app.set_streaming("send", true);
                app.tick_activity();
                assert!((app.activity_row_height() - reserved).abs() < 0.001, "acknowledgement preserves the reserved band");
            }
        }
    }

    #[test]
    fn queue_snapshots_update_the_activity_and_reserved_space_per_conversation() {
        use neoism_protocol::agent::AgentServerMessage as M;
        let mut app = App::new();
        app.load_fixture("active", "Steering", "[]");
        app.sessions.get_mut("active").unwrap().streaming = true;
        app.tick_activity();
        let base = app.activity_row_height();
        let extra = LINE_H * app.ty.scale();
        let update = |session: &str, count| M::QueueUpdate {
            session_id: session.into(), count, preview: None, started_at: None,
        };

        app.apply_agent(update("active", 1));
        assert!(app.tick_activity().1);
        assert_eq!(app.activity.as_ref().unwrap().queued, 1);
        // (padding + line) + line and padding + 2 * line can round differently in f32.
        // A thousandth of a logical pixel admits that rounding, not a visible spacing change.
        assert!((app.activity_row_height() - (base + extra)).abs() < 0.001, "one queued row reserves one line");
        let revision = app.sessions["active"].structure;
        app.apply_agent(update("active", 1));
        assert!(!app.tick_activity().1);
        assert_eq!(app.sessions["active"].structure, revision);

        app.apply_agent(M::SessionEvent { session_id: "active".into(), kind: "session.queue.updated".into(),
            properties: serde_json::json!({"queue": {"count": 2}, "action": "enqueued"}) });
        app.tick_activity();
        assert_eq!(app.activity.as_ref().unwrap().queued, 2);
        assert!((app.activity_row_height() - (base + extra)).abs() < 0.001, "multiple queued prompts still reserve one line");
        app.apply_agent(update("other", 8));
        assert!(!app.tick_activity().1);
        assert_eq!(app.activity.as_ref().unwrap().queued, 2);

        app.apply_agent(update("active", 0));
        app.tick_activity();
        assert_eq!(app.activity.as_ref().unwrap().queued, 0);
        assert!((app.activity_row_height() - base).abs() < 0.001, "emptying the queue releases its line");
        app.apply_agent(M::SessionIdle { session_id: "active".into() });
        app.tick_activity();
        app.apply_agent(update("active", 1));
        app.tick_activity();
        assert!(app.activity.is_none(), "waiting work must not resurrect a completed turn's loader");
    }

    #[test]
    fn the_timer_counts_the_whole_turn_not_the_time_on_screen() {
        use neoism_protocol::agent::AgentServerMessage as M;
        use std::time::Duration;
        let mut app = App::new();
        app.load_fixture("a", "A", include_str!("../../fixtures/tools-timeline.json"));
        let last = app.sessions.get_mut("a").unwrap().messages.last_mut().unwrap();
        (last.kind, last.tool, last.status) = (HistoryMessageKind::Tool, "task".into(), "running".into());
        app.load_fixture("b", "B", "[]");
        let ago = |secs| Instant::now() - Duration::from_secs(secs);
        let elapsed = |app: &App| app.activity.as_ref().unwrap().turn.elapsed().as_secs();
        for (id, secs) in [("a", 300), ("b", 40)] {
            let session = app.sessions.get_mut(id).unwrap();
            session.streaming = true;
            session.turn_started = Some(ago(secs));
        }
        // Waiting on sub-agents hides the line; the turn's clock is the conversation's.
        app.view_session("a");
        app.sessions.get_mut("a").unwrap().live_from = Some(0);
        app.tick_activity();
        assert!(app.activity.is_none());
        app.sessions.get_mut("a").unwrap().messages.last_mut().unwrap().status = "completed".into();
        app.tick_activity();
        assert_eq!(elapsed(&app), 300, "the wait on sub-agents is part of the turn");
        // Another running conversation shows its own clock, and coming back resumes this one.
        app.view_session("b");
        app.tick_activity();
        assert_eq!(elapsed(&app), 40);
        app.view_session("a");
        app.tick_activity();
        assert_eq!(elapsed(&app), 300);
        // The server's start time wins, and the turn's end clears the clock.
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as u64;
        app.apply_agent(M::QueueUpdate { session_id: "a".into(), count: 0, preview: None, started_at: Some(now - 90_000) });
        app.tick_activity();
        assert_eq!(elapsed(&app), 90);
        app.apply_agent(M::SessionIdle { session_id: "a".into() });
        assert!(app.sessions["a"].turn_started.is_none());
    }

    fn working_turn(reply: &str, reduced: bool, neo: bool) -> App {
        let mut app = App::new();
        app.focused_view = true;
        app.neo_lights.reduced = reduced;
        app.load_fixture("work", "Work", "[]");
        if neo {
            app.sessions.get_mut("work").unwrap().selection.get_or_insert_with(Default::default).agent = "neo".into();
        }
        app.set_streaming("work", true);
        app.sessions.get_mut("work").unwrap().messages = serde_json::from_value(serde_json::json!([
            {"id":"prompt", "role":"User", "kind":"User", "text":"Check this"},
            {"id":"reply", "role":"Assistant", "kind":"Assistant", "text":reply},
            {"id":"read", "role":"Assistant", "kind":"Tool", "tool":"read", "title":"Reading", "text":"", "status":"running"}
        ])).unwrap();
        app.tick_activity();
        app
    }

    #[test]
    fn working_eases_without_a_visible_reply_but_activity_is_immediate() {
        use std::time::Duration;
        let mut app = working_turn("  ", false, false);
        assert_eq!(app.work_ink.get().a, 0.0);
        let activity = app.activity.as_mut().unwrap();
        assert_eq!(activity.opacity.get(), 1.0);
        let reveal = &mut activity.work_reveal;
        let start = reveal.started.unwrap();
        let session = &app.sessions["work"];
        assert!((reveal.opacity(session, start + Duration::from_millis(30)) - 0.15625).abs() < 0.001);
        assert_eq!(reveal.opacity(session, start + Duration::from_millis(120)), 1.0);
        assert!(!app.tick_activity().1, "the fade only changes live ink");
        assert_eq!(app.work_ink.get().a, 1.0);
    }

    #[test]
    fn working_does_not_restart_on_tool_updates() {
        let mut app = working_turn("", false, false);
        let session = app.sessions.get_mut("work").unwrap();
        session.messages[2].status = "completed".into();
        session.turn_started = Some(Instant::now() - std::time::Duration::from_secs(5));
        let mut next = session.messages[2].clone();
        next.id = "next".into();
        next.status = "running".into();
        session.messages.push(next);
        app.activity.as_mut().unwrap().work_reveal.started = Some(Instant::now() - std::time::Duration::from_secs(1));
        app.tick_activity();
        assert_eq!(app.work_ink.get().a, 1.0);
        app.sessions.get_mut("work").unwrap().messages[3].status = "completed".into();
        app.tick_activity();
        assert_eq!(app.work_ink.get().a, 1.0);
    }

    #[test]
    fn visible_reply_reduced_motion_and_neo_skip_working_reveal() {
        for (reply, reduced, neo) in [("Checking", false, false), ("", true, false), ("", false, true)] {
            let app = working_turn(reply, reduced, neo);
            assert_eq!(app.work_ink.get().a, 1.0);
            assert_eq!(app.activity.as_ref().unwrap().opacity.get(), 1.0);
            if neo { assert!(app.neo_typing()); }
        }
    }

    #[test]
    fn live_status_tracks_the_operation_and_returns_to_crafting() {
        let mut app = App::new();
        app.focused_view = false;
        app.load_fixture("work", "Work", "[]");
        app.set_streaming("work", true);
        assert_eq!(app.activity_state("work"), Some(State::Generating));
        for tool in ["read", "grep", "bash", "apply_patch", "custom_tool"] {
            let message = serde_json::from_value(serde_json::json!({
                "id": "operation", "role": "Assistant", "kind": "Tool", "tool": tool,
                "title": "Checking behavior", "text": "", "status": "running"
            })).unwrap();
            app.sessions.get_mut("work").unwrap().messages = vec![message];
            app.tick_activity();
            assert_eq!(app.activity.as_ref().unwrap().state, State::Working);
            app.sessions.get_mut("work").unwrap().messages[0].status = "completed".into();
            assert_eq!(app.activity_state("work"), Some(State::Generating));
        }
        app.sessions.get_mut("work").unwrap().messages[0].kind = HistoryMessageKind::Reasoning;
        assert_eq!(app.activity_state("work"), Some(State::Thinking));
    }

    #[test]
    fn labels_and_elapsed() {
        assert_eq!(State::Generating.label(), "Crafting");
        assert_eq!(State::Thinking.label(), "Pondering");
        assert_eq!(State::Working.label(), "Tinkering");
        assert_eq!(format_elapsed(4.24), "4.2s");
        assert_eq!(format_elapsed(61.0), "1m 1s");
    }
}
