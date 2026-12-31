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

#[cfg(all(test, target_os = "macos"))]
#[test]
fn glass_cursor_hidden_editor_popup_does_not_override_tab_or_workspace_material() {
    use crate::app::Focus;
    let mut app = App::new();
    app.open_file("cursor-test.rs", None);
    app.apply_opened_file("cursor-test.rs", b"let value = 1;\n");
    let editor = app.active_tab().id;
    let buffer = app.buffers.get_mut("cursor-test.rs").unwrap();
    buffer.view_rect = Some([100.0, 100.0, 700.0, 400.0]);
    buffer.lsp.hover = Some(crate::editor::lsp::Hover { seq: 7, text: None, anchor: None });
    app.focus = Focus::Content;
    assert!(glass_cursor_allowed(&app), "a pending hover doesn't cover the caret");
    let hover = app.active_buffer_mut().unwrap().lsp.hover.as_mut().unwrap();
    hover.text = Some("A visible hover".into());
    hover.anchor = Some([120.0, 550.0, 9.0, 22.0]);
    assert!(glass_cursor_allowed(&app), "an offscreen hover doesn't cover the caret");
    app.active_buffer_mut().unwrap().lsp.hover.as_mut().unwrap().anchor = None;
    assert!(!glass_cursor_allowed(&app), "a genuinely visible popup retains ordering fallback");
    for focus in [Focus::Buffers(app.active), Focus::Workspaces(0), Focus::Sidebar] {
        app.focus = focus;
        assert!(glass_cursor_allowed(&app), "hidden popup cannot disable glass for {focus:?}");
    }
    app.open_tab(crate::tabs::TabKind::Agent { session: None });
    app.select_tab(editor);
    app.focus = Focus::Buffers(app.active);
    assert!(glass_cursor_allowed(&app), "selecting a tab can restore stored popup state, not popup visibility");
    app.new_workspace();
    app.select_workspace(0);
    assert!(glass_cursor_allowed(&app), "workspace restoration retains chrome focus and glass");
    app.focus = Focus::Content;
    assert!(!glass_cursor_allowed(&app), "returning to the editor restores real popup ordering");
}

#[cfg(all(test, target_os = "macos"))]
#[test]
fn glass_cursor_theme_picker_does_not_restore_a_stale_editor_popup() {
    let mut app = App::new();
    let (daemon, _requests) = crate::daemon::Daemon::capture_requests();
    app.daemon = Some(daemon);
    app.open_file("theme-test.rs", None);
    app.apply_opened_file("theme-test.rs", b"let value = 1;\n");
    app.focus = crate::app::Focus::Content;
    let buffer = app.active_buffer_mut().unwrap();
    buffer.view_rect = Some([100.0, 100.0, 700.0, 400.0]);
    buffer.lsp.hover = Some(crate::editor::lsp::Hover { seq: 7, text: Some("Editor hover".into()), anchor: None });
    assert!(!glass_cursor_allowed(&app));
    app.open_picker(crate::palette::Mode::Themes);
    assert!(app.cursor_target().is_none(), "wait for picker layout, not the underlying editor caret");
    assert!(glass_cursor_allowed(&app));
    app.rects.insert("picker-results".into(), [120.0, 150.0, 300.0, 200.0]);
    assert!(app.cursor_target().is_some());
    let theme = if app.pal.name == "nvchad_one" { "pastel_dark" } else { "nvchad_one" };
    let index = app.picker.as_ref().unwrap().rows().iter().position(|row| {
        matches!(row.target, crate::palette::Target::Theme(name) if name == theme)
    }).unwrap();
    app.accept_picker(Some(index), &mut rune::Tx::default());
    assert_eq!(app.pal.name, theme);
    assert!(app.picker.is_none());
    assert!(glass_cursor_allowed(&app), "theme change must not revive an editor popup");
}

#[cfg(all(test, target_os = "macos"))]
#[test]
fn glass_cursor_stays_enabled_for_composer_pickers() {
    use crate::agent::slash::{Kind, Picker};
    let mut app = App::new();
    assert!(glass_cursor_allowed(&app));
    for kind in [Kind::Slash, Kind::Model] {
        app.composer.picker = Some(Picker::new(kind, "Search", Vec::new()));
        assert!(glass_cursor_allowed(&app), "the focused composer/query caret must stay glass");
    }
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

#[cfg(test)]
mod heartbeat_tests {
    use super::*;

    #[test]
    fn the_heartbeat_retargets_only_while_moving_and_at_most_once_a_beat() {
        let mut app = App::new();
        let rest = app.heartbeat.beat.get();
        app.keep_vsync(false);
        assert_eq!(app.heartbeat.beat.get(), rest, "at rest it stays at rest");
        app.keep_vsync(true);
        let first = app.heartbeat.beat.get();
        assert_ne!(first, rest);
        app.keep_vsync(true);
        assert_eq!(app.heartbeat.beat.get(), first, "one target per beat");
        app.heartbeat.at = Some(std::time::Instant::now() - Heartbeat::BEAT);
        app.keep_vsync(true);
        assert_eq!(app.heartbeat.beat.get(), rest, "the next beat swings back");
    }
}