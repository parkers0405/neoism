//! Cursor tracking and rendering shared by the desktop shells.

use crate::{app::App, tabs::TabKind, ui::{ChildIf, theme::rgb}};
use rune::{Cx, El, el, text};

pub(crate) fn tick(app: &mut App, now: std::time::Instant) -> (Option<[f32; 4]>, Option<std::time::Duration>) {
    let owner = app.markdown_cursor().map(|c| c.scroll);
    app.cursor.management_focus(owner);
    let riding = app.cursor_riding();
    app.cursor.carry(riding.as_ref().map(|(key, offset)| (key.as_str(), *offset)));
    let target = app.cursor_target();
    (target, app.cursor.tick(target, now))
}

/// Report the focused field's caret line (and its font) so `poll` can trail the block to it.
pub(crate) fn track_caret(app: &App, cx: &mut Cx<App>) {
    let line = if app.picker.is_none() && app.finder.is_none() {
        match app.active_tab().kind {
            TabKind::Agent { .. } => cx.caret(&format!("composer:{}", app.active_tab().id)),
            // Markdown supplies the full measured beam/block directly to cursor_target.
            TabKind::Skills | TabKind::Automations => None,
            _ => cx.caret("app-shell"),
        }
    } else { cx.caret("app-shell") };
    let font = if app.picker.is_some() {
        app.ty.sized(14.0).size
    } else {
        match app.active_tab().kind {
            TabKind::Agent { .. } => app.ty.chat_composer().size,
            TabKind::Home | TabKind::Terminal | TabKind::Editor { .. } | TabKind::Image { .. } | TabKind::Database { .. } | TabKind::GitDiff | TabKind::Skills | TabKind::Automations => app.ty.small().size,
        }
    };
    app.cursor.caret_font.set(font);
    if app.cursor.caret_line.get() != line {
        app.cursor.caret_line.set(line);
        if let Some(wake) = &app.waker { wake(); }
    }
}

/// The trailing cursor in the accent colour.
pub(crate) fn cursor_quad(app: &App) -> El {
    // A focus dispatch can commit before the next cursor tick.
    if app.cursor.management != app.markdown_cursor().map(|c| c.scroll) { return el(); }
    let quad = app.cursor.trail.quad();
    let (qx, qy) = quad.iter().fold((f32::MAX, f32::MAX), |(x, y), p| (x.min(p[0]), y.min(p[1])));
    let (x1, y1) = quad.iter().fold((f32::MIN, f32::MIN), |(x, y), p| (x.max(p[0]), y.max(p[1])));
    let (w, h) = ((x1 - qx).max(1.0), (y1 - qy).max(1.0));
    let points: Vec<[f32; 2]> = quad.iter().map(|p| [p[0] - qx, p[1] - qy]).collect();
    // Built where `poll` last settled it; from there it rides a live offset (`Cursor::place`).
    let [x0, y0] = app.cursor.base;
    let quad = rune::canvas(rune::Shape::new().view_box(w, h).fill(points, rgb(app.pal.accent))).w(w).h(h);
    // Settled on an editor cell, the block shows its character in the background colour.
    let (glyph, cursor_font) = if app.cursor.trail.animating() { (None, app.ty.code()) }
        else if let Some(cursor) = app.markdown_cursor() {
            cursor.field.glyph(app).map_or((None, app.ty.code()), |(g,f)| (Some(g),f))
        } else {
            let font = app.active_buffer().filter(|b| crate::editor::markdown::enabled(b) && b.prompt.is_none())
                .map_or_else(|| app.ty.code(), |b| crate::editor::markdown::cursor_font(app, b));
            (app.editor_cursor_glyph(), font)
        };
    // Mounted while placed and blinking by a live opacity: a half period repaints the block
    // alone. Re-running the views for it cost a whole commit twice a second, a missed refresh
    // whenever something else was moving.
    let block = |x: f32, y: f32| el().key("window-cursor").w(w).h(h).absolute(x, y)
        .live_opacity(&app.cursor.blink).live_offset(&app.cursor.offset).instant_changes()
        .child(quad)
        .child_if(glyph.is_some(), || text(glyph.clone().unwrap_or_default())
            .font(cursor_font.lh(h)).color(rgb(app.pal.bg)).absolute(0.0, 0.0));
    // Inside a scroll view the block is clipped to it (its trail too), never over the chrome.
    // Focus changes must not let the trail paint over headers or neighbouring surfaces either.
    let clip = app.cursor_clip();
    // A blink is one frame on, one off: the default enter/exit fade would repaint the window
    // for 0.2 s of every 0.53 s half period while the cursor sits still.
    match clip {
        Some([cx0, cy0, cw, ch]) => el().key("window-cursor-clip").w(cw).h(ch).absolute(cx0, cy0).clip_rounded(0.0)
            .transition(rune::Transition::none())
            .child(block(x0 - cx0, y0 - cy0)),
        None => block(x0, y0).transition(rune::Transition::none()),
    }
}