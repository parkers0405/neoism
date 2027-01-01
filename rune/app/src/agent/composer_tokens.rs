//! Native atomic input pills. Payloads stay out of the visible draft and expand only on send.
use crate::{app::App, tabs::TabKind};
use rune::TextEdit;
use std::ops::Range;

/// The unfinished `$skill` at the caret, never a committed pill or a shell variable mid-word.
pub(super) fn skill_query(draft: &TextEdit) -> Option<(Range<usize>, &str)> {
    if draft.anchor != draft.focus { return None; }
    let caret = draft.focus.min(draft.text.len());
    let before = draft.text.get(..caret)?;
    let start = before.rfind(char::is_whitespace).map_or(0, |i| i + before[i..].chars().next().unwrap().len_utf8());
    let word = &before[start..];
    let query = word.strip_prefix('$')?;
    let skill_char = |c: char| c.is_alphanumeric() || matches!(c, '-' | '_' | '.' | '/' | ':');
    if !query.chars().all(skill_char) { return None; }
    if draft.pills().any(|(r, _)| r.start < caret && start < r.end) { return None; }
    let end = caret + draft.text[caret..].chars().take_while(|c| skill_char(*c)).map(char::len_utf8).sum::<usize>();
    Some((start..end, query))
}

impl App {
    /// Compact only substantial pastes; ordinary prose stays ordinary editable text.
    pub(crate) fn paste_composer(&mut self, content: &rune::ClipboardContent) -> bool {
        if self.has_prompt() || !matches!(self.tabs[self.active].kind, TabKind::Agent { .. }) { return false; }
        if self.paste_image(content) { self.composer_changed(); return true; }
        self.paste_composer_text(content.text())
    }

    pub(crate) fn paste_composer_text(&mut self, text: &str) -> bool {
        if self.has_prompt() || !matches!(self.tabs[self.active].kind, TabKind::Agent { .. }) { return false; }
        let count = text.chars().count();
        if count <= 1000 && text.lines().take(11).count() <= 10 { return false; }
        let tab = &mut self.tabs[self.active];
        let id = format!("paste:{}", uuid::Uuid::new_v4());
        tab.pastes.insert(id.clone(), text.to_owned());
        tab.draft.insert_pill(id, &format!("[pasted {count} chars]"));
        self.composer_changed();
        true
    }

    pub(crate) fn insert_skill_pill(&mut self, name: &str, range: Option<Range<usize>>) {
        let draft = &mut self.tabs[self.active].draft;
        let label = format!("${name}");
        let id = format!("skill:{name}");
        if let Some(range) = range { draft.replace_with_pill(range, id, &label); }
        else { draft.insert_pill(id, &label); }
        if !draft.text[draft.focus..].starts_with(char::is_whitespace) { draft.paste(" "); }
    }

    pub(crate) fn expanded_composer_text(&self, index: usize) -> String {
        let tab = &self.tabs[index];
        let mut out = String::new();
        let mut end = 0;
        for (range, id) in tab.draft.pills() {
            let Some(payload) = tab.pastes.get(id) else { continue; };
            out.push_str(&tab.draft.text[end..range.start]);
            out.push_str(payload);
            end = range.end;
        }
        out.push_str(&tab.draft.text[end..]);
        out
    }

    /// Deleted attachment pills stay available to Undo, but must never be sent invisibly.
    pub(crate) fn prepare_composer_submit(&mut self, index: usize) {
        let tab = &self.tabs[index];
        if let Some(list) = self.attach.pending.get_mut(&tab.id) {
            list.retain(|a| tab.draft.pills().any(|(_, id)| id.strip_prefix("attachment:") == Some(a.token.as_str())));
        }
    }
}