//! The tabs along the right edge of the model picker.
use super::{picker::Kind, view::{composer_transition, sans}};
use crate::ui::ChildIf;
use crate::{App, ui::theme::rgb};
use rune::{El, el, text};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Tab { Model, Subagent, Connect }

impl App {
    fn switch_model_tab(&mut self, from: Tab, to: Tab) {
        if from == to { return; }
        let modal = self.composer.card_modal;
        self.composer.connect = None;
        self.composer.connect_from_model = false;
        match to {
            Tab::Model => {
                self.reset_subagent_setup_return();
                self.open_selection(Kind::Model);
            }
            Tab::Subagent => {
                if !self.return_to_subagent_models() { self.open_subagent_models(None); }
            }
            Tab::Connect if from == Tab::Subagent => self.connect_from_subagent_models(None),
            Tab::Connect => self.connect_from_model_card(),
        }
        self.composer.card_modal = modal;
    }
}

pub(super) fn width(s: f32) -> f32 { 76.0 * s }

#[derive(Clone, Copy)]
#[allow(dead_code)] // Preview layouts are parked until the next design pass.
enum Layout { Current, Attached, Stepped, Detached }

fn layout(_app: &App) -> Layout {
    /*
    let app = _app;
    if !app.chat_first { return Layout::Current; }
    static PREVIEW: std::sync::LazyLock<Layout> = std::sync::LazyLock::new(|| {
        match std::env::var("NEOISM_RUNE_MODEL_TABS").as_deref() {
            Ok("attached") => Layout::Attached,
            Ok("stepped") => Layout::Stepped,
            Ok("detached") => Layout::Detached,
            _ => Layout::Current,
        }
    });
    *PREVIEW
    */
    Layout::Current
}

pub(super) fn panel_width(app: &App, card_w: f32, s: f32) -> f32 {
    let trim = match layout(app) { Layout::Current => 12.0 * s, _ => width(s) };
    (card_w - trim).max(1.0)
}

/// The chat composer can be narrower than the space available to the picker on phones.
pub(super) fn chat_anchor(app: &App, [x, y, w, h]: [f32; 4], safe_left: f32, safe_right: f32) -> [f32; 4] {
    if !app.chat_first { return [x, y, w, h]; }
    let usable = app.window[0] - safe_left - safe_right;
    let wider = w.max((370.0 * app.ty.scale()).min(usable - 24.0));
    if wider == w { return [x, y, w, h]; }
    [(x + (w - wider) * 0.5).clamp(safe_left, safe_left + usable - wider), y, wider, h]
}

pub(super) fn attach(app: &App, card: El, active: Tab, content_w: f32, height: f32) -> El {
    let (p, s) = (app.pal, app.ty.scale());
    let w = width(s);
    let layout = layout(app);
    let top = (14.0 * s).min(height * 0.1);
    let gap = match layout { Layout::Current => 0.0, Layout::Detached => 5.0 * s, _ => 3.0 * s };
    let slot = ((height - 2.0 * top - 2.0 * gap) / 3.0).clamp(1.0, 34.0 * s);
    let offset = match layout { Layout::Current => 0.0, Layout::Detached => 6.0 * s, _ => -1.0 };
    let mut tabs = rune::col().key("model-section-rail").w(w).pt(top).gap(gap);
    for (tab, label, id) in [
        (Tab::Model, "Model", "model"),
        (Tab::Subagent, "Sub agent", "subagent"),
        (Tab::Connect, "Connect", "connect"),
    ] {
        let selected = active == tab;
        let help = match tab {
            Tab::Connect if active == Tab::Subagent => "Connect an agent",
            Tab::Connect if active == Tab::Model => "Connect a provider",
            _ => label,
        };
        let button_w = match layout {
            Layout::Current if !selected => w - 14.0 * s,
            Layout::Stepped if !selected => w - 13.0 * s,
            Layout::Detached => w - offset,
            _ => w,
        };
        let mut button = rune::row().key(format!("model-section:{id}")).w(button_w).h(slot).center_y().pl(7.0 * s)
            .role("button").label(label).checked(selected).help(help).help_above().cursor(rune::Cursor::Pointer)
            .on_press(move |a: &mut App| a.switch_model_tab(active, tab))
            .child(text(label).font(sans(11.0 * s, if selected { 600.0 } else { 500.0 })).color(rgb(if selected { p.fg } else { p.dim })));
        let edge = rgb(p.fg).alpha(if selected { 0.18 } else { 0.1 });
        button = match layout {
            Layout::Current if !selected => button.radius(6.0 * s).hover(rgb(p.fg).alpha(0.07)),
            Layout::Detached => button.radius(7.0 * s)
                .fill(rgb(if selected { p.surface } else { p.bg })).border(1.0, edge)
                .hover(rgb(p.fg).alpha(0.07))
                .child_if(selected, || el().w(2.0 * s).h((slot - 12.0 * s).max(1.0)).radius(s)
                    .fill(rgb(p.blue)).absolute(0.0, 6.0 * s)),
            _ => button.corners([0.0, 7.0 * s, 7.0 * s, 0.0])
                .fill(rgb(if selected { p.bg } else { p.surface }))
                .border_sides([1.0, 1.0, 1.0, if selected { 0.0 } else { 1.0 }], edge)
                .hover(rgb(p.fg).alpha(0.07)),
        };
        tabs = tabs.child(button);
    }
    // Draw the selected tab over the panel border so their surfaces join without a seam.
    el().key("model-tabbed-picker").w(content_w + w).h(height).transition(composer_transition(s))
        .child(card.transition(rune::Transition::none()))
        .child(tabs.absolute(content_w + offset, 0.0))
}