//! The editor document owns the bytes, history and save baseline. DrawPane is a
//! projection of one revision, including any uncommitted pointer preview.
use super::{Buffer, Document};
use crate::app::{App, Focus};
use crate::ui::theme::{NERD, rgb};
use neoism_drawing::toolbar::{ToolbarItem, build_toolbar};
use neoism_drawing::{self as draw, DrawGesture, DrawPane, Scene, ShapeKind, Tool, Vec2};
use rune::tok::TextStyle;
use rune::{Color, Drag, El, Key, Phase, Shape, Tx, WheelEvent, canvas, col, el, row, text};
use serde_json::Value;
use std::collections::HashSet;
use std::path::Path;

pub(super) fn enabled(b: &Buffer) -> bool {
    draw::is_neodraw_path(Path::new(&b.path))
}

pub(super) struct State {
    revision: u64,
    paint_version: u64,
    pane: DrawPane,
    committed: Scene,
    layout_dirty: bool,
}

// Serde ignores unknown fields. Don't silently drop them on the next stroke.
fn check_fields(source: &Value, encoded: &Value) -> bool {
    match source {
        Value::Object(fields) => fields.iter().all(|(k, v)| {
            encoded.get(k).is_some_and(|out| check_fields(v, out))
                || (v.is_null() && ((k == "fill" && encoded.get("stroke").is_some())
                    || (k == "width" && encoded["type"] == "text")))
        }),
        Value::Array(items) => items.iter().enumerate().all(|(i, v)| check_fields(v, &encoded[i])),
        Value::Number(_) => encoded.is_number(),
        _ => true,
    }
}

fn parse(source: &str) -> Result<Scene, String> {
    if source.trim().is_empty() { return Ok(Scene::empty()); }
    let raw: Value = serde_json::from_str(source).map_err(|e| e.to_string())?;
    // The colour parser slices hex digits at byte offsets.
    for shape in raw["shapes"].as_array().into_iter().flatten() {
        for field in ["stroke", "fill"] {
            if shape["style"][field].as_str().is_some_and(|s| !s.is_ascii()) {
                return Err("Invalid hex colour".into());
            }
        }
    }
    let scene = Scene::from_json(source)?;
    if scene.version != draw::SCENE_VERSION {
        return Err(format!("Unsupported drawing version {}", scene.version));
    }
    let mut ids = HashSet::new();
    if scene.shapes.iter().any(|s| !ids.insert(s.id) || s.id.0 == u64::MAX) {
        return Err("Duplicate or exhausted shape IDs".into());
    }
    let encoded = serde_json::to_value(&scene).map_err(|e| e.to_string())?;
    if !check_fields(&raw, &encoded) {
        return Err("Unsupported drawing fields or coordinates".into());
    }
    Ok(scene)
}

fn sync(b: &Buffer) {
    let mut slot = b.drawing.borrow_mut();
    if slot.as_ref().is_some_and(|s| s.revision == b.doc.revision) { return; }
    let mut pane = DrawPane::new(b.path.clone().into());
    match parse(&b.doc.text_for_disk()) {
        Ok(scene) => pane.scene = scene,
        Err(error) => pane.error = Some(error),
    }
    if let Some(old) = slot.as_ref() {
        pane.camera = old.pane.camera;
        pane.tool = old.pane.tool;
        pane.style_defaults = old.pane.style_defaults.clone();
        pane.fit_pending = old.pane.error.is_some() || old.pane.fit_pending;
    } else {
        pane.fit_pending = true;
    }
    let committed = pane.scene.clone();
    *slot = Some(Box::new(State {
        pane, committed, revision: b.doc.revision, paint_version: 0, layout_dirty: true,
    }));
}

pub(super) fn can_save(b: &Buffer) -> bool {
    sync(b);
    b.drawing.borrow().as_ref().is_some_and(|s| s.pane.error.is_none() && !s.pane.pointer_active())
}

impl State {
    fn layout(&mut self, rect: [f32; 4]) {
        let pane = &mut self.pane;
        pane.last_rect = Some(rect);
        if self.layout_dirty {
            pane.prepare_text_layouts(|s, size| rune::text::advance(s, TextStyle::new(size, 400.0)));
            self.layout_dirty = false;
        }
        if pane.fit_pending && rect[2] > 0.0 && rect[3] > 0.0 {
            pane.fit_to_view(rect);
            pane.fit_pending = false;
        }
    }

    fn commit(&mut self, doc: &mut Document, typing: bool) -> Result<(), String> {
        let pane = &mut self.pane;
        // Use only the document's undo stack, including the daemon's shared history.
        pane.history = Default::default();
        if !pane.dirty && self.committed.shapes.len() == pane.scene.shapes.len() { return Ok(()); }
        pane.dirty = false;
        self.layout_dirty = true;
        if pane.scene == self.committed { return Ok(()); }
        // A new, still empty text caret is UI, not a document edit.
        if pane.editing_text.is_some_and(|id| !self.committed.shapes.iter().any(|s| s.id == id)
            && pane.scene.shapes.iter().any(|s| s.id == id
                && matches!(&s.kind, ShapeKind::Text { content, .. } if content.is_empty()))) {
            return Ok(());
        }
        let source = serde_json::to_string_pretty(&pane.scene).map_err(|e| e.to_string())?;
        if Scene::from_json(&source)? != pane.scene || pane.scene.shapes.iter().any(|s| s.id.0 == u64::MAX) {
            return Err("Cannot represent this edit in the drawing format".into());
        }
        let lines: Vec<_> = source.lines().map(str::to_owned).collect();
        if lines == doc.lines { return Ok(()); }
        if typing { doc.begin_insert_group(); } else { doc.save_undo(); }
        doc.lines = lines;
        doc.clamp_cursor();
        doc.mark_edited();
        doc.commit_undo();
        self.revision = doc.revision;
        self.committed.clone_from(&pane.scene);
        Ok(())
    }
}

fn edit(b: &mut Buffer, typing: bool, action: impl FnOnce(&mut DrawPane)) {
    if !enabled(b) || !b.loaded || b.error.is_some() { return; }
    sync(b);
    let Some(state) = b.drawing.get_mut().as_mut() else { return };
    if state.pane.error.is_some() { return; }
    action(&mut state.pane);
    state.paint_version = state.paint_version.wrapping_add(1);
    state.layout_dirty |= state.pane.dirty;
    if state.pane.pointer_active() { return; }
    let typing = typing && state.pane.editing();
    if !typing { b.doc.end_insert_group(); }
    let revision = b.doc.revision;
    if let Err(error) = state.commit(&mut b.doc, typing) {
        *b.drawing.get_mut() = None;
        b.message = Some(error);
    } else if b.doc.revision != revision {
        b.message = None;
    }
}

pub(super) fn paste(b: &mut Buffer, value: &str) {
    edit(b, true, |p| { if !p.pointer_active() { p.insert_text(value); } });
}

pub(super) fn key(app: &mut App, event: &rune::KeyEvent) -> bool {
    let mods = event.mods;
    if mods.logo || mods.ctrl {
        let command = match &event.key {
            Key::Command(c) => Some(*c),
            Key::Text(t) => t.chars().next(),
            _ => None,
        }.map(|c| c.to_ascii_lowercase());
        match command {
            Some('s') => app.save_active(),
            Some('z' | 'y') => {
                if let Some(b) = app.active_buffer_mut().filter(|b| b.loaded && b.error.is_none() && can_save(b)) {
                    if mods.shift || command == Some('y') { b.doc.redo(); } else { b.doc.undo(); }
                }
            }
            Some('a') => if let Some(b) = app.active_buffer_mut() {
                edit(b, false, |p| if !p.editing() && !p.pointer_active() { p.select_all(); });
            },
            _ => return false,
        }
        return true;
    }
    if mods.alt { return false; }
    let Some(b) = app.active_buffer_mut() else { return false };
    edit(b, !matches!(event.key, Key::Escape), |p| {
        if p.pointer_active() { return; }
        match &event.key {
            Key::Escape => { p.cancel(); }
            Key::Backspace if p.editing() => { p.text_backspace(); }
            Key::Enter if p.editing() => { p.text_newline(); }
            Key::Text(t) if p.editing() => { p.insert_text(t); }
            Key::Delete | Key::Backspace if !p.editing() => { p.delete_selection(); }
            Key::Text(t) => match t.as_str() {
                "v" => p.set_tool(Tool::Select), "h" => p.set_tool(Tool::Hand),
                "p" => p.set_tool(Tool::Pen), "r" => p.set_tool(Tool::Rect),
                "e" => p.set_tool(Tool::Ellipse), "a" => p.set_tool(Tool::Arrow),
                "l" => p.set_tool(Tool::Line), "t" => p.set_tool(Tool::Text),
                "0" => p.fit_pending = true,
                _ => {}
            },
            _ => {}
        }
    });
    true
}

fn focus(app: &mut App, tab: u64, tx: &mut Tx) {
    app.select_tab(tab);
    app.focus = Focus::Content;
    tx.blur();
}

fn drag(b: &mut Buffer, d: &Drag) {
    if d.cancelled() {
        // Move and resize preview directly in the scene. Discard both, not
        // just the gesture flag, without touching document history.
        if let Some(s) = b.drawing.get_mut().as_mut() {
            s.pane.cancel();
            s.pane.scene.clone_from(&s.committed);
            s.pane.dirty = false;
            s.paint_version = s.paint_version.wrapping_add(1);
            s.layout_dirty = true;
        }
        return;
    }
    edit(b, false, |p| {
        let [x, y] = d.window_point();
        if d.phase == Phase::Down {
            let Some(rect) = p.last_rect else { return };
            if d.clicks == 2 && matches!(p.tool, Tool::Select | Tool::Text) {
                p.double_click(x, y);
            } else {
                // DrawPane reserves the bottom of its rect for a floating bar.
                // Rune lays the buttons out separately above the viewport.
                let mut hit_rect = rect;
                hit_rect[3] += 80.0;
                p.last_rect = Some(hit_rect);
                p.begin_pointer(x, y, false);
                p.last_rect = Some(rect);
            }
        } else if p.pointer_active() {
            if d.phase != Phase::Up || d.dx != 0.0 || d.dy != 0.0 { p.drag_pointer(x, y); }
            if d.phase == Phase::Up { p.end_pointer(); }
        }
    });
}

fn ink(c: draw::Color, opacity: f32) -> Color {
    rgb(u32::from_be_bytes([0, c.r, c.g, c.b])).alpha(c.a as f32 / 255.0 * opacity.clamp(0.0, 1.0))
}

fn toolbar(app: &App, pane: &DrawPane) -> El {
    let tab = app.active_tab().id;
    let mut bar = row().w_full().flex_wrap().gap(3.0).padding(5.0).center_y();
    for (i, button) in build_toolbar([0.0; 4]).buttons.into_iter().enumerate() {
        let item = button.item;
        let (active, icon) = match item {
            ToolbarItem::Tool(tool) => (pane.tool == tool, text(button.glyph)
                .font(TextStyle::new(14.0, 400.0).family(NERD)).color(rgb(app.pal.fg))),
            ToolbarItem::Color(color) => (pane.style_defaults.stroke == color,
                el().w(14.0).h(14.0).radius(7.0).fill(ink(color, 1.0))),
            ToolbarItem::Size(size) => (pane.style_defaults.width == size,
                text(button.glyph).font(app.ty.small()).color(rgb(app.pal.fg))),
        };
        let mut cell = el().key(format!("draw-button:{i}")).w(26.0).h(26.0).radius(5.0).center()
            .cursor(rune::Cursor::Pointer).hover(rgb(app.pal.fg).alpha(0.12)).child(icon);
        if active { cell = cell.border(1.0, rgb(app.pal.accent)).fill(rgb(app.pal.accent).alpha(0.17)); }
        bar = bar.child(cell.on_press_tx(move |a: &mut App, tx| {
            focus(a, tab, tx);
            if let Some(b) = a.active_buffer_mut() {
                edit(b, false, |p| if !p.pointer_active() { p.apply_toolbar_item(item); });
            }
        }));
    }
    bar.child(el().key("draw-fit").h(26.0).px(6.0).center().cursor(rune::Cursor::Pointer)
        .child(text(format!("Fit · {:.0}%", pane.camera.zoom * 100.0)).font(app.ty.small()).color(rgb(app.pal.dim)))
        .on_press_tx(move |a: &mut App, tx| {
            focus(a, tab, tx);
            if let Some(b) = a.active_buffer_mut() { edit(b, false, |p| p.fit_pending = true); }
        }))
}

pub(super) fn view(app: &App, b: &Buffer) -> El {
    sync(b);
    let mut slot = b.drawing.borrow_mut();
    let s = slot.as_mut().unwrap();
    if let Some(error) = &s.pane.error {
        return col().w_full().grow(1.0).padding(24.0)
            .child(text(format!("Cannot edit drawing: {error}")).font(app.ty.body()).color(rgb(app.pal.red)).wrap());
    }
    if let Some(rect) = b.view_rect { s.layout(rect); }
    let tab = app.active_tab().id;
    let path = b.path.clone();
    let wheel_path = path.clone();
    let pinch_path = path.clone();
    let mut area = el().key(format!("draw-canvas:{tab}")).w_full().grow(1.0).clip_rounded(0.0)
        .fill(rgb(0x20232b))
        .on_layout(move |a: &mut App, r| {
            if let Some(b) = a.buffers.get_mut(&path) { b.view_rect = Some(r); }
        })
        .on_drag(move |a: &mut App, d: &mut Drag, tx: &mut Tx| {
            if d.phase == Phase::Down { focus(a, tab, tx); }
            if a.active_tab().id == tab && let Some(b) = a.active_buffer_mut() { drag(b, d); }
        })
        .on_wheel(move |a: &mut App, e: WheelEvent, _: &mut Tx| {
            if let Some(b) = a.buffers.get_mut(&wheel_path) {
                edit(b, false, |p| {
                    if p.pointer_active() { return; }
                    if e.precise && !e.mods.ctrl && !e.mods.logo { p.pan_by(e.dx, e.dy); }
                    else if let Some(r) = p.last_rect { p.zoom_at(r[0]+e.x, r[1]+e.y, (e.dy * 0.003).exp()); }
                });
            }
            true
        })
        .on_magnify(move |a: &mut App, e: rune::MagnifyEvent, _: &mut Tx| {
            if let Some(b) = a.buffers.get_mut(&pinch_path) {
                edit(b, false, |p| if !p.pointer_active() && let Some(r) = p.last_rect {
                    p.zoom_at(r[0]+e.x, r[1]+e.y, 1.0 + e.delta);
                });
            }
            true
        });
    if let Some([_, _, w, h]) = b.view_rect && w > 0.0 && h > 0.0 {
        // Chat streaming and cursor animation must not retessellate an idle drawing.
        let version = (s.revision, s.paint_version, w.to_bits(), h.to_bits());
        area = area.child(rune::memo(format!("drawing:{tab}:{}", b.path), version, || {
            paint(el().absolute(0.0, 0.0).w(w).h(h), &s.pane, w, h)
        }));
    }
    col().w_full().grow(1.0).child(toolbar(app, &s.pane)).child(area)
}

fn screen(camera: draw::Camera, v: Vec2) -> [f32; 2] {
    let p = camera.world_to_screen(v);
    [p.x, p.y]
}

fn box_points([x, y]: [f32; 2], [r, b]: [f32; 2]) -> [[f32; 2]; 4] {
    [[x, y], [r, y], [r, b], [x, b]]
}

fn vector(mut layer: Shape, camera: draw::Camera, s: &draw::Shape) -> Shape {
    let style = &s.style;
    let stroke = ink(style.stroke, style.opacity);
    let width = style.width * camera.zoom;
    let closed = matches!(s.kind, ShapeKind::Rect { .. } | ShapeKind::Ellipse { .. } | ShapeKind::Polygon { .. });
    let points: Vec<_> = match &s.kind {
        ShapeKind::Rect { .. } | ShapeKind::Ellipse { .. } => {
            let bounds = s.bounds();
            let [x, y] = screen(camera, bounds.min);
            let [r, b] = screen(camera, bounds.max);
            let (rx, ry) = if let ShapeKind::Rect { corner, .. } = s.kind {
                let radius = (corner * camera.zoom).min((r-x).min(b-y) * 0.5).max(0.0);
                (radius, radius)
            } else { ((r-x)*0.5, (b-y)*0.5) };
            if rx == 0.0 || ry == 0.0 { box_points([x,y], [r,b]).to_vec() } else {
                let mut points = Vec::new();
                let steps = (rx.max(ry).sqrt().ceil() as usize).clamp(4, 48);
                for (i, [cx, cy]) in [[r-rx,b-ry], [x+rx,b-ry], [x+rx,y+ry], [r-rx,y+ry]].into_iter().enumerate() {
                    for step in 0..=steps {
                        let angle = (i as f32 + step as f32 / steps as f32) * std::f32::consts::FRAC_PI_2;
                        points.push([cx + rx*angle.cos(), cy + ry*angle.sin()]);
                    }
                }
                points
            }
        }
        ShapeKind::Text { .. } => return layer,
        ShapeKind::Line { points } | ShapeKind::Polygon { points } |
        ShapeKind::Freehand { points } | ShapeKind::Arrow { points, .. } => {
            points.iter().map(|&v| screen(camera, v)).collect()
        }
    };
    if closed && let Some(fill) = style.fill {
        layer = layer.fill(points.clone(), ink(fill, style.opacity));
    }
    if matches!(s.kind, ShapeKind::Arrow { head: draw::ArrowHead::Triangle, .. })
        && let [.., [ax, ay], [x, y]] = points.as_slice() {
        let angle = (y-ay).atan2(x-ax);
        let length = (width * 4.0).max(camera.zoom * 10.0);
        let wing = |a: f32| [x-length*a.cos(), y-length*a.sin()];
        layer = layer.fill([[*x,*y], wing(angle-0.45), wing(angle+0.45)], stroke);
    }
    layer.stroke_with(points, closed, width, rune::LineCap::Round, stroke)
}

fn paint(mut area: El, pane: &DrawPane, w: f32, h: f32) -> El {
    let camera = pane.camera;
    let accent = rgb(0x69baff);
    let blank = || Shape::new().view_box(w, h);
    let flush = |area: El, layer: Shape| {
        if layer.is_empty() { area } else { area.child(canvas(layer).absolute(0.0, 0.0).w(w).h(h)) }
    };
    let mut layer = blank();
    let draft = pane.draft_preview();
    for s in pane.scene.shapes.iter().chain(draft.iter()) {
        if pane.erasing.contains(&s.id) { continue; }
        let bounds = pane.shape_bounds(s);
        let [x, y] = screen(camera, bounds.min);
        let [r, b] = screen(camera, bounds.max);
        let pad = s.style.width * camera.zoom + 16.0;
        if r < -pad || b < -pad || x > w+pad || y > h+pad { continue; }
        if let ShapeKind::Text { .. } = s.kind {
            let Some(layout) = pane.text_layouts.get(&s.id) else { continue };
            // Split vector batches at text so later strokes cover earlier labels.
            area = flush(area, layer);
            layer = blank();
            let line_h = layout.line_height * camera.zoom;
            let font = TextStyle::new((layout.font_size * camera.zoom).clamp(1.0, 512.0), 400.0).lh(line_h);
            for (i, line) in layout.rows.iter().enumerate() {
                let top = y + i as f32 * line_h;
                if top > h || top + line_h < 0.0 { continue; }
                if !line.text.is_empty() {
                    area = area.child(text(line.text.clone()).absolute(x, top).font(font)
                        .color(ink(s.style.stroke, s.style.opacity)));
                }
                if pane.editing_text == Some(s.id) && i + 1 == layout.rows.len() {
                    let end = x + line.advance * camera.zoom;
                    layer = layer.stroke([[end, top], [end, top+line_h]], 1.5, accent);
                }
            }
        } else {
            layer = vector(layer, camera, s);
        }
    }
    if let DrawGesture::Marquee { start, current, .. } = &pane.gesture {
        let rect = box_points(screen(camera, *start), screen(camera, *current));
        layer = layer.fill(rect, accent.alpha(0.12)).stroke_with(rect, true, 1.0, rune::LineCap::Round, accent);
    }
    if let Some(bounds) = pane.selection_bounds() {
        let rect = box_points(screen(camera, bounds.min), screen(camera, bounds.max));
        layer = layer.stroke_with(rect, true, 1.0, rune::LineCap::Round, accent);
        for (_, p) in pane.selection_handle_positions(&camera) {
            let d = draw::HANDLE_HALF_PX;
            layer = layer.fill(box_points([p.x-d, p.y-d], [p.x+d, p.y+d]), accent);
        }
    }
    flush(area, layer)
}

#[cfg(test)]
mod tests {
    use super::*;

    const PATH: &str = "boards/Plan.NEODRAW";
    const EMPTY: &str = "{\"version\":1,\"shapes\":[]}\r\n";

    fn open(source: &[u8]) -> App {
        let mut app = App::new();
        app.open_file(PATH, None);
        app.apply_opened_file(PATH, source);
        app
    }

    fn start_rect(b: &mut Buffer) {
        edit(b, false, |p| {
            p.last_rect = Some([0.0, 0.0, 800.0, 600.0]);
            p.set_tool(Tool::Rect);
            p.begin_pointer(10.0, 10.0, false);
            p.drag_pointer(100.0, 90.0);
        });
    }

    #[test]
    fn preview_is_transient_and_release_is_one_document_edit() {
        let mut app = open(EMPTY.as_bytes());
        let b = app.active_buffer_mut().unwrap();
        start_rect(b);
        assert!(!b.dirty());
        assert!(!can_save(b));
        edit(b, false, |p| { p.end_pointer(); });
        assert!(b.dirty() && can_save(b));
        let edited = b.doc.text_for_disk();
        assert!(edited.ends_with("\r\n"));
        assert_eq!(parse(&edited).unwrap().shapes.len(), 1);
        assert!(b.doc.undo());
        assert_eq!(b.doc.text_for_disk(), EMPTY);
        assert!(b.doc.redo());
        assert_eq!(b.doc.text_for_disk(), edited);
    }

    #[test]
    fn invalid_data_never_becomes_a_blank_editable_scene() {
        for source in ["{", r#"{"version":2}"#, r#"{"version":1,"metadata":true}"#,
            r#"{"version":1,"shapes":[{"type":"line","points":[],"id":1,"extra":2}]}"#] {
            let mut app = open(source.as_bytes());
            app.paste_content("not JSON");
            let b = app.active_buffer_mut().unwrap();
            start_rect(b);
            assert!(!can_save(b));
            assert_eq!(b.doc.text_for_disk(), source);
            assert!(!b.dirty());
        }
        assert!(open(&[0xff]).active_buffer().unwrap().error.is_some());
    }

    #[test]
    fn incoming_revision_discards_stale_gesture() {
        let mut app = open(EMPTY.as_bytes());
        start_rect(app.active_buffer_mut().unwrap());
        let remote = r#"{"version":1,"shapes":[{"id":7,"type":"line","points":[]}]}"#;
        app.apply_opened_file(PATH, remote.as_bytes());
        let b = app.active_buffer_mut().unwrap();
        edit(b, false, |p| { p.end_pointer(); });
        assert_eq!(b.doc.text_for_disk(), remote);
        assert!(!b.dirty());
    }

    #[test]
    fn shared_edits_use_replica_and_save_ack_only_marks_sent_revision() {
        use neoism_protocol::crdt::CrdtServerMessage;
        let mut app = open(EMPTY.as_bytes());
        let buffer_id = App::buffer_id(&app.active_buffer().unwrap().host_path());
        let hub = crate::crdt::CrdtTextBuffer::with_text(9_000_000_000, EMPTY);
        app.apply_crdt(0, CrdtServerMessage::Snapshot {
            buffer_id, update_v1: hub.encode_full_update_v1(), state_vector_v1: hub.state_vector_v1(),
        });
        let b = app.active_buffer_mut().unwrap();
        edit(b, false, |p| p.begin_text_at(Vec2::ZERO, 0.0));
        assert!(!b.dirty());
        paste(b, "one");
        b.saving = Some(b.doc.lines.clone());
        b.saving_request = Some(42);
        app.collab_flush();
        assert!(app.buffers[PATH].shared.as_ref().unwrap().in_flight());
        app.paste_content(" two");
        app.apply_file_written(PATH, 42);
        let b = app.active_buffer().unwrap();
        assert!(b.dirty());
        assert!(b.doc.text_for_disk().contains("one two"));
        assert!(!b.doc.saved_text_for_disk().contains("one two"));
    }
}