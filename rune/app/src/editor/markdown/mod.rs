//! The Markdown document editor, not a read-only preview. Normal/Visual draw rendered text;
//! Insert reveals only the caret's source line. Tables remain a grid in every mode.
mod parse;
mod edit;
pub(crate) mod links;
pub(super) use links::{pointer_target as link_pointer_target, click as link_click};
mod table;
mod checkbox;
mod drag;
mod presence;
mod code;
mod page;
mod image;
mod mermaid;
mod spellcheck;
pub(crate) mod spelling;
pub(crate) use table::table_wheel;
pub(crate) use table::place as place_table_scroll;

pub(super) fn checkbox_press(app: &mut App, point: [f32; 2]) -> bool { checkbox::press(app, point) }

use super::{Buffer, Mode, input::Key, vim::Pos};
use crate::{app::App, ui::theme::rgb};
use parse::{Kind, Line};
use rune::{Drag, El, ScrollSpec, Span, Tx, WheelEvent, col, el};
use rune::tok::TextStyle;
use std::{cell::{Cell, RefCell}, collections::HashMap, hash::{Hash, Hasher}, ops::Range, rc::Rc};
use unicode_segmentation::UnicodeSegmentation;

#[derive(Default)]
pub struct Cache {
    embedded: bool,
    parsed: RefCell<Option<Parsed>>,
    layout: RefCell<Option<Rc<Layout>>>,
    vertical_goal: Cell<Option<VerticalGoal>>,
    tables: RefCell<HashMap<usize, Rc<table::Scroll>>>,
    drag: drag::State,
    spelling: spellcheck::State,
    spelling_seen: Cell<u64>,
}
struct Parsed {
    revision: u64,
    lines: Rc<Vec<Line>>,
    tables: Vec<Range<usize>>,
    blocks: Rc<Vec<Range<usize>>>,
    page: Option<Rc<page::Page>>,
    mermaid: Vec<mermaid::Fence>,
}
impl Cache {
    pub fn clear(&self) { self.parsed.borrow_mut().take(); self.layout.borrow_mut().take(); self.vertical_goal.set(None); self.tables.borrow_mut().clear(); }
    pub(super) fn clear_vertical_goal(&self) { self.vertical_goal.set(None); }
}

#[derive(Clone, Copy)]
struct VerticalGoal {
    pos: Pos,
    revision: u64,
    x: f32,
    row: usize,
    table_cell: Option<(usize, usize)>,
}

pub fn enabled(buffer: &Buffer) -> bool {
    buffer.language().is_some_and(|ext| ["md", "markdown", "mdown"].iter().any(|md| ext.eq_ignore_ascii_case(md)))
}

pub(crate) fn spelling_changed(app: &App) -> bool {
    if !app.markdown_spellcheck { return false; }
    let Some(buffer) = app.active_buffer().filter(|b| enabled(b)) else { return false };
    let cache = &buffer.markdown_cache;
    let epoch = cache.spelling.epoch();
    cache.spelling_seen.replace(epoch) != epoch
}

fn parsed(buffer: &Buffer) -> Rc<Vec<Line>> {
    let mut slot = buffer.markdown_cache.parsed.borrow_mut();
    if let Some(parsed) = slot.as_ref().filter(|p| p.revision == buffer.doc.revision) {
        return parsed.lines.clone();
    }
    let mut lines = parse::project(&buffer.doc.lines, usize::MAX..=usize::MAX);
    // Form drafts have no file-relative page, image or diagram resources.
    let page = if buffer.markdown_cache.embedded { None } else { page::Page::new(&buffer.doc.lines).map(Rc::new) };
    if let Some(page) = &page {
        for line in page.range.clone() { lines[line] = page.project(&buffer.doc.lines[line], line); }
    }
    let lines = Rc::new(lines);
    let tables = edit::tables(&buffer.doc.lines);
    let blocks = Rc::new(drag::blocks(&buffer.doc.lines, &lines, &tables));
    let mermaid = if buffer.markdown_cache.embedded { Vec::new() } else { mermaid::fences(&buffer.doc.lines, &lines) };
    *slot = Some(Parsed { revision: buffer.doc.revision, lines: lines.clone(), tables, blocks, page, mermaid });
    lines
}

fn table_at(buffer: &Buffer, line: usize) -> Option<Range<usize>> {
    parsed(buffer);
    let parsed = buffer.markdown_cache.parsed.borrow();
    let tables = &parsed.as_ref()?.tables;
    let i = tables.partition_point(|r| r.end <= line);
    tables.get(i).filter(|r| r.contains(&line)).cloned()
}

fn visible_offsets(buffer: &Buffer) -> Vec<usize> {
    let line = buffer.doc.cursor_line;
    let mut offsets = if table_at(buffer, line).is_some() && !edit::separator(&buffer.doc.lines[line]) {
        edit::cells(&buffer.doc.lines[line]).into_iter().flat_map(|range| {
            let projection = parse::inline_line(&buffer.doc.lines[line][range.clone()]);
            if projection.text.is_empty() { return vec![range.start]; }
            projection.text.grapheme_indices(true).map(|(i, _)| range.start + projection.source[i]).collect()
        }).collect()
    } else {
        let projected = parsed(buffer);
        projected[line].text.grapheme_indices(true).map(|(i, _)| projected[line].source[i]).collect::<Vec<_>>()
    };
    offsets.dedup();
    offsets
}

#[derive(Clone)]
struct Piece {
    text: String,
    spans: Vec<Span>,
    source: Vec<usize>,
    geometry: rune::text::Geometry,
    x: f32,
    width: f32,
    font: TextStyle,
    strikes: Vec<Range<usize>>,
    cell: Option<usize>,
}
struct VisualRow {
    pieces: Vec<Piece>,
    height: f32,
    first: bool,
    hash: u64,
    image: Option<image::Row>,
}
struct Entry {
    line: usize,
    y: f32,
    row: Rc<VisualRow>,
}
struct Layout {
    version: (u64, Option<usize>, u32, TextStyle, u64, usize, usize, usize),
    rows: Vec<Entry>,
    height: f32,
    left: f32,
    width: f32,
    shapes: HashMap<u64, Rc<Vec<Rc<VisualRow>>>>,
    tables: Vec<table::Table>,
    cards: Vec<code::Card>,
    page: Option<Rc<page::Page>>,
    page_height: f32,
    diagrams: Vec<mermaid::Diagram>,
}

impl Layout {
    fn card(&self, line: usize) -> Option<&code::Card> {
        let i = self.cards.partition_point(|c| c.range.end <= line);
        self.cards.get(i).filter(|c| c.range.contains(&line))
    }
    fn table(&self, line: usize) -> Option<&table::Table> {
        let i = self.tables.partition_point(|t| t.range.end <= line);
        self.tables.get(i).filter(|t| t.range.contains(&line))
    }
}

fn font(app: &App, kind: &Kind) -> TextStyle {
    match kind {
        Kind::Heading(level) => app.ty.chat_heading(*level),
        Kind::Code { .. } | Kind::Fence => app.ty.body(),
        Kind::Frontmatter | Kind::Table => app.ty.code().lh(app.ty.body().line_px()),
        _ => app.ty.chat_body(),
    }
}

fn slice_spans(spans: &[Span], range: Range<usize>) -> Vec<Span> {
    spans.iter().filter_map(|s| {
        let (a, b) = ((s.start as usize).max(range.start), (s.end as usize).min(range.end));
        (a < b).then(|| Span { start: (a - range.start) as u32, end: (b - range.start) as u32, ..s.clone() })
    }).collect()
}

fn ink(app: &App, line: &Line) -> Vec<Span> {
    if matches!(line.kind, Kind::Frontmatter) { return page::ink(app, line); }
    if let Kind::Code { language } = &line.kind {
        return rune_kit::syntax::highlight(Some(language), &line.text).iter().filter_map(|(range, paint)| {
            let color = match paint {
                rune_kit::syntax::Paint::Kind(kind) => super::view::syntax_color(app.pal, *kind).map(rgb),
                rune_kit::syntax::Paint::Color(color) => Some(*color),
            }?;
            Some(Span::new(range.start, range.end).color(color))
        }).collect();
    }
    line.marks.iter().map(|m| {
        let mut span = Span::new(m.start, m.end);
        if m.bold { span = span.bold(); }
        if m.italic { span = span.italic(); }
        if m.code { span = span.mono().color(rgb(app.pal.syn_string)).bg(rgb(app.pal.surface), 2.0); }
        if m.link { span = span.color(rgb(app.pal.blue)).underline(rgb(app.pal.blue).alpha(0.5)); }
        if m.strike { span = span.color(rgb(app.pal.muted)); }
        span
    }).collect()
}

#[derive(Clone, Default)]
pub(crate) struct Field {
    caret: Rc<Cell<Option<[f32; 4]>>>,
    width: Rc<Cell<f32>>,
    buffer: Rc<RefCell<Option<Buffer>>>,
}

impl Field {
    pub(crate) fn target(&self, app: &App) -> Option<[f32; 4]> {
        let [x,y,_,_] = *app.rects.get("management-markdown")?;
        let [cx,cy,w,h] = self.caret.get()?;
        Some([x+cx,y+cy,w,h])
    }

    pub(crate) fn glyph(&self, app: &App) -> Option<(String, TextStyle)> {
        let slot = self.buffer.borrow();
        let b = slot.as_ref()?;
        if b.doc.mode == Mode::Insert { return None; }
        Some((cursor_glyph(app, b)?, cursor_font(app, b)))
    }

    pub(crate) fn vertical(&self, edit: &rune::TextEdit, key: Key) -> Option<Pos> {
        let slot = self.buffer.borrow();
        let b = slot.as_ref()?;
        if !vertical_key(b, key) { b.markdown_cache.clear_vertical_goal(); return None; }
        if !b.doc.lines.iter().map(String::as_str).eq(edit.text.split('\n')) { return None; }
        let layout = b.markdown_cache.layout.borrow();
        let goal = vertical_goal(b, layout.as_ref()?, key);
        b.markdown_cache.vertical_goal.set(goal);
        goal.map(|g| g.pos)
    }
}

pub(crate) fn live_input(app: &App, edit: &rune::TextEdit, input: El, block: Option<usize>, field: &Field) -> El {
    let s = app.ty.scale();
    let width = field.width.clone();
    let active = app.render_tab.get().is_none();
    let input = input.on_layout_tx(move |a: &mut App, rect, tx| {
        if active { a.rects.insert("management-markdown".into(), rect); }
        if width.replace(rect[2]) == rect[2] { tx.live_only(); } else { tx.instant(); }
    });
    let animated = !cfg!(target_os = "ios") && !edit.is_composing();
    let input = if animated { input.caret(rune::Color::TRANSPARENT, crate::ui::cursor::selection(app)) } else { input };
    if edit.is_composing() || (edit.text.is_empty() && !animated) {
        field.caret.set(None);
        field.buffer.borrow_mut().take();
        return input.padding(10.0*s).min_h(98.0*s);
    }
    let mut slot = field.buffer.borrow_mut();
    let b = slot.get_or_insert_with(|| {
        let mut buffer = field_buffer(&edit.text);
        buffer.markdown_cache.embedded = true;
        buffer
    });
    if !b.doc.lines.iter().map(String::as_str).eq(edit.text.split('\n')) {
        b.doc.lines = edit.text.split('\n').map(str::to_owned).collect();
        b.doc.revision += 1;
    }
    let byte = block.unwrap_or(edit.focus);
    let line = edit.line_of_byte(byte);
    b.doc.mode = if edit.focused && block.is_none() { Mode::Insert } else { Mode::Normal };
    b.doc.set_cursor(Pos { line, col: byte - edit.line_range(line).start });
    if block.is_some() { normalize(b); }
    // Replace file gutters (32 horizontal, 24 top) with the field's 10pt inset.
    let w = if field.width.get() > 0.0 { field.width.get() } else { app.window[0] };
    let inset = 10.0 * s;
    let (dx, dy) = (inset - 32.0*s, inset - 24.0*s);
    b.view_rect = Some([dx, dy, w - 2.0*dx, app.window[1]]);
    let laid = layout(app, b);
    follow_horizontal(app,b);
    let height = laid.rows.last().map_or(0.0, |e| e.y + e.row.height + dy + inset).max(98.0*s);
    let mut rows = el().w_full().h(height).clip_rounded(0.0);
    for card in &laid.cards {
        rows = rows.child(card.view(app, b, laid.width, 0.0).absolute(laid.left + dx, card.top + dy));
    }
    // Native accessibility and editing still need the display-to-model map, not a
    // second painted paragraph. All visual coordinates belong to the mounted rows.
    let active = (b.doc.mode == Mode::Insert).then_some(line);
    let mut content = String::with_capacity(edit.text.len());
    let mut source = Vec::with_capacity(edit.text.len() + 1);
    let mut starts = Vec::new();
    let mut offset = 0;
    for (i, (raw, line)) in b.doc.lines.iter().zip(parsed(b).iter()).enumerate() {
        starts.push(offset);
        if offset != 0 { content.push('\n'); }
        if active == Some(i) && laid.table(i).is_none() {
            content.push_str(raw);
            source.extend(offset..=offset + raw.len());
        } else {
            content.push_str(&line.text);
            source.extend(line.source.iter().map(|byte| offset + byte));
        }
        offset += raw.len() + 1;
    }
    let (a,z) = edit.range();
    for (i,entry) in laid.rows.iter().enumerate() {
        let start = starts[entry.line];
        let end = start + b.doc.lines[entry.line].len();
        let selected = (edit.focused && a < z && z > start && a < end)
            .then(|| (a.saturating_sub(start), z.min(end)-start));
        rows = rows.child(row_view(app, b, i, selected).absolute(laid.left + dx, entry.y + dy));
    }
    let caret = cursor_rect(app, b);
    field.caret.set(caret);
    if edit.text.is_empty() { return input.padding(inset).min_h(98.0*s); }
    rows = rows.child(input.input_projection(content, vec![], source).absolute(0.0, 0.0).h(height)
        .input_geometry(caret, move |x,y| hit_layout(&laid, x - dx, y - dy)
            .map_or(0, |(line,col)| starts[line] + col)));
    if !animated && block.is_some() && let Some([x,y,w,h]) = caret && let Some(glyph) = cursor_glyph(app, b) {
        rows = rows.child(rune::text(glyph).font(cursor_font(app, b)).color(rgb(app.pal.surface))
            .absolute(x, y).w(w).h(h).clip_rounded(0.0));
    }
    rows
}

fn raw_line(raw: &str, kind: Kind) -> Line {
    Line { text: raw.to_owned(), source: (0..=raw.len()).collect(), marks: Vec::new(), kind, indent: 0 }
}

/// Wrap the same rich runs Rune draws, then retain measured grapheme stops for both the
/// cursor and hit testing. Source offsets never come from the length of stripped text.
fn pieces(app: &App, line: &Line, width: f32, x: f32) -> Vec<Piece> {
    pieces_with_ink(app, line, width, x, None)
}

fn pieces_with_ink(app: &App, line: &Line, width: f32, x: f32, code_ink: Option<&[Span]>) -> Vec<Piece> {
    let font = font(app, &line.kind);
    let mut spans = code_ink.map_or_else(|| ink(app, line), <[Span]>::to_vec);
    // The checked mark is a native overlay, not a different-width font glyph. Toggling a
    // task must not shift the label, selection or caret beside it.
    let stable = if let Kind::Task { marker, .. } = line.kind {
        line.text.char_indices().find(|&(i, ch)| matches!(ch, '☐' | '☑') && line.source[i] == marker - 1).and_then(|(i, ch)| {
            // Reserve the hit area without painting over the editor or selection.
            spans.insert(0, Span::new(i, i + ch.len_utf8()).color(rgb(app.pal.fg).alpha(0.0)));
            if ch == '☐' { return None; }
            let mut value = line.text.clone();
            value.replace_range(i..i + ch.len_utf8(), "☐");
            Some(value)
        })
    } else { None };
    let value = stable.as_deref().unwrap_or(&line.text);
    let shaped = rune::text::geometry_with(value, &spans, font, Some(width), rune::text::RichLayoutOptions::new().wrap_anywhere());
    let mut out = Vec::new();
    for range in shaped.line_ranges() {
        let value = value[range.clone()].to_owned();
        let local_spans = slice_spans(&spans, range.clone());
        let geometry = rune::text::geometry(&value, &local_spans, font, None);
        let strikes = line.marks.iter().filter(|m| m.strike).filter_map(|m| {
            let (a, b) = (m.start.max(range.start), m.end.min(range.end));
            (a < b).then_some(a - range.start..b - range.start)
        }).collect();
        out.push(Piece { text: value, spans: local_spans, source: line.source[range.start..=range.end].to_vec(), geometry, x, width, font, strikes, cell: None });
    }
    out
}

fn layout(app: &App, buffer: &Buffer) -> Rc<Layout> {
    let s = app.ty.scale();
    let viewport = buffer.view_rect.map_or(900.0, |r| r[2]);
    let width = (viewport - 64.0 * s).min(900.0 * s).max(40.0);
    let left = ((viewport - width) * 0.5).max(12.0 * s);
    let reveal = (buffer.doc.mode == Mode::Insert).then_some(buffer.doc.cursor_line);
    let lines = parsed(buffer);
    let diagram_version = if buffer.markdown_cache.parsed.borrow().as_ref().unwrap().mermaid.is_empty() { 0 } else { app.mermaid_cache.epoch() };
    let version = (buffer.doc.revision, reveal, viewport.to_bits(), app.ty.code(), rune::text::font_epoch(), app.pal as *const _ as usize, app.inline_images_version(), diagram_version);
    let mut slot = buffer.markdown_cache.layout.borrow_mut();
    if let Some(cached) = slot.as_ref().filter(|c| c.version == version) { return cached.clone(); }
    let mut old = slot.take().map_or_else(HashMap::new, |l| l.shapes.clone());
    let page = buffer.markdown_cache.parsed.borrow().as_ref().unwrap().page.clone();
    let mut diagrams = Vec::new();
    let mut editing_diagram = None;
    {
        let parsed = buffer.markdown_cache.parsed.borrow();
        for fence in &parsed.as_ref().unwrap().mermaid {
            if reveal.is_some_and(|line| fence.range.contains(&line)) {
                editing_diagram = Some(fence.range.clone());
                continue;
            }
            let entry = app.mermaid_cache.cached(&fence.source, app.pal).unwrap_or(crate::mermaid::Entry::Pending);
            diagrams.push(mermaid::Diagram { range: fence.range.clone(), entry, row: 0, source: fence.source.clone() });
        }
    }
    let mut cards = code::cards(app, buffer, &lines, &diagrams);
    let ranges = buffer.markdown_cache.parsed.borrow().as_ref().unwrap().tables.clone();
    buffer.markdown_cache.tables.borrow_mut().retain(|start, _| ranges.iter().any(|range| range.start == *start));
    let mut tables: Vec<_> = ranges.into_iter().map(|range| table::Table::new(app, buffer, range, width)).collect();
    let mut shapes = HashMap::new();
    let mut rows = Vec::new();
    let page_height = page.as_ref().map_or(0.0, |p| p.height(app, width));
    let mut y = 24.0 * s + page_height;
    for (index, preview) in lines.iter().enumerate() {
        let diagram_index = diagrams.partition_point(|d| d.range.end <= index);
        if let Some(diagram) = diagrams.get_mut(diagram_index).filter(|d| d.range.contains(&index)) {
            // Ready/pending replaces the fence; errors add a diagnostic above the
            // original editable code card, so invalid source is never lost.
            let failed = matches!(diagram.entry, crate::mermaid::Entry::Failed(_));
            if index == diagram.range.start {
                let height = crate::ui::mermaid::height(&diagram.entry, width, s) + if failed { 0.0 } else { 38.0 };
                let anchor = pieces(app, &raw_line("", Kind::Prose), width, 0.0);
                let hash = index as u64 ^ (version.7 as u64).rotate_left(32) ^ height.to_bits() as u64 ^ version.0.rotate_left(16);
                diagram.row = rows.len();
                rows.push(Entry { line: index, y, row: Rc::new(VisualRow { pieces: anchor, height, first: true, hash, image: None }) });
                y += height + 12.0 * s;
            }
            if !failed { continue; }
        }
        let card_index = cards.partition_point(|c| c.range.end <= index);
        let card = cards.get(card_index).filter(|c| c.range.contains(&index));
        let inset = card.as_ref().map_or(0.0, |c| c.inset);
        if card.is_some_and(|c| c.range.start == index) {
            cards[card_index].top = y;
            // Hidden fences retain their eight-point source hit row, within the
            // same twelve-point body padding the chat card uses.
            y += 38.0 + if preview.text.is_empty() && reveal != Some(index) { (12.0 - 8.0 * s).max(0.0) } else { 12.0 };
        }
        let code_ink = cards.get(card_index).and_then(|c| c.ink(index));
        let table_index = tables.partition_point(|t| t.range.end <= index);
        let table = tables.get_mut(table_index).filter(|t| t.range.contains(&index));
        let raw = &buffer.doc.lines[index];
        let source_reveal = reveal == Some(index) || editing_diagram.as_ref().is_some_and(|r| r.contains(&index));
        let revealed = (source_reveal && table.is_none()).then(|| raw_line(raw, preview.kind.clone()));
        let display = revealed.as_ref().unwrap_or(preview);
        let mut hash = std::collections::hash_map::DefaultHasher::new();
        (raw, source_reveal && table.is_none(), width.to_bits(), app.ty.size.to_bits(), app.ty.weight.to_bits(), app.ty.code_family, rune::text::font_epoch(), app.pal as *const _ as usize, format!("{:?}", preview.kind)).hash(&mut hash);
        if matches!(preview.kind, Kind::Frontmatter) {
            (&preview.text, &preview.source, format!("{:?}", preview.marks)).hash(&mut hash);
        }
        if let Some(spans) = code_ink {
            // A preceding multiline delimiter can recolor unchanged source text.
            format!("{spans:?}").hash(&mut hash);
        }
        // A table row shares column widths with the rest of its grid.
        let cols = table.as_ref().map_or(0, |t| t.widths.len());
        (cols, table.as_ref().is_some_and(|t| t.range.start == index), inset.to_bits()).hash(&mut hash);
        if let Some(t) = table.as_ref() { for w in &t.widths { w.to_bits().hash(&mut hash); } }
        let hash = hash.finish();
        let visual = shapes.get(&hash).cloned().or_else(|| old.remove(&hash)).unwrap_or_else(|| {
            let mut visual = Vec::new();
            if table.is_some() && edit::separator(raw) {
                visual.push(Rc::new(VisualRow { pieces: Vec::new(), height: 1.0, first: true, hash, image: None }));
            } else if table.is_some() && cols > 0 {
                let table = table.as_ref().unwrap();
                let cells = edit::cells(raw);
                let mut wrapped = Vec::new();
                let mut x = 0.0;
                for (cell, cell_width) in table.widths.iter().enumerate() {
                    let range = cells.get(cell).cloned().unwrap_or(raw.len()..raw.len());
                    let mut projection = parse::inline_line(&raw[range.clone()]);
                    projection.kind = Kind::Table;
                    if table.range.start == index {
                        projection.marks.push(parse::Mark { start: 0, end: projection.text.len(), bold: true, italic: false, strike: false, code: false, link: false });
                    }
                    for byte in &mut projection.source { *byte += range.start; }
                    wrapped.push(pieces(app, &projection, (cell_width - 28.0 * s).max(16.0), x + 14.0 * s)
                        .into_iter().map(|mut p| { p.cell = Some(cell); p }).collect::<Vec<_>>());
                    x += cell_width;
                }
                let count = wrapped.iter().map(Vec::len).max().unwrap_or(1);
                for n in 0..count {
                    let mut cells = Vec::new();
                    for column in &wrapped {
                        let piece = column.get(n).cloned().unwrap_or_else(|| {
                            let mut empty = column.last().unwrap().clone();
                            empty.text.clear(); empty.spans.clear(); empty.strikes.clear();
                            empty.source = vec![*empty.source.last().unwrap()];
                            empty.geometry = rune::text::geometry("", &[], empty.font, None);
                            empty
                        });
                        cells.push(piece);
                    }
                    visual.push(Rc::new(VisualRow { pieces: cells, height: font(app, &Kind::Table).line_px(), first: n == 0, hash, image: None }));
                }
            } else if let Some(properties) = page.as_ref().filter(|_| reveal != Some(index))
                .and_then(|page| page.rows(app, display, index, width, hash)) {
                visual = properties;
            } else {
                let indent = if inset > 0.0 { inset } else if reveal == Some(index) { 0.0 } else { match display.kind { Kind::Quote => 20.0 * s, _ => 0.0 } };
                for (n, piece) in pieces_with_ink(app, &display, (width - indent - if inset > 0.0 { 22.0 } else { 0.0 }).max(16.0), indent, code_ink).into_iter().enumerate() {
                    let height = if display.text.is_empty() && matches!(display.kind, Kind::Fence | Kind::Frontmatter) { 8.0 * s } else { piece.font.line_px() };
                    visual.push(Rc::new(VisualRow { pieces: vec![piece], height, first: n == 0, hash, image: None }));
                }
            }
            Rc::new(visual)
        });
        shapes.insert(hash, visual.clone());
        if let Some(table) = table { if table.range.start == index { table.top = y; } table.bottom = y + visual.iter().map(|r| r.height).sum::<f32>(); }
        for item in visual.iter() {
            rows.push(Entry { line: index, y, row: item.clone() });
            y += item.height;
        }
        // Keep prose/source mapping intact. Images occupy their own virtual rows
        // under the source line, rather than replacing text or swallowing syntax.
        if !buffer.markdown_cache.embedded && reveal != Some(index) && !matches!(preview.kind, Kind::Code { .. } | Kind::Fence | Kind::Frontmatter)
            && !tables.get(table_index).is_some_and(|t| t.range.contains(&index)) {
            for row in image::rows(app, buffer, raw, width) {
                let mut anchor = pieces(app, &raw_line("", Kind::Prose), width, 0.0).remove(0);
                anchor.source = vec![row.source];
                let height = row.height + 12.0 * s;
                let mut state = std::collections::hash_map::DefaultHasher::new();
                (hash, row.source, row.width.to_bits(), row.height.to_bits(), app.inline_images_version()).hash(&mut state);
                rows.push(Entry { line: index, y, row: Rc::new(VisualRow { pieces: vec![anchor], height, first: false, hash: state.finish(), image: Some(row) }) });
                y += height;
            }
        }
        if let Some(table) = tables.get(table_index).filter(|t| t.range.end == index + 1) {
            y += table.gutter(s);
        }
        if let Some(card) = cards.get_mut(card_index).filter(|c| c.range.end == index + 1) {
            y += if matches!(preview.kind, Kind::Fence) && preview.text.is_empty() && reveal != Some(index) { (12.0 - 8.0 * s).max(0.0) } else { 12.0 };
            card.bottom = y;
            y += 14.0;
        }
    }
    let tile_h = tile_height(app);
    let result = Rc::new(Layout { version, rows, height: ((y + 96.0 * s) / tile_h).ceil() * tile_h, left, width, shapes, tables, cards, page, page_height, diagrams });
    *slot = Some(result.clone());
    result
}

impl Piece {
    fn visible(&self, source: usize) -> usize {
        self.text.char_indices().map(|(i, _)| i).chain(std::iter::once(self.text.len()))
            .take_while(|&i| self.source[i] <= source).last().unwrap_or(0)
    }
    fn x_at(&self, byte: usize) -> f32 {
        self.geometry.caret(byte)[0]
    }
    fn selected(&self, source: Range<usize>) -> Range<usize> {
        let mut chars = self.text.char_indices().filter(|(i, _)| source.contains(&self.source[*i]));
        let Some((start, ch)) = chars.next() else { return 0..0 };
        let end = chars.next_back().map_or(start + ch.len_utf8(), |(i, ch)| i + ch.len_utf8());
        start..end
    }
    fn hit(&self, x: f32) -> usize {
        let i = self.geometry.hit(x, self.font.line_px() * 0.5).min(self.text.len());
        self.source[i]
    }
}

fn cursor_entry<'a>(layout: &'a Layout, buffer: &Buffer) -> Option<(&'a Entry, &'a Piece)> {
    let line = buffer.doc.cursor_line;
    let source = buffer.doc.cursor_col;
    // A source byte at a soft-wrap boundary belongs to two visual lines. Keep the
    // line/column selected by a vertical motion instead of resolving it to the next one.
    if let Some(goal) = buffer.markdown_cache.vertical_goal.get()
        .filter(|g| g.pos == buffer.doc.cursor() && g.revision == buffer.doc.revision)
        && let Some(entry) = layout.rows.get(goal.row).filter(|e| e.line == line)
        && layout.table(line).map(|t| t.range.start) == goal.table_cell.map(|(start, _)| start)
        && let Some(piece) = entry.row.pieces.iter().find(|p| p.cell == goal.table_cell.map(|(_, cell)| cell)
            && p.source[0] <= source && source <= *p.source.last().unwrap()) {
        return Some((entry, piece));
    }
    let mut before = None;
    let mut after = None;
    for entry in layout.rows.iter().filter(|e| e.line == line) {
        for piece in &entry.row.pieces {
            let (start, end) = (piece.source[0], *piece.source.last().unwrap());
            if start <= source && source < end { return Some((entry, piece)); }
            if end <= source && before.as_ref().is_none_or(|(_, p): &(&Entry, &Piece)| end > *p.source.last().unwrap()) {
                before = Some((entry, piece));
            }
            if start > source && after.as_ref().is_none_or(|(_, p): &(&Entry, &Piece)| start < p.source[0]) {
                after = Some((entry, piece));
            }
        }
    }
    before.or(after).or_else(|| {
        let diagram = layout.diagrams.iter().find(|d| d.range.contains(&line))?;
        let entry = &layout.rows[diagram.row];
        Some((entry, &entry.row.pieces[0]))
    })
}

pub fn cursor_row_y(app: &App, buffer: &Buffer) -> (f32, f32) {
    let layout = layout(app, buffer);
    (cursor_entry(&layout, buffer).map_or(24.0 * app.ty.scale(), |(e, _)| e.y + diagram_offset(&layout, e)), layout.height)
}

fn diagram_offset(layout: &Layout, entry: &Entry) -> f32 {
    if layout.diagrams.iter().any(|d| std::ptr::eq(&layout.rows[d.row], entry)) { 38.0 } else { 0.0 }
}

pub fn cursor_rect(app: &App, buffer: &Buffer) -> Option<[f32; 4]> {
    let rect = buffer.view_rect?;
    let layout = layout(app, buffer);
    let (entry, piece) = cursor_entry(&layout, buffer)?;
    let byte = piece.visible(buffer.doc.cursor_col);
    let x = piece.x_at(byte);
    let next = piece.text[byte..].graphemes(true).next().map_or(x + piece.font.size * 0.55, |g| piece.x_at(byte + g.len()));
    // Narrow glyphs and collapsed whitespace stops must not turn the Normal block into a beam.
    let width = if buffer.doc.mode == Mode::Insert { 2.0 } else { (next - x).abs().max(piece.font.size * 0.55).max(2.0) };
    let x = if buffer.doc.mode != Mode::Insert { x.min(next) } else { x };
    let offset = layout.table(entry.line).map_or(0.0, table::Table::offset);
    let x = layout.left + piece.x + x - offset;
    if layout.table(entry.line).is_some() && (x < layout.left || x + width > layout.left + layout.width) { return None; }
    let diagram_offset = diagram_offset(&layout, entry);
    let height = if diagram_offset > 0.0 { piece.font.line_px() } else { entry.row.height };
    Some([rect[0] + x, rect[1] + entry.y + diagram_offset - buffer.scroll.get().0, width, height])
}

pub fn cursor_font(app: &App, buffer: &Buffer) -> TextStyle {
    cursor_entry(&layout(app, buffer), buffer).map_or_else(|| app.ty.body(), |(_, p)| p.font)
}

pub fn follow_horizontal(app: &App, buffer: &Buffer) {
    if !enabled(buffer) { return; }
    let laid = layout(app, buffer);
    let Some((entry, piece)) = cursor_entry(&laid, buffer) else { return };
    let Some(table) = laid.table(entry.line) else { return };
    let x = piece.x + piece.x_at(piece.visible(buffer.doc.cursor_col));
    table.reveal(x, piece.font.size, laid.width, app.ty.scale());
}

pub fn cursor_glyph(app: &App, buffer: &Buffer) -> Option<String> {
    let layout = layout(app, buffer);
    let (_, piece) = cursor_entry(&layout, buffer)?;
    let byte = piece.visible(buffer.doc.cursor_col);
    piece.text[byte..].graphemes(true).next().filter(|s| !s.trim().is_empty()).map(str::to_owned)
}

pub fn hit(app: &App, buffer: &Buffer, x: f32, y: f32) -> Option<(usize, usize)> {
    hit_layout(&layout(app, buffer), x, y)
}

fn hit_layout(layout: &Layout, x: f32, y: f32) -> Option<(usize, usize)> {
    let i = layout.rows.partition_point(|r| r.y <= y).saturating_sub(1);
    let entry = layout.rows.get(i)?;
    if let Some(diagram) = layout.diagrams.iter().find(|d| d.row == i) {
        return Some(((diagram.range.start + 1).min(diagram.range.end - 1), 0));
    }
    let entry = if entry.row.pieces.is_empty() {
        layout.rows.iter().filter(|e| !e.row.pieces.is_empty())
            .min_by(|a, b| (a.y - y).abs().total_cmp(&(b.y - y).abs()))?
    } else { entry };
    let x = x - layout.left + layout.table(entry.line).map_or(0.0, table::Table::offset);
    let piece = entry.row.pieces.iter().rev().find(|p| p.x <= x).or_else(|| entry.row.pieces.first());
    Some((entry.line, piece.map_or(0, |p| p.hit(x - p.x))))
}

fn row_view(app: &App, buffer: &Buffer, i: usize, selected: Option<(usize,usize)>) -> El {
    let layout = layout(app, buffer);
    let Some(entry) = layout.rows.get(i) else { return el() };
    if let Some(diagram) = layout.diagrams.iter().find(|d| d.row == i) {
        // Only mounted virtual tiles admit work; opening a long note must not render
        // every offscreen chart or churn a bounded cache continuously.
        let requested;
        let diagram = if matches!(diagram.entry, crate::mermaid::Entry::Pending) {
            requested = mermaid::Diagram { range: diagram.range.clone(), source: diagram.source.clone(), row: diagram.row,
                entry: app.mermaid_cache.request(&diagram.source, app.pal, app.waker.clone()) };
            &requested
        } else { diagram };
        let peers = mermaid::marks(app, buffer, diagram);
        let selected = buffer.doc.mode == Mode::Visual && buffer.doc.selection_range()
            .is_some_and(|(a, b)| a.line < diagram.range.end && b.line >= diagram.range.start);
        let flash = buffer.external_edit.as_ref().filter(|f| f.first < diagram.range.end && f.last >= diagram.range.start);
        return rune::memo(format!("md-diagram:{}:{}:{i}", app.active_tab().id, buffer.path),
            (entry.row.hash, layout.width.to_bits(), app.ty.body(), app.pal as *const _ as usize, peers.clone(), selected, flash.map(|f| (f.first, f.last, f.revision))),
            || {
                let visual = mermaid::view(app, buffer, diagram, layout.width, peers, selected);
                if let Some(flash) = flash {
                    visual.child(el().key("external-edit").absolute(0.0, 0.0).w(layout.width).h(entry.row.height)
                        .fill(rgb(app.pal.accent).alpha(0.30)).live_opacity(&flash.opacity).live_offset(&flash.offset))
                } else { visual }
            });
    }
    let table_layout = layout.table(entry.line);
    let peers = presence::marks(app, buffer, entry.line);
    let flash = buffer.external_edit.as_ref().filter(|f| (f.first..=f.last).contains(&entry.line));
    let spelling = if buffer.markdown_cache.embedded { Vec::new() } else { spelling::words(app, buffer, entry.line) };
    let version = (entry.row.hash, entry.line, selected, buffer.search_highlight.clone(), buffer.doc.cursor_line == entry.line, buffer.doc.mode == Mode::Insert,
        table_layout.map(|t| Rc::as_ptr(&t.scroll) as usize), peers.clone(), layout.card(entry.line).map(|c| c.range.start),
        flash.map(|f| (f.first, f.last, f.revision)));
    let spelling_version: Vec<_> = spelling.iter().map(|word| word.range.clone()).collect();
    rune::memo(format!("md-row:{}:{}:{i}", app.active_tab().id, buffer.path), (version, spelling_version), || {
        let p = app.pal;
        let s = app.ty.scale();
        let preview = parsed(buffer);
        let kind = &preview[entry.line].kind;
        let table = table_layout;
        let revealed = buffer.doc.mode == Mode::Insert && buffer.doc.cursor_line == entry.line && table.is_none();
        let mut visual = el().w(table.map_or(layout.width, |t| t.width)).h(entry.row.height);
        if let Some(image) = &entry.row.image {
            visual = visual.child(image::view(app, image));
        }
        if let Some(flash) = flash {
            visual = visual.child(el().key("external-edit").absolute(0.0, 0.0).w_full().h(entry.row.height)
                .fill(rgb(p.accent).alpha(0.30)).live_opacity(&flash.opacity).live_offset(&flash.offset));
        }
        if let Some(table) = table {
            let mut x = 0.0;
            for w in table.widths.iter().chain(std::iter::once(&0.0)) {
                visual = visual.child(el().absolute(x, 0.0).w(1.0).h(entry.row.height).fill(rgb(p.fg)));
                x += w;
            }
            if entry.row.first { visual = visual.child(el().absolute(0.0, 0.0).w_full().h(1.0).fill(rgb(p.fg))); }
            if entry.line + 1 == table.range.end && layout.rows.get(i + 1).is_none_or(|next| next.line != entry.line) {
                visual = visual.child(el().absolute(0.0, (entry.row.height - 1.0).max(0.0)).w_full().h(1.0).fill(rgb(p.fg)));
            }
        } else if matches!(kind, Kind::Frontmatter) && !revealed
            && layout.page.as_ref().is_some_and(|page| entry.line + 1 == page.range.end) {
            visual = visual.child(el().absolute(0.0, entry.row.height * 0.5).w_full().h(1.0).fill(rgb(p.border)));
        } else if matches!(kind, Kind::Quote) && !revealed {
            visual = visual.child(el().absolute(2.0 * s, 0.0).w(3.0 * s).h(entry.row.height).fill(rgb(p.accent)));
        } else if matches!(kind, Kind::Rule) && !revealed {
            visual = visual.child(el().absolute(0.0, entry.row.height * 0.5).w_full().h(1.0).fill(rgb(p.border)));
        }
        if let Some(card) = layout.card(entry.line) && let Some(number) = card.number(entry) {
            visual = visual.child(rune::row().absolute(22.0, 0.0).w(card.inset - 22.0 - 18.0).justify_end()
                .child(rune::text(number.to_string()).font(app.ty.body()).color(rgb(p.muted))));
        }
        for piece in &entry.row.pieces {
            let mut bands = Vec::new();
            if let Some((a, b)) = selected { bands.push((a, b, rgb(p.accent).alpha(0.28))); }
            if let Some(pattern) = buffer.search_highlight.as_deref().filter(|s| !s.is_empty()) {
                for (a, _) in buffer.doc.lines[entry.line].match_indices(pattern) { bands.push((a, a + pattern.len(), rgb(p.yellow).alpha(0.3))); }
            }
            for (a, b, color) in bands {
                if b > piece.source[0] && a <= *piece.source.last().unwrap() {
                    for [x, _, w, _] in piece.geometry.range_rects(piece.selected(a..b)) {
                        visual = visual.child(el().absolute(piece.x + x, 0.0).w(w.max(3.0)).h(entry.row.height).fill(color));
                    }
                }
            }
            visual = visual.child(rune::rich(piece.text.clone(), piece.spans.clone()).font(piece.font).color(rgb(p.fg)).wrap_anywhere()
                .absolute(piece.x, 0.0).w(piece.width).h(entry.row.height));
            visual = spelling::decorate(app, visual, piece, entry.row.height, &spelling);
            if let Kind::Task { checked, marker } = kind && !revealed
                && let Some((byte, ch)) = piece.text.char_indices().find(|&(i, ch)| ch == '☐' && piece.source[i] == marker - 1) {
                for [x, _, w, _] in piece.geometry.range_rects(byte..byte + ch.len_utf8()) {
                    let size = (12.0 * s).min(w);
                    let mut control = el().w(size).h(size).radius(2.0 * s)
                        .border(1.0 * s, rgb(if *checked { p.green } else { p.dim }));
                    if *checked { control = control.fill(rgb(p.green)).child(rune::text("✓").font(TextStyle::new(size, 600.0).lh(size)).color(rgb(p.bg)).absolute(0.0, 0.0)); }
                    visual = visual.child(control.absolute(piece.x + x + (w - size) * 0.5, (entry.row.height - size) * 0.5));
                }
            }
            for strike in &piece.strikes {
                let x = piece.x_at(strike.start);
                visual = visual.child(el().absolute(piece.x + x, entry.row.height * 0.52).w((piece.x_at(strike.end) - x).max(0.0)).h(1.0).fill(rgb(p.muted)));
            }
        }
        visual = presence::decorate(app, visual, &layout, i, &peers);
        if let Some(table) = table { table::row(buffer, table, visual, layout.width, entry.row.height) } else { visual }
    })
}

pub fn view(app: &App, buffer: &Buffer) -> El {
    let laid = layout(app, buffer);
    let path = buffer.path.clone();
    let tile_h = tile_height(app);
    // Fixed-height virtual tiles give Rune exact offscreen geometry even when one source
    // line is a large heading or a wrapped table cell. All content is still native elements.
    let rows = col().key("markdown-rows").w_full().growth(rune::GrowthSpec::default()).instant_changes()
        .virtual_rows((laid.height / tile_h).round() as usize, tile_h,
            |_: &App, i| format!("md-tile:{i}").into(),
            move |a: &App, tile| {
                let Some(b) = a.buffers.get(&path) else { return el().h(tile_h) };
                let layout = layout(a, b);
                let top = tile as f32 * tile_h;
                let first = layout.rows.partition_point(|r| r.y + r.row.height <= top);
                let mut content = el().w_full().h(tile_h).clip_rounded(0.0);
                if let Some(page) = &layout.page && top < layout.page_height {
                    let viewport = b.view_rect.map_or(layout.width + layout.left * 2.0, |r| r[2]);
                    content = content.child(page.view(a, b, layout.width, layout.left, viewport).absolute(0.0, -top));
                }
                for card in layout.cards.iter().filter(|c| c.bottom > top && c.top < top + tile_h) {
                    content = content.child(card.view(a, b, layout.width, top).absolute(layout.left, card.top - top));
                }
                for i in first..layout.rows.len() {
                    let entry = &layout.rows[i];
                    if entry.y >= top + tile_h { break; }
                    let selected = super::view::selection_on_line(&b.doc, entry.line);
                    content = content.child(drag::row(a, b, &layout, i, row_view(a, b, i, selected)).key(format!("md-line:{i}"))
                        .absolute(0.0, entry.y - top));
                }
                content
            })
        .virtual_rows_version(app.markdown_spellcheck.then(|| buffer.markdown_cache.spelling.epoch()));
    let tab = app.active_tab().id;
    let rows = rows.touch_drag_after_hold().on_drag(move |a: &mut App, d: &mut Drag, tx: &mut Tx| {
        a.select_tab(tab);
        if drag::event(a, d, tx) { return; }
        a.editor_drag(d, tx);
    }).on_secondary_press(move |a: &mut App, at: rune::PointerPress, tx: &mut Tx| {
        a.select_tab(tab);
        tx.blur();
        spelling::open(a, [at.x, at.y]);
    });
    let mirror = buffer.scroll.clone();
    let path = buffer.path.clone();
    let wheel_path = path.clone();
    let tables = laid.tables.clone();
    let scale = app.ty.scale();
    let viewport = col().key(super::view::scroll_key(&app.workspace_id, &path)).w_full().grow(1.0).shrink()
        .scroll(ScrollSpec { stick_bottom: false })
        .on_scroll_offset(move |pos| {
            mirror.set((pos.offset[1], pos.max[1], pos.viewport[1]));
            for table in &tables { table.vertical(pos.offset[1], pos.viewport[1], scale); }
        })
        .on_layout(move |a: &mut App, rect: [f32; 4]| { if let Some(b) = a.buffers.get_mut(&path) { b.view_rect = Some(rect); } })
        .on_wheel(move |a: &mut App, e: WheelEvent, tx: &mut Tx| a.editor_wheel(&wheel_path, e, tx))
        .child(rows);
    let mut pane = col().key("markdown-pane").w_full().grow(1.0).shrink().clip_rounded(0.0).child(viewport);
    let (offset, _, height) = buffer.scroll.get();
    for table in &laid.tables {
        table.vertical(offset, height, scale);
        pane = pane.child(table::bar(app, table, laid.width, laid.left));
    }
    drag::overlay(app, buffer, pane)
}

fn tile_height(app: &App) -> f32 { (256.0 * app.ty.scale()).round() }

/// Keep Normal-mode caret motions on visible characters; entering Insert maps back into
/// the exact original bytes. Vim operators, registers, undo and Ex commands stay in Document.
/// Modified arrows navigate the source grid, not the soft-wrapped visual rows.
pub(super) fn table_arrow(app: &mut App, event: &rune::KeyEvent) -> bool {
    if !event.mods.ctrl || event.mods.alt || event.mods.logo { return false; }
    let key = match event.key {
        rune::Key::Left => Key::Left, rune::Key::Right => Key::Right,
        rune::Key::Up => Key::Up, rune::Key::Down => Key::Down,
        _ => return false,
    };
    let Some(buffer) = app.active_buffer() else { return false; };
    if !enabled(buffer) || buffer.prompt.is_some() || !buffer.doc.vim.pending.showcmd().is_empty() { return false; }
    let laid = layout(app, buffer);
    let Some((entry, piece)) = cursor_entry(&laid, buffer) else { return false; };
    let Some(table) = laid.table(entry.line) else { return false; };
    let Some(cell) = piece.cell else { return false; };
    let (line, cell) = match key {
        Key::Left => (entry.line, cell.saturating_sub(1)),
        Key::Right => (entry.line, (cell + 1).min(table.widths.len() - 1)),
        Key::Up => (if entry.line <= table.range.start + 2 { table.range.start } else { entry.line - 1 }, cell),
        Key::Down => (if entry.line == table.range.start {
            if table.range.start + 2 < table.range.end { table.range.start + 2 } else { entry.line }
        } else { (entry.line + 1).min(table.range.end - 1) }, cell),
        _ => unreachable!(),
    };
    let Some((row, target)) = laid.rows.iter().enumerate().find(|(_, e)| e.line == line && e.row.first) else { return false; };
    let Some(piece) = target.row.pieces.iter().find(|p| p.cell == Some(cell)) else { return false; };
    let pos = Pos { line, col: piece.source[0] };
    let b = app.active_buffer_mut().unwrap();
    b.doc.key(key, &mut b.prompt, None);
    b.doc.set_cursor(pos);
    b.doc.clear_vertical_goal();
    b.markdown_cache.vertical_goal.set(Some(VerticalGoal { pos: b.doc.cursor(), revision: b.doc.revision,
        x: laid.left + piece.x, row, table_cell: Some((table.range.start, cell)) }));
    app.editor_follow = true;
    true
}

fn vertical_key(buffer: &Buffer, key: Key) -> bool {
    matches!(key, Key::Up | Key::Down)
        || (buffer.doc.mode != Mode::Insert && matches!(key, Key::Char('j' | 'k') | Key::Ctrl('u' | 'd' | 'b' | 'f')))
}

fn vertical_goal(buffer: &Buffer, layout: &Layout, key: Key) -> Option<VerticalGoal> {
    if buffer.doc.vim.pending.showcmd().is_empty() {
        if let Some((entry, piece)) = cursor_entry(layout, buffer) {
            let i = layout.rows.partition_point(|e| e.y < entry.y);
            let down = matches!(key, Key::Down | Key::Char('j') | Key::Ctrl('d' | 'f'));
            let table = layout.table(entry.line);
            let current_cell = table.and_then(|t| piece.cell.map(|cell| (t.range.start, cell)));
            let x = buffer.markdown_cache.vertical_goal.get()
                .filter(|g| g.pos == buffer.doc.cursor() && g.revision == buffer.doc.revision && g.table_cell == current_cell)
                .map_or_else(|| layout.left + piece.x + piece.x_at(piece.visible(buffer.doc.cursor_col)), |g| g.x);
            let target = if matches!(key, Key::Ctrl('u' | 'd' | 'b' | 'f')) {
                let fraction = if matches!(key, Key::Ctrl('b' | 'f')) { 1.0 } else { 0.5 };
                let step = buffer.view_rect.map_or(600.0, |r| r[3]) * fraction;
                let y = entry.y + if down { step } else { -step };
                layout.rows.partition_point(|r| r.y <= y).saturating_sub(1)
            } else if down { (i + 1).min(layout.rows.len() - 1) } else { i.saturating_sub(1) };
            let usable = |n: usize| {
                let candidate = &layout.rows[n];
                if let Some((start, cell)) = current_cell
                    && layout.table(candidate.line).is_some_and(|t| t.range.start == start) {
                    return candidate.row.pieces.iter().any(|p| p.cell == Some(cell)
                        && (candidate.row.first || !p.text.is_empty()));
                }
                !candidate.row.pieces.is_empty()
            };
            let target = if down { (target..layout.rows.len()).find(|&n| usable(n)).unwrap_or(i) }
                else { (0..=target).rev().find(|&n| usable(n)).unwrap_or(i) };
            let target_entry = &layout.rows[target];
            let target_table = layout.table(target_entry.line);
            let same_table = table.zip(target_table).is_some_and(|(a, b)| a.range.start == b.range.start);
            // Table goals use content coordinates, so revealing a column horizontally
            // cannot change the destination of the next vertical motion.
            let target_x = if same_table { x }
                else if table.is_some() { x - piece.x }
                else { x + target_table.map_or(0.0, table::Table::offset) };
            let target_piece = if same_table {
                target_entry.row.pieces.iter().find(|p| p.cell == piece.cell)
            } else {
                let local = target_x - layout.left;
                target_entry.row.pieces.iter().rev().find(|p| p.x <= local).or_else(|| target_entry.row.pieces.first())
            };
            let target_piece = target_piece?;
            let mut col = target_piece.hit(target_x - layout.left - target_piece.x);
            if buffer.doc.mode != Mode::Insert {
                col = target_piece.text.grapheme_indices(true).map(|(i, _)| target_piece.source[i])
                    .min_by_key(|byte| byte.abs_diff(col)).unwrap_or(target_piece.source[0]);
            }
            let target_cell = target_table.and_then(|t| target_piece.cell.map(|cell| (t.range.start, cell)));
            return Some(VerticalGoal { pos: Pos { line: target_entry.line, col }, revision: buffer.doc.revision,
                x: target_x, row: target, table_cell: target_cell });
        }
    }
    None
}

pub fn before_key(app: &mut App, key: Key, shift: bool) -> bool {
    let Some(buffer) = app.active_buffer() else { return false };
    if !enabled(buffer) || buffer.prompt.is_some() { return false; }
    if vertical_key(buffer, key) && let Some(mut goal) = vertical_goal(buffer, &layout(app, buffer), key) {
        let b = app.active_buffer_mut().unwrap();
        b.doc.key(key, &mut b.prompt, None);
        b.doc.set_cursor(goal.pos);
        if goal.table_cell.is_none() { normalize(b); }
        goal.pos = b.doc.cursor();
        b.markdown_cache.vertical_goal.set(Some(goal));
        app.editor_follow = true;
        return true;
    }
    buffer.markdown_cache.vertical_goal.set(None);
    if key == Key::Enter && buffer.doc.mode == Mode::Normal && buffer.doc.vim.pending.showcmd().is_empty()
        && links::follow(app) { return true; }
    let Some(buffer) = app.active_buffer_mut() else { return false };
    let handled = source_key(buffer, key, shift);
    if handled { app.editor_follow = true; }
    handled
}

/// Form fields borrow the Markdown editing rules, never a file tab or its save target.
pub(crate) fn field_buffer(source: &str) -> Buffer {
    let mut buffer = Buffer::new("field.md".into(), String::new(), None);
    buffer.loaded = true;
    // A final empty input line is editable, not a disk line-ending preference.
    buffer.doc.lines = source.split('\n').map(str::to_owned).collect();
    buffer.doc.set_shared_history(true);
    buffer
}

pub(crate) fn source_key(buffer: &mut Buffer, key: Key, shift: bool) -> bool {
    if buffer.prompt.is_none() && buffer.doc.mode == Mode::Normal && buffer.doc.vim.pending.showcmd().is_empty() {
        let visible = visible_offsets(buffer);
        let i = visible.partition_point(|s| *s <= buffer.doc.cursor_col).saturating_sub(1);
        match key {
            Key::Left | Key::Char('h') | Key::Right | Key::Char('l') => {
                let target = if matches!(key, Key::Left | Key::Char('h')) { i.saturating_sub(1) } else { (i + 1).min(visible.len().saturating_sub(1)) };
                buffer.doc.key(key, &mut buffer.prompt, None);
                buffer.doc.cursor_col = visible.get(target).copied().unwrap_or(0);
                return true;
            }
            Key::Char('i' | 'a') => {
                buffer.doc.cursor_col = visible.get(i).copied().unwrap_or(buffer.doc.lines[buffer.doc.cursor_line].len());
                buffer.doc.key(key, &mut buffer.prompt, None);
                return true;
            }
            _ => {}
        }
    }
    edit::key(buffer, key, shift)
}

pub fn normalize(buffer: &mut Buffer) {
    if !enabled(buffer) || buffer.doc.mode == Mode::Insert { return; }
    if let Some(table) = table_at(buffer, buffer.doc.cursor_line)
        && edit::separator(&buffer.doc.lines[buffer.doc.cursor_line]) {
        buffer.doc.cursor_line = if table.start + 2 < table.end { table.start + 2 } else { table.start };
    }
    buffer.doc.cursor_col = visible_offsets(buffer).into_iter().min_by_key(|s| s.abs_diff(buffer.doc.cursor_col)).unwrap_or(0);
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(super) fn app(raw: &str) -> App {
        let mut app = App::new();
        app.open_file("/notes/test.md", None);
        app.apply_opened_file("/notes/test.md", raw.as_bytes());
        app.active_buffer_mut().unwrap().view_rect = Some([20.0, 30.0, 620.0, 380.0]);
        app
    }

    #[test]
    fn normal_cursor_stays_a_block_on_list_markers_spaces_and_empty_lines() {
        let raw = "- item\n  - nested\n- \ntext  \n  \n\n**bold** and i\n# Heading\n";
        let mut app = app(raw);
        for mode in [Mode::Normal, Mode::Visual, Mode::Insert] {
            for (line, text) in raw.lines().enumerate() {
                for col in text.char_indices().map(|(byte, _)| byte).chain(std::iter::once(text.len())) {
                    let b = app.active_buffer_mut().unwrap();
                    b.doc.mode = mode;
                    b.doc.cursor_line = line;
                    b.doc.cursor_col = col;
                    let b = app.active_buffer().unwrap();
                    let rect = cursor_rect(&app, b).unwrap();
                    assert!(rect.iter().all(|n| n.is_finite()));
                    if mode == Mode::Insert {
                        assert_eq!(rect[2], 2.0, "Insert retains its beam at {line}:{col}");
                    } else {
                        let minimum = cursor_font(&app, b).size * 0.55;
                        assert!(rect[2] >= minimum, "{mode:?} cursor became thin at {line}:{col}: {rect:?}");
                    }
                    assert_eq!(b.doc.mode, mode);
                    assert_eq!(b.doc.text_for_disk(), raw);
                }
            }
        }
        if let Some(path) = std::env::var_os("NEOISM_RUNE_CURSOR_WHITESPACE_PNG") {
            let b = app.active_buffer_mut().unwrap();
            b.doc.mode = Mode::Normal;
            b.doc.cursor_line = 2;
            b.doc.cursor_col = 1;
            let mut rt = rune::Runtime::with_text(app, crate::shells::chat_first::root, (900.0, 600.0), rune::Env::new(true, 1.0),
                rune::text::TextSystem::new(crate::FONTS, ("Geist", "Geist Mono")));
            let now = std::time::Instant::now();
            for frame in 0..40 {
                rt.update(|a, _| {
                    let target = a.cursor_target();
                    a.cursor.tick(target, now + std::time::Duration::from_millis(frame * 8));
                    let clip = a.cursor_clip();
                    a.cursor.place(clip);
                });
                rt.frame(1.0 / 120.0);
            }
            use rune::render::{Gpu, Offscreen, Renderer, OFFSCREEN_FORMAT};
            let gpu = Gpu::headless();
            let target = Offscreen::with_format(&gpu.device, 900, 600, OFFSCREEN_FORMAT);
            let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
            renderer.prepare(&gpu.device, &gpu.queue, &mut rt.text.atlas, &rt.instances, (900, 600));
            renderer.upload_images(&gpu.device, &gpu.queue, &mut rt.images);
            let mut enc = gpu.device.create_command_encoder(&Default::default());
            renderer.draw(&mut enc, &target.view, [0.0, 0.0, 0.0, 1.0]);
            target.copy(&mut enc);
            renderer.submit(&gpu.queue, enc);
            rune::render::write_png(std::path::Path::new(&path), 900, 600, &target.read(&gpu.device)).unwrap();
        }
    }

    #[test]
    fn external_edit_landing_mounts_on_cached_rows_and_keeps_reader_state() {
        let mut rt = rune::Runtime::new(app("# Title\n\nSome **prose**\n\n| head |\n| --- |\n| cell |\n"), |a, _| {
            el().size(620.0, 380.0).child(view(a, a.active_buffer().unwrap()))
        }, (620.0, 380.0), rune::Env::new(true, 1.0));
        for _ in 0..4 { rt.frame(1.0 / 60.0); }
        let count = |rt: &rune::Runtime<App>| rt.elements().iter().filter(|e| e.key.as_deref() == Some("external-edit")).count();
        assert_eq!(count(&rt), 0);
        // Mount after a plain row has already been memoized; repeat on a table row.
        for line in [2, 6] {
            rt.update(|a, _| {
                let b = a.active_buffer_mut().unwrap();
                b.external_edit = Some(super::super::external_edit::Flash::new(line, line, b.doc.revision));
            });
            for _ in 0..4 { rt.frame(1.0 / 60.0); }
            assert!(count(&rt) > 0, "the landing must reach the native render tree");
            assert_eq!(rt.state.active_buffer().unwrap().doc.cursor_line, 0);
            assert!(!rt.state.active_buffer().unwrap().doc.follow_cursor);
            rt.update(|a, _| {
                let f = a.active_buffer_mut().unwrap().external_edit.as_mut().unwrap();
                f.started -= std::time::Duration::from_secs(1);
                assert!(!a.external_edit_tick());
            });
            for _ in 0..4 { rt.frame(1.0 / 60.0); }
            assert_eq!(count(&rt), 0);
        }
    }

    #[test]
    fn normal_renders_and_insert_reveals_only_current_source_line() {
        let raw = "### Heading\n**body** and [[Target|label]]\n";
        let mut app = app(raw);
        let text = |a: &App| {
            let b = a.active_buffer().unwrap();
            layout(a, b).rows.iter().map(|e| e.row.pieces.iter().map(|p| p.text.clone()).collect::<String>()).collect::<Vec<_>>()
        };
        assert_eq!(&text(&app)[..2], &["Heading", "body and label"]);
        assert!(before_key(&mut app, Key::Char('i'), false));
        assert_eq!(&text(&app)[..2], &["### Heading", "body and label"]);
        let b = app.active_buffer_mut().unwrap();
        b.doc.key(Key::Esc, &mut b.prompt, None);
        normalize(b);
        assert_eq!(&text(&app)[..2], &["Heading", "body and label"]);
        let b = app.active_buffer().unwrap();
        assert_eq!(b.doc.text_for_disk(), raw);
        assert!(!b.dirty(), "mode changes must not alter the saved document");
    }

    #[test]
    fn blank_lines_and_hidden_fences_keep_valid_empty_source_ranges() {
        let app = app("# Title\n\n```rust\n\nlet x = 1;\n```\n\n---\n");
        let b = app.active_buffer().unwrap();
        let layout = layout(&app, b);
        assert!(layout.height > 0.0);
        for entry in &layout.rows {
            for piece in &entry.row.pieces {
                assert_eq!(piece.source.len(), piece.text.len() + 1);
                assert!(piece.source.iter().all(|byte| *byte <= b.doc.lines[entry.line].len()));
            }
        }
    }

    #[test]
    fn rendered_unicode_clicks_and_scrolled_caret_use_source_bytes() {
        let mut app = app("### hé **世界**\nline two\n");
        let (x, y, expected) = {
            let b = app.active_buffer().unwrap();
            let layout = layout(&app, b);
            let entry = &layout.rows[0];
            let p = &entry.row.pieces[0];
            let byte = p.text.find('世').unwrap();
            (layout.left + p.x_at(byte) + 0.1, entry.y, b.doc.lines[0].find('世').unwrap())
        };
        assert_eq!(hit(&app, app.active_buffer().unwrap(), x, y), Some((0, expected)));
        app.active_buffer_mut().unwrap().doc.cursor_col = expected;
        let before = cursor_rect(&app, app.active_buffer().unwrap()).unwrap();
        app.active_buffer().unwrap().scroll.set((19.0, 100.0, 380.0));
        let after = cursor_rect(&app, app.active_buffer().unwrap()).unwrap();
        assert!((before[1] - after[1] - 19.0).abs() < 0.1);
        assert_eq!(cursor_glyph(&app, app.active_buffer().unwrap()).as_deref(), Some("世"));
    }

    #[test]
    fn table_stays_rendered_in_insert_and_cell_hit_maps_to_raw_source() {
        let raw = "| **hé** | 世界 |\n| --- | --- |\n| a | b |\n";
        let mut app = app(raw);
        let b = app.active_buffer_mut().unwrap();
        b.doc.mode = Mode::Insert;
        b.doc.cursor_col = b.doc.lines[0].find('世').unwrap();
        let b = app.active_buffer().unwrap();
        let layout = layout(&app, b);
        let entry = &layout.rows[0];
        assert_eq!(entry.row.pieces.len(), 2);
        assert_eq!(entry.row.pieces[0].text, "hé");
        let cell = &entry.row.pieces[1];
        assert_eq!(hit(&app, b, layout.left + cell.x + 0.1, entry.y), Some((0, b.doc.cursor_col)));
        assert_eq!(b.doc.text_for_disk(), raw);
    }

    #[test]
    fn append_edits_inside_formatting_and_undo_restores_saved_source() {
        let mut app = app("**word**\n");
        app.active_buffer_mut().unwrap().doc.cursor_col = 5;
        assert!(before_key(&mut app, Key::Char('a'), false));
        let b = app.active_buffer_mut().unwrap();
        assert_eq!(b.doc.cursor_col, 6);
        b.doc.type_text("!");
        b.doc.key(Key::Esc, &mut b.prompt, None);
        normalize(b);
        assert_eq!(b.doc.text_for_disk(), "**word!**\n");
        assert!(b.doc.undo());
        assert_eq!(b.doc.text_for_disk(), "**word**\n");
        assert!(!b.dirty());
        let layout = layout(&app, app.active_buffer().unwrap());
        let piece = &layout.rows[0].row.pieces[0];
        assert_eq!(piece.selected(5..6), 3..4, "the last visible character before hidden delimiters is selected");
    }

    #[test]
    fn wrapped_table_cells_keep_their_own_caret_and_hit_coordinates() {
        let raw = format!("| short | {} |\n| --- | --- |\n", "long cell ".repeat(30));
        let mut app = app(&raw);
        let b = app.active_buffer_mut().unwrap();
        b.doc.mode = Mode::Insert;
        b.doc.cursor_col = edit::cells(&b.doc.lines[0])[0].end;
        let b = app.active_buffer().unwrap();
        let layout = layout(&app, b);
        let (entry, p) = cursor_entry(&layout, b).unwrap();
        assert_eq!(entry.y, layout.rows[0].y);
        assert!(p.x < layout.width * 0.5);
        let entry = layout.rows.iter().filter(|e| e.line == 0).next_back().unwrap();
        assert_eq!(hit(&app, b, layout.left + 8.1 * app.ty.scale(), entry.y), Some((0, b.doc.cursor_col)));
    }

    #[test]
    fn vertical_motions_skip_the_hidden_table_delimiter() {
        let mut app = app("| head |\n| --- |\n| body |\n");
        assert!(before_key(&mut app, Key::Char('j'), false));
        assert_eq!(app.active_buffer().unwrap().doc.cursor_line, 2);
        assert!(cursor_rect(&app, app.active_buffer().unwrap()).is_some());
        assert!(before_key(&mut app, Key::Char('k'), false));
        assert_eq!(app.active_buffer().unwrap().doc.cursor_line, 0);
    }

    fn table_runtime(raw: &str, mode: Mode, cell: usize) -> rune::Runtime<App> {
        let mut app = app(raw);
        app.ty.size = 14.0;
        let b = app.active_buffer_mut().unwrap();
        b.doc.mode = mode;
        b.doc.cursor_col = edit::cells(&b.doc.lines[0])[cell].start;
        if mode == Mode::Visual { b.doc.visual_anchor = Some(b.doc.cursor()); }
        let mut rt = rune::Runtime::new(app, crate::shells::chat_first::root,
            (620.0, 500.0), rune::Env::new(true, 1.0));
        rt.on_key = Some(crate::on_key);
        for _ in 0..4 { rt.frame(1.0 / 60.0); }
        rt
    }

    fn arrow(rt: &mut rune::Runtime<App>, key: rune::Key) {
        rt.key(rune::KeyEvent { key, mods: Default::default() });
        rt.frame(1.0 / 60.0);
    }

    #[test]
    fn control_arrows_move_by_whole_table_cells_and_rows_without_editing() {
        let raw = format!("| left | {} | right |\n| --- | --- | --- |\n| one | | three |\n| last | {} | end |\n\nAfter table\n", "wrapped 世界 ".repeat(30), "wrapped again ".repeat(20));
        for mode in [Mode::Normal, Mode::Insert, Mode::Visual] {
            let mut rt = table_runtime(&raw, mode, 1);
            let anchor = rt.state.active_buffer().unwrap().doc.visual_anchor;
            // Native Ctrl on Linux/Windows includes the primary-shortcut alias.
            let mods = rune::Mods { ctrl: true, cmd: !cfg!(target_os = "macos"), ..Default::default() };
            let check = |rt: &rune::Runtime<App>, line, cell| {
                let b = rt.state.active_buffer().unwrap();
                let laid = layout(&rt.state, b);
                let (entry, piece) = cursor_entry(&laid, b).unwrap();
                assert_eq!((entry.line, piece.cell), (line, Some(cell)), "{mode:?}");
                assert!(entry.row.first, "modified arrows skip visual continuations");
                assert_eq!(b.doc.cursor_col, piece.source[0]);
                assert_eq!(b.doc.mode, mode);
                assert_eq!(b.doc.visual_anchor, anchor);
            };
            // Ordinary Down still enters a soft wrap in the same source cell.
            arrow(&mut rt, rune::Key::Down);
            let b = rt.state.active_buffer().unwrap();
            assert_eq!(b.doc.cursor_line, 0);
            assert!(!cursor_entry(&layout(&rt.state, b), b).unwrap().0.row.first);
            for (key, line, cell) in [
                (rune::Key::Down, 2, 1), (rune::Key::Down, 3, 1),
                (rune::Key::Down, 3, 1), (rune::Key::Up, 2, 1),
                (rune::Key::Up, 0, 1), (rune::Key::Up, 0, 1),
                (rune::Key::Right, 0, 2), (rune::Key::Right, 0, 2),
                (rune::Key::Left, 0, 1), (rune::Key::Left, 0, 0),
                (rune::Key::Left, 0, 0),
            ] {
                rt.key(rune::KeyEvent { key, mods }); rt.frame(1.0 / 60.0);
                check(&rt, line, cell);
            }
            assert_eq!(rt.state.active_buffer().unwrap().doc.text_for_disk(), raw);
            assert!(!rt.state.active_buffer().unwrap().dirty());
        }
        let mut rt = table_runtime("| head |\n| --- |\n\nAfter\n", Mode::Insert, 0);
        rt.key(rune::KeyEvent { key: rune::Key::Down, mods: rune::Mods { ctrl: true, ..Default::default() } });
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.active_buffer().unwrap().doc.cursor_line, 0, "header-only table must never enter its separator");
    }

    #[test]
    fn markdown_uses_configured_body_size_and_refreshes_geometry_when_it_changes() {
        let raw = "# Heading\nbody 世界 text\n\n| head | value |\n| --- | --- |\n| body | text |\n\n```rust\nlet value = 2;\n```\n";
        let mut rt = rune::Runtime::new(app(raw), crate::shells::chat_first::root,
            (620.0, 500.0), rune::Env::new(true, 1.0));
        for _ in 0..4 { rt.frame(1.0 / 60.0); }
        let mut previous = None;
        for size in [11.0, 14.0, 22.0] {
            rt.update(|a, _| { a.ty.size = size; });
            rt.frame(1.0 / 60.0);
            let b = rt.state.active_buffer().unwrap();
            let laid = layout(&rt.state, b);
            for line in [1, 3, 5, 8] {
                let e = laid.rows.iter().find(|e| e.line == line).unwrap();
                assert_eq!(e.row.pieces[0].font.size, size, "body, table and code all use the configured size");
                assert_eq!(hit(&rt.state, b, laid.left + e.row.pieces[0].x + 0.1, e.y), Some((line, e.row.pieces[0].source[0])));
            }
            assert_eq!(laid.rows[0].row.pieces[0].font, rt.state.ty.chat_heading(1));
            if let Some(height) = previous { assert!(laid.rows.iter().find(|e| e.line == 1).unwrap().row.height > height); }
            previous = Some(laid.rows.iter().find(|e| e.line == 1).unwrap().row.height);
            assert_eq!(b.doc.text_for_disk(), raw);
            assert!(!b.dirty());
        }
    }

    #[test]
    fn table_arrows_skip_other_cells_padding_and_keep_empty_cells_in_the_same_column() {
        let raw = format!("| short | {} |\n| --- | --- |\n| | middle |\n| final | tail |\n\nAfter table\n", "long neighbouring cell ".repeat(30));
        for mode in [Mode::Normal, Mode::Insert, Mode::Visual] {
            let mut rt = table_runtime(&raw, mode, 0);
            let laid = layout(&rt.state, rt.state.active_buffer().unwrap());
            assert!(laid.rows.iter().filter(|e| e.line == 0).count() > 3);
            for expected in [2, 3] {
                arrow(&mut rt, rune::Key::Down);
                let b = rt.state.active_buffer().unwrap();
                assert_eq!(b.doc.cursor_line, expected, "mode={mode:?}");
                let cell = &edit::cells(&b.doc.lines[expected])[0];
                assert!(cell.start <= b.doc.cursor_col && b.doc.cursor_col <= cell.end);
                let laid = layout(&rt.state, b);
                assert_eq!(cursor_entry(&laid, b).unwrap().1.cell, Some(0));
                assert_eq!(b.doc.mode, mode);
            }
            arrow(&mut rt, rune::Key::Up);
            assert_eq!(rt.state.active_buffer().unwrap().doc.cursor_line, 2);
            arrow(&mut rt, rune::Key::Up);
            assert_eq!(rt.state.active_buffer().unwrap().doc.cursor_line, 0);
            arrow(&mut rt, rune::Key::Down);
            arrow(&mut rt, rune::Key::Down);
            arrow(&mut rt, rune::Key::Down);
            assert_eq!(rt.state.active_buffer().unwrap().doc.cursor_line, 4, "only the final table row may exit to the following line");
            assert_eq!(rt.state.active_buffer().unwrap().doc.text_for_disk(), raw);
            assert!(!rt.state.active_buffer().unwrap().dirty());
        }
    }

    #[test]
    fn table_insert_arrows_visit_each_wrapped_cell_line_even_after_horizontal_scroll() {
        let raw = format!("| first | {} |\n| --- | --- |\n| end | last |\n\nAfter table\n", "wrapped words ".repeat(24));
        let mut rt = table_runtime(&raw, Mode::Insert, 1);
        let laid = layout(&rt.state, rt.state.active_buffer().unwrap());
        let rows: Vec<usize> = laid.rows.iter().enumerate().filter_map(|(i, e)| (e.line == 0).then_some(i)).collect();
        assert!(rows.len() > 3);
        let first = &laid.rows[rows[0]].row.pieces[1];
        let byte = first.text.grapheme_indices(true).next_back().unwrap().0;
        let source = first.source[byte];
        rt.update(|a, _| { a.active_buffer_mut().unwrap().doc.cursor_col = source; });
        rt.frame(1.0 / 60.0);
        for (step, expected) in rows.iter().enumerate().skip(1) {
            if step == 2 {
                let table = &laid.tables[0];
                table.reveal(table.width, 1.0, laid.width, rt.state.ty.scale());
                assert!(table.offset() > 0.0);
            }
            arrow(&mut rt, rune::Key::Down);
            let b = rt.state.active_buffer().unwrap();
            let current = layout(&rt.state, b);
            let (entry, cell) = cursor_entry(&current, b).unwrap();
            assert_eq!(b.doc.cursor_line, 0, "a wrapped cell must not jump to another source row");
            assert_eq!(entry.y, current.rows[*expected].y, "wrapped step {step}");
            assert_eq!(cell.cell, Some(1));
        }
        arrow(&mut rt, rune::Key::Down);
        let b = rt.state.active_buffer().unwrap();
        assert_eq!(b.doc.cursor_line, 2);
        assert_eq!(cursor_entry(&layout(&rt.state, b), b).unwrap().1.cell, Some(1));
        arrow(&mut rt, rune::Key::Up);
        let b = rt.state.active_buffer().unwrap();
        let current = layout(&rt.state, b);
        assert_eq!(cursor_entry(&current, b).unwrap().0.y, current.rows[*rows.last().unwrap()].y);
        assert_eq!(b.doc.text_for_disk(), raw);
        assert!(!b.dirty());
    }

    #[test]
    fn native_view_mounts_only_visible_tiles_and_reveals_without_dirtying() {
        let text = format!("### Heading\n{}", "A paragraph with **bold** and `code`.\n".repeat(500));
        let mut app = app(&text);
        app.active_buffer_mut().unwrap().view_rect = None;
        let mut runtime = rune::Runtime::new(app, |a: &App, _: &mut rune::Cx<App>| {
            col().w_full().h_full().child(super::view(a, a.active_buffer().unwrap()))
        }, (620.0, 380.0), rune::Env::new(true, 1.0));
        for _ in 0..3 { runtime.frame(1.0 / 60.0); }
        let elements = runtime.elements();
        assert!(elements.iter().any(|e| e.text.as_deref() == Some("Heading")));
        assert!(elements.iter().filter(|e| e.text.as_deref() == Some("A paragraph with bold and code.")).count() < 80);
        runtime.update(|a, _| { assert!(before_key(a, Key::Char('i'), false)); });
        runtime.frame(1.0 / 60.0);
        assert!(runtime.elements().iter().any(|e| e.text.as_deref() == Some("### Heading")));
        assert!(!runtime.state.active_buffer().unwrap().dirty());
    }

    #[test]
    fn wheel_and_trackpad_travel_match_code_editor() {
        let mut distances = Vec::new();
        for path in ["/notes/scroll.rs", "/notes/scroll.md"] {
            let mut app = App::new();
            app.open_file(path, None);
            app.apply_opened_file(path, "plain line\n".repeat(400).as_bytes());
            let mut runtime = rune::Runtime::new(app, |a: &App, _: &mut rune::Cx<App>| {
                super::super::view::view(a)
            }, (620.0, 380.0), rune::Env::new(true, 1.0));
            for _ in 0..3 { runtime.frame(1.0 / 120.0); }
            runtime.wheel_event(WheelEvent::new(0.0, -40.0).at(300.0, 180.0));
            for frame in 0..180 {
                runtime.update(|a, tx| { a.scrollers.step(frame as f64 / 120.0, tx); });
                runtime.frame(1.0 / 120.0);
            }
            let notch = runtime.state.active_buffer().unwrap().scroll.get().0;
            runtime.wheel_event(WheelEvent::new(0.0, -6.0).precise(true).at(300.0, 180.0));
            for frame in 180..184 {
                runtime.update(|a, tx| { a.scrollers.step(frame as f64 / 120.0, tx); });
                runtime.frame(1.0 / 120.0);
            }
            distances.push((notch, runtime.state.active_buffer().unwrap().scroll.get().0));
        }
        assert!(distances[0].0 > 0.0);
        assert!(distances[0].1 > distances[0].0);
        assert!((distances[0].0 - distances[1].0).abs() < 0.1, "wheel: {distances:?}");
        assert!((distances[0].1 - distances[1].1).abs() < 0.1, "trackpad: {distances:?}");
    }
}