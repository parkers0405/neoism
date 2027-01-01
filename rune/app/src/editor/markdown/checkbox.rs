//! Rendered task controls edit source bytes without borrowing the editor's caret.
use super::{Kind, Mode, layout, parsed};
use crate::app::App;

/// Consume only the measured checkbox glyph, never its trailing space or label.
/// `Kind::Task::marker` is the interior byte (the closing `]` for shorthand `[]`).
pub(super) fn press(app: &mut App, point: [f32; 2]) -> bool {
    let Some(buffer) = app.active_buffer() else { return false; };
    if !super::enabled(buffer) || !buffer.loaded || buffer.prompt.is_some() { return false; }
    let Some(rect) = buffer.view_rect else { return false; };
    // Do not shape an unrelated document for clicks in chrome or another pane.
    if !(point[0] >= rect[0] && point[0] < rect[0] + rect[2]
        && point[1] >= rect[1] && point[1] < rect[1] + rect[3]) { return false; }
    let laid = layout(app, buffer);
    let y = point[1] - rect[1] + buffer.scroll.get().0;
    let i = laid.rows.partition_point(|e| e.y <= y).saturating_sub(1);
    let Some(entry) = laid.rows.get(i) else { return false; };
    if y < entry.y || y >= entry.y + entry.row.height
        || (buffer.doc.mode == Mode::Insert && buffer.doc.cursor_line == entry.line)
    { return false; }
    let projected = parsed(buffer);
    let Kind::Task { checked, marker } = projected[entry.line].kind else { return false; };
    let Some(open) = marker.checked_sub(1) else { return false; };
    let x = point[0] - rect[0] - laid.left;
    let hit = entry.row.pieces.iter().any(|piece| {
        // The source map distinguishes the task prefix from checkbox characters
        // written in its label, including on wrapped continuation rows.
        let Some((byte, ch)) = piece.text.char_indices().find(|&(byte, ch)| {
            matches!(ch, '☐' | '☑') && piece.source[byte] == open
        }) else { return false; };
        piece.geometry.range_rects(byte..byte + ch.len_utf8()).into_iter().any(|r| {
            let local = [x - piece.x, y - entry.y];
            local[0] >= r[0] && local[0] < r[0] + r[2]
                && local[1] >= r[1] && local[1] < r[1] + r[3]
        })
    });
    if !hit { return false; }
    let line = entry.line;
    let doc = &mut app.active_buffer_mut().unwrap().doc;
    // Validate the parser contract before starting a transaction. For [] only
    // insert the interior byte; all other toggles are a one-byte replacement.
    let raw = doc.lines[line].as_bytes();
    if raw.get(open) != Some(&b'[') { return false; }
    let (end, replacement) = match raw.get(marker) {
        Some(b']') if !checked => (marker, "x"),
        Some(b' ') if raw.get(marker + 1) == Some(&b']') => (marker + 1, "x"),
        Some(b'x' | b'X') if raw.get(marker + 1) == Some(&b']') => (marker + 1, " "),
        _ => return false,
    };
    let follow = doc.follow_cursor;
    doc.end_insert_group();
    doc.break_undo_group();
    doc.save_undo();
    doc.lines[line].replace_range(marker..end, replacement);
    if end == marker {
        // [] grows by one byte: keep positions attached to the same source text.
        // Snapshot the original caret above so undo still returns to its old byte.
        if doc.cursor_line == line && doc.cursor_col >= marker { doc.cursor_col += 1; }
        if let Some(anchor) = &mut doc.visual_anchor {
            if anchor.line == line && anchor.col >= marker { anchor.col += 1; }
        }
    }
    doc.mark_edited();
    doc.follow_cursor = follow;
    doc.commit_undo();
    true
}