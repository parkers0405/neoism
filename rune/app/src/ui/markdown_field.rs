use crate::{agent::timeline, app::App, ui::theme::rgb};
use crate::editor::{self, Mode, input::{Key, Outcome, Prompt}, markdown, vim::{self, Pos, VimState}};
use rune::{El, KeyEvent, TextEdit, Tx, col, row, text};
use std::sync::Arc;

pub fn rendered(app: &App, scope: &'static str, source: &str) -> El {
    let look = (app.pal as *const _ as usize, app.ty.size.to_bits(), app.ty.weight.to_bits(), app.window[0].to_bits());
    rune::memo(format!("markdown:{scope}"), (source, look), || {
        rune_kit::markdown::Markdown::new(source.to_owned())
            .highlights(crate::agent::prose::highlights(source, app.pal))
            .reveal(0.0).code_frame(timeline::code_frame(app, scope.into())).selectable(true)
            .on_link_tx(|a: &mut App, url: &str, _| a.open_link(url))
            .render(&timeline::markdown_style(app))
    })
}

/// Only modal state belongs here. Native input owns the source, IME, selection and history,
/// including edits made while Vi is off or while the field is in Insert mode.
#[derive(Clone, Default)]
pub(crate) struct Vi {
    field: markdown::Field,
    mode: Mode,
    vim: Box<VimState>,
    prompt: Option<Prompt>,
    goal: Option<usize>,
    // A linewise selection loses the original columns when projected into TextEdit.
    visual: Option<((usize, usize), Pos, Pos)>,
    paste: Option<Arc<()>>,
}

#[derive(Default, Clone, Debug)]
pub(crate) struct FormScroll(std::rc::Rc<std::cell::Cell<f32>>);

impl FormScroll {
    pub(crate) fn fields(&self, key: &'static str) -> El {
        let mirror = self.0.clone();
        let saved = mirror.get();
        col().key(key).w_full().grow(1.0).shrink().min_h(0.0)
            .scroll(rune::ScrollSpec { stick_bottom: false })
            .on_scroll_offset(move |pos| mirror.set(pos.offset[1]))
            .on_layout_tx(move |a: &mut App, rect, tx| {
                a.rects.insert(key.into(), rect);
                if saved > 0.0 { tx.scroll_to_y(key, saved); }
            })
    }
}

pub(crate) struct Cursor<'a> {
    pub field: &'a markdown::Field,
    pub scroll: &'static str,
}

impl App {
    pub(crate) fn markdown_cursor(&self) -> Option<Cursor<'_>> {
        use crate::tabs::TabKind;
        if cfg!(target_os = "ios") || self.focus != crate::app::Focus::Content
            || self.modal.is_some() || self.context.is_some() || self.prompt.is_some() || self.form.is_some()
            || self.mobile_pairing.device_keyboard_active()
            || self.attach.preview.is_some() || self.attach.pdf.is_open() || self.menu.is_some() || self.settings.is_some()
            || self.browser.is_some() || self.finder.is_some() || self.project_menu.is_some() || self.project_add.is_some()
            || self.picker.is_some() { return None; }
        match self.active_tab().kind {
            TabKind::Skills => self.composer.picker.as_ref()?.skill_form.as_ref()?.markdown_cursor(),
            TabKind::Automations => self.workflows.as_ref()?.markdown_cursor(),
            _ => None,
        }
    }
}

type Access = fn(&mut App) -> Option<(&mut TextEdit, &mut Vi)>;

fn pos(edit: &TextEdit, byte: usize) -> Pos {
    let line = edit.line_of_byte(byte);
    Pos { line, col: byte - edit.line_range(line).start }
}

impl Vi {
    pub(crate) fn cursor(&self, edit: &TextEdit, key: &'static str) -> Option<Cursor<'_>> {
        (edit.focused && !edit.is_composing()).then_some(Cursor { field: &self.field, scroll: key })
    }

    fn status(&self) -> String {
        if let Some(p) = &self.prompt { return format!("{}{}", p.kind, p.text); }
        let mode = match self.mode {
            Mode::Normal => "NORMAL", Mode::Insert => "INSERT", Mode::Visual => "VISUAL",
        };
        format!("{mode} {}", self.vim.pending.showcmd())
    }

    fn apply(&mut self, edit: &mut TextEdit, key: Key, shift: bool, clipboard: Option<&str>) -> Outcome {
        let mut b = markdown::field_buffer(&edit.text);
        b.prompt = self.prompt.take();
        std::mem::swap(&mut b.doc.vim, self.vim.as_mut());
        b.doc.mode = self.mode;
        b.doc.set_cursor(pos(edit, edit.focus));
        b.doc.goal_visual_col = self.goal;
        if let Some((_, anchor, cursor)) = self.visual.take().filter(|(range, _, _)| {
            *range == (edit.anchor, edit.focus) && self.mode == Mode::Visual
        }) {
            b.doc.visual_anchor = Some(anchor);
            b.doc.set_cursor(cursor);
        } else if self.mode != Mode::Insert {
            b.doc.vim.visual_linewise = false;
            b.doc.vim.visual_block = false;
            if edit.anchor != edit.focus {
                let (start, end) = edit.range();
                let (a, z) = (pos(edit, start), pos(edit, vim::prev_char_boundary(&edit.text, end)));
                let (anchor, cursor) = if edit.anchor < edit.focus { (a, z) } else { (z, a) };
                b.doc.mode = Mode::Visual;
                b.doc.visual_anchor = Some(anchor);
                b.doc.set_cursor(cursor);
            } else {
                b.doc.mode = Mode::Normal;
                markdown::normalize(&mut b);
            }
        }
        let movement = if b.prompt.is_none() && b.doc.vim.pending.showcmd().is_empty() {
            self.field.vertical(edit,key)
        } else { None };
        let outcome = if markdown::source_key(&mut b, key, shift) { Outcome::Handled }
            else { b.doc.key(key, &mut b.prompt, clipboard) };
        if let Some(pos) = movement { b.doc.set_cursor(pos); }
        markdown::normalize(&mut b);
        self.mode = b.doc.mode;
        self.goal = b.doc.goal_visual_col;
        self.prompt = b.prompt;
        let history = b.doc.take_history_requests();
        if !history.is_empty() {
            for redo in history { if redo { edit.redo(); } else { edit.undo(); } }
        } else {
            let cursor = b.doc.cursor();
            let select = |e: &mut TextEdit| {
                let byte = |p: Pos| e.line_range(p.line).start + p.col;
                if b.doc.mode == Mode::Visual && let Some((a, z)) = b.doc.selection_range() {
                    let (start, end) = if b.doc.vim.visual_linewise {
                        (e.line_range(a.line).start, (e.line_range(z.line).end + 1).min(e.text.len()))
                    } else {
                        (byte(a), vim::next_char_boundary(&e.text, byte(z)).min(e.line_range(z.line).end))
                    };
                    if cursor == a && a != z { e.set_selection(end, start); } else { e.set_selection(start, end); }
                } else { e.set_caret(byte(cursor)); }
            };
            if b.doc.revision != 0 {
                edit.undo_group(|e| {
                    e.set_selection(0, e.text.len());
                    e.insert(&b.doc.lines.join("\n"));
                    select(e);
                });
            } else { select(edit); }
            if let Some(anchor) = b.doc.visual_anchor && self.mode == Mode::Visual {
                self.visual = Some(((edit.anchor, edit.focus), anchor, cursor));
            }
        }
        *self.vim = b.doc.vim;
        outcome
    }
}

pub(crate) fn key(app: &mut App, event: &KeyEvent, tx: &mut Tx, access: Access, save: fn(&mut App)) -> bool {
    if (event.mods.alt || event.mods.ctrl) && matches!(event.key, rune::Key::Left | rune::Key::Right | rune::Key::Up | rune::Key::Down)
        && crate::shells::chat_first::desktop_shortcut(app, event, tx) { return true; }
    let enabled = app.editor_vi;
    let Some((edit, vi)) = access(app) else { return true };
    vi.paste = None;
    if edit.is_composing() { return false; }
    let Some(key) = editor::editor_key(event) else {
        return enabled && vi.mode != Mode::Insert && matches!(event.key, rune::Key::Text(_)) && !event.mods.cmd && !event.mods.alt;
    };
    if key == Key::Ctrl('s') { if !tx.key_repeat() { save(app); } return true; }
    let inserting = !enabled || vi.mode == Mode::Insert;
    if inserting && !(enabled && key == Key::Esc) {
        if matches!(key, Key::Up | Key::Down) && !event.mods.cmd && !event.mods.alt && !event.mods.ctrl
            && let Some(pos) = vi.field.vertical(edit,key) {
            let byte = edit.line_range(pos.line).start + pos.col;
            if event.mods.shift { edit.set_selection(edit.anchor, byte); } else { edit.set_caret(byte); }
            tx.instant();
            tx.follow_input_caret();
            return true;
        }
        // Leave typing, selection replacement and composition to Rune.
        if !matches!(key, Key::Enter | Key::Tab | Key::Char('|')) || edit.anchor != edit.focus { return false; }
        vi.mode = Mode::Insert;
    }
    if let Key::Char(c @ ('p' | 'P')) = key && vi.prompt.is_none() && !inserting
        && matches!(vi.vim.pending_register, None | Some('"' | '+' | '*'))
        && matches!(vi.vim.clone().feed(c, vi.mode == Mode::Visual), vim::VimKeyFeed::Action(vim::VimAction::Paste { .. })) {
        let ticket = Arc::new(());
        vi.paste = Some(ticket.clone());
        let state = (edit.text.clone(), edit.anchor, edit.focus);
        tx.read_clipboard(move |a: &mut App, content, tx| {
            if !a.editor_vi { return; }
            let Some((edit, vi)) = access(a) else { return };
            if !edit.focused || !vi.paste.as_ref().is_some_and(|t| Arc::ptr_eq(t, &ticket))
                || state.0 != edit.text || (state.1, state.2) != (edit.anchor, edit.focus) { return; }
            vi.paste = None;
            let value = (!content.text().is_empty()).then_some(content.text());
            if let Outcome::Yanked(text) = vi.apply(edit, key, false, value) { tx.copy(text); }
            tx.instant();
            tx.follow_input_caret();
        });
        return true;
    }
    let before = (edit.focus, edit.anchor, vi.mode);
    let outcome = vi.apply(edit, key, event.mods.shift, None);
    if before != (edit.focus, edit.anchor, vi.mode) {
        tx.instant();
        tx.follow_input_caret();
    }
    match outcome {
        Outcome::Yanked(value) => { tx.copy(value.clone()); app.clipboard = Some(value); }
        Outcome::Command(cmd) if matches!(cmd.as_str(), "w" | "write" | "wq" | "x") => save(app),
        // Never forward Ex commands to a file tab, or discard a draft on :q/Escape.
        Outcome::Unhandled => return matches!(key, Key::Char(_) | Key::Enter | Key::Backspace | Key::Delete),
        _ => {}
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normal_motion_skips_markup_and_insert_keeps_native_undo() {
        let mut edit = TextEdit::new("**é**x\n");
        edit.set_caret(0);
        let mut vi = Vi::default();
        vi.apply(&mut edit, Key::Char('l'), false, None);
        assert_eq!(edit.focus, "**é**".len());
        vi.apply(&mut edit, Key::Char('i'), false, None);
        assert_eq!(vi.mode, Mode::Insert);
        edit.insert("✓");
        vi.apply(&mut edit, Key::Esc, false, None);
        assert_eq!(vi.mode, Mode::Normal);
        assert_eq!(edit.text, "**é**✓x\n");
        vi.apply(&mut edit, Key::Char('u'), false, None);
        assert_eq!(edit.text, "**é**x\n");
    }

    #[test]
    fn reverse_native_selection_deletes_only_selected_utf8_and_undo_restores_it() {
        let mut edit = TextEdit::new("aé✓z\n");
        edit.set_selection("aé✓".len(), 1);
        let mut vi = Vi::default();
        vi.apply(&mut edit, Key::Char('d'), false, None);
        assert_eq!(edit.text, "az\n");
        edit.undo();
        assert_eq!(edit.text, "aé✓z\n");
        assert_eq!((edit.anchor, edit.focus), ("aé✓".len(), 1));
    }

    #[test]
    fn visual_escape_and_pending_operator_escape_keep_draft() {
        let mut edit = TextEdit::new("one\ntwo");
        edit.set_caret(0);
        let mut vi = Vi::default();
        for c in ['v', 'l'] { vi.apply(&mut edit, Key::Char(c), false, None); }
        assert_eq!(edit.selected(), "on");
        vi.apply(&mut edit, Key::Esc, false, None);
        assert_eq!(edit.anchor, edit.focus);
        vi.apply(&mut edit, Key::Char('d'), false, None);
        vi.apply(&mut edit, Key::Esc, false, None);
        vi.apply(&mut edit, Key::Char('w'), false, None);
        assert_eq!(edit.text, "one\ntwo");
        assert_eq!(vi.mode, Mode::Normal);
    }
}

pub(crate) fn field(app: &App, label: &'static str, value: &TextEdit, input: El, vi: &Vi) -> El {
    let (p, s) = (app.pal, app.ty.scale());
    let mut header = row().w_full().gap(8.0*s)
        .child(text(label).font(app.ty.sans(12.0, 550.0)).color(rgb(p.dim)));
    if app.editor_vi && value.focused {
        header = header.child(text(vi.status()).font(app.ty.sans(11.0, 550.0)).color(rgb(p.blue)).truncate());
    }
    let inserting = !app.editor_vi || vi.mode == Mode::Insert || value.is_composing();
    // TextEdit uses an exclusive selection end. Visual mode's cursor is inclusive,
    // and in linewise mode can be anywhere on the selected line.
    let block = (value.focused && !inserting).then(|| {
        if let Some((range, _, cursor)) = vi.visual
            && range == (value.anchor, value.focus) && vi.mode == Mode::Visual {
            value.line_range(cursor.line).start + cursor.col
        } else if value.focus > value.anchor {
            value.text[..value.focus].char_indices().next_back().map_or(0, |(i, _)| i)
        } else { value.focus }
    });
    col().w_full().min_w(0.0).gap(5.0*s)
        .child(header)
        .child(markdown::live_input(app, value, input.wrap_anywhere(), block, &vi.field)
            .radius(7.0*s).fill(rgb(p.surface))
            .border(1.0, rgb(if value.focused { p.blue } else { p.border })))
}