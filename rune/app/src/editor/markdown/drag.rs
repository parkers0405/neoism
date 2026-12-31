//! Block reordering over Document: no source copy is edited during a gesture.
use super::{App, Buffer, Kind, Layout, Line, Mode, layout, parsed, rgb};
use crate::editor::Document;
use rune::{Drag, El, Phase, Tx, el, text};
use std::{cell::{Cell, RefCell}, ops::Range, rc::Rc};

#[derive(Default)]
pub(super) struct State {
    hover: Cell<Option<usize>>,
    active: RefCell<Option<Gesture>>,
}
struct Gesture {
    revision: u64,
    source: Range<usize>,
    start: [f32; 2],
    point: [f32; 2],
    moved: bool,
    target: Option<(usize, f32)>,
}

/// Partition source, not visual rows. A fence's closing delimiter belongs to the
/// same block; two adjacent fences must never be combined. Unclosed fences own EOF.
pub(super) fn blocks(raw: &[String], lines: &[Line], tables: &[Range<usize>]) -> Vec<Range<usize>> {
    let mut out = Vec::new();
    let mut tables = tables.iter().peekable();
    let mut i = 0;
    while i < raw.len() {
        let start = i;
        if tables.peek().is_some_and(|t| t.start == i) { i = tables.next().unwrap().end; }
        else if matches!(lines[i].kind, Kind::Fence) {
            i += 1;
            while i < raw.len() && matches!(lines[i].kind, Kind::Code { .. }) { i += 1; }
            if i < raw.len() && matches!(lines[i].kind, Kind::Fence) { i += 1; }
        } else if matches!(lines[i].kind, Kind::Frontmatter) {
            i += 1;
            while i < raw.len() && matches!(lines[i].kind, Kind::Frontmatter) { i += 1; }
        } else if matches!(lines[i].kind, Kind::Prose) && !raw[i].trim().is_empty() {
            i += 1;
            while i < raw.len() && matches!(lines[i].kind, Kind::Prose) && !raw[i].trim().is_empty() { i += 1; }
        } else { i += 1; }
        out.push(start..i);
    }
    out
}

fn ranges(buffer: &Buffer) -> Rc<Vec<Range<usize>>> {
    parsed(buffer);
    buffer.markdown_cache.parsed.borrow().as_ref().unwrap().blocks.clone()
}

fn boundary(laid: &Layout, line: usize) -> f32 {
    let i = laid.rows.partition_point(|r| r.line < line);
    laid.rows.get(i).map_or_else(|| laid.rows.last().map_or(24.0, |r| r.y + r.row.height), |r| r.y)
}

fn target(laid: &Layout, blocks: &[Range<usize>], y: f32) -> Option<(usize, f32)> {
    let i = blocks.partition_point(|block| y >= (boundary(laid, block.start) + boundary(laid, block.end)) * 0.5);
    if let Some(block) = blocks.get(i) { return Some((block.start, boundary(laid, block.start))); }
    blocks.last().map(|b| (b.end, boundary(laid, b.end)))
}

fn inside(p: [f32; 2], r: [f32; 4]) -> bool {
    p[0].is_finite() && p[1].is_finite() && p[0] >= r[0] && p[0] < r[0] + r[2]
        && p[1] >= r[1] && p[1] < r[1] + r[3]
}

/// Called ahead of text selection by the Markdown surface only. Consume all
/// subsequent events even after a stale revision, so they cannot become selection.
pub(super) fn event(app: &mut App, d: &Drag, tx: &mut Tx) -> bool {
    let Some(b) = app.active_buffer() else { return false; };
    let state = &b.markdown_cache.drag;
    let point = d.window_point();
    if d.phase == Phase::Down {
        if !b.loaded || b.prompt.is_some() { return false; }
        let Some(rect) = b.view_rect.filter(|r| inside(point, *r)) else { return false; };
        let laid = layout(app, b);
        let x = point[0] - rect[0];
        let s = app.ty.scale();
        if x < laid.left - 28.0 * s || x >= laid.left - 4.0 * s { return false; }
        let y = point[1] - rect[1] + b.scroll.get().0;
        let row = laid.rows.partition_point(|r| r.y <= y).saturating_sub(1);
        let Some(entry) = laid.rows.get(row).filter(|r| y >= r.y && y < r.y + r.row.height) else { return false; };
        let blocks = ranges(b);
        let i = blocks.partition_point(|r| r.end <= entry.line);
        let Some(source) = blocks.get(i).filter(|r| r.contains(&entry.line)).cloned() else { return false; };
        if !entry.row.first || entry.line != source.start { return false; }
        *state.active.borrow_mut() = Some(Gesture { revision: b.doc.revision, source, start: point, point,
            moved: false, target: None });
        app.focus = crate::app::Focus::Content;
        tx.blur();
        return true;
    }
    let Some(mut gesture) = state.active.borrow_mut().take() else { return false; };
    gesture.point = point;
    gesture.moved |= (point[0] - gesture.start[0]).hypot(point[1] - gesture.start[1]) >= 4.0 * app.ty.scale();
    gesture.target = if gesture.revision == b.doc.revision && b.view_rect.is_some_and(|r| inside(point, r)) {
        let rect = b.view_rect.unwrap();
        target(&layout(app, b), &ranges(b), point[1] - rect[1] + b.scroll.get().0)
            .filter(|(at, _)| !(gesture.source.start..=gesture.source.end).contains(at))
    } else { None };
    if d.phase == Phase::Up {
        if d.cancelled() {
            // Rune consumes Escape while the pointer is held. Match the ordinary
            // editor selection path's Vim mode transition on cancelled release.
            app.editor_key(&rune::KeyEvent { key: rune::Key::Escape, mods: Default::default() }, tx);
            return true;
        }
        if gesture.moved {
            if let Some((at, _)) = gesture.target {
                let b = app.active_buffer_mut().unwrap();
                reorder(&mut b.doc, gesture.revision, gesture.source, at);
            }
        }
    } else { *state.active.borrow_mut() = Some(gesture); }
    true
}

fn reorder(doc: &mut Document, revision: u64, source: Range<usize>, at: usize) -> bool {
    if doc.revision != revision || source.is_empty() || source.end > doc.lines.len()
        || at > doc.lines.len() || (source.start..=source.end).contains(&at) { return false; }
    let insert = if at > source.end { at - source.len() } else { at };
    doc.end_insert_group();
    doc.break_undo_group();
    doc.save_undo();
    let moved: Vec<_> = doc.lines.drain(source).collect();
    doc.lines.splice(insert..insert, moved);
    doc.cursor_line = insert;
    doc.visual_anchor = None;
    if doc.mode == Mode::Visual { doc.mode = Mode::Normal; }
    doc.clear_vertical_goal();
    doc.clamp_cursor();
    doc.mark_edited();
    doc.commit_undo();
    true
}

/// Full-width hover area, including the gutter, but no new hit surface over prose.
pub(super) fn row(app: &App, b: &Buffer, laid: &Layout, i: usize, content: El) -> El {
    let entry = &laid.rows[i];
    let path = b.path.clone();
    let s = app.ty.scale();
    let mut row = el().w_full().h(entry.row.height)
        .on_hover_change(move |a: &mut App, inside: bool, _: &mut Tx| {
            if let Some(b) = a.buffers.get(&path) {
                let hover = &b.markdown_cache.drag.hover;
                if inside { hover.set(Some(i)); } else if hover.get() == Some(i) { hover.set(None); }
            }
        }).child(content.absolute(laid.left, 0.0));
    // Hovering any continuation reveals the block's one handle, anchored to its
    // first visual row. Soft wraps and subsequent source lines get no handles.
    let hovered_start = b.markdown_cache.drag.hover.get().and_then(|hover| laid.rows.get(hover)).and_then(|hover| {
        let blocks = ranges(b);
        let block = blocks.get(blocks.partition_point(|r| r.end <= hover.line))?;
        block.contains(&hover.line).then_some(block.start)
    });
    if entry.row.first && hovered_start == Some(entry.line) && b.markdown_cache.drag.active.borrow().is_none() {
        row = row.child(el().key("md-grab").absolute(laid.left - 28.0 * s, 0.0).w(24.0 * s).h(entry.row.height)
            .center().radius(4.0 * s).hover(rgb(app.pal.hover)).cursor(rune::Cursor::Grab)
            .child(text("⠿").font(app.ty.small()).color(rgb(app.pal.muted))));
    }
    row
}

/// Native keyed elements retain Rune's spring position/opacity animation; they
/// live outside the instant-change virtual tiles and never perturb source layout.
pub(super) fn overlay(app: &App, b: &Buffer, pane: El) -> El {
    let active = b.markdown_cache.drag.active.borrow();
    let Some(g) = active.as_ref().filter(|g| g.moved && g.revision == b.doc.revision) else { return pane; };
    let Some(rect) = b.view_rect else { return pane; };
    let laid = layout(app, b);
    let s = app.ty.scale();
    let mut pane = pane;
    if let Some((_, y)) = g.target {
        pane = pane.child(el().key("md-drop-indicator").absolute(laid.left, y - b.scroll.get().0)
            .w(laid.width).h(3.0 * s).radius(1.5 * s).fill(rgb(app.pal.blue))
            .transition(rune::Transition::opacity()));
    }
    // A bounded first-line preview, never a second editable document.
    let projected = parsed(b);
    let first = &projected[g.source.start].text;
    let first = if first.is_empty() { &b.doc.lines[g.source.start] } else { first };
    let preview: String = first.chars().take(72).collect();
    pane.child(el().key("md-drag-ghost").absolute(
        (g.point[0] - rect[0] + 14.0 * s).clamp(0.0, (rect[2] - 220.0 * s).max(0.0)),
        (g.point[1] - rect[1] + 12.0 * s).clamp(0.0, (rect[3] - 46.0 * s).max(0.0)))
        .w(220.0 * s).h(46.0 * s).px(10.0 * s).center_y().clip_rounded(6.0 * s)
        .fill(rgb(app.pal.surface).alpha(0.94)).border(s, rgb(app.pal.blue).alpha(0.5))
        .transition(rune::Transition::opacity())
        .child(text(format!("⠿ {preview}")).font(app.ty.small()).color(rgb(app.pal.fg))))
}