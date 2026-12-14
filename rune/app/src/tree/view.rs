//! Tree rows (`file_tree/render.rs`), in original points × scale: 26 pt rows, 12 pt padding,
//! 14 pt indent per depth holding the chevron, 13 pt icon, 8 pt gap, 13 pt label. Folders draw in
//! the theme folder colour; file labels are dim until selected.

use crate::app::{App, Focus};
use crate::ui::{ChildIf, icons};
use crate::ui::theme::{NERD, rgb};
use rune::tok::TextStyle;
use crate::ui::follow::Reveal;
use rune::{Color, El, ScrollSpec, col, el, row, text};

pub(crate) const ROW_H: f32 = 26.0;
const PAD_X: f32 = 8.0;
const INDENT: f32 = 14.0;
const FONT: f32 = 13.0;
const ICON_GAP: f32 = 8.0;
pub(crate) const HEADER_H: f32 = 36.0;
pub(crate) const SCROLL_KEY: &str = "file-tree-rows";
pub(crate) fn row_height(app: &App) -> f32 {
    (if app.chat_first && app.sidebar == Some(crate::app::Sidebar::Files) { 34.0 } else { ROW_H }) * app.ty.scale()
}
/// The Notes header's buttons (Material Design: file-plus, folder-plus).
const NEW_NOTE: &str = "\u{f0752}";
const NEW_FOLDER: &str = "\u{f0257}";
/// Rows kept between the selection and the view's edge (`file_tree::SCROLL_OFF_ROWS`).
const SCROLLOFF: i64 = 4;

impl App {
    /// Keep the selected row in view as the keyboard walks the tree (held arrows included).
    pub fn tree_follow_selection(&mut self, tx: &mut rune::Tx) {
        let Some(tree) = self.active_tree() else { return };
        let (selected, count) = (tree.selected, tree.rows().len());
        let row_h = row_height(self);
        self.tree_follow.apply(SCROLL_KEY, selected, row_h, count as f32 * row_h, Reveal::Margin(SCROLLOFF), tx);
    }
}

pub fn view(app: &App) -> El {
    view_with_header(app, None)
}

pub(crate) fn view_with_header(app: &App, header: Option<El>) -> El {
    let p = app.pal;
    let s = app.ty.scale();
    let Some(tree) = app.active_tree() else { return el() };
    let rows = tree.rows();
    let focused = app.focus == Focus::Sidebar;
    let notes = app.sidebar == Some(crate::app::Sidebar::Notes);
    let chat_shell = app.chat_first && !notes;
    let searching = !tree.query.text.trim().is_empty();
    let mut list = col().w_full().px(6.0 * s);
    for (index, item) in rows.iter().enumerate() {
        // While something is dragged: the lifted row dims, the folder it would land in is
        // tinted and shivers (`tree/drag.rs`).
        let (lifted, landing) = app.tree_drag_row(notes, &item.path);
        let selected = index == tree.selected;
        let open = item.entry.is_dir && tree.open.contains(&item.path);
        let (glyph, mut icon_color) = if item.entry.is_dir {
            (if open { icons::FOLDER_OPEN } else { icons::FOLDER_CLOSED }, p.folder)
        } else {
            icons::for_file(&item.entry.name)
        };
        let git = tree.git_statuses.get(&item.path).map(|status| super::git::decoration(*status, p));
        let label_color = git.map_or_else(|| if item.entry.is_dir || selected { p.fg } else { p.dim }, |(_, color)| color);
        if item.entry.is_dir && let Some((_, color)) = git { icon_color = color; }
        let chevron = item.entry.is_dir.then(|| if open { "\u{f078}" } else { "\u{f054}" });
        let icon_font = TextStyle::new(FONT * s, 400.0).family(NERD);
        let chevron_font = TextStyle::new((INDENT - 6.0) * s, 400.0).family(NERD);
        let mut line = row().key(format!("tree:{}", item.path)).w_full().h(row_height(app))
            .pl(PAD_X * s + item.depth as f32 * INDENT * s).pr(PAD_X * s).center_y().radius(6.0 * s)
            .fill(if landing.is_some() { rgb(p.accent).alpha(0.22) } else if selected && focused { rgb(p.hover) } else { Color::TRANSPARENT })
            .hover(rgb(p.hover).alpha(0.5))
            .opacity(if lifted { 0.35 } else { 1.0 })
            .child(el().w(INDENT * s).center().child_opt(chevron.map(|c| text(c).font(chevron_font).color(rgb(p.muted)))))
            .child(el().w(FONT * s).center().child(text(glyph).font(icon_font).color(rgb(icon_color))))
            .child(text(if searching { item.path.clone() } else { item.entry.name.clone() })
                .font(if chat_shell { TextStyle::new(14.0 * s, 600.0) } else { app.ty.chat_sized(FONT) })
                .color(rgb(label_color)).ml(ICON_GAP * s).truncate().grow(1.0).shrink())
            // The people with their cursor in this file, at the row's right end.
            .child_opt((!item.entry.is_dir).then(|| {
                let path = tree.open_path(&item.path);
                let host = if crate::startup::absolute(&path) { path } else { format!("{}/{path}", app.cwd.trim_end_matches('/')) };
                crate::collab::view::tree_row(app, &host)
            }).flatten())
            .child_opt(git.map(|(marker, color)| row().pl(8.0 * s)
                .child(text(marker).font(app.ty.sized_bold(FONT * 0.9)).color(rgb(color)))))
            .on_press(move |a: &mut App| {
                // The release that ends a drag is not a click on the row it started on.
                if std::mem::take(&mut a.tree_press_suppressed) { return; }
                a.tree_of(if notes { crate::app::Sidebar::Notes } else { crate::app::Sidebar::Files }).query.focused = false;
                if !a.chat_first { a.focus = Focus::Sidebar; }
                else { a.focus = Focus::Content; }
                a.tree_activate(Some(index));
            })
            .touch_drag_after_hold()
            .on_drag(move |a: &mut App, d: &mut rune::Drag, tx: &mut rune::Tx| a.tree_drag(index, d, tx))
            .on_secondary_press(move |a: &mut App, at: rune::PointerPress, _: &mut rune::Tx| a.open_tree_context(Some(index), [at.x, at.y]));
        if let Some(shiver) = landing { line = line.live_offset(shiver); }
        if selected && !tree.query.focused {
            line = line.on_layout(|a: &mut App, r: [f32; 4]| { a.rects.insert("tree-row".into(), r); });
        }
        list = list.child(line);
    }
    if rows.is_empty() {
        let status = if app.paired_chat_device() && notes { "Notes are not available on paired connections." }
            else if let Some(error) = &tree.listing_error { error }
            else if app.paired_chat_device() && !tree.loaded() { "Loading files..." }
            else if !tree.loaded() { if notes { "Waiting for notes..." } else { "Waiting for the workspace files..." } }
            else if searching { if notes { "No matching notes" } else { "No matching files" } }
            else { "This folder is empty" };
        list = list.child(text(status.to_owned()).font(app.ty.chat_sized(13.0)).color(rgb(p.muted)).wrap().ml(12.0 * s).mr(12.0 * s).mt(14.0 * s));
    }
    let mirror = app.tree_follow.scroll.clone();
    let notch = 3.0 * crate::editor::view::line_height(app);
    let panel = col().key("file-tree").w_full().h_full().fill(rgb(p.bg));
    let panel = if app.chat_first { panel } else { panel.border_sides([0.0, 1.0, 0.0, 0.0], rgb(p.border)) };
    panel
        .child(header.unwrap_or_else(|| {
            let mut header = row().w_full().h(if chat_shell { 39.0 } else { HEADER_H * s }).pl(if chat_shell { 16.0 } else { 16.0 * s }).pr(8.0 * s).center_y()
                .child(text(if notes { "Notes" } else { "File Tree" }).font(if chat_shell { app.ty.sans(20.0, 650.0) } else { app.ty.sans(13.0, 600.0) }).color(rgb(p.fg)));
            // Notes are made here: a new note or a new folder beside the selection.
            if notes && app.notes.root.is_some() {
                let button = |key: &'static str, glyph: &'static str, folder: bool| el().key(key).w(26.0 * s).h(26.0 * s).radius(6.0 * s).center()
                    .cursor(rune::Cursor::Pointer).hover(rgb(p.fg).alpha(0.085))
                    .child(text(glyph).font(TextStyle::new(15.0 * s, 400.0).family(NERD)).color(rgb(p.dim)))
                    .on_press(move |a: &mut App| a.notes_create(folder));
                header = header.child(row().grow(1.0).justify_end().gap(2.0 * s)
                    .child(button("notes-new-note", NEW_NOTE, false))
                    .child(button("notes-new-folder", NEW_FOLDER, true)));
            }
            header
        }))
        .child_opt((!cfg!(target_os = "ios") && app.paired_chat_device() && !notes).then(||
            text("Read-only. Pair again with a new QR code for full access.").font(app.ty.chat_sized(12.0)).color(rgb(p.dim)).wrap().ml(16.0 * s).mr(8.0 * s)))
        .child_opt(tree.paired_root.as_ref().map(|root| text(root.clone()).key("paired-files-root")
            .font(app.ty.chat_sized(12.0)).color(rgb(p.dim)).truncate().ml(16.0 * s).mr(8.0 * s)))
        .child_opt(chat_shell.then(|| row().w_full().h(48.0).pl(16.0 * s).pr(10.0 * s).center_y().gap(2.0 * s)
            .child(text(crate::ui::theme::glyph::SEARCH_LINE).font(app.ty.icon_sized(13.0)).color(rgb(p.muted)).mr(8.0 * s))
            .child(rune::text_input(&tree.query, app.ty.chat_sized(14.0)).key("file-tree-search").label("Search files")
                .caret(rgb(p.fg), crate::ui::cursor::selection(app)).placeholder("Search", rgb(p.muted)).color(rgb(p.fg)).grow(1.0).shrink()
                .on_edit(|a: &mut App| &mut a.tree.query)
                .on_input_change(|a: &mut App, tx: &mut rune::Tx| {
                    a.tree.selected = 0;
                    a.rects.remove("tree-row");
                    a.scrollers.stop(SCROLL_KEY);
                    tx.scroll_to_instant(SCROLL_KEY, 0.0, 0.0);
                })
                .on_input_key(|a: &mut App, e: &rune::KeyEvent, tx: &mut rune::Tx| {
                    if crate::keys::shortcut(a, e, tx) { return true; }
                    if e.key == rune::Key::Down || e.key == rune::Key::Escape {
                        a.tree.query.focused = false;
                        a.focus = Focus::Sidebar;
                        return true;
                    }
                    false
        }))
            .child_if(!app.paired_chat_device(), || crate::agent::sidebar::header_button(app, crate::agent::ConvHeader::Projects, crate::ui::theme::glyph::FILTER, 15.0, app.project_menu.is_some())
                .key("file-tree-projects").label("Filter projects")
                .on_press(|a: &mut App| {
                    a.tree.query.focused = false;
                    if a.project_menu.is_some() { a.close_project_menu(); } else { a.open_project_menu(); }
                }))
            .child_if(!app.paired_chat_device(), || crate::agent::sidebar::header_button(app, crate::agent::ConvHeader::AddProject, crate::ui::theme::glyph::FOLDER_PLUS_LINE, 14.5, app.project_add.is_some())
                .key("file-tree-add-project").label("Add project").on_press(|a: &mut App| { a.tree.query.focused = false; a.open_project_add(); }))
            .child_if(!app.paired_chat_device(), || crate::agent::sidebar::header_button(app, crate::agent::ConvHeader::NewChat, crate::ui::theme::glyph::COMPOSE, 12.5, false)
                .key("file-tree-new-chat").label("New chat").on_press(crate::shells::chat_first::new_chat))))
        .child(col().key(SCROLL_KEY).w_full().grow(1.0).shrink().scroll(ScrollSpec { stick_bottom: false })
            .on_scroll_offset(move |pos| mirror.set((pos.offset[1], pos.max[1], pos.viewport[1])))
            .on_layout(|a: &mut App, r: [f32; 4]| { a.rects.insert(SCROLL_KEY.into(), r); })
            // The shared wheel/trackpad feel (`ui/scroll.rs`).
            .on_wheel(move |a: &mut App, e: rune::WheelEvent, tx: &mut rune::Tx| {
                let mirror = a.tree_follow.scroll.clone();
                crate::ui::scroll::handle(&mut a.scrollers, SCROLL_KEY, &e, notch, std::rc::Rc::new(move || { let (o, m, _) = mirror.get(); (o, m) }), tx)
            })
            // Right-click on the blank space under the rows: the tree's own menu.
            .on_secondary_press(|a: &mut App, at: rune::PointerPress, _: &mut rune::Tx| a.open_tree_context(None, [at.x, at.y]))
            .child(list)
            // A drop here lands in the root: the whole panel says so (`tree-root-drop`).
            .child_opt(app.tree_drag_root(notes).then(|| el().key("tree-root-drop").pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                .fill(rgb(p.accent).alpha(0.14)).border(s.max(1.0), rgb(p.accent)))))
}

/// The keyboard cursor on the selected row (`file_tree::keyboard_cursor_rect`): a 0.6 em block in
/// the row's left padding, 6 pt shorter than the row.
pub fn cursor_rect(app: &App, row: [f32; 4]) -> [f32; 4] {
    let s = app.ty.scale();
    let font = FONT * s;
    let w = (font * 0.6).max(2.0);
    let h = (row[3] - 6.0 * s).max(font).min(row[3]);
    [row[0] + (PAD_X * s - w).max(0.0), row[1] + (row[3] - h) / 2.0, w, h]
}

trait ChildOpt {
    fn child_opt(self, child: Option<El>) -> Self;
}

impl ChildOpt for El {
    fn child_opt(self, child: Option<El>) -> El {
        match child { Some(c) => self.child(c), None => self }
    }
}
