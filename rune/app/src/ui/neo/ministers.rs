use super::{App, El, HashMap, Look, Motion, RefCell, el, layers, reactions::{self, Cue, Player}};
use crate::agent::sidebar::Status;

#[cfg(test)]
mod tests;

#[derive(Hash, PartialEq, Eq, Debug)]
enum Identity {
    Chat(String),
    Preview(String),
}

#[derive(Default)]
struct Actor {
    motion: Motion,
    player: Player,
    look: Look,
    sidebar: Option<Status>,
}

#[derive(Default)]
pub(super) struct Cast(RefCell<HashMap<Identity, Actor>>);

impl Cast {
    pub(super) fn wake(&mut self) {
        for actor in self.0.get_mut().values_mut() { actor.player.wake(); }
    }
}

pub(crate) fn chat_portrait(app: &App, avatar: u32, size: f32, session: &str, key: &str, status: Option<Status>) -> El {
    let look = Look::from_minister_avatar(avatar).unwrap_or_default();
    mount(app, size, look, Some(session), key, status)
}

pub(super) fn mount(app: &App, size: f32, look: Look, session: Option<&str>, key: &str, status: Option<Status>) -> El {
    let lights = &app.neo_lights;
    if lights.reduced || crate::glass_cursor::reduce_motion() {
        return super::portrait(app, size, look, false);
    }
    let identity = match session {
        Some(id) => Identity::Chat(id.into()),
        None => Identity::Preview(key.into()),
    };
    let node = format!("minister-rig:{identity:?}:{key}");
    let mut cast = lights.ministers.0.borrow_mut();
    let actor = cast.entry(identity).or_default();
    actor.look = look;
    if status.is_some() { actor.sidebar = status; }
    let pose = actor.motion.pose(key, false);
    let face = layers(app, size, look, &actor.motion, Some(&pose), false);
    // Observe the stationary mount, not the translated body or the reply's label.
    el().w(size).h(size).child(el().key(node).w(size).h(size)
        .drawn_rect_into(&pose.rect)
        .on_visible(move |_: &mut App, on, tx| {
            pose.visible.set(on);
            if on { tx.wake_after(std::time::Duration::ZERO); }
            tx.live_only();
        })
        .child(actor.player.view(face, size)))
}

impl App {
    pub(crate) fn tick_ministers(&self, clock: f64) -> bool {
        let lights = &self.neo_lights;
        let mut cast = lights.ministers.0.borrow_mut();
        if cast.is_empty() || lights.reduced || crate::glass_cursor::reduce_motion() { return false; }
        let current = match &self.active_tab().kind {
            crate::tabs::TabKind::Agent { session } => session.as_deref(),
            _ => None,
        };
        let mut running = false;
        cast.retain(|identity, actor| {
            let poses = actor.motion.poses.get_mut();
            let active = matches!(identity, Identity::Chat(id) if current == Some(id.as_str()) && !self.is_neo());
            let mut visible = false;
            poses.retain(|key, weak| {
                let Some(pose) = weak.upgrade() else { return false };
                // A memo can retain a reply handler after leaving its chat. Only
                // the sidebar may still be on screen for a background session.
                if !active && key != "sidebar" && matches!(identity, Identity::Chat(_)) {
                    pose.visible.set(false);
                }
                visible |= pose.visible.get();
                true
            });
            if !visible { return !poses.is_empty(); }
            let cue = match identity {
                Identity::Preview(_) => Cue::Idle,
                Identity::Chat(_) if active => reactions::cue(self),
                Identity::Chat(_) => match actor.sidebar {
                    Some(Status::Running) => Cue::Play,
                    Some(Status::NeedsYou) => Cue::Notification,
                    Some(Status::Background) => Cue::Orbit,
                    Some(Status::Compacting) => Cue::Swirl,
                    _ => Cue::Idle,
                },
            };
            let attention = matches!(cue, Cue::Alert | Cue::Notification | Cue::Exclamation);
            let background = matches!(cue, Cue::Orbit | Cue::Comet);
            let busy = cue != Cue::Idle && !attention;
            let look = actor.look;
            actor.player.tick(clock, cue, super::speed(look), look);
            actor.motion.tick(clock, look, lights.pointer, busy, attention, background);
            running = true;
            true
        });
        running
    }
}