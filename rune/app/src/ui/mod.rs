//! Shared widgets, theme, and rendering helpers for both shells.

pub mod cursor;
pub mod feather;
pub mod fire;
pub mod fps;
pub mod follow;
pub mod fonts;
pub mod icons;
pub(crate) mod motion;
pub mod marquee;
pub mod context;
pub mod menu;
pub mod modal;
pub mod mermaid;
pub mod markdown_field;
pub mod wallpaper;
pub mod orb;
pub(crate) mod neo;
pub mod dictation;
pub mod palettes;
pub mod phone_share;
pub mod rows;
pub mod scroll;
pub mod sidebar;
pub mod selection;
pub mod status;
pub mod theme;
pub mod tab_drag;
pub(crate) mod window_cursor;
pub(crate) mod workspace_tabs;

use crate::app::App;
use rune::{Color, El, el, text};

/// A Nerd Font icon at `scale` times the UI font size.
pub fn icon(app: &App, glyph: &str, scale: f32, color: Color) -> El {
    text(glyph.to_owned()).font(app.ty.icon(scale)).color(color)
}

/// The Neoism mark (the agent tab's image), `size` points square; a plain "n" until it loads.
pub fn neoism_mark(app: &App, size: f32, key: &str) -> El {
    match app.tools.icons.agent(Some("neoism")) {
        Some(image) => el().key(key.to_owned()).w(size).h(size).pixels(image.pixels()),
        None => text("n").font(app.ty.sized(size)).color(theme::rgb(app.pal.fg)),
    }
}

pub(crate) fn agent_tab_mark(app: &App, kind: &crate::tabs::TabKind, key: &str) -> El {
    use crate::agent::sidebar::{Status, status_mark};
    let status = Status::for_tab(app, kind);
    let size = 13.0 * app.ty.scale();
    if status != Status::Idle {
        return el().key(key.to_owned()).w(size).h(size).center().child(status_mark(app, status));
    }
    if let crate::tabs::TabKind::Agent { session: Some(id) } = kind {
        let look = if app.is_neo_session(id) {
            Some(app.neo_lights.look)
        } else {
            app.cabinet_profile(id).and_then(|m| neo::Look::from_minister_avatar(m.avatar))
        };
        if let Some(look) = look {
            // Paint into the existing padding without moving the title or mounting a live pose.
            let face = 19.0 * app.ty.scale();
            let inset = (size - face) * 0.5;
            return el().key(key.to_owned()).w(size).h(size).child(
                rune::memo(format!("{key}:portrait"), (look, face.to_bits(), app.images.is_some()), || {
                    neo::portrait(app, face, look, false).absolute(inset, inset)
                })
            );
        }
    }
    neoism_mark(app, size, key)
}

#[cfg(test)]
mod tab_portraits;

pub trait ChildIf {
    fn child_if(self, condition: bool, f: impl FnOnce() -> El) -> Self;
}

impl ChildIf for El {
    fn child_if(self, condition: bool, f: impl FnOnce() -> El) -> El {
        if condition { self.child(f()) } else { self }
    }
}
