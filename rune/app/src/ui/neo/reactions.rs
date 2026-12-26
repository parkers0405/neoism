//! Reactions transform the live portrait, never a second, baked-in character.
use super::Look;
use crate::{agent::activity::State, app::App};
use rune::{El, Live, el};
use std::f32::consts::{PI, TAU};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub(super) enum Cue {
    #[default]
    Idle, Thinking, Wink, Wide, Alert, Notification, Exclamation, Sleep,
    Egg, Hexagon, Play, Orbit, Swirl, Burst, Comet,
}
use Cue::*;

// Lives with the host's root session, not the shared blink/gaze clock. A burst
// counts completed presses on the portrait only, never the surrounding row.
pub(crate) struct Greeting {
    start: Option<f64>,
    pokes: u8,
    variant: u8,
    header: bool,
    wink: bool,
    cue: Cue,
    offset: Live<[f32;2]>,
    scale: Live<f32>,
    rise: Live<[f32;2]>,
    ink: Live<f32>,
}

impl Default for Greeting {
    fn default() -> Self {
        Self { start: None, pokes: 0, variant: 0, header: false, wink: false, cue: Idle,
            offset: Live::new([0.;2]), scale: Live::new(1.), rise: Live::new([0.;2]), ink: Live::new(0.) }
    }
}

impl Greeting {
    pub(crate) fn press(&mut self, now: f64, poke: bool, header: bool) {
        let recent = self.start.is_some_and(|t| (0.0..=0.48).contains(&(now-t)));
        self.pokes = if !poke { 0 } else if recent { self.pokes.saturating_add(1) } else { 1 };
        self.variant = self.variant.wrapping_add(1);
        self.start = Some(now);
        self.header = header;
        self.wink = false;
        self.cue = match self.pokes {
            0..=2 => [Wide,Wink,Burst][self.variant as usize % 3],
            3 => Thinking,
            _ => Alert,
        };
        self.offset.set([0.;2]);
        self.scale.set(1.);
        self.ink.set(0.);
    }

    pub(super) fn finished_reply(&mut self, now: f64) {
        if self.start.is_some() { return; }
        self.header = true;
        self.start = Some(now);
        self.cue = Play;
    }

    // Only phase changes rebuild the view. The gesture and caption are live bindings.
    pub(crate) fn tick(&mut self, now: f64, look: Look, reduced: bool) -> (bool,bool) {
        let Some(start) = self.start else { return (false,false); };
        let age = (now-start).max(0.) as f32 * [0.68,1.,1.45][look.speed];
        let angry = self.pokes >= 4;
        let duration = if angry { 1.36 } else if self.pokes == 3 { 0.78 } else { 0.62 };
        if reduced || age >= duration {
            self.start = None;
            self.cue = Idle;
            self.wink = false;
            self.pokes = 0;
            return (false,true);
        }
        let previous = (self.cue,self.wink);
        self.wink = self.cue == Wink && look.blink && look.clay.is_none() && (0.08..0.29).contains(&age);
        if angry && age > 0.83 { self.cue = Thinking; }
        let t = (age/duration).min(1.);
        let pop = (PI*t.sqrt()).sin().powi(2);
        let (x,y,zoom) = match self.cue {
            Alert => (2.3*(TAU*6.*age).sin(), -3., 0.13),
            Thinking => (-2., 0., -0.05),
            Wink => (1.6, -4., 0.07),
            Burst => (0., -5.*(TAU*t).sin().abs(), 0.11),
            Play => (0., -1.5, 0.035),
            _ => (-1.5, -2.5, 0.15),
        };
        self.offset.set([x*pop,y*pop]);
        self.scale.set(1.+zoom*pop);
        if self.cue == Alert {
            self.rise.set([age*6.,-age*17.]);
            self.ink.set((age*15.).min(1.).min((0.82-age)*6.).max(0.));
        }
        (true,previous != (self.cue,self.wink) || (self.cue == Play && now == start))
    }

    pub(super) fn view(&self, app: &App, size: f32, header: bool) -> Option<El> {
        if self.header != header || self.cue == Idle || app.neo_lights.reduced { return None; }
        let mut look = super::picker_look(app.neo_lights.look);
        // Temporary preset only. Do not edit the saved look or broadcast to replies.
        look.face = match self.cue {
            Alert => 6,       // Angry
            Thinking => 9,    // Suspicious
            Wide => 11,       // Curious
            Burst => 3,       // Excited
            Wink if self.wink => 0,
            _ => 4,           // Happy
        };
        let face = super::placed_with_wink(app,size,look,header.then_some("neo-avatar"),self.wink);
        Some(el().key("neo-greeting").w(size).h(size).instant_changes().transition(rune::Transition::none())
            .live_offset(&self.offset).live_scale(&self.scale).child(face))
    }

    pub(crate) fn caption(&self, app: &App) -> Option<El> {
        if self.cue != Alert || self.header || app.neo_lights.reduced { return None; }
        let swear = ["#@!", "F*&#", "%!@#"][self.variant as usize % 3];
        Some(rune::text(swear).key("neo-grumble").absolute(0.,18.*app.ty.scale()).transition(rune::Transition::none())
            .font(app.ty.sans(14.,800.)).color(crate::ui::theme::rgb(0xff4848))
            .live_offset(&self.rise).live_opacity(&self.ink))
    }
}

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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn neo_greeting_burst_is_deliberate_local_and_temporary() {
        let mut a = Greeting::default();
        let mut b = Greeting::default();
        let look = Look::default();
        for i in 0..8 {
            a.press(i as f64*0.1,false,false);
            assert!(matches!(a.cue,Wide|Wink|Burst));
        }
        a.press(1.,true,false);
        a.tick(1.17,look,false);
        assert_eq!(a.pokes,1);
        a.press(1.2,true,false);
        a.press(1.4,true,false);
        assert_eq!(a.cue,Thinking);
        b.press(1.45,true,false);
        b.tick(1.6,look,false);
        assert!(b.wink);
        b.tick(1.65,Look { blink: false, ..look },false);
        assert!(!b.wink);
        a.press(1.6,true,false);
        a.finished_reply(1.65);
        a.tick(1.8,look,false);
        assert_eq!(a.cue,Alert);
        assert!(a.ink.get()>0.9);
        a.tick(2.55,look,false);
        assert_eq!(a.cue,Thinking);
        assert_eq!(a.tick(3.,look,false),(false,true));
        assert_eq!(a.cue,Idle);
        a.press(4.,true,false);
        assert!(matches!(a.cue,Wide|Wink|Burst));
        assert_eq!(a.tick(4.1,look,true),(false,true));
        assert_eq!(a.tick(4.2,look,false),(false,false));
    }
}