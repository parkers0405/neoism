//! Live recording surface. One small texture updates without relaying audio to the daemon
//! or rebuilding the transcript for every microphone sample.
use crate::app::App;
use crate::mobile_dictation::{Action, finish};
use crate::ui::{feather, theme::rgb};
use rune::{Color, El, LiveText, Pixels, TextStyle, el, row, text};

pub(crate) struct Scope {
    pixels: Pixels,
    time: LiveText,
    second: u32,
    level: f32,
    dark: bool,
}

impl Scope {
    pub fn new(dark: bool) -> Self {
        let mut scope = Self { pixels: Pixels::new(), time: LiveText::new("0:00"), second: 0, level: 0.0, dark: !dark };
        scope.update(0.0, 0.0, dark);
        scope
    }

    pub fn update(&mut self, elapsed: f32, level: f32, dark: bool) {
        let seconds = elapsed as u32;
        if self.second != seconds {
            self.time.set(format!("{}:{:02}", seconds / 60, seconds % 60));
            self.second = seconds;
        }
        let level = level.max(self.level * 0.86);
        if level < 0.015 && self.level == 0.0 && dark == self.dark { return; }
        self.dark = dark;
        self.level = if level < 0.015 { 0.0 } else { level };
        const W: usize = 360;
        const H: usize = 84;
        let mut pixels = vec![0; W * H * 4];
        let t = elapsed * 4.0;
        for x in (3..W).step_by(6) {
            let u = x as f32 / W as f32;
            let taper = (u * std::f32::consts::PI).sin();
            let amp = self.level * taper * 5.6;
            let a = amp * (0.72 * (u * 20.0 - t).sin() + 0.42 * (u * 36.0 + t).cos());
            let b = amp * (0.64 * (u * 22.0 + t * 0.8).sin() - 0.4 * (u * 12.0 - t).cos());
            for y in (6..H).step_by(6) {
                let v = (y as f32 - 42.0) / 6.0;
                let distance = (v - a).abs().min((v - b).abs());
                let glow = (-distance * 0.86).exp();
                let strength = (0.16 + 0.84 * taper.sqrt()) * (0.05 + 0.95 * glow);
                let ink = if dark { [255, (183.0 + 66.0 * glow) as u8, (125.0 + 107.0 * glow) as u8] }
                    else { [95, (53.0 + 25.0 * glow) as u8, 35] };
                for dy in 0..6 {
                    for dx in 0..6 {
                        let radius = (dx as f32 - 2.5).hypot(dy as f32 - 2.5);
                        let alpha = strength * (2.1 + glow - radius).clamp(0.0, 1.0);
                        let i = ((y + dy - 3) * W + x + dx - 3) * 4;
                        pixels[i..i + 4].copy_from_slice(&[ink[0], ink[1], ink[2], (255.0 * alpha) as u8]);
                    }
                }
            }
        }
        self.pixels.set(W as u32, H as u32, pixels);
    }

    pub fn view(&self, app: &App, finishing: Option<Action>) -> El {
        let p = app.pal;
        let button = |name: &'static str, label: &'static str, action, child| {
            let tap = el().key(name).label(label).role("button").w(44.0).h(44.0).center().radius(22.0).child(child);
            if finishing.is_none() || action == Action::Cancel {
                tap.on_press(move |a: &mut App| finish(a, action))
            } else { tap.opacity(0.55) }
        };
        let disc = |ink| el().w(36.0).h(36.0).radius(18.0).center().fill(ink);
        row().key("dictation-bar").w_full().h(58.0).px(7.0).center_y().radius(29.0)
            .backdrop_blur(10.0).fill(rgb(p.bg).mix(rgb(p.surface), 0.6).alpha(0.94))
            .border(1.0, rgb(p.fg).alpha(0.16)).shadow(3.0, 14.0, Color::BLACK.alpha(0.14))
            .child(button("dictation-cancel", "Cancel dictation", Action::Cancel,
                feather::view(app, feather::Icon::Close, 19.0, p.fg)))
            .child(el().w(7.0).h(7.0).radius(3.5).fill(rgb(0xff554e)))
            .child(text("0:00").live_text(&self.time).font(TextStyle::new(13.0, 550.0).mono()).color(rgb(p.fg)).ml(6.0))
            .child(if finishing.is_some() {
                el().grow(1.0).min_w(0.0).center().child(text("Finishing…").font(app.ty.sans(13.0, 500.0)).color(rgb(p.dim)).truncate())
            } else {
                el().key("dictation-scope").w(0.0).min_w(0.0).grow(1.0).mx(5.0).h(42.0).pixels(&self.pixels)
            })
            .child(button("dictation-stop", "Stop and keep in draft", Action::Stop,
                disc(rgb(p.fg).alpha(0.13)).child(el().w(12.0).h(12.0).radius(3.0).fill(rgb(p.fg)))))
            .child(button("dictation-send", "Finish and send message", Action::Send,
                disc(rgb(p.fg)).child(feather::view(app, feather::Icon::ArrowUp, 22.0, p.bg))))
    }
}