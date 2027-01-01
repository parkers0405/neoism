//! Shared, captured edge dragging for chrome and modal sidebars.

use crate::app::App;
use super::theme::rgb;
use rune::{Cursor, Drag, El, Phase, Tx, col, el};

pub fn chrome_max(app: &App) -> f32 {
    let available = (app.window[0] - 240.0).max(0.0);
    let count = if app.sidebar.is_some() && app.git_panel.open { 2.0 } else { 1.0 };
    (available / count).min(600.0)
}

pub(crate) fn width(app: &App, key: &'static str, default: f32, min: f32, max: f32) -> f32 {
    let max = max.max(0.0);
    app.sidebar_widths.get(key).copied().unwrap_or(default).clamp(min.min(max), max)
}

pub fn view(app: &App, key: &'static str, content: El, default: f32, min: f32, max: f32, right: bool) -> El {
    let max = max.max(0.0);
    let min = min.min(max);
    let width = width(app, key, default, min, max);
    let handle = el().key(format!("sidebar-resize:{key}")).w(6.0).h_full()
        .pin(if right { Some(0.0) } else { None }, Some(0.0), if right { None } else { Some(0.0) }, Some(0.0))
        .cursor(Cursor::ResizeColumn).hover(rgb(app.pal.border))
        .on_drag(move |a: &mut App, d: &mut Drag, tx: &mut Tx| {
            if d.phase == Phase::Down { d.data = width; }
            let travel = if right { -d.dx } else { d.dx };
            a.sidebar_widths.insert(key, (d.data + travel).clamp(min, max));
            tx.instant();
        });
    col().key(format!("sidebar-frame:{key}")).w(width).h_full()
        .child(content.w_full().grow(1.0).shrink())
        .child(handle)
}