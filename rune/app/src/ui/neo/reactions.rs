//! Studio motion captures: 10 x 6 transparent frames per sheet at 25 Hz.
use super::{COLORS, Look};
use crate::{agent::activity::State, app::App};
use rune::{El, Live, Pixels, el};
use std::sync::mpsc::{Receiver, TryRecvError};

#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub(super) enum Cue {
    #[default]
    Idle, Thinking, Wink, Wide, Alert, Notification, Exclamation, Sleep,
    Egg, Hexagon, Play, Orbit, Swirl, Burst, Comet,
}
use Cue::*;

const CLIPS: [&[u8]; 15] = [
    include_bytes!("clip-0.png"), include_bytes!("clip-1.png"), include_bytes!("clip-2.png"),
    include_bytes!("clip-3.png"), include_bytes!("clip-4.png"), include_bytes!("clip-5.png"),
    include_bytes!("clip-6.png"), include_bytes!("clip-7.png"), include_bytes!("clip-8.png"),
    include_bytes!("clip-9.png"), include_bytes!("clip-10.png"), include_bytes!("clip-11.png"),
    include_bytes!("clip-12.png"), include_bytes!("clip-13.png"), include_bytes!("clip-14.png"),
];

pub(super) fn cue(app: &App) -> Cue {
    if app.has_prompt() { return Notification; }
    let Some(a) = &app.activity else { return Idle; };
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
    morph: f32,
    shrink: Live<f32>,
    pub(super) eyes: Live<f32>,
    dots: [(Live<f32>, Live<f32>); 2],
    pixels: Pixels,
    base: Live<f32>,
    effect: Live<f32>,
    requested: Cue,
    current: Cue,
    returning: bool,
    pending: Option<Receiver<Vec<u8>>>,
    sheet: Vec<u8>,
    last: Option<f64>,
    age: f32,
    idle: f32,
    frame: Option<usize>,
    color: usize,
    pub(crate) demo: bool,
}

impl Default for Player {
    fn default() -> Self {
        Self { morph: 0.0, shrink: Live::new(1.0), eyes: Live::new(1.0),
            dots: std::array::from_fn(|_| (Live::new(0.01), Live::new(0.0))),
            pixels: Pixels::new(), base: Live::new(1.0), effect: Live::new(0.0),
            current: Idle, requested: Idle, returning: false, pending: None, sheet: Vec::new(), last: None,
            age: 0.0, idle: 0.0, frame: None, color: 0, demo: false }
    }
}

impl Player {
    pub(super) fn wake(&mut self) { self.idle = 0.0; }

    fn start(&mut self, cue: Cue, color: usize) {
        self.current = cue;
        self.returning = false;
        self.color = color;
        self.frame = None;
        self.age = 0.0;
        self.sheet.clear();
        self.base.set(1.0);
        self.effect.set(0.0);
        let (tx, rx) = std::sync::mpsc::channel();
        self.pending = Some(rx);
        // Decode off the UI thread. Only the current animation is retained.
        let _ = std::thread::Builder::new().name("neo-reaction".into()).spawn(move || {
            let Ok(image) = image::load_from_memory(CLIPS[cue as usize]) else { return; };
            let mut rgba = image.into_rgba8().into_raw();
            if color != 0 {
                let [_,r,g,b] = COLORS[color].1.to_be_bytes();
                for px in rgba.chunks_exact_mut(4) {
                    if px[3] != 0 && px[0] > 100 && px[0].abs_diff(px[2]) < 25 {
                        let light = px[0] as i16 - 244;
                        for (v, tint) in px.iter_mut().zip([r,g,b]) { *v = (tint as i16 + light).clamp(0,255) as u8; }
                    }
                }
            }
            let _ = tx.send(rgba);
        });
    }

    pub(super) fn tick(&mut self, clock: f64, cue: Cue, speed: f32, look: Look) {
        let dt = self.last.replace(clock).map_or(0.0, |t| (clock-t).clamp(0.0,0.1) as f32);
        let demo_cue = if self.demo {
            let cues = [Idle,Thinking,Wink,Wide,Alert,Notification,Exclamation,Sleep,Egg,Hexagon,Play,Orbit,Swirl,Burst,Comet];
            Some(cues[(clock / 2.65) as usize % cues.len()])
        } else { None };
        let thinking = demo_cue.map_or(cue == Thinking, |c| c == Thinking && clock.rem_euclid(2.65) < 2.34);
        if let Some(frame) = self.frame {
            let interrupted = demo_cue.map_or(cue != self.requested || self.current == Sleep && self.idle < 60.0, |next| next != self.current);
            if !self.sheet.is_empty() && (self.returning || interrupted) {
                // Rewind from the displayed frame, not from the beginning of a new clip.
                self.returning = true;
                self.age = (self.age - dt * speed * (self.age * 12.0).max(1.0)).max(0.0);
                let back = ((self.age * 25.0) as usize).min(frame);
                if back > 0 {
                    self.show_frame(back);
                    return;
                }
                self.finish();
            }
        }
        if thinking || self.morph > 0.0 {
            self.pending = None;
            self.sheet.clear();
            self.effect.set(0.0);
            self.idle = 0.0;
            self.current = Thinking;
            self.requested = Thinking;
            // Reverse from the current pose even if reasoning ends during the contraction.
            self.morph = (self.morph + dt * speed * if thinking { 4.8 } else { -3.9 }).clamp(0.0,1.0);
            let t = self.morph;
            let body = (1.0-t).powi(2);
            self.eyes.set((1.0-2.5*t).max(0.0));
            let spread = ((t-0.13)*1.5).clamp(0.0,1.0);
            let phase = (clock * speed as f64 * 6.5).rem_euclid(std::f64::consts::TAU) as f32;
            let wave = |i:f32| (phase-i*1.7).cos()*0.5+0.5;
            let middle = 0.18*(0.82+0.2*wave(1.0));
            self.shrink.set(middle + (1.0-middle)*body);
            self.base.set(1.0-0.43*(1.0-wave(1.0))*spread);
            for (i,(scale,alpha)) in self.dots.iter().enumerate() {
                let beat = wave(i as f32*2.0);
                scale.set(((0.82+0.2*beat)*spread).max(0.01));
                alpha.set(spread*(0.57+0.43*beat));
            }
            return;
        }
        let previous = self.requested;
        self.requested = cue;
        let before = self.idle;
        self.idle = if cue == Idle { before+dt } else { 0.0 };
        let transition = if let Some(next) = demo_cue {
            (next != Thinking && next != self.current).then_some(next)
        } else if previous != cue || self.color != look.color && self.pending.is_some() {
            Some(match (previous,cue) {
                (Orbit | Comet, Idle) => Burst,
                (Notification | Alert | Exclamation, Idle) => Wide,
                (_, Idle) if look.blink => Wink,
                (_, Idle) => Idle,
                (Idle, Play) => Egg,
                _ => cue,
            })
        } else if before < 60.0 && self.idle >= 60.0 { Some(Sleep) }
        else if self.current == Sleep && self.idle < 60.0 { Some(Wide) }
        else if self.current == Egg && self.age >= 2.4 && cue == Play { Some(Play) }
        else { None };
        if let Some(next) = transition { self.start(next,look.color); }
        if let Some(rx) = &self.pending {
            match rx.try_recv() {
                Ok(bytes) => self.sheet = bytes,
                Err(TryRecvError::Empty) => return,
                Err(TryRecvError::Disconnected) => (),
            }
            self.pending = None;
        }
        if self.sheet.is_empty() { return; }
        self.age += dt*speed;
        if self.age >= 2.4 {
            self.finish();
            return;
        }
        // Sleep and Orbit are sustained poses. Their last frames do not morph back.
        let frame = if matches!(self.current, Sleep | Orbit) && self.age > 2.0 {
            ((2.4-self.age)*125.0) as usize
        } else { (self.age*25.0) as usize };
        self.show_frame(frame.min(59));
    }

    fn finish(&mut self) {
        self.effect.set(0.0);
        self.base.set(1.0);
        self.frame = None;
        self.returning = false;
        self.sheet = Vec::new();
    }

    fn show_frame(&mut self, frame: usize) {
        if self.frame != Some(frame) {
            self.frame = Some(frame);
            let mut tile = Vec::with_capacity(128*128*4);
            for y in 0..128 {
                let start = ((frame/10*128+y)*1280 + frame%10*128)*4;
                tile.extend_from_slice(&self.sheet[start..start+512]);
            }
            self.pixels.set(128,128,tile);
        }
        // Exactly one silhouette is visible. The frames contain the deformation.
        self.base.set(0.0);
        self.effect.set(1.0);
    }

    pub(super) fn view(&self, face: El, size: f32, look: Look) -> El {
        let side = size * 1.48;
        let inset = (size-side)*0.5;
        let mut view = el().w(size).h(size);
        for (i,(scale,alpha)) in self.dots.iter().enumerate() {
            view = view.child(el().absolute(size*(0.15+i as f32*0.52),size*0.41)
                .w(size*0.18).h(size*0.18).radius(size*0.09).fill(crate::ui::theme::rgb(COLORS[look.color].1))
                .live_scale(scale).live_opacity(alpha));
        }
        view.child(el().w(size).h(size).live_scale(&self.shrink).child(face.live_opacity(&self.base)))
            .child(el().absolute(inset,inset).w(side).h(side).pixels(&self.pixels).live_opacity(&self.effect))
    }
}