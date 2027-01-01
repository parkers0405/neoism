//! Card chrome is tiled independently of editable source rows. A 100k-line fence
//! still mounts only viewport rows, never a single enormous code text element.
use super::*;
use crate::agent::timeline::{code_header, code_surface};

pub(super) struct Card {
    pub range: Range<usize>,
    pub top: f32,
    pub bottom: f32,
    pub inset: f32,
    language: String,
    end: usize,
    ink: Vec<Vec<Span>>,
}

pub(super) fn cards(app: &App, buffer: &Buffer, lines: &[Line], diagrams: &[mermaid::Diagram]) -> Vec<Card> {
    let mut result = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        if !matches!(lines[i].kind, Kind::Fence) { i += 1; continue; }
        let start = i;
        i += 1;
        while i < lines.len() && matches!(lines[i].kind, Kind::Code { .. }) { i += 1; }
        let end = i;
        if i < lines.len() && matches!(lines[i].kind, Kind::Fence) { i += 1; }
        let diagram = diagrams.get(diagrams.partition_point(|d| d.range.end <= start));
        if diagram.is_some_and(|d| d.range == (start..i) && !matches!(d.entry, crate::mermaid::Entry::Failed(_))) { continue; }
        let raw = buffer.doc.lines[start].trim_start();
        let language = raw.trim_start_matches(['`', '~']).split_whitespace().next().unwrap_or("text").to_owned();
        let digits = end.saturating_sub(start + 1).max(1).to_string();
        let number_width = rune::text::geometry(&digits, &[], app.ty.body(), None).caret(digits.len())[0];
        let body = &buffer.doc.lines[start + 1..end];
        let source = body.join("\n");
        let mut offsets = Vec::with_capacity(body.len());
        let mut offset = 0;
        for line in body { offsets.push(offset); offset += line.len() + 1; }
        let mut ink = vec![Vec::new(); body.len()];
        // Highlight the entire fence, as chat does, so multiline strings/comments
        // keep their state. Distribute tokens, not repeated scans per source line.
        if language != "mermaid" {
        for (range, paint) in rune_kit::syntax::highlight(Some(&language), &source).iter() {
            let color = match paint {
                rune_kit::syntax::Paint::Kind(kind) => super::super::view::syntax_color(app.pal, *kind).map(rgb),
                rune_kit::syntax::Paint::Color(color) => Some(*color),
            };
            let Some(color) = color else { continue };
            let first = offsets.partition_point(|&at| at <= range.start).saturating_sub(1);
            for n in first..body.len() {
                let start = offsets[n];
                if start >= range.end { break; }
                let a = range.start.max(start) - start;
                let b = range.end.min(start + body[n].len()).saturating_sub(start);
                if a < b { ink[n].push(Span::new(a, b).color(color)); }
            }
        }
        }
        result.push(Card { range: start..i, top: 0.0, bottom: 0.0, inset: 22.0 + number_width + 18.0, language, end, ink });
    }
    result
}

impl Card {
    pub fn ink(&self, line: usize) -> Option<&[Span]> {
        line.checked_sub(self.range.start + 1).and_then(|n| self.ink.get(n)).map(Vec::as_slice)
    }
    pub fn number(&self, entry: &Entry) -> Option<usize> {
        (entry.row.first && entry.line > self.range.start && entry.line < self.end).then_some(entry.line - self.range.start)
    }
    pub fn view(&self, app: &App, buffer: &Buffer, width: f32, tile_top: f32) -> El {
        let surface = code_surface(app.pal).w(width).h(self.bottom - self.top);
        if self.top + 38.0 <= tile_top { return surface; }
        // Match the chat Copy payload: body only, with its terminating newline.
        let mut source = buffer.doc.lines[self.range.start + 1..self.end].join("\n");
        if self.end > self.range.start + 1 { source.push('\n'); }
        let header = if mermaid::language(&self.language) {
            let editing = buffer.doc.mode == Mode::Insert && self.range.contains(&buffer.doc.cursor_line);
            crate::agent::timeline::code_header_with_action(app.pal, app.ty, &self.language, source,
                Some(mermaid::edit_button(app, buffer, self.range.start, editing)))
        } else { code_header(app.pal, app.ty, &self.language, source) };
        surface.child(header)
    }
}