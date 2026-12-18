//! Models and provider setup share a selector inside the picker.
use super::{picker::Kind, view::sans};
use crate::{App, ui::theme::rgb};
use rune::{El, text};

pub(super) fn width(s: f32) -> f32 { 76.0 * s }

/// The chat composer can be narrower than the space available to the picker on phones.
pub(super) fn chat_anchor(app: &App, [x, y, w, h]: [f32; 4], safe_left: f32, safe_right: f32) -> [f32; 4] {
    if !app.chat_first { return [x, y, w, h]; }
    let usable = app.window[0] - safe_left - safe_right;
    let wider = w.max((370.0 * app.ty.scale()).min(usable - 24.0));
    if wider == w { return [x, y, w, h]; }
    [(x + (w - wider) * 0.5).clamp(safe_left, safe_left + usable - wider), y, wider, h]
}

pub(super) fn view(app: &App, connecting: bool, height: f32) -> El {
    sections(app, connecting, height, None)
}

pub(super) fn tabs(app: &App, connecting: bool, width: f32) -> El {
    sections(app, connecting, 44.0 * app.ty.scale(), Some(width))
}

fn sections(app: &App, connecting: bool, height: f32, horizontal: Option<f32>) -> El {
    let (p, s) = (app.pal, app.ty.scale());
    let top = (8.0 * s).min(height * 0.1);
    let slot = ((height - 2.0 * top) / 2.0).min(32.0 * s);
    let mut tabs = if let Some(w) = horizontal {
        rune::row().w(w).h(height).center_y().px(8.0 * s)
    } else { rune::col().w(width(s)).pt(top).px(5.0 * s) }.key("model-section-rail");
    for (connect, label, key) in [(false, "Models", "model-section:model"), (true, "Connect", "model-section:connect")] {
        let selected = connecting == connect;
        let button = if let Some(w) = horizontal { rune::row().w((w - 16.0*s) / 2.0).h(34.0*s) } else { rune::row().w_full().h(slot) };
        tabs = tabs.child(button.key(key).center().radius(6.0 * s)
            .role("button").label(label).checked(selected).cursor(rune::Cursor::Pointer)
            .fill(rgb(p.fg).alpha(if selected { 0.09 } else { 0.0 })).hover(rgb(p.fg).alpha(0.07))
            .on_press(move |a: &mut App| {
                if selected { return; }
                if connect { a.connect_from_model_card(); }
                else {
                    let modal = a.composer.card_modal;
                    a.composer.connect = None;
                    a.composer.connect_from_model = false;
                    a.open_selection(Kind::Model);
                    a.composer.card_modal = modal;
                }
            })
            .child(text(label).font(sans(if horizontal.is_some() { 13.0*s } else { 11.0*s }, if selected { 600.0 } else { 500.0 })).color(rgb(if selected { p.fg } else { p.dim }))));
    }
    tabs
}