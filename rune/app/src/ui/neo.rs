//! Cached vector and clay layers; the frame clock only changes live transforms.
mod clay;
#[cfg(test)]
pub(crate) use clay::PLATE_COST;
pub(crate) use clay::CLAY;
mod presets;
mod profile;
pub(crate) use profile::Profile;
mod reactions;
mod ministers;
pub(crate) use ministers::chat_portrait;
pub(crate) use reactions::Greeting;
use crate::app::App;
use rune::{El, Live, el};
use std::{cell::{Cell, RefCell}, collections::HashMap, rc::{Rc, Weak}};

pub(crate) const SHAPES: [&str; Look::SHAPE_COUNT] = ["Circle", "Pebble", "Squircle", "Capsule", "Triangle", "Hexagon", "Cloud", "Droplet"];
pub(crate) const FACES: [&str; 16] = ["Neutral", "Attentive", "Surprised", "Excited", "Happy", "Laughing", "Angry", "Sad", "Scared", "Suspicious", "Confused", "Curious", "Proud", "Shy", "Unimpressed", "Sleepy"];
pub(crate) const COLORS: [(&str, u32); 8] = [("Cream",0xf4f1eb),("Butter",0xffdd79),("Peach",0xffa576),("Rose",0xffa6c4),("Lilac",0xbca4ff),("Sky",0x86c6ff),("Mint",0x7ee3c1),("Lime",0xbbe879)];
pub(crate) const SPEEDS: [&str; 3] = ["Slow", "Normal", "Fast"];
fn speed(look: Look) -> f32 { [0.68, 1.0, 1.45][look.speed] }

pub(crate) use neoism_protocol::agent::NeoLook as Look;
use neoism_protocol::agent::NeoAvatar;

fn checked(mut avatar: NeoAvatar) -> NeoAvatar {
    if avatar.look.dough_color >= COLORS.len() { avatar.look.dough_color = 0; }
    avatar.look.clay = avatar.look.clay.filter(|&i| Look::valid_clay(i));
    let s = avatar.look;
    if s.shape >= SHAPES.len() || s.face >= FACES.len() || s.color >= COLORS.len() || s.speed >= SPEEDS.len() {
        avatar.look = Look::default();
    }
    if avatar.name.trim().is_empty() || avatar.name.chars().any(char::is_control) { avatar.name = "Neo".into(); }
    avatar
}

impl Lights {
    pub(crate) fn set_paired(&mut self, avatar: Option<NeoAvatar>) -> Option<NeoAvatar> {
        let previous = self.local.take().map(|local| {
            let old = NeoAvatar { name: std::mem::replace(&mut self.name, local.name), look: self.look };
            self.look = local.look;
            old
        });
        if let Some(avatar) = avatar {
            let avatar = checked(avatar);
            self.local = Some(NeoAvatar { name: std::mem::replace(&mut self.name, avatar.name), look: self.look });
            self.look = avatar.look;
        }
        previous
    }

    pub(crate) fn follows_host(&self) -> bool { self.local.is_some() }

    pub(crate) fn avatar(&self) -> NeoAvatar {
        NeoAvatar { name: self.name.clone(), look: self.look }
    }

    pub(crate) fn set_local(&mut self, avatar: NeoAvatar) {
        let avatar = checked(avatar);
        if self.local.is_some() { self.local = Some(avatar); }
        else { self.name = avatar.name; self.look = avatar.look; }
    }
}

struct Pose {
    rect: Live<[f32; 4]>,
    visible: Cell<bool>,
    tracking: Cell<[f32; 2]>,
    jaw: Live<[f32; 2]>,
    pupils: [Live<[f32; 2]>; 2],
    body: Live<[f32; 2]>,
    scale: Live<f32>,
    eyes: Live<[f32; 2]>,
}

impl Default for Pose {
    fn default() -> Self {
        Self { rect: Live::new([0.;4]), visible: Cell::new(true), tracking: Cell::default(), jaw: Live::new([0.0; 2]), pupils: std::array::from_fn(|_| Live::new([0.0; 2])), body: Live::new([0.0; 2]), scale: Live::new(1.0), eyes: Live::new([0.0; 2]) }
    }
}

pub(crate) struct Sent {
    pub id: String,
    start: Option<f64>,
    pub offset: Live<[f32; 2]>,
    pub opacity: Live<f32>,
}

impl Sent {
    fn finish(slot: &mut Option<Self>) {
        if let Some(old) = slot.take() {
            old.offset.set([0.0, 0.0]);
            old.opacity.set(1.0);
        }
    }

    fn begin(slot: &mut Option<Self>, id: &str, reduced: bool) {
        Self::finish(slot);
        if !reduced && !crate::glass_cursor::reduce_motion() {
            *slot = Some(Self { id: id.into(), start: None, offset: Live::new([0.0, 9.0]), opacity: Live::new(0.62) });
        }
    }

    fn tick(slot: &mut Option<Self>, clock: f64, reduced: bool) {
        let Some(sent) = slot else { return };
        let elapsed = clock - *sent.start.get_or_insert(clock);
        let left = if elapsed < 0.0 || reduced || crate::glass_cursor::reduce_motion() { 0.0 }
            else { (1.0 - elapsed as f32 / 0.15).clamp(0.0, 1.0).powi(3) };
        sent.offset.set([0.0, left * 9.0]);
        sent.opacity.set(1.0 - left * 0.38);
        if left == 0.0 { *slot = None; }
    }
}

impl Lights {
    pub(crate) fn finish_send(&mut self) { Sent::finish(&mut self.sent); }
    pub(crate) fn finish_queue_entry(&mut self) { Sent::finish(&mut self.queued); }

    pub(crate) fn direct_send(&mut self, id: &str) {
        Sent::begin(&mut self.sent, id, self.reduced);
    }

    pub(crate) fn queue_entry(&mut self, session: &str, entering: bool) {
        if entering {
            Sent::begin(&mut self.queued, session, self.reduced);
        } else if self.queued.as_ref().is_some_and(|q| q.id == session) {
            self.finish_queue_entry();
        }
    }
}

pub(crate) struct Lights {
    pub(crate) sent: Option<Sent>,
    pub(crate) queued: Option<Sent>,
    local: Option<NeoAvatar>,
    pub(crate) player: reactions::Player,
    pub name: String,
    pub rename: Option<rune::TextEdit>,
    pub colour_edit: Option<rune::TextEdit>,
    pub customizing: Option<&'static str>,
    pub look: Look,
    pub open: bool,
    motion: Motion,
    ministers: ministers::Cast,
    pub reduced: bool,
    dots: [Live<[f32; 2]>; 3],
    morph: Morph,
    pub(crate) arriving: Option<String>,
    pointer: Option<[f32; 2]>,
}

struct Motion {
    last: Option<f64>,
    elapsed: f32,
    working: bool,
    did_work: bool,
    attention: bool,
    poses: RefCell<HashMap<String, Weak<Pose>>>,
    focus: f32,
    lids: [[Live<f32>; 8]; 2],
}

impl Default for Motion {
    fn default() -> Self {
        Self { last: None, elapsed: 0.0, working: false, did_work: false, attention: false,
            poses: RefCell::default(), focus: 0.0,
            lids: std::array::from_fn(|_| std::array::from_fn(|i| Live::new(if i==6 {1.0} else {0.0}))) }
    }
}

impl Default for Lights {
    fn default() -> Self {
        let path = crate::config::dir().join("neo-avatar.json");
        let NeoAvatar { name, look } = checked(neoism_protocol::agent::read_neo_avatar(&path).unwrap_or_default());
        Self { look, name, local: None, rename: None, colour_edit: None, customizing: None, open: false, sent: None, queued: None,
            player: reactions::Player::default(),
            motion: Motion::default(), ministers: Default::default(),
            reduced: std::env::var("NEOISM_REDUCED_MOTION").as_deref() == Ok("1") || crate::glass_cursor::reduce_motion(),
            morph: Morph::new(), arriving: None,
            dots: std::array::from_fn(|_| Live::new([0.0; 2])), pointer: None }
    }
}

impl App {
    pub(crate) fn tick_neo_lights(&mut self, clock: f64, busy: bool) -> bool {
        let reduced = self.neo_lights.reduced;
        Sent::tick(&mut self.neo_lights.sent, clock, reduced);
        Sent::tick(&mut self.neo_lights.queued, clock, reduced);
        if self.neo_lights.reduced { return false; }
        let attention = self.has_prompt() || self.activity.as_ref().is_some_and(|a| a.retry_warning.is_some());
        let background = self.activity.as_ref().is_some_and(|a| a.background > 0);
        let cue = reactions::cue(self);
        let working = self.neo_lights.motion.working;
        let reply = if working && !busy {
            self.active_session().and_then(|id| self.sessions.get(&id)).and_then(|s| s.messages.last())
                .filter(|m| m.kind == neoism_protocol::agent::HistoryMessageKind::Assistant).map(|m| m.id.clone())
        } else { None };
        let l = &mut self.neo_lights;
        let speed = speed(l.look);
        l.player.tick(clock, cue, speed, l.look);
        let dt = l.motion.tick(clock, l.look, l.pointer, busy, attention, background);
        if busy && !working {
            // Old memoized replies keep their own settled bindings.
            l.morph.set(0.0);
            l.morph = Morph::new();
            // Start the pending indicator at full ink. Morph back on the reply.
            l.morph.set(1.0);
            l.arriving = None;
        } else if working && !busy {
            if l.motion.did_work && reply.is_some() { self.neo.greeting.finished_reply(clock); }
            l.arriving = reply;
        }
        let target = if busy { 1.0 } else { 0.0 };
        let step = dt.clamp(0.0, 0.08) * speed / 0.32;
        let progress = l.morph.progress;
        l.morph.set(progress + (target - progress).clamp(-step, step));
        // Keep the wave continuous across the avatar clock's 120s wrap and tool changes.
        // A clipped half-wave left all three dots stationary between crests.
        let phase = clock * f64::from(speed) * 5.7;
        for (i, dot) in l.dots.iter().enumerate() {
            let wave = (phase - i as f64 * 0.85).sin() as f32;
            dot.set([0.0, -1.5 * (1.0 + wave)]);
        }
        true
    }

    pub(crate) fn neo_pointer(&mut self, x: f32, y: f32) {
        self.neo_lights.pointer = Some([x,y]);
        if self.is_neo() { self.neo_lights.player.wake(); }
        self.neo_lights.ministers.wake();
    }
}

impl Motion {
    fn tick(&mut self, clock: f64, look: Look, pointer: Option<[f32;2]>, busy: bool, attention: bool, background: bool) -> f32 {
        let l = self;
        let dt = (clock - l.last.replace(clock).unwrap_or(clock)) as f32;
        let speed = speed(look);
        if dt > 0.5 || dt < 0.0 || busy != l.working || attention != l.attention {
            l.did_work = l.working && !busy && !attention && (0.0..=0.5).contains(&dt);
            l.elapsed = if dt > 0.5 || dt < 0.0 { 2.0 } else { 0.0 };
        }
        l.working = busy;
        l.attention = attention;
        l.elapsed += dt.clamp(0.0,0.08)*speed;
        let age = l.elapsed;
        let t = (clock * speed as f64).rem_euclid(120.0) as f32;
        let ease = 1.0 - (-12.0 * dt.clamp(0.0,0.1)).exp();
        let target = if busy && !attention { 1.0 } else { 0.0 };
        l.focus += (target - l.focus)*ease;
        let f = l.focus;
        // An asymmetric eyelid beat, with an occasional double blink.
        let phase = t.rem_euclid(11.0);
        let mut closed = 0.0_f32;
        if look.blink {
            for at in [1.54, 5.32, 5.61, 9.13] {
                let x = (phase-at) / if phase < at {0.063} else {0.115};
                closed = closed.max((1.0-x*x).max(0.0).powi(2));
            }
        }
        let (clip, at) = if attention {
            (&presets::NOTIFICATION, age.min(1.1))
        } else if busy {
            // Use only the settling end of Wide Eyes, not the repeated startle intro.
            (&presets::WIDE_EYES, (1.65+age).min(2.35))
        } else if age < 0.54 && l.did_work && look.blink {
            (&presets::WINK, if age < 0.22 {age} else {1.55 + (age-0.22)*1.6})
        } else {
            (&presets::IDLE, t.rem_euclid(2.35))
        };
        let frame = (at*20.0).min(47.0);
        let i = frame as usize;
        let mut first_level = 6;
        for eye in 0..2 {
            let a = clip[i][eye] as f32;
            let b = clip[(i+1).min(47)][eye] as f32;
            let height = ((a+(b-a)*frame.fract())/40.0).clamp(if look.blink {0.0} else {1.0},1.16);
            let mut level = (6.0*height*(1.0-closed)).round() as usize;
            if eye == 0 { first_level = level; }
            if eye == 1 && look.clay.is_some_and(clay::single_eye) { level = first_level.min(level); }
            for (j, opacity) in l.lids[eye].iter().enumerate() {
                opacity.set(if j==level {1.0} else {0.0});
            }
        }
        // Anticipation, lift, then a damped settle. Eyes lead the body on a turn.
        let hop = if l.did_work || attention {(-5.5*age).exp()*(age*12.0).sin()} else {0.0};
        let breath = (t*1.75).sin();
        let scan = ((t*1.85).sin()*1.55).tanh();
        let orbit = if background {1.0} else {0.0};
        l.poses.get_mut().retain(|_, weak| {
            let Some(pose) = weak.upgrade() else { return false; };
            if !pose.visible.get() { return true; }
            let [left,top,w,h] = pose.rect.get();
            let mut tracking = pose.tracking.get();
            let target = if let Some([x,y]) = pointer.filter(|_| look.follow && w > 0.) {
                let x = x-left-w*0.5;
                let y = y-top-h*0.5;
                // Keep the horizontal neutral correction. Vertical travel is independent:
                // a distant pointer at the side must not flatten an up/down sweep.
                [4.0*x/x.hypot(y).max(100.)-2.2, (y*0.04).clamp(-2.2,3.0)]
            } else { [0.;2] };
            for (pos, dest) in tracking.iter_mut().zip(target) { *pos += (dest-*pos)*ease; }
            pose.tracking.set(tracking);
            let dx = tracking[0]*(1.0-f) + f*(2.1*scan-0.8);
            let dy = tracking[1]*(1.0-f) - f*(0.65+0.45*(t*2.2).sin());
            let k = if w > 80. {3.45} else {1.0};
            pose.body.set([k*(dx*0.26 + orbit*(t*3.0).cos()),k*(breath*0.88 - 5.2*hop + f*(t*3.5).sin()*0.64)]);
            pose.scale.set(1.0 - 0.016*breath + 0.11*hop + if attention {0.036*(t*4.0).sin()} else {0.0});
            let gaze = [dx.clamp(-3.8,2.4), (dy-1.6*hop).clamp(-2.2,3.0)];
            if let Some(i) = look.clay {
                if i == clay::DENTURES {
                    pose.jaw.set([0., k*(0.52+1.62*(t*21.).sin())]);
                }
                clay::track(&pose,i,look.face,k,gaze);
            } else {
                let reach = if matches!(look.shape, 3|4|7) {0.58} else {1.0};
                pose.eyes.set(gaze.map(|x| k*reach*x));
            }
            true
        });
        dt
    }
}

struct Morph {
    progress: f32,
    face: Live<f32>,
    dots: Live<f32>,
    alpha: Live<f32>,
    inverse: Live<f32>,
}

impl Morph {
    fn new() -> Self {
        Self { progress: 0.0, face: Live::new(1.0), dots: Live::new(0.01), alpha: Live::new(0.0), inverse: Live::new(1.0) }
    }

    fn set(&mut self, progress: f32) {
        self.progress = progress;
        let p = progress * progress * (3.0 - 2.0 * progress);
        let alpha = ((p - 0.25) * 2.0).clamp(0.0, 1.0);
        self.alpha.set(alpha);
        self.inverse.set(1.0 - alpha);
        self.face.set(1.0 - 0.92 * p);
        self.dots.set(0.08 + 0.92 * p);
    }
}

pub(crate) fn typing(app: &App, height: f32) -> El {
    rune::row().key("neo-typing").h(height).center_y().label(format!("{} working",app.neo_lights.name))
        .child(message_avatar(app, "neo-typing", true, true, false))
}

pub(crate) const REPLY_AVATAR: f32 = 28.0;
pub(crate) const REPLY_GAP: f32 = 8.0;
pub(crate) const REPLY_LANE: f32 = REPLY_AVATAR + REPLY_GAP;

pub(crate) fn reply_avatar(app: &App, id: &str, transition: bool, streaming: bool) -> El {
    let key = format!("neo-portrait:{id}");
    let face = message_avatar(app, &key, transition, false, streaming);
    if app.neo_lights.reduced { return face; }
    let s = app.ty.scale();
    let hop = Live::new([0.0, 0.0]);
    let pop = Live::new(1.0);
    let spring = rune::Spring::new(0.23, 0.23);
    el().key(key).w(REPLY_AVATAR*s).h(REPLY_AVATAR*s)
        .cursor(rune::Cursor::Pointer).label(format!("Bounce {}", app.neo_lights.name))
        .child(el().w(REPLY_AVATAR*s).h(REPLY_AVATAR*s).live_offset(hop.smooth(spring)).live_scale(pop.smooth(spring)).child(face))
        .on_press_tx(move |_: &mut App, tx: &mut rune::Tx| {
            tx.live_only();
            hop.pulse([0.0, -7.0*s], [0.0, 0.0], std::time::Duration::from_millis(135));
            pop.pulse(1.13, 1.0, std::time::Duration::from_millis(95));
        })
}

fn message_avatar(app: &App, key: &str, transition: bool, working: bool, streaming: bool) -> El {
    let lights = &app.neo_lights;
    let s = app.ty.scale();
    let size = REPLY_AVATAR * s;
    let face = if streaming { avatar(app, size, true, key) } else { placed(app, size, lights.look, Some(key)) };
    if !transition || (lights.reduced && !working) { return face; }
    let mut dots = rune::row().w(size).h(size).center().gap(4.0 * s);
    let light = !super::theme::is_dark(app.pal.bg);
    for (index, offset) in lights.dots.iter().enumerate() {
        let dot = el().w(6.0*s).h(6.0*s).radius(3.0*s).fill(super::theme::rgb(shape_colour(lights.look)));
        let dot = if working { dot.key(["neo-dot-1", "neo-dot-2", "neo-dot-3"][index]) } else { dot };
        let dot = if light { dot.border(0.75 * s, rune::Color::BLACK) } else { dot };
        dots = dots.child(if lights.reduced { dot } else { dot.pixel_snap(false).live_offset(offset) });
    }
    if lights.reduced { return dots; }
    let m = &lights.morph;
    el().w(size).h(size)
        .child(el().absolute(0.0,0.0).w(size).h(size).live_scale(&m.face).live_opacity(&m.inverse).child(face))
        .child(dots.absolute(0.0,0.0).live_scale(&m.dots).live_opacity(&m.alpha))
}

pub(crate) fn shape_colour(look: Look) -> u32 {
    look.shape_rgb.map(|[r,g,b]| u32::from_be_bytes([0,r,g,b])).unwrap_or(COLORS[look.color].1)
}

fn silhouette(look: Look) -> String {
    let d = ["M50 1a49 49 0 1 1 0 98a49 49 0 1 1 0-98", "M2 49C2 6 98 -12 98 41C98 71 73 95 49 95C25 95 2 73 2 49", "M50 3C94 3 97 6 97 50S94 97 50 97S3 94 3 50S6 3 50 3", "M31 19H69a31 31 0 0 1 0 62H31a31 31 0 0 1 0-62", "M35 15Q50 -8 65 15L96 70Q105 93 81 93H19Q-5 93 4 70Z", "M32 5H68Q76 5 80 13L97 43Q101 50 97 57L80 87Q76 95 68 95H32Q24 95 20 87L3 57Q-1 50 3 43L20 13Q24 5 32 5", "M15 39C15 18 36 6 54 18C69 9 88 24 87 41C113 64 86 91 70 85Q50 101 30 85C5 88 -9 55 15 39", "M47 5Q50 0 53 5L78 45C97 75 74 99 50 99S3 75 22 45Z"][look.shape];
    let color = shape_colour(look);
    format!(r##"<defs><radialGradient id="c" cx="27%" cy="18%" r="84%"><stop stop-color="white" stop-opacity=".48"/><stop offset=".63" stop-color="white" stop-opacity="0"/><stop offset=".92" stop-opacity=".02"/><stop offset="1" stop-opacity=".18"/></radialGradient></defs><path d="{d}" fill="#{color:06x}"/><path d="{d}" fill="url(#c)"/>"##)
}

fn eye(look: Look, side: usize, step: usize) -> String {
    let (path, matrix) = presets::EYES[look.face][side];
    let (scale, y) = match look.shape {
        4 | 7 => (0.32, 61),
        3 => (0.37, 52),
        _ => (0.49, 50),
    };
    let height = [0.12,0.22,0.36,0.52,0.68,0.85,1.0,1.15][step];
    // Thumbnail matrices include a hard upper-right gaze. The large neutral
    // portrait instead has two parallel rounded strokes, tilted as one pair.
    if look.face == 0 {
        let dx = if side == 0 { -26.0 } else { 26.0 };
        let width = if side == 0 { 1.0 } else { 0.92 };
        let y = if matches!(look.shape,4|7) { 60 } else { 43 };
        let x = if matches!(look.shape,4|7) { 50 } else { 57 };
        return format!(r##"<g transform="translate({x} {y}) rotate(-13) scale({scale})" fill="#0b0b0b"><path transform="translate({dx} 0) scale({width} {height})" d="{path}"/></g>"##);
    }
    format!(r##"<g transform="translate(50 {y}) scale({scale})" fill="#0b0b0b"><path transform="{matrix} scale(1 {height})" d="{path}"/></g>"##)
}

pub(crate) fn portrait(app: &App, size: f32, look: Look, animate: bool) -> El {
    placed(app, size, look, animate.then_some("neo-welcome-avatar"))
}

pub(crate) fn minister_portrait(app: &App, size: f32, look: Look, key: &str) -> El {
    ministers::mount(app, size, look, None, key, None)
}

fn placed(app: &App, size: f32, look: Look, key: Option<&str>) -> El {
    placed_with_wink(app,size,look,key,false)
}

fn placed_with_wink(app: &App, size: f32, look: Look, key: Option<&str>, wink: bool) -> El {
    let motion = &app.neo_lights.motion;
    let Some(key) = key.filter(|_| !app.neo_lights.reduced) else { return layers(app,size,look,motion,None,wink); };
    // A mounted (possibly memoized) portrait owns its pose. Reuse it on rebuilds,
    // but don't keep old transcript rows alive just to animate them.
    let pose = motion.pose(key, true);
    layers(app,size,look,motion,Some(&pose),wink).on_layout_tx(move |_: &mut App, rect, tx| {
        pose.rect.set(rect);
        tx.live_only();
    })
}

impl Motion {
    fn pose(&self, key: &str, visible: bool) -> Rc<Pose> {
        let mut poses = self.poses.borrow_mut();
        poses.get(key).and_then(Weak::upgrade).unwrap_or_else(|| {
            let pose = Rc::new(Pose { visible: Cell::new(visible), ..Pose::default() });
            poses.insert(key.to_owned(), Rc::downgrade(&pose));
            pose
        })
    }
}

fn layers(app: &App, size: f32, look: Look, motion: &Motion, pose: Option<&Pose>, wink: bool) -> El {
    if let Some(index) = look.clay {
        return clay::portrait(motion, index, look, size, pose);
    }
    let Some(images) = &app.images else { return el().w(size).h(size); };
    let layer = |content: String| {
        let svg = format!(r#"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="100" viewBox="0 0 100 100">{content}</svg>"#);
        el().w(size).h(size).pixels(images.svg(svg.into_bytes(), size, 2.0).pixels())
    };
    let body = if look.clay_style() { clay::shape(look,size) } else { layer(silhouette(look)) };
    let lid = |side,step| {
        if look.clay_style() { clay::shape_eye(look,size,side,step) } else { layer(eye(look,side,step)) }
    };
    let Some(pose) = pose else {
        let left = if wink { 0 } else { 6 };
        if !look.clay_style() { return body.child(layer(eye(look,0,left) + &eye(look,1,6)).absolute(0.,0.)); }
        return body.child(lid(0,left).absolute(0.,0.)).child(lid(1,6).absolute(0.,0.));
    };
    let mut eyes = el().w(size).h(size).absolute(0.0,0.0).live_offset(&pose.eyes);
    for (side, levels) in motion.lids.iter().enumerate() {
        if wink && side == 0 {
            eyes = eyes.child(lid(side,0).absolute(0.,0.));
            continue;
        }
        for (step, opacity) in levels.iter().enumerate() {
            eyes = eyes.child(lid(side,step).absolute(0.0,0.0).live_opacity(opacity));
        }
    }
    body.live_scale(&pose.scale).live_offset(&pose.body).child(eyes)
}

// Loki is temporarily off the shelf. Never feed this display copy back into profile edits.
pub(crate) fn picker_look(mut look: Look) -> Look {
    if look.clay == Some(51) { look.clay = Some(0); }
    look
}

pub(crate) fn navigation_avatar(app: &App, size: f32, working: bool, key: &str) -> El {
    if key == "neo-avatar" && !app.neo_lights.reduced {
        if let Some(face) = app.neo.greeting.view(app,size,true) { return face; }
    }
    let look = picker_look(app.neo_lights.look);
    if look != app.neo_lights.look { return portrait(app,size,look,false); }
    avatar(app,size,working,key)
}

pub(crate) fn sidebar_avatar(app: &App, size: f32) -> El {
    let portrait = app.neo.greeting.view(app,size,false).unwrap_or_else(|| {
        if crate::shells::chat_first::desktop_chat(app) {
            portrait(app,size,picker_look(app.neo_lights.look),false)
        } else {
            navigation_avatar(app,size,app.is_neo() && app.neo_typing(),"neo-sidebar-avatar")
        }
    });
    // Keep the hit box still while its child hops. Rune activates only the innermost press.
    el().key("neo-sidebar-avatar").w(size).h(size).instant_changes().child(portrait)
        .on_press_tx(|a: &mut App, tx| a.press_neo(tx.clock(),true))
}

fn avatar(app: &App, size: f32, working: bool, key: &str) -> El {
    let active = app.is_neo();
    let attention = active && (app.has_prompt() || app.activity.as_ref().is_some_and(|a| a.retry_warning.is_some()));
    let look = app.neo_lights.look;
    let mut face = placed(app,size,look,active.then_some(key));
    if attention {
        face = face.child(el().absolute(size*0.75,size*0.07).w(size*0.19).h(size*0.19)
            .radius(size*0.1).fill(super::theme::rgb(0x249cff)));
    }
    let state = if attention { "needs attention" } else if working { "working" } else { "idle" };
    if active && !app.neo_lights.reduced {
        face = app.neo_lights.player.view(face, size);
    }
    face.label(format!("{} {state}",app.neo_lights.name))
}

#[test]
fn neo_pointer_follows_each_layout_and_respects_motion_settings() {
    let mut app = App::new_surface(String::new());
    app.images = Some(rune::ImageCache::new(std::sync::Arc::new(|| {})));
    app.neo_lights.look = Look::default();
    app.neo_lights.reduced = false;
    let mut rt = rune::Runtime::new(app, |a, _| {
        el().w_full().h_full()
            .child(placed(a, 96., a.neo_lights.look, Some("left")).absolute(32., 32.))
            .child(placed(a, 96., a.neo_lights.look, Some("right")).absolute(632., 332.))
            .on_pointer_move_local(|a: &mut App, p, tx| {
                a.neo_pointer(p.window_x,p.window_y);
                tx.live_only();
            })
    }, (800.,500.), rune::Env::default());
    rt.frame(0.);
    let pose = |key: &str| rt.state.neo_lights.motion.poses.borrow()[key].upgrade().unwrap();
    let (left,right) = (pose("left"),pose("right"));
    let mut clock = 0.;
    let mut settle = |rt: &mut rune::Runtime<App>, x,y| {
        rt.pointer_move(x,y);
        rt.frame(1./60.);
        assert_eq!(rt.state.neo_lights.pointer,Some([x,y]));
        for _ in 0..10 {
            clock += 0.05;
            rt.state.tick_neo_lights(clock,false);
        }
    };
    settle(&mut rt,380.,225.);
    assert!(left.eyes.get()[0] > 2. && left.eyes.get()[1] > 8., "{:?} {:?}", left.rect.get(), left.eyes.get());
    assert!(right.eyes.get()[0] < -8. && right.eyes.get()[1] < -6.);
    settle(&mut rt,380.,5.);
    assert!(left.eyes.get()[1] < -6.);
    rt.state.neo_lights.look.follow = false;
    settle(&mut rt,100.,300.);
    assert!(left.eyes.get().iter().all(|v| v.abs()<0.1));
    rt.state.tick_neo_lights(1.54,false);
    assert_eq!(rt.state.neo_lights.motion.lids[0][0].get(),1.);
    rt.state.neo_lights.reduced = true;
    assert!(!rt.state.tick_neo_lights(2.,false));
    assert_eq!(rt.state.neo_lights.motion.lids[0][0].get(),1.);
}