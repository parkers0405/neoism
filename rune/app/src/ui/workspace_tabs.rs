//! Shared workspace tabs and tab-strip scrolling.

use crate::{app::App, ui::{self, ChildIf, icon, theme::{glyph, rgb}}};
use rune::{El, el, row};

const TAB_ROW_H: f32 = 30.0;

/// A vertical wheel over an overflowing tab strip scrolls it sideways (a horizontal wheel or
/// trackpad keeps its own direction): notches glide on the follow spring, retargeting
/// mid-glide; trackpads move 1:1.
pub fn strip_wheel(app: &mut App, key: &str, e: &rune::WheelEvent, tx: &mut rune::Tx) -> bool {
    let delta = if e.dx.abs() > e.dy.abs() { e.dx } else { e.dy };
    let Some([offset, max]) = app.chrome_scroll.borrow().get(key).copied() else { return false };
    if delta == 0.0 || max <= 0.0 { return false; }
    let base = app.strip_target.as_ref().filter(|(k, t, at)| k == key && at.elapsed().as_secs_f32() < 0.6 && (t - offset).abs() > 0.5)
        .map_or(offset, |(_, t, _)| *t);
    let step = if e.precise { delta } else { delta / 40.0 * 96.0 };
    let target = (base - step).clamp(0.0, max);
    app.strip_target = Some((key.to_owned(), target, std::time::Instant::now()));
    if e.precise { tx.scroll_to(key.to_owned(), target, 0.0); } else { tx.scroll_to_with(key.to_owned(), target, 0.0, crate::ui::follow::SPRING); }
    tx.live_only();
    true
}

pub(crate) fn preview_style(tab: El, active: bool, p: &crate::ui::theme::Palette) -> Result<El, El> {
    use rune::{Color, Cursor};
    let Ok(style) = std::env::var("NEOISM_TAB_PREVIEW") else { return Err(tab); };
    let accent = rgb(p.accent);
    let marks = match style.as_str() {
        "underline" => vec![el().pin(Some(7.0), None, Some(7.0), Some(1.0)).h(2.0).radius(1.0).fill(accent)],
        "dot" => vec![el().pin(Some(2.0), Some(12.0), None, None).w(4.0).h(4.0).radius(2.0).fill(accent)],
        "top" => vec![el().pin(Some(4.0), Some(1.0), Some(4.0), None).h(2.0).fill(accent)],
        "pixel" => vec![
            el().pin(Some(1.0), Some(4.0), None, None).w(7.0).h(7.0).border_sides([2.0, 0.0, 0.0, 2.0], accent),
            el().pin(None, None, Some(1.0), Some(4.0)).w(7.0).h(7.0).border_sides([0.0, 2.0, 2.0, 0.0], accent),
        ],
        _ => return Err(tab),
    };
    Ok(tab.corners([0.0; 4]).fill(if active && style == "top" { rgb(p.surface) } else { Color::TRANSPARENT })
        .cursor(Cursor::Pointer).hover(rgb(p.hover)).children(marks.into_iter().filter(|_| active)))
}

pub(crate) fn view(app: &App, show_qr: bool) -> El {
    let p = crate::shells::chat_first::header_palette(app);
    let mirror = app.chrome_scroll.clone();
    let bar_h = if app.chat_first { 40.0 } else { TAB_ROW_H };
    let mut strip = row().key("workspace-tabs").grow(1.0).min_w(0.0).shrink().h(bar_h).scroll_x()
        .on_scroll_offset(move |pos| { mirror.borrow_mut().insert("workspace-tabs".into(), [pos.offset[0],pos.max[0]]); })
        .on_layout(|a: &mut App, r: [f32; 4]| { a.rects.insert("workspace-tabs".into(), r); }).fill(rgb(p.surface)).items_end()
        .on_wheel(|a: &mut App, e: rune::WheelEvent, tx: &mut rune::Tx| strip_wheel(a, "workspace-tabs", &e, tx));
    if app.chat_first { strip = strip.px(12.0).gap(6.0).center_y().fill(rune::Color::TRANSPARENT); }
    for (index, entry) in app.workspaces.iter().enumerate() {
        let active = index == app.workspace_active;
        let title = if active { app.workspace_name.clone() } else { entry.title.clone() };
        let identity = entry.id.clone();
        let drag_identity = identity.clone();
        let hover_identity = identity.clone();
        let press_identity = identity.clone();
        let close_identity = identity.clone();
        let hovered = app.workspace_hover.as_deref() == Some(identity.as_str());
        // A workspace on a server or an SSH system wears a cloud, a local one its folder.
        let remote = entry.server.is_some();
        let title_key = format!("workspace-tab:{identity}");
        let (title_w, hover_key) = (ui::marquee::natural(&title, app.ty.tab()), title_key.clone());
        let tab = row().key(format!("workspace-tab:{identity}")).h(if app.chat_first { 30.0 } else { TAB_ROW_H }).px(if app.chat_first { 10.0 } else { 14.0 }).gap(8.0).center_y()
            .fill(rgb(if active { p.bg } else { p.surface })).corners([6.0, 6.0, 0.0, 0.0])
            .child(icon(app, if remote { glyph::CLOUD } else { glyph::FOLDER }, 1.25, rgb(p.folder)))
            .child(app.title(&title_key, title, app.ty.tab(), rgb(if active { p.fg } else { p.dim }), Some(180.0)))
            // Touch has no prior hover: retain the hit target, only hide the glyph.
            .child(el().key(format!("workspace-close:{index}")).w(18.0).h(20.0).center()
                .child_if(hovered, || icon(app, glyph::CLOSE, 0.6, rgb(if app.chat_first { p.dim } else { p.red })))
                .on_press(move |a: &mut App| {
                    if let Some(index) = a.workspaces.iter().position(|w| w.id == close_identity) { a.close_workspace(index); }
                }))
            .on_hover_change(move |a: &mut App, inside: bool, _: &mut rune::Tx| {
                if inside { a.workspace_hover = Some(hover_identity.clone()); } else if a.workspace_hover.as_deref() == Some(hover_identity.as_str()) { a.workspace_hover = None; }
                a.title_hover(&hover_key, title_w, inside);
            })
            .on_press(move |a: &mut App| { if !std::mem::take(&mut a.suppress_tab_press) { if let Some(index) = a.workspaces.iter().position(|w| w.id == press_identity) { a.select_workspace(index); } } })
            .on_layout(move |a: &mut App, r: [f32; 4]| {
                a.rects.insert(ui::tab_drag::Source::Workspace(identity.clone()).rect_key(), r);
            });
        let tab = if app.chat_first { preview_style(tab, active, p).unwrap_or_else(|tab| {
            tab.corners([12.0; 4]).cursor(rune::Cursor::Pointer)
                .fill(rgb(if active { p.surface } else { p.bg })).hover(rgb(p.hover)).border(1.0, rgb(p.fg).alpha(if active { 0.18 } else { 0.10 }))
        }) } else { tab };
        let tab = if !app.chat_first || !cfg!(target_os = "ios") {
            tab.on_drag(move |a: &mut App, d: &mut rune::Drag, tx: &mut rune::Tx| a.drag_tab(ui::tab_drag::Source::Workspace(drag_identity.clone()), d, tx))
        } else { tab };
        strip = strip.child(app.tab_slide(ui::tab_drag::Source::Workspace(entry.id.clone()), tab));
    }
    let add = el().key("workspace-new").w(32.0).h(if app.chat_first { 30.0 } else { TAB_ROW_H }).center();
    let add = if app.chat_first { add.label("New workspace tab").radius(10.0).hover(rgb(p.hover)).cursor(rune::Cursor::Pointer) } else { add };
    let strip = strip.child(add.child(icon(app, glyph::PLUS, 0.8, rgb(if app.chat_first { p.dim } else { p.muted })))
        .on_press(App::new_workspace_from_strip)
        .on_layout(|a: &mut App, r: [f32; 4]| { a.rects.insert("workspace-new".into(), r); }));
    // The action stays visible even when the workspace tabs overflow horizontally.
    row().w_full().h(bar_h).fill(if app.chat_first { rune::Color::TRANSPARENT } else { rgb(p.surface) })
        .child_if(show_qr && cfg!(windows), || ui::phone_share::button(app, TAB_ROW_H))
        .child(strip)
        .child_if(show_qr && !cfg!(windows), || ui::phone_share::button(app, TAB_ROW_H))
}
