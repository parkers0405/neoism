//! One horizontal position per table, shared by its virtualized row fragments.
use super::{edit, parse};
use crate::{app::App, editor::Buffer, ui::theme::rgb};
use rune::{El, Live, Phase, Tx, WheelEvent, el};
use std::{cell::Cell, ops::Range, rc::Rc};

const BAR: f32 = 16.0;
const END: f32 = 14.0;

pub(super) struct Scroll {
    key: String,
    source: Cell<(f32, f32)>,
    track: Cell<(f32, f32)>,
    pub content: Live<[f32; 2]>,
    thumb: Live<[f32; 2]>,
    bar: Live<[f32; 2]>,
    visible: Live<f32>,
}

impl Scroll {
    fn new(key: String) -> Self {
        Self { key, source: Cell::new((0.0, 0.0)), track: Cell::new((0.0, 0.0)), content: Live::new([0.0, 0.0]),
            thumb: Live::new([0.0, 0.0]), bar: Live::new([0.0, 0.0]), visible: Live::new(0.0) }
    }

    fn place(&self, to: f32) {
        let max = self.source.get().1;
        let to = to.clamp(0.0, max);
        self.source.set((to, max));
        self.content.set([-to, 0.0]);
        self.thumb.set([self.track.get().1 * to / max.max(1.0), 0.0]);
    }
}

#[derive(Clone)]
pub(super) struct Table {
    pub range: Range<usize>,
    pub widths: Vec<f32>,
    pub width: f32,
    pub top: f32,
    pub bottom: f32,
    pub scroll: Rc<Scroll>,
}

impl Table {
    pub fn new(app: &App, buffer: &Buffer, range: Range<usize>, viewport: f32) -> Self {
        let rows: Vec<Vec<String>> = range.clone().filter(|&i| !edit::separator(&buffer.doc.lines[i])).map(|i| {
            edit::cells(&buffer.doc.lines[i]).into_iter().map(|r| parse::inline_line(&buffer.doc.lines[i][r]).text).collect()
        }).collect();
        let widths = crate::agent::table::column_widths(&rows, viewport, app.ty.scale(), app.ty.size * 0.6);
        let width = widths.iter().sum::<f32>();
        let scroll = buffer.markdown_cache.tables.borrow_mut().entry(range.start).or_insert_with(|| {
            Rc::new(Scroll::new(format!("md-table:{}:{}:{}", app.workspace_id, buffer.path, range.start)))
        }).clone();
        let max = if width > viewport + 1.0 { width + END * app.ty.scale() - viewport } else { 0.0 };
        let (thumb, travel) = crate::agent::table::thumb(viewport, viewport, width + END * app.ty.scale(), app.ty.scale());
        scroll.source.set((scroll.source.get().0, max));
        scroll.track.set((thumb, travel));
        scroll.place(scroll.source.get().0);
        Self { range, widths, width, top: 0.0, bottom: 0.0, scroll }
    }

    pub fn offset(&self) -> f32 { self.scroll.source.get().0 }

    pub fn gutter(&self, scale: f32) -> f32 {
        if self.scroll.source.get().1 > 0.0 { (BAR + 4.0) * scale } else { 0.0 }
    }

    pub fn reveal(&self, x: f32, caret_w: f32, viewport: f32, scale: f32) {
        let offset = self.offset();
        if x < offset { self.scroll.place(x - 14.0 * scale); }
        else if x + caret_w > offset + viewport { self.scroll.place(x + caret_w + 14.0 * scale - viewport); }
    }

    pub fn vertical(&self, offset: f32, viewport: f32, scale: f32) {
        // Follow the viewport while the table continues below it, then settle
        // into the reserved footer without covering the closing border.
        let top = (self.bottom - offset).min(viewport - BAR * scale).max(self.top - offset);
        let visible = self.scroll.source.get().1 > 0.0 && top < viewport
            && top + BAR * scale > 0.0 && self.bottom + BAR * scale > offset;
        self.scroll.bar.set([0.0, top]);
        self.scroll.visible.set(if visible { 1.0 } else { 0.0 });
    }
}

pub(super) fn row(buffer: &Buffer, table: &Table, grid: El, viewport: f32, height: f32) -> El {
    let path = buffer.path.clone();
    let start = table.range.start;
    let group = format!("{}:hover", table.scroll.key);
    el().w(viewport).h(height).clip_rounded(0.0).hover_group_shared(group)
        .on_wheel(move |a: &mut App, event: WheelEvent, tx: &mut Tx| wheel(a, &path, start, event, tx))
        .child(grid.live_offset(&table.scroll.content))
}

pub(super) fn bar(app: &App, table: &Table, viewport: f32, left: f32) -> El {
    let s = app.ty.scale();
    let scroll = table.scroll.clone();
    let thumb = scroll.track.get().0;
    let group = format!("{}:hover", scroll.key);
    let wheeled = app.table_active.as_ref().is_some_and(|(key, _)| *key == scroll.key);
    let pill = |w: f32, color| el().w(w).h(5.0 * s).radius(2.5 * s).fill(color);
    let key = scroll.key.clone();
    el().key(format!("{key}:bar")).w(viewport).h(BAR * s).absolute(left, 0.0).instant_changes()
        .live_offset(&scroll.bar).live_opacity(&scroll.visible).hover_group_shared(group)
        .child(el().w(viewport).h(12.0 * s).absolute(0.0, 2.0 * s).radius(4.0 * s)
            .fill(rgb(app.pal.surface).alpha(0.94)).group_opacity(if wheeled { 1.0 } else { 0.0 }, 1.0))
        .child(pill(viewport, rgb(app.pal.border).alpha(0.72)).absolute(0.0, 5.5 * s).group_opacity(if wheeled { 1.0 } else { 0.0 }, 1.0))
        .child(pill(thumb, rgb(app.pal.fg).alpha(0.78)).absolute(0.0, 5.5 * s).live_offset(&scroll.thumb)
            .group_opacity(if wheeled { 1.0 } else { 0.0 }, 1.0))
        .on_drag(move |a: &mut App, drag: &mut rune::Drag, tx: &mut Tx| {
            a.scrollers.stop(&key);
            tx.live_only();
            if drag.phase == Phase::Down {
                let at = scroll.thumb.get()[0];
                drag.data = if drag.x >= at && drag.x <= at + thumb { drag.x - at } else { thumb / 2.0 };
            }
            let travel = scroll.track.get().1;
            if travel > 0.0 { scroll.place(((drag.x - drag.data) / travel).clamp(0.0, 1.0) * scroll.source.get().1); }
        })
}

fn wheel(app: &mut App, path: &str, start: usize, event: WheelEvent, tx: &mut Tx) -> bool {
    let Some(scroll) = app.buffers.get(path).and_then(|b| b.markdown_cache.tables.borrow().get(&start).cloned()) else { return false };
    if scroll.source.get().1 <= 0.0 { return app.editor_wheel(path, event, tx); }
    app.table_active = Some((scroll.key.clone(), std::time::Instant::now()));
    if event.precise && !event.momentum && event.phase == rune::GesturePhase::Began { app.scrollers.stop(&scroll.key); }
    let Some((horizontal, event)) = app.table_gesture.wheel(&scroll.key, event, std::time::Instant::now()) else { tx.live_only(); return true };
    if !horizontal { return app.editor_wheel(path, event, tx); }
    app.scrollers.stop(&super::super::view::scroll_key(&app.workspace_id, path));
    let delta = if event.dx.abs() > event.dy.abs() { event.dx } else { event.dy };
    let delta = if event.precise && !cfg!(target_os = "macos") { delta * 2.0 } else { delta };
    let source = scroll.clone();
    app.scrollers.own(&scroll.key);
    let line_h = super::super::view::line_height(app);
    app.scrollers.sideways(&scroll.key, &event, delta, 3.0 * line_h, Rc::new(move || source.source.get()), tx);
    tx.live_only();
    true
}

pub(crate) fn table_wheel(app: &mut App, start: usize, event: WheelEvent, tx: &mut Tx) -> bool {
    let Some(buffer) = app.active_buffer() else { return false };
    if !super::enabled(buffer) { return false; }
    let path = buffer.path.clone();
    super::layout(app, buffer);
    wheel(app, &path, start, event, tx)
}

pub(crate) fn place(app: &App, step: &crate::ui::scroll::Move) -> bool {
    if !step.key.starts_with("md-table:") { return false; }
    for buffer in app.buffers.values() {
        for scroll in buffer.markdown_cache.tables.borrow().values() {
            if scroll.key == step.key { scroll.place(step.to); return true; }
        }
    }
    true
}