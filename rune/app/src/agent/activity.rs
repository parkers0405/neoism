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
