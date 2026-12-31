//! Right-click menus for the sidebars (GPUiX `SidebarContext`, `tree-context-actions.ts`,
//! `AgentSidePanelView.tsx`): a file or note row (Edit / Open, New File, New Folder, Rename,
//! Delete), the blank space under them (New File, New Folder at the root), and a chat row
//! (Pin / Unpin, Rename, Delete). Each row shows the letter that picks it. Anything that needs
//! a name or a yes opens a small card over the window first (`Prompt`).
//!
//! What a menu acts on is captured when it opens (the tree, the path, the chat): a reply or
//! a click elsewhere in between changes nothing about it.

use super::theme::{panel_bg, rgb};
use crate::app::{App, Sidebar};
use crate::daemon::Family;
use neoism_protocol::agent::AgentClientMessage;
use rune::{Color, El, Key, KeyEvent, TextEdit, Tx, col, el, row, text};

mod minister;
pub(crate) use minister::{Draft as MinisterDraft, MinisterSave};

const WIDTH: f32 = 196.0;
const ITEM_H: f32 = 26.0;
const PAD_Y: f32 = 4.0;
const FONT: f32 = 12.5;
const RADIUS: f32 = 8.0;

/// What a menu was opened on.
#[derive(Clone, Debug, PartialEq)]
pub enum Target {
    Automation { root: String, source: String, revision: String },
    /// A row of the file or notes tree (`path`), or the tree itself (`None`). `directory` is
    /// where a new file lands: the row when it is a folder, else its folder.
    Tree { notes: bool, path: Option<String>, is_dir: bool, directory: String },
    Chat { session: String, title: String, pinned: bool, directory: Option<String>, link: Option<(u32, u64)> },
    Spelling(crate::editor::markdown::spelling::WordTarget),
}

use crate::agent::CabinetRole;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Command { Open, NewFile, NewFolder, Rename, Delete, Pin, RenameChat, DeleteChat, Appoint(CabinetRole), EditProfile(CabinetRole), RemoveProfile(CabinetRole), SpellingReplace(usize), SpellingIgnore, SpellingLearn, Automation(crate::workflows::Operation) }

impl Command {
    fn label(self, target: &Target) -> &str {
        match self {
            Command::Open => "Edit / Open",
            Command::Automation(op) => op.label(),
            Command::NewFile => "New File",
            Command::NewFolder => "New Folder",
            Command::Rename => "Rename",
            Command::Delete => "Delete",
            Command::Pin => if matches!(target, Target::Chat { pinned: true, .. }) { "Unpin Chat" } else { "Pin Chat" },
            Command::RenameChat => "Rename Chat",
            Command::DeleteChat => "Delete Chat",
            Command::Appoint(CabinetRole::Minister) => "Appoint Minister",
            Command::Appoint(CabinetRole::Governor) => "Appoint Governor",
            Command::EditProfile(CabinetRole::Minister) => "Edit Minister",
            Command::EditProfile(CabinetRole::Governor) => "Edit Governor",
            Command::RemoveProfile(_) => "Remove from Cabinet",
            Command::SpellingReplace(index) => match target { Target::Spelling(word) => word.suggestions.get(index).map_or("", String::as_str), _ => "" },
            Command::SpellingIgnore => "Ignore Word",
            Command::SpellingLearn => "Add to Dictionary",
        }
    }

    fn hint(self) -> char {
        match self {
            Command::Open => 'e',
            Command::Automation(op) => op.label().to_ascii_lowercase().chars().next().unwrap(),
            Command::NewFile => 'n',
            Command::NewFolder => 'f',
            Command::Rename | Command::RenameChat => 'r',
            Command::Delete | Command::DeleteChat => 'd',
            Command::Pin => 'p',
            Command::Appoint(CabinetRole::Minister) => 'a',
            Command::Appoint(CabinetRole::Governor) => 'g',
            Command::EditProfile(_) => 'e',
            Command::RemoveProfile(_) => 'c',
            Command::SpellingReplace(index) => char::from_digit(index as u32 + 1, 10).unwrap_or(' '),
            Command::SpellingIgnore => 'i',
            Command::SpellingLearn => 'a',
        }
    }
}

pub struct Menu {
    at: [f32; 2],
    target: Target,
    items: Vec<Command>,
    selected: usize,
}

/// A name to type or a deletion to confirm, for one command on one target.
pub struct Prompt {
    title: String,
    body: String,
    meta: String,
    accept: &'static str,
    input: Option<TextEdit>,
    minister: Option<neoism_protocol::agent::Minister>,
    target: Target,
    command: Command,
}

fn parent(path: &str) -> &str { path.rsplit_once('/').map_or("", |(dir, _)| dir) }
fn file_name(path: &str) -> &str { path.rsplit('/').next().unwrap_or(path) }
fn join(dir: &str, name: &str) -> String { if dir.is_empty() { name.to_owned() } else { format!("{dir}/{name}") } }

/// A name with no path in it (`tree-context-actions.ts` `name`).
fn valid_name(name: &str) -> bool {
    let name = name.trim();
    !name.is_empty() && name != "." && name != ".." && !name.contains(['/', '\\', '\0'])
}

fn valid_note_path(path: &str) -> bool {
    !crate::startup::absolute(path) && !path.contains(['\\', '\0'])
        && path.split('/').all(valid_name)
}

impl App {
    pub(crate) fn set_markdown_spellcheck(&mut self, enabled: bool) {
        self.markdown_spellcheck = enabled;
        if !enabled && self.context.as_ref().is_some_and(|menu| matches!(menu.target, Target::Spelling(_))) {
            self.context = None;
        }
    }

    pub(crate) fn open_spelling_context(&mut self, target: crate::editor::markdown::spelling::WordTarget, at: [f32; 2]) {
        let mut items: Vec<_> = (0..target.suggestions.len()).map(Command::SpellingReplace).collect();
        items.extend([Command::SpellingIgnore, Command::SpellingLearn]);
        self.context = Some(Menu { at, target: Target::Spelling(target), items, selected: 0 });
    }
    /// Keyboard actions on the selected row use the same captured target and dialogs as clicks.
    pub(crate) fn tree_prompt(&mut self, command: Command) {
        let Some(tree) = self.active_tree() else { return };
        let index = (tree.selected < tree.rows().len()).then_some(tree.selected);
        self.open_tree_context(index, [0.0, 0.0]);
        if let Some(index) = self.context.as_ref().and_then(|menu| menu.items.iter().position(|item| *item == command)) {
            self.run_context(index);
        } else {
            self.context = None;
        }
    }

    /// Right-click on a tree row (`index`) or on the tree's blank space (`None`).
    pub fn open_tree_context(&mut self, index: Option<usize>, at: [f32; 2]) {
        if self.paired_chat_device() { return; }
        let Some(sidebar) = self.sidebar.filter(|s| matches!(s, Sidebar::Files | Sidebar::Notes)) else { return };
        let notes = sidebar == Sidebar::Notes;
        let tree = if notes { &mut self.notes } else { &mut self.tree };
        if notes && tree.root.is_none() { return; }
        let row = index.and_then(|i| tree.rows().get(i).cloned());
        if let (Some(i), Some(_)) = (index, &row) { tree.selected = i; }
        let target = match &row {
            Some(row) => Target::Tree { notes, path: Some(row.path.clone()), is_dir: row.entry.is_dir,
                directory: if row.entry.is_dir { row.path.clone() } else { parent(&row.path).to_owned() } },
            None => Target::Tree { notes, path: None, is_dir: false, directory: String::new() },
        };
        let items = match row {
            Some(_) => vec![Command::Open, Command::NewFile, Command::NewFolder, Command::Rename, Command::Delete],
            None => vec![Command::NewFile, Command::NewFolder],
        };
        self.focus = crate::app::Focus::Sidebar;
        self.context = Some(Menu { at, target, items, selected: 0 });
    }

    /// Right-click on a conversation row.
    fn chat_target(&self, session: &str) -> Option<Target> {
        if self.families.is_child(session) {
            let (title, directory) = self.cabinet_target(session)?;
            return Some(Target::Chat { session: session.into(), title: title.into(), pinned: false,
                directory: Some(directory.into()), link: self.catalog.cabinet_link });
        }
        let thread = self.threads.iter().find(|t| t.session_id == session)?;
        Some(Target::Chat { session: session.to_owned(), title: thread.title.clone(), pinned: thread.pinned,
            directory: thread.directory.clone(), link: self.catalog.cabinet_link })
    }

    pub(crate) fn edit_minister(&mut self, session: &str) {
        if self.active_session().as_deref() != Some(session) { return; }
        if self.minister_studio().is_some() { self.close_minister_studio(); }
        else if let Some((role, _)) = self.appointment(session) { self.open_minister_studio(session, role, false); }
    }

    pub fn open_chat_context(&mut self, session: &str, at: [f32; 2]) {
        let Some(target) = self.chat_target(session) else { return };
        let child = self.families.is_child(session);
        let mut items = if child { vec![] } else { vec![Command::Pin, Command::RenameChat] };
        if self.cabinet_available() && self.can_manage_cabinet() {
            if let Some((role, _)) = self.appointment(session) {
                items.extend([Command::EditProfile(role), Command::RemoveProfile(role)]);
            } else {
                for role in [CabinetRole::Minister, CabinetRole::Governor] {
                    if self.can_appoint(session, role) { items.push(Command::Appoint(role)); }
                }
            }
        }
        if !child { items.push(Command::DeleteChat); }
        if items.is_empty() { return; }
        self.context = Some(Menu { at, target, items, selected: 0 });
    }

    pub(crate) fn automation_menu(&mut self, source: String, revision: String, actions: Vec<crate::workflows::Operation>) {
        let Some(&[x, y, w, h]) = self.rects.get("automation-more") else { return };
        let at = [(x + w - WIDTH * self.ty.scale()).max(0.0), y + h + 4.0];
        let target = Target::Automation { root: self.cwd.clone(), source, revision };
        let items = actions.into_iter().map(Command::Automation).collect();
        self.context = Some(Menu { at, target, items, selected: 0 });
    }

    fn run_context(&mut self, index: usize) {
        let Some(menu) = self.context.take() else { return };
        let Some(command) = menu.items.get(index).copied() else { return };
        let target = menu.target;
        if let (Target::Automation { root, source, revision }, Command::Automation(op)) = (&target, command) {
            self.run_automation_action(root, source, revision, op);
            return;
        }
        if let Target::Spelling(word) = &target {
            crate::editor::markdown::spelling::apply(self, word, command);
            return;
        }
        let field = |value: &str| { let mut edit = TextEdit::new(value); edit.anchor = 0; edit.focused = true; Some(edit) };
        self.prompt = match (&target, command) {
            (Target::Tree { path: Some(path), is_dir, .. }, Command::Open) => {
                let (path, is_dir) = (path.clone(), *is_dir);
                self.open_tree_path(&target, &path, is_dir);
                None
            }
            (Target::Tree { directory, notes, .. }, Command::NewFile | Command::NewFolder) => Some(Prompt {
                title: if command == Command::NewFolder { "New Folder" } else if *notes { "New Note" } else { "New File" }.into(),
                body: format!("Create in {}", if directory.is_empty() { self.tree_root_label(&target) } else { directory.clone() }),
                meta: if *notes { "Use / for nested paths; end with / to create a folder.".into() } else { String::new() },
                accept: "Create", input: field(if *notes && command == Command::NewFile { "Untitled.md" } else { "" }), minister: None, target, command }),
            (Target::Tree { path: Some(path), .. }, Command::Rename) => Some(Prompt {
                title: "Rename".into(), body: format!("Rename \u{201c}{path}\u{201d}."), meta: String::new(), accept: "Rename",
                input: field(file_name(path)), minister: None, target, command }),
            (Target::Tree { path: Some(path), is_dir, .. }, Command::Delete) => Some(Prompt {
                title: "Delete?".into(), body: format!("Delete \u{201c}{path}\u{201d}{}?", if *is_dir { " and its contents" } else { "" }),
                meta: "This cannot be undone.".into(), accept: "Delete", input: None, minister: None, target, command }),
            (Target::Chat { session, pinned, .. }, Command::Pin) => {
                let (session, pinned) = (session.clone(), !*pinned);
                self.update_thread_metadata(&session, None, Some(pinned));
                self.send_agent_message(AgentClientMessage::SetPinned { session_id: session, pinned });
                None
            }
            (Target::Chat { title, .. }, Command::RenameChat) => Some(Prompt {
                title: "Rename Chat".into(), body: format!("Rename \u{201c}{title}\u{201d}."), meta: "Changes the conversation title everywhere.".into(),
                accept: "Rename", input: field(title), minister: None, target, command }),
            (Target::Chat { session, directory, link, .. }, Command::Appoint(role) | Command::EditProfile(role)) => {
                if *link == self.catalog.cabinet_link && self.cabinet_target(session).map(|t| t.1) == directory.as_deref() {
                    self.open_minister_studio(session, role, command == Command::Appoint(role));
                }
                None
            }
            (Target::Chat { .. }, Command::RemoveProfile(role)) => minister::removal(self, target, role),
            (Target::Chat { title, .. }, Command::DeleteChat) => Some(Prompt {
                title: "Delete Chat?".into(), body: format!("Delete \u{201c}{title}\u{201d} and its conversation history?"),
                meta: "This cannot be undone.".into(), accept: "Delete", input: None, minister: None, target, command }),
            _ => None,
        };
    }

    fn send_agent_message(&self, message: AgentClientMessage) {
        #[cfg(test)]
        self.agent_sent.borrow_mut().push(serde_json::to_string(&message).unwrap_or_default());
        if let Some(daemon) = &self.daemon { daemon.agent(&message); }
    }

    fn tree_root_label(&self, target: &Target) -> String {
        match target {
            Target::Tree { notes: true, .. } => self.notes.root.clone().unwrap_or_default(),
            _ => self.cwd.clone(),
        }
    }

    fn open_tree_path(&mut self, target: &Target, path: &str, is_dir: bool) {
        let Target::Tree { notes, .. } = target else { return };
        let tree = if *notes { &self.notes } else { &self.tree };
        let Some(index) = tree.rows().iter().position(|row| row.path == path) else { return };
        if is_dir { self.tree_activate(Some(index)); } else { let file = tree.open_path(path); self.open_file(&file, None); }
    }

    /// The prompt's accept button (Enter): do what it was opened for.
    pub fn accept_prompt(&mut self) {
        let Some(prompt) = self.prompt.take() else { return };
        let value = prompt.input.as_ref().map(|edit| edit.text.trim().to_owned()).unwrap_or_default();
        match (&prompt.target, prompt.command) {
            (Target::Tree { notes, directory, .. }, Command::NewFile | Command::NewFolder) => {
                let folder = prompt.command == Command::NewFolder || (*notes && value.ends_with('/'));
                let name = if *notes { value.trim_end_matches('/') } else { &value };
                if !(if *notes { valid_note_path(name) } else { valid_name(name) }) { self.prompt = Some(prompt); return; }
                self.tree_create(*notes, directory, name, folder);
            }
            (Target::Tree { notes, path: Some(path), .. }, Command::Rename) => {
                if !valid_name(&value) { self.prompt = Some(prompt); return; }
                if value != file_name(path) { self.tree_move_path(*notes, path, &join(parent(path), &value)); }
            }
            (Target::Tree { notes, path: Some(path), .. }, Command::Delete) => {
                let root = if *notes { self.notes.root.clone() } else { Some(self.cwd.clone()) };
                if let (Some(root), Some(daemon)) = (root, &self.daemon) {
                    daemon.send_scoped(Family::Files, serde_json::json!({"Delete": {"path": path}}), &root);
                }
            }
            (Target::Chat { session, directory, link, .. }, Command::RemoveProfile(role)) => {
                if *link == self.catalog.cabinet_link && self.cabinet_target(session).map(|t| t.1) == directory.as_deref()
                    && self.appointment(session) == prompt.minister.as_ref().map(|m| (role, m)) {
                    self.set_appointment(session, role, None);
                }
            }
            (Target::Chat { session, .. }, Command::RenameChat) => {
                if value.is_empty() { self.prompt = Some(prompt); return; }
                self.update_thread_metadata(session, Some(&value), None);
                self.send_agent_message(AgentClientMessage::SetTitle { session_id: session.clone(), title: value });
            }
            (Target::Chat { session, .. }, Command::DeleteChat) => {
                let session = session.clone();
                self.threads.retain(|t| t.session_id != session);
                self.send_agent_message(AgentClientMessage::DeleteThread { session_id: session });
            }
            _ => {}
        }
    }

    /// Keys while a menu is open: Up/Down move, Enter or a row's letter picks, Escape closes.
    pub fn context_key(&mut self, event: &KeyEvent) -> bool {
        let Some(menu) = &mut self.context else { return false };
        let count = menu.items.len();
        match &event.key {
            Key::Up => menu.selected = (menu.selected + count - 1) % count,
            Key::Down => menu.selected = (menu.selected + 1) % count,
            Key::Enter => { let index = menu.selected; self.run_context(index); }
            Key::Escape => self.context = None,
            Key::Text(typed) => {
                let Some(index) = typed.chars().next().and_then(|c| menu.items.iter().position(|item| item.hint() == c.to_ascii_lowercase())) else { return true };
                self.run_context(index);
            }
            _ => {}
        }
        true
    }

    /// Keys while a prompt is open and its field (if any) did not take them.
    pub fn context_prompt_key(&mut self, event: &KeyEvent) -> bool {
        if self.prompt.is_none() { return false; }
        match event.key {
            Key::Enter => self.accept_prompt(),
            Key::Escape => self.prompt = None,
            _ => {}
        }
        true
    }
}

/// The menu card at the pointer, kept above the phone's home indicator.
pub(crate) fn menu_view_in(app: &App, safe: [f32; 4]) -> El {
    let Some(menu) = &app.context else { return el() };
    let p = app.pal;
    let s = app.ty.scale();
    let item_h = (ITEM_H * s).max(44.0);
    let height = item_h * menu.items.len() as f32 + PAD_Y * s * 2.0;
    let [top, right, bottom, left] = if matches!(menu.target, Target::Chat { .. }) { safe } else { [0.0; 4] };
    let x = menu.at[0].min(app.window[0] - right - WIDTH * s - 4.0).max(left);
    let y = menu.at[1].min(app.window[1] - bottom - height - 4.0).max(top);
    let last = menu.items.len() - 1;
    let mut rows = col().w_full().py(PAD_Y * s);
    for (index, item) in menu.items.iter().enumerate() {
        let selected = index == menu.selected;
        let radius = if index == 0 || index == last { RADIUS * s * 0.6 } else { 0.0 };
        rows = rows.child(row().key(format!("context-row:{index}")).w_full().h(item_h).px(4.0 * s)
            .on_hover_change(move |a: &mut App, inside: bool, _: &mut Tx| {
                if let (true, Some(menu)) = (inside, &mut a.context) { menu.selected = index; }
            })
            .on_press(move |a: &mut App| a.run_context(index))
            .child(row().w_full().h_full().px(8.0 * s).center_y().justify_between().radius(radius)
                .fill(if selected { rgb(p.hover) } else { Color::TRANSPARENT })
                .child(text(item.label(&menu.target)).font(app.ty.chat_sized(FONT)).color(rgb(if matches!(item, Command::Delete | Command::DeleteChat) { p.red } else { p.fg })))));
    }
    el().key("context-scrim").pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .on_press(|a: &mut App| a.context = None)
        .on_secondary_press(|a: &mut App, _: rune::PointerPress, _: &mut Tx| a.context = None)
        .child(col().key("context-menu").w(WIDTH * s).h(height).radius(RADIUS * s).fill(rgb(panel_bg(p)))
            .border(s.max(1.0), rgb(p.border))
            .on_press(|_: &mut App| {})
            .absolute(x, y)
            .child(rows))
}

/// The name-or-confirm card, in the universal modal's place and look.
pub fn prompt_view(app: &App) -> El {
    let Some(prompt) = &app.prompt else { return el() };
    let p = app.pal;
    let s = app.ty.scale();
    let [w, h] = super::modal::available(app, 8.0);
    let mut card = col().key("context-prompt").w((420.0 * s).min(w)).max_h(h).padding(18.0 * s).radius(13.0 * s).gap(8.0 * s)
        .fill(rgb(p.bg)).border(1.0, rgb(p.border))
        .on_press(|_: &mut App| {})
        .child(text(prompt.title.clone()).font(app.ty.sans(15.0, 600.0)).color(rgb(p.fg)))
        .child(text(prompt.body.clone()).font(app.ty.chat_sized(12.0)).color(rgb(p.dim)).wrap().w_full());
    if !prompt.meta.is_empty() {
        card = card.child(text(prompt.meta.clone()).font(app.ty.chat_sized(12.0)).color(rgb(p.muted)).wrap().w_full());
    }
    if let Some(edit) = &prompt.input {
        let input = rune::text_input(edit, app.ty.chat_sized(13.0)).key("context-prompt-field")
            .placeholder("name".to_owned(), rgb(p.muted)).color(rgb(p.fg)).w_full().single_line()
            .caret(rgb(p.fg), crate::ui::cursor::selection(app))
            .on_edit(|a: &mut App| a.prompt.as_mut().and_then(|prompt| prompt.input.as_mut()).expect("prompt field"))
            .on_input_key(|a: &mut App, e: &KeyEvent, _: &mut Tx| matches!(e.key, Key::Escape) && a.context_prompt_key(e))
            .on_submit(|a: &mut App, _: &mut Tx| a.accept_prompt());
        card = card.child(row().w_full().h(32.0 * s).px(10.0 * s).center_y().radius(6.0 * s).fill(rgb(p.surface)).child(input));
    }
    let button = |label: &str, key: &str, ink: u32, accept: bool| row()
        .key(if accept { "context-prompt-accept" } else { "context-prompt-cancel" })
        .h((30.0 * s).max(44.0)).px(12.0 * s).gap(8.0 * s).center_y().radius(6.0 * s)
        .fill(if accept { rgb(p.hover) } else { Color::TRANSPARENT }).hover(rgb(p.hover))
        .child(text(label.to_owned()).font(app.ty.chat_sized(13.0)).color(rgb(ink)))
        .on_press(move |a: &mut App| if accept { a.accept_prompt() } else { a.prompt = None });
    let danger = matches!(prompt.command, Command::Delete | Command::DeleteChat);
    card = card.child(row().w_full().justify_end().gap(6.0 * s).mt(6.0 * s)
        .child(button("Cancel", "Esc", p.dim, false))
        .child(button(prompt.accept, "Enter", if danger { p.red } else { p.fg }, true)));
    super::modal::layer("context-prompt-scrim")
        .fill(Color::BLACK.alpha(0.35))
        .on_press(|a: &mut App| a.prompt = None)
        .child(super::modal::scroll_body(card))
}
