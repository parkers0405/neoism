//! Reactions transform the live portrait, never a second, baked-in character.
use super::Look;
use crate::{agent::activity::State, app::App};
use rune::{El, Live, el};
use std::f32::consts::{PI, TAU};

#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub(super) enum Cue {
    #[default]
    Idle, Thinking, Wink, Wide, Alert, Notification, Exclamation, Sleep,
    Egg, Hexagon, Play, Orbit, Swirl, Burst, Comet,
}
use Cue::*;

pub(super) fn cue(app: &App) -> Cue {
    if app.has_prompt() { return Notification; }
    let Some(a) = &app.activity else {
        return if app.active_session().and_then(|id| app.sessions.get(&id)).is_some_and(|s| s.streaming) { Play } else { Idle };
    };
    if a.retry_warning.is_some() { return Alert; }
    if a.queued > 0 { return Exclamation; }
    match a.state {
        State::Thinking => Thinking,
        State::Compacting => Swirl,
        State::Working => Hexagon,
        State::WaitingSubagents | State::Background => Orbit,
        State::Generating if a.background > 0 => Comet,
        State::Generating => Play,
    }
}

pub(crate) struct Player {
    scale: Live<f32>,
    offset: Live<[f32; 2]>,
    requested: Cue,
    current: Cue,
    age: f32,
    idle: f32,
    last: Option<f64>,
    pub(crate) demo: bool,
}

impl Default for Player {
    fn default() -> Self {
        Self { scale: Live::new(1.0), offset: Live::new([0.0; 2]), requested: Idle,
            current: Idle, age: 0.0, idle: 0.0, last: None, demo: false }
    }
}

impl Player {
    pub(super) fn wake(&mut self) { self.idle = 0.0; }

    pub(super) fn tick(&mut self, clock: f64, cue: Cue, speed: f32, look: Look) {
        let dt = (clock - self.last.replace(clock).unwrap_or(clock)).clamp(0.0, 0.08) as f32;
        self.idle = if cue == Idle { self.idle + dt } else { 0.0 };
        self.age += dt * speed;
        if self.demo {
            let cues = [Idle,Thinking,Wink,Wide,Alert,Notification,Exclamation,Sleep,Egg,Hexagon,Play,Orbit,Swirl,Burst,Comet];
            self.current = cues[(clock / 2.65) as usize % cues.len()];
            self.age = clock.rem_euclid(2.65) as f32;
        } else if cue != self.requested || (self.current == Sleep && self.idle < 60.0) {
            self.current = match (self.requested, cue) {
                (Orbit | Comet, Idle) => Burst,
                (Notification | Alert | Exclamation | Idle, Idle) => Wide,
                (_, Idle) if look.blink => Wink,
                (Idle, Play) => Egg,
                _ => cue,
            };
            self.requested = cue;
            self.age = 0.0;
        } else if self.age >= 2.4 {
            self.age -= 2.4;
            self.current = match cue {
                Play => match self.current { Play => Comet, Comet => Swirl, _ => Play },
                Hexagon if self.current == Hexagon => Swirl,
                Orbit if self.current == Orbit => Comet,
                Idle if self.idle >= 60.0 => Sleep,
                _ => cue,
            };
        }

        // Ease each gesture back to neutral before the next cycle. Keep the
        // baseline fixed or lift it so the composer never covers a downstroke.
        let t = (self.age / 2.4).min(1.0);
        let u = TAU * t;
        let ease = (PI * t).sin().powi(2);
        let beat = (2.0 * u).sin();
        let (x, lift, zoom) = match self.current {
            Idle => (0.0, 0.0, 0.0),
            Thinking => (1.7 * u.sin(), 1.0 + u.cos(), -0.12),
            Wink => (1.0, 1.6, 0.03),
            Wide => (0.0, 1.4, 0.09),
            Alert => (2.1 * (5.0 * u).sin(), 0.5, 0.02),
            Notification | Exclamation => (0.0, 4.0 * beat.abs(), 0.06 * beat),
            Sleep => (0.0, 0.0, -0.1),
            Egg => (beat, 2.5 * beat.abs(), -0.09 * beat),
            Hexagon => (1.8 * beat, 2.0 * (3.0 * u).sin().abs(), -0.04),
            Play => (1.5 * u.sin(), 1.5 * (1.0 - u.cos()), 0.05 * beat),
            Orbit => (2.5 * beat, 2.0 * (1.0 - (2.0 * u).cos()), -0.05),
            Swirl => (2.5 * beat, 1.5 * (1.0 + u.sin()), 0.07 * u.cos()),
            Burst => (0.0, 4.0, 0.1),
            Comet => (2.8 * u.cos(), 3.0 * u.sin().abs(), 0.04),
        };
        self.offset.set([x * ease, -lift * ease]);
        self.scale.set(1.0 + zoom * ease);
    }

    pub(super) fn view(&self, face: El, size: f32) -> El {
        el().w(size).h(size).live_offset(&self.offset).live_scale(&self.scale).child(face)
    }
}