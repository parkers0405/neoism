use crate::app::App;
use rune::{El, el};

#[cfg(target_os = "macos")]
/// Whether the cursor marks a row inside an overlay (the palette, finder, a menu, settings, the
/// project menu): then it's drawn over them; otherwise under every popup.
fn cursor_in_overlay(app: &App) -> bool {
    app.picker.is_some() || app.finder.is_some() || app.browser.is_some() || app.menu.is_some() || app.settings.is_some() || app.project_menu.is_some() || app.project_add.is_some()
}

#[cfg(target_os = "macos")]
pub fn glass_cursor_allowed(app: &App) -> bool {
    if app.context.is_some() || app.prompt.is_some() || app.modal.is_some() || app.form.is_some()
        || (app.workflows.is_some() && app.markdown_cursor().is_none())
        || app.diag_popup.is_some() || app.tab_drag.is_some() || app.tree_dnd.is_some()
        || app.server.progress().is_some() { return false; }
    // Slash/mention suggestions sit above the composer; other composer pickers own
    // the focused query field themselves. Neither needs to cover that field's caret.
    cursor_in_overlay(app) || (app.terminals.get(&app.active_tab().id).is_none_or(|t| t.more.is_none())
        && !crate::editor::lsp_view::popup_visible(app))
}

/// Keeps Rune drawing every vblank while the app steps a motion itself (`App::keep_vsync`).
///
/// Linux has no display link: a poll that only asks to wake again waits a timer frame
/// (16.7 ms), so a glide stepped from `poll` would beat against a faster display. An invisible
/// element's opacity rides a spring on this value; while the app moves, `poll` keeps giving it
/// a new target, so Rune has motion to present on every refresh and polls once per frame. It
/// is a live value: nothing re-runs the views to start, renew or stop it, and it comes to rest
/// by itself shortly after the last motion.
pub struct Heartbeat {
    beat: rune::Live<f32>,
    high: bool,
    at: Option<std::time::Instant>,
}

impl Default for Heartbeat {
    fn default() -> Heartbeat { Heartbeat { beat: rune::Live::new(0.0), high: false, at: None } }
}

impl Heartbeat {
    /// How often a moving app retargets the spring, and the spring it rides: it is still far
    /// from rest when the next target lands, and settles in a few frames after the last.
    const BEAT: std::time::Duration = std::time::Duration::from_millis(120);
    const SPRING: rune::Spring = rune::Spring::new(0.35, 0.0);

    pub(crate) fn view(&self) -> El {
        el().key("vsync-heartbeat").w(1.0).h(1.0).absolute(0.0, 0.0)
            .fill(rune::Color::TRANSPARENT).live_opacity(self.beat.smooth(Self::SPRING)).transition(rune::Transition::none())
    }
}

impl App {
    /// Keep the vsync heartbeat going while an app-stepped motion runs.
    pub fn keep_vsync(&mut self, moving: bool) {
        if !moving { return; }
        let now = std::time::Instant::now();
        let beat = &mut self.heartbeat;
        if beat.at.is_some_and(|at| now.duration_since(at) < Heartbeat::BEAT) { return; }
        beat.high = !beat.high;
        beat.at = Some(now);
        beat.beat.set(if beat.high { 1.0 } else { 0.0 });
    }
}