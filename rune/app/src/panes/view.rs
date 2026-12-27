//! A single pane uses the shell's header strip. Several panes use the solver with 4 pt gaps, each
//! framed (1 pt, 14 pt corners; the focused pane's frame in the border colour, the rest in the
//! surface colour) with its own tab row. Dividers in the gaps drag to resize.

use super::{Divider, Pane, PaneId};
use crate::app::{App, Focus};
use crate::tabs::TabKind;
use crate::ui::icon;
use crate::ui::theme::{glyph, rgb};
use rune::{Color, Cursor, Drag, El, Phase, Tx, col, el, row, text};

pub const TAB_ROW_H: f32 = 44.0;
pub const GAP: f32 = 4.0;
const FRAME_RADIUS: f32 = 14.0;

pub(crate) fn view(app: &App, width: f32, render: fn(&App, f32) -> El) -> El {
    let area = col().key("panes").w_full().grow(1.0).shrink()
        .on_layout(|a: &mut App, r: [f32; 4]| { a.rects.insert("panes-area".into(), r); });
    // A dragged tab over a drop zone shows the layout its release would give.
    let drag = app.tab_drag.as_ref().filter(|d| d.splitting());
    let layout = drag.and_then(|d| d.preview()).unwrap_or(&app.layout);
    if !layout.is_split() {
        if !app.layout.is_split() { return area.child(render(app, width).w_full().grow(1.0).shrink()); }
        // A drop preview can temporarily merge the last two framed panes.
        let pane = layout.focused();
        let area = area.child(tab_row(app, pane, false)).child(content(app, pane, width, render));
        return match drag_anchor(app, layout) { Some(anchor) => area.child(anchor), None => area };
    }
    let s = app.ty.scale();
    let h = app.rects.get("panes-area").map_or(app.window[1], |r| r[3]);
    let (rects, dividers) = layout.solve([0.0, 0.0, width, h], GAP * s);
    let mut area = area;
    for (id, rect) in &rects {
        let Some(pane) = layout.pane(*id) else { continue };
        let focused = *id == layout.focus;
        let id = *id;
        let frame = col().key(format!("pane:{id}")).w(rect[2]).h(rect[3]).absolute(rect[0], rect[1])
            .radius(FRAME_RADIUS * s).clip_rounded(FRAME_RADIUS * s).fill(app.surface(app.pal.bg))
            .border(s, rgb(if focused { app.pal.border } else { app.pal.surface }))
            .on_layout(move |a: &mut App, r: [f32; 4]| { a.rects.insert(format!("pane:{id}"), r); })
            // A press anywhere in a pane focuses it (surfaces that consume presses focus their
            // pane through their own handlers or the field-focus sync).
            .on_press(move |a: &mut App| a.focus_pane(id))
            .child(tab_row(app, pane, true))
            .child(content(app, pane, (rect[2] - 2.0 * s).max(0.0), render));
        // Panes ease to a previewed drop and back; every other layout change lands at once.
        let frame = if drag.is_some() { frame.motion(crate::ui::tab_drag::PREVIEW) } else { frame };
        area = area.child(frame);
    }
    for divider in dividers {
        area = area.child(divider_view(app, divider));
    }
    if let Some(anchor) = drag_anchor(app, layout) { area = area.child(anchor); }
    area
}

/// The hidden stand-in a dragged tab leaves on the key path it was pressed on (see
/// `TabDrag::anchor`).
fn anchor_tab(tab: u64) -> El {
    el().key(format!("pane-tab:{tab}")).w(0.0).h(0.0).opacity(0.0)
        .on_drag(move |a: &mut App, d: &mut Drag, tx: &mut Tx| a.drag_tab(crate::ui::tab_drag::Source::Buffer(tab), d, tx))
}

/// Keep a disappearing frame's drag path alive. Unframed drags retain the shell header.
fn drag_anchor(app: &App, layout: &super::Layout) -> Option<El> {
    let (tab, home, framed) = app.tab_drag.as_ref()?.anchor()?;
    if !framed || (layout.is_split() && layout.pane(home).is_some()) { return None; }
    let strip = el().key(format!("pane-tab-strip:{}:{home}", app.workspace_id)).w(0.0).h(0.0)
        .child(row().key(format!("pane-tabs:{home}")).child(anchor_tab(tab)));
    Some(el().key(format!("pane:{home}")).w(0.0).h(0.0).absolute(0.0, 0.0).child(strip))
}

fn divider_view(app: &App, divider: Divider) -> El {
    let horizontal = divider.axis == super::Axis::Horizontal;
    let [x, y, w, h] = divider.rect;
    let (path, gap, available, ratio) = (divider.path, divider.gap, divider.available.max(1.0), divider.ratio);
    el().key(format!("pane-divider:{path:?}:{gap}")).w(w).h(h).absolute(x, y)
        .hover(rgb(app.pal.border))
        .cursor(if horizontal { Cursor::ResizeColumn } else { Cursor::ResizeRow })
        .on_drag(move |a: &mut App, d: &mut Drag, _: &mut Tx| {
            if d.phase == Phase::Down { d.data = ratio; }
            let travel = if horizontal { d.dx } else { d.dy };
            a.layout.set_ratio(&path, gap, d.data + travel / available);
        })
}

/// A pane's tab strip. Only the focused pane's tabs carry the chrome cursor's rects.
pub(crate) fn tab_row(app: &App, pane: &Pane, framed: bool) -> El {
    let p = crate::shells::chat_first::header_palette(app);
    let s = app.ty.scale();
    let mut tabs = row().key(format!("pane-tabs:{}", pane.id)).w_full().h(TAB_ROW_H).px(12.0).gap(6.0).center_y();
    if framed { tabs = tabs.corners([6.0 * s, 6.0 * s, 0.0, 0.0]); }
    let pane_id = pane.id;
    for (slot, tab_id) in pane.tabs.iter().enumerate() {
        let Some(index) = app.tabs.iter().position(|t| t.id == *tab_id) else { continue };
        let tab = &app.tabs[index];
        let selected = slot == pane.active;
        let (g, color) = match &tab.kind {
            TabKind::Home => (glyph::HOME, rgb(p.fg)),
            TabKind::Database { .. } => ("\u{f1c0}", rgb(p.blue)),
            TabKind::GitDiff => ("\u{e725}", rgb(p.blue)),
            TabKind::Skills => ("\u{f02d}", rgb(p.blue)),
            TabKind::Automations => ("\u{f017}", rgb(p.blue)),
            TabKind::Image { .. } => (crate::image_viewer::ICON, rgb(p.cyan)),
            TabKind::Terminal => ("\u{f489}", rgb(p.accent)),
            TabKind::Agent { .. } => ("\u{f0a1e}", rgb(p.fg)),
            TabKind::Editor { path } => {
                let (glyph, color) = crate::ui::icons::for_file(path.rsplit('/').next().unwrap_or(path));
                (glyph, rgb(color))
            }
        };
        let fg = rgb(if selected { p.fg } else { p.dim });
        let tab_id = *tab_id;
        // A title cut short slides to show the rest while the pointer is on its tab.
        let (title, title_key) = (app.tab_title(tab), format!("pane-tab:{tab_id}"));
        let (title_w, hover_key) = (crate::ui::marquee::natural(&title, app.ty.tab()), title_key.clone());
        let mut item = row().key(format!("pane-tab:{tab_id}")).h(34.0).px(11.0).gap(8.0).center_y()
            .max_w(212.5)
            .fill(if selected { rgb(p.surface) } else { Color::TRANSPARENT })
            .child(if let Some(program) = app.tab_program(tab_id).filter(|_| matches!(tab.kind, TabKind::Home | TabKind::Terminal)) {
                // A coding-agent TUI shows its own logo until it exits.
                match app.tools.icons.agent(Some(program)) {
                    Some(image) => el().key(format!("pane-tab-icon:{tab_id}:{program}")).w(13.0 * s).h(13.0 * s).pixels(image.pixels()),
                    None => text(g).font(app.ty.icon_sized(13.0)).color(color),
                }
            } else if matches!(tab.kind, TabKind::Agent { .. }) {
                crate::ui::agent_tab_mark(app, &tab.kind, &format!("pane-tab-icon:{tab_id}"))
            } else { text(g).font(app.ty.icon_sized(13.0)).color(color) })
            .child(app.title(&title_key, title, app.ty.tab(), fg, None))
            .on_hover_change(move |a: &mut App, inside: bool, _: &mut rune::Tx| {
                if inside { a.tab_hover = Some(tab_id); } else if a.tab_hover == Some(tab_id) { a.tab_hover = None; }
                a.title_hover(&hover_key, title_w, inside);
            })
            .on_press(move |a: &mut App| { if !std::mem::take(&mut a.suppress_tab_press) { a.select_tab(tab_id); a.focus = Focus::Content; } });
        item = crate::ui::workspace_tabs::preview_style(item, selected, p).unwrap_or_else(|item| {
            item.radius(10.0).cursor(Cursor::Pointer).hover(rgb(p.hover))
                .border(1.0, if selected { rgb(p.fg).alpha(0.18) } else { Color::TRANSPARENT })
        });
        if !cfg!(target_os = "ios") {
            item = item.on_drag(move |a: &mut App, d: &mut Drag, tx: &mut Tx| a.drag_tab(crate::ui::tab_drag::Source::Buffer(tab_id), d, tx));
        }
        // By the tab's id, never its index: an index changes meaning when a tab elsewhere
        // closes or moves without this rect changing (and so without this firing again).
        item = item.on_layout(move |a: &mut App, r: [f32; 4]| {
            a.rects.insert(crate::ui::tab_drag::Source::Buffer(tab_id).rect_key(), r);
        });
        let modified = match &tab.kind {
            TabKind::Editor { path } => app.buffers.get(path).is_some_and(crate::editor::Buffer::dirty),
            _ => false,
        };
        // Keep the close hit target alive before hover so a finger's first tap can close it.
        let mut close = el().key(format!("pane-close:{tab_id}")).w(18.0).h(18.0).center()
            .on_press(move |a: &mut App| {
                if let Some(index) = a.tabs.iter().position(|t| t.id == tab_id) { a.close_tab(index); }
            });
        if modified && app.tab_hover != Some(tab_id) {
            // Unsaved: a yellow dot in a soft halo takes the close glyph's place (`buffer_tabs`).
            close = close.child(el().w(12.0).h(12.0).radius(6.0).center().fill(rgb(p.yellow).alpha(0.22))
                .child(el().w(8.0).h(8.0).radius(4.0).fill(rgb(p.yellow))));
        } else if app.tab_hover == Some(tab_id) || selected {
            close = close.child(icon(app, glyph::CLOSE, 0.6, rgb(p.dim)));
        }
        item = item.child(close);
        tabs = tabs.child(app.tab_slide(crate::ui::tab_drag::Source::Buffer(tab_id), item));
    }
    // The dragged tab is previewed in another pane: its stand-in stays in this strip.
    if let Some((tab, home, was_framed)) = app.tab_drag.as_ref().and_then(|d| d.anchor()) {
        if home == pane_id && was_framed == framed && !pane.tabs.contains(&tab) { tabs = tabs.child(anchor_tab(tab)); }
    }
    let new_tab = el().key(format!("pane-new:{pane_id}")).w(32.0).h(32.0).center()
        .child(icon(app, glyph::PLUS, 0.8, rgb(p.dim)))
        .on_press(move |a: &mut App| {
            a.focus_pane(pane_id);
            crate::shells::chat_first::new_chat_tab(a);
        })
        .label("New chat tab").radius(10.0).hover(rgb(p.hover)).cursor(Cursor::Pointer)
        .on_layout(move |a: &mut App, r: [f32; 4]| { a.rects.insert(format!("pane-new:{pane_id}"), r); });
    let strip_key = format!("pane-tab-strip:{}:{pane_id}", app.workspace_id);
    let mirror = app.chrome_scroll.clone();
    let mirror_key = strip_key.clone();
    let wheel_key = strip_key.clone();
    el().key(strip_key).w_full().h(TAB_ROW_H).scroll_x()
        .on_wheel(move |a: &mut App, e: rune::WheelEvent, tx: &mut Tx| crate::ui::workspace_tabs::strip_wheel(a, &wheel_key, &e, tx))
        .on_scroll_offset(move |pos| { mirror.borrow_mut().insert(mirror_key.clone(), [pos.offset[0],pos.max[0]]); })
        .on_layout(move |a: &mut App, r: [f32; 4]| { a.rects.insert(format!("pane-tab-strip:{pane_id}"), r); })
        .child(tabs.child(new_tab))
}

/// The pane's active tab's surface. Unfocused panes draw theirs through `render_tab`, so the
/// surfaces' `active_tab()` reads the tab being drawn.
fn content(app: &App, pane: &Pane, width: f32, render: fn(&App, f32) -> El) -> El {
    let Some(index) = pane.active_tab().and_then(|id| app.tabs.iter().position(|t| t.id == id)) else {
        return el().w_full().grow(1.0).fill(app.surface(app.pal.bg));
    };
    let background = index != app.active;
    let previous = app.render_tab.replace(background.then_some(index));
    let tab = &app.tabs[index];
    let surface = render(app, width);
    app.render_tab.set(previous);
    // Management callbacks target the focused input slots. Let the frame take the
    // first press and restore those slots before enabling the page's controls.
    let surface = if background && matches!(tab.kind, TabKind::Skills | TabKind::Automations) {
        surface.inert()
    } else { surface };
    surface.key(format!("pane-content:{}", tab.id)).grow(1.0).shrink().w_full()
}

/// The panes' laid-out rects, for directional focus.
pub fn pane_rects(app: &App) -> Vec<(PaneId, [f32; 4])> {
    app.layout.panes().iter().filter_map(|p| app.rects.get(&format!("pane:{}", p.id)).map(|r| (p.id, *r))).collect()
}
