//! Spelling is a prose decoration, independent of language servers and source projection.
use super::*;
use crate::ui::context::Command;

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct WordTarget {
    pub path: String,
    pub tab: u64,
    pub revision: u64,
    pub line: usize,
    pub range: Range<usize>,
    pub word: String,
    pub suggestions: Vec<String>,
}

#[derive(Clone)]
pub(super) struct Word {
    pub(super) range: Range<usize>,
    text: String,
    suggestions: Vec<String>,
}

fn prose(line: &Line) -> String {
    if matches!(line.kind, Kind::Code { .. } | Kind::Fence | Kind::Frontmatter | Kind::Rule) { return String::new(); }
    let mut bytes = line.text.as_bytes().to_vec();
    for mark in line.marks.iter().filter(|m| m.code || m.link) {
        bytes[mark.start..mark.end].fill(b' ');
    }
    String::from_utf8(bytes).expect("whole marked spans replaced")
}

pub(super) fn words(app: &App, buffer: &Buffer, line: usize) -> Vec<Word> {
    if !app.markdown_spellcheck { return Vec::new(); }
    let projected = parsed(buffer);
    let Some(projected) = projected.get(line) else { return Vec::new() };
    let text = prose(projected);
    if text.is_empty() { return Vec::new(); }
    let Some(found) = buffer.markdown_cache.spelling.check(&text, app.waker.clone()) else { return Vec::new() };
    found.iter().filter_map(|word| {
        let start = *projected.source.get(word.range.start)?;
        // A display boundary after **bold** can skip closing syntax. End at the last
        // actual source byte instead, and never replace words spanning hidden markup.
        let end = projected.source.get(word.range.end.checked_sub(1)?)? + 1;
        (buffer.doc.lines[line].get(start..end) == Some(word.text.as_str())).then(|| Word {
            range: start..end, text: word.text.clone(), suggestions: word.suggestions.clone(),
        })
    }).collect()
}

pub(super) fn decorate(app: &App, mut visual: El, piece: &Piece, height: f32, words: &[Word]) -> El {
    let scale = app.ty.scale();
    for word in words {
        if word.range.end <= piece.source[0] || word.range.start >= *piece.source.last().unwrap() { continue; }
        for (index, [x, _, w, _]) in piece.geometry.range_rects(piece.selected(word.range.clone())).into_iter().enumerate() {
            if w <= 0.0 { continue; }
            let color = rgb(app.pal.red);
            let steps = (w / (2.0 * scale)).ceil() as usize;
            let points: Vec<_> = (0..=steps).map(|i| [(i as f32 * 2.0 * scale).min(w),
                if i % 2 == 0 { scale } else { 2.0 * scale }]).collect();
            visual = visual.child(rune::canvas(rune::Shape::new().view_box(w, 3.0 * scale)
                .stroke(points, scale.max(1.0), color)).key(format!("spelling-underline:{}:{}:{index}", piece.source[0], word.range.start))
                .absolute(piece.x + x, height - 3.0 * scale).w(w).h(3.0 * scale));
        }
    }
    visual
}

pub(crate) fn open(app: &mut App, at: [f32; 2]) {
    if !app.markdown_spellcheck { return; }
    let Some(buffer) = app.active_buffer().filter(|b| enabled(b)) else { return };
    let Some(rect) = buffer.view_rect else { return };
    let Some((line, col)) = super::super::view::hit_window(app, at[0], at[1], false) else { return };
    let laid = layout(app, buffer);
    let y = at[1] - rect[1] + buffer.scroll.get().0;
    let x = at[0] - rect[0] - laid.left + laid.table(line).map_or(0.0, table::Table::offset);
    let Some(word) = words(app, buffer, line).into_iter().find(|w| w.range.contains(&col) || col == w.range.end) else { return };
    // Nearest-caret hit testing also accepts blank row space. A spelling menu does not.
    if !laid.rows.iter().filter(|e| e.line == line && e.y <= y && y < e.y + e.row.height).any(|e|
        e.row.pieces.iter().any(|p| p.geometry.range_rects(p.selected(word.range.clone())).iter()
            .any(|r| x >= p.x + r[0] && x <= p.x + r[0] + r[2]))) { return; }
    let target = WordTarget { path: buffer.path.clone(), tab: app.active_tab().id, revision: buffer.doc.revision,
        line, range: word.range, word: word.text, suggestions: word.suggestions };
    app.focus = crate::app::Focus::Content;
    app.open_spelling_context(target, at);
}

pub(crate) fn apply(app: &mut App, target: &WordTarget, command: Command) {
    if !app.markdown_spellcheck || app.active_tab().id != target.tab { return; }
    let Some(buffer) = app.active_buffer_mut().filter(|b| b.path == target.path
        && b.doc.revision == target.revision && enabled(b)) else { return };
    if buffer.doc.lines.get(target.line).and_then(|s| s.get(target.range.clone())) != Some(target.word.as_str()) { return; }
    match command {
        Command::SpellingReplace(index) => {
            let Some(replacement) = target.suggestions.get(index) else { return };
            let doc = &mut buffer.doc;
            doc.end_insert_group();
            doc.save_undo();
            doc.lines[target.line].replace_range(target.range.clone(), replacement);
            doc.visual_anchor = None;
            if doc.mode == Mode::Visual { doc.mode = Mode::Normal; }
            doc.set_cursor(Pos { line: target.line, col: target.range.start });
            doc.mark_edited();
            doc.commit_undo();
            buffer.markdown_cache.clear_vertical_goal();
            app.editor_follow = true;
        }
        Command::SpellingIgnore => buffer.markdown_cache.spelling.ignore(&target.word),
        Command::SpellingLearn => {
            if let Err(error) = buffer.markdown_cache.spelling.learn(&target.word) {
                buffer.message = Some(format!("Dictionary: {error}"));
            }
        }
        _ => {}
    }
}