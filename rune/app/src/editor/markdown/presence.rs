//! Project the code editor's presence marks through Markdown's measured source map.
//! No second collaboration path: UTF-16 wire positions are decoded by collab::view,
//! then rendered with its same colours, blink, mode shapes and orb/name flags.
use super::*;
use crate::collab::view::{self, Mark, RowGeometry};

pub(super) fn marks(app: &App, buffer: &Buffer, line: usize) -> Vec<Mark> {
    view::line_marks(app, buffer.shared.as_ref().map(|s| s.buffer_id.as_str()), line, &buffer.doc.lines[line])
}

/// Resolve hidden syntax, wrap boundaries and cell padding to exactly one piece. Like
/// the local cursor, prefer a containing piece, then the nearest preceding endpoint.
fn owner(layout: &Layout, line: usize, source: usize) -> Option<(usize, usize)> {
    let mut before = None;
    let mut after = None;
    let first = layout.rows.partition_point(|e| e.line < line);
    for (i, entry) in layout.rows.iter().enumerate().skip(first).take_while(|(_, e)| e.line == line) {
        for (j, piece) in entry.row.pieces.iter().enumerate() {
            let (start, end) = (piece.source[0], *piece.source.last().unwrap());
            if start <= source && source < end { return Some((i, j)); }
            if end <= source && before.is_none_or(|(_, _, best)| end > best) { before = Some((i, j, end)); }
            if start > source && after.is_none_or(|(_, _, best)| start < best) { after = Some((i, j, start)); }
        }
    }
    before.or(after).map(|(i, j, _)| (i, j)).or_else(|| {
        layout.diagrams.iter().find(|d| d.range.contains(&line)).map(|d| (d.row, 0))
    })
}

fn project(mark: &Mark, piece: &Piece, owns_caret: bool, newline: bool) -> Mark {
    let mut projected = mark.clone();
    projected.caret = mark.caret.filter(|_| owns_caret).map(|(byte, insert)| (piece.visible(byte), insert));
    projected.band = mark.band.and_then(|(a, b, runs_on)| {
        let range = piece.selected(a..b);
        let runs_on = runs_on && newline;
        (!range.is_empty() || runs_on).then_some((if range.is_empty() { piece.text.len() } else { range.start },
            if range.is_empty() { piece.text.len() } else { range.end }, runs_on))
    });
    projected
}

pub(super) fn decorate(app: &App, mut visual: El, layout: &Layout, i: usize, marks: &[Mark]) -> El {
    let entry = &layout.rows[i];
    for (peer, mark) in marks.iter().enumerate() {
        let caret_owner = mark.caret.and_then(|(byte, _)| owner(layout, entry.line, byte));
        // The newline stub belongs only to the final cell/row, never to padded cells.
        let newline_owner = owner(layout, entry.line, usize::MAX);
        for (j, piece) in entry.row.pieces.iter().enumerate() {
            let projected = project(mark, piece, caret_owner == Some((i, j)), newline_owner == Some((i, j)));
            let byte = projected.caret.map_or(piece.text.len(), |(b, _)| b);
            let x = piece.x_at(byte);
            let advance = piece.text[byte..].graphemes(true).next()
                .map_or(piece.font.size * 0.55, |g| (piece.x_at(byte + g.len()) - x).abs()).max(2.0);
            let x_of = |byte| piece.x_at(byte);
            let geometry = RowGeometry { x_of: &x_of, start: 0, end: piece.text.len(), last: true,
                line_len: piece.text.len(), line_h: entry.row.height, adv: advance,
                font: piece.font.size, top: i == 0 };
            // Isolate child keys: one peer can select several cells on the same row.
            let overlay = el().key(format!("md-peer:{peer}:{j}")).w(piece.width).h(entry.row.height).absolute(piece.x, 0.0);
            visual = visual.child(view::decorate(app, overlay, &projected, &geometry));
        }
    }
    visual
}