//! Pane tabs: what each tab shows, opening and closing them, and where a submitted line goes.

use crate::app::App;
use rune::TextEdit;

#[derive(Clone, Debug, PartialEq)]
pub enum TabKind {
    /// Welcome splash with the Home block terminal under it.
    Home,
    /// A plain terminal (`Alt+T`): the block terminal without the splash.
    Terminal,
    /// An agent conversation; `None` until the first prompt creates the thread.
    Agent { session: Option<String> },
    /// A file in the code editor (workspace-relative path).
    Editor { path: String },
    Image { path: String },
    Database { path: String },
    GitDiff,
    Skills,
    Automations,
}

#[cfg(test)]
mod git_tests {
    use super::*;

    #[test]
    fn file_review_reuses_a_tab_and_does_not_own_other_tabs_keyboard() {
        let mut app = App::new();
        let home = app.active_tab().id;
        app.open_git_review("first.rs");
        assert_eq!(app.active_tab().kind, TabKind::GitDiff);
        let review = app.active_tab().id;
        app.select_tab(home);
        assert!(!app.git_panel_key(&rune::KeyEvent { key: rune::Key::Text("x".into()), mods: Default::default() }, &mut rune::Tx::default()));
        app.open_git_review("second.rs");
        assert_eq!(app.active_tab().id, review);
        assert_eq!(app.tabs.len(), 2);
        app.close_tab_now(app.active);
        assert_eq!(app.active_tab().id, home);
        assert!(!app.git_panel.review_open());
    }
}

#[cfg(all(test, not(target_os = "ios")))]
#[test]
fn database_split_keeps_chat_navigable_with_the_tab_strip_hidden() {
    let mut app = App::new();
    app.chat_chrome.content_tabs = false;
    let chat = app.active_tab().id;
    app.open_tab(TabKind::Database { path: "example.db".into() });
    let db = app.active_tab().id;
    assert_ne!(chat, db);
    app.layout.remove(db);
    app.layout.split(crate::panes::Axis::Horizontal, db);
    assert!(!app.single_chat_view());
    assert!(app.focus_split(false));
    assert_eq!(app.active_tab().id, chat);
    app.select_tab(db);
    app.close_tab_now(app.active);
    assert_eq!(app.active_tab().id, chat);
    assert!(app.single_chat_view());
}

/// Exact close aliases precede fuzzy palette matches on every surface.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CloseCommand { pub workspace: bool, pub discard: bool }
impl CloseCommand {
    pub fn parse(text: &str) -> Option<Self> {
        let text = text.trim().strip_prefix(':').unwrap_or(text.trim());
        let discard = text.ends_with('!');
        let name = text.strip_suffix('!').unwrap_or(text);
        let workspace = match name {
            "q" | "quit" | "quite" | "close" => false,
            "qa" | "qall" | "quitall" => true,
            _ => return None,
        };
        Some(Self { workspace, discard })
    }
}

pub struct Tab {
    pub id: u64,
    pub kind: TabKind,
    pub draft: TextEdit,
    /// Full text behind compact paste pills, retained for the draft's undo history.
    pub pastes: std::collections::HashMap<String, String>,
    /// Prompt waiting for `ThreadCreated` on a new conversation.
    pub pending_prompt: Option<String>,
    pub(crate) project: Option<DraftProject>,
    pub creating_since: Option<std::time::Instant>,
    pub selection: Option<crate::agent::slash::Selection>,
}

#[derive(Default)]
pub(crate) struct ChatNavigation {
    pub(crate) skills: Option<Box<crate::agent::slash::Picker>>,
    pub(crate) skill_history: crate::shells::chat_first::PageForward,
    pub(crate) automations: Option<Box<crate::workflows::Panel>>,
    pub(crate) view: Option<u64>,
    pub(crate) parked: Option<String>,
    pub(crate) drafts: std::collections::BTreeMap<Option<String>, ChatDraft>,
}

#[derive(Clone)]
pub(crate) struct DraftProject {
    pub host: String,
    /// None explicitly selects the host default, not the workspace.
    pub path: Option<String>,
}

pub(crate) struct ChatDraft {
    pub(crate) project: Option<DraftProject>,
    pub(crate) edit: TextEdit,
    pub(crate) pastes: std::collections::HashMap<String, String>,
    pub(crate) selection: Option<crate::agent::slash::Selection>,
    pub(crate) attachments: Vec<crate::agent::attach::Attached>,
}

impl App {
    pub(crate) fn content_tabs_visible(&self) -> bool {
        self.chat_chrome.content_tabs || self.tabs.iter().any(|t| matches!(t.kind, TabKind::Skills | TabKind::Automations))
    }

    pub(crate) fn open_management_tab(&mut self, kind: TabKind) {
        if let Some(tab) = self.tabs.iter().find(|tab| tab.kind == kind) {
            self.select_tab(tab.id);
        } else {
            self.open_tab(kind);
        }
        self.focus = crate::app::Focus::Content;
    }

    // An inert tree still paints its fields. Suppress the caret and Vi cursor
    // without changing the parked selection, focus, composition or undo stack.
    pub(crate) fn pane_field<'a>(&self, field: &'a TextEdit) -> std::borrow::Cow<'a, TextEdit> {
        if self.render_tab.get().is_some() && field.focused {
            std::borrow::Cow::Owned(TextEdit::new(&field.text))
        } else { std::borrow::Cow::Borrowed(field) }
    }

    // Only the focused page belongs in the global input/clipboard dispatch slots.
    pub(crate) fn park_management_tab(&mut self) {
        match self.tabs.get(self.active).map(|t| &t.kind) {
            Some(TabKind::Skills) => {
                if self.skills_page().is_some() {
                    self.chat_navigation.skills = self.composer.picker.take().map(Box::new);
                    self.chat_navigation.skill_history = std::mem::take(&mut self.page_forward);
                }
            }
            Some(TabKind::Automations) if self.workflows.is_some() => {
                self.chat_navigation.automations = self.workflows.take().map(Box::new);
            }
            _ => {}
        }
    }

    pub(crate) fn restore_management_tab(&mut self) {
        let skills = match self.tabs[self.active].kind {
            TabKind::Skills if self.skills_page().is_none() => true,
            TabKind::Automations if self.workflows.is_none() => false,
            _ => return,
        };
        // A pointer dispatch can commit the new tab before the next cursor poll.
        self.cursor.tick(None, std::time::Instant::now());
        self.cursor.caret_line.set(None);
        self.conv_query.focused = false;
        self.tree.query.focused = false;
        self.close_prompt_picker();
        self.tabs[self.active].draft.focused = false;
        if skills {
            self.page_forward = std::mem::take(&mut self.chat_navigation.skill_history);
            self.composer.picker = self.chat_navigation.skills.take().map(|p| *p);
            if self.skills_page().is_none_or(|p| p.loading && p.skill_form.is_none()) { self.load_skills_page(); }
        } else if let Some(panel) = self.chat_navigation.automations.take() {
            self.workflows = Some(*panel);
        } else {
            self.open_workflows();
        }
    }

    pub(crate) fn single_chat_view(&self) -> bool {
        cfg!(target_os = "ios") || (!self.chat_chrome.content_tabs && !self.layout.is_split())
    }

    #[cfg(test)]
    pub(crate) fn with_home_tab() -> Self {
        let mut app = Self::new();
        app.chat_chrome.content_tabs = true;
        app.chat_chrome.show_home = true;
        app.open_tab(TabKind::Home);
        app.close_tab_now(0);
        app
    }

    pub(crate) fn show_home(&self) -> bool {
        !cfg!(target_os = "ios") && self.chat_chrome.show_home
    }

    pub(crate) fn open_starting_tab(&mut self) {
        let index = self.open_tab(TabKind::Home);
        if !self.show_home() && self.single_chat_view() { self.chat_navigation.view = Some(self.tabs[index].id); }
    }

    pub(crate) fn open_chat_with_draft(&mut self, session: Option<String>) {
        let key = session.as_deref().map(|id| self.families.root_of(id).to_owned());
        let index = self.open_tab(TabKind::Agent { session });
        if let Some(draft) = self.chat_navigation.drafts.remove(&key) {
            let tab = &mut self.tabs[index];
            let focused = tab.draft.focused;
            tab.draft = draft.edit;
            tab.draft.focused = focused;
            tab.pastes = draft.pastes;
            tab.selection = draft.selection;
            tab.project = draft.project;
            if !draft.attachments.is_empty() { self.attach.pending.insert(tab.id, draft.attachments); }
            self.composer.selection_owner = None;
            self.restore_composer_selection();
        }
        if self.single_chat_view() {
            self.leave_chat_view();
            self.chat_navigation.view = Some(self.tabs[self.active].id);
        }
    }

    /// Retire the previous History view once another tab has been selected. A prompt still
    /// waiting for ThreadCreated needs its original tab until the daemon assigns it a session.
    pub(crate) fn leave_chat_view(&mut self) {
        let Some(id) = self.chat_navigation.view else { return };
        if id == self.tabs[self.active].id { return; }
        self.chat_navigation.view = None;
        let Some(index) = self.tabs.iter().position(|tab| tab.id == id) else { return };
        let tab = &mut self.tabs[index];
        if tab.pending_prompt.is_some() { return; }
        let TabKind::Agent { session } = &tab.kind else { return };
        let key = session.as_deref().map(|id| self.families.root_of(id).to_owned());
        let attachments = self.attach.pending.remove(&id).unwrap_or_default();
        if !tab.draft.text.is_empty() || !attachments.is_empty() || tab.selection.is_some() || tab.project.is_some() {
            self.chat_navigation.drafts.insert(key, ChatDraft {
                project: tab.project.take(),
                edit: std::mem::replace(&mut tab.draft, TextEdit::new("")),
                pastes: std::mem::take(&mut tab.pastes),
                selection: tab.selection.take(), attachments,
            });
        }
        self.close_tab_now(index);
    }

    pub fn open_tab(&mut self, kind: TabKind) -> usize {
        self.open_tab_with_terminal_command(kind, None)
    }

    pub(crate) fn open_tab_with_terminal_command(&mut self, kind: TabKind, command: Option<(&'static str, &'static [&'static str])>) -> usize {
        // Includes pre-chat-first saved tabs. Keep the slot and draft, but don't start a PTY.
        let kind = if kind == TabKind::Home && !self.show_home() { TabKind::Agent { session: None } } else { kind };
        if cfg!(target_os = "ios") && !matches!(kind, TabKind::Agent { .. }) { return self.active; }
        self.close_automations();
        let id = self.next_tab;
        self.discard_build_link();
        self.next_tab += 1;
        let terminal = matches!(kind, TabKind::Home | TabKind::Terminal);
        self.tabs.push(Tab { id, kind, draft: TextEdit::new(""), pastes: Default::default(), pending_prompt: None, project: None, creating_since: None, selection: None });
        self.active = self.tabs.len() - 1;
        self.focus_active_draft();
        self.layout.open(id);
        self.restore_composer_selection();
        self.restore_management_tab();
        if terminal { self.open_terminal_with_command(id, command); }
        self.active
    }

    pub(crate) fn focus_active_draft(&mut self) {
        for (i, tab) in self.tabs.iter_mut().enumerate() {
            tab.draft.focused = i == self.active && !cfg!(target_os = "ios")
                && matches!(tab.kind, TabKind::Agent { .. } | TabKind::Home | TabKind::Terminal);
        }
    }

    /// Close a tab; its pane closes with its last tab, and the last tab reopens the starting view.
    pub fn close_tab(&mut self, index: usize) {
        let Some(tab) = self.tabs.get(index) else { return };
        let (dirty, can_save) = match &tab.kind {
            TabKind::Automations if self.workflows.as_ref().or(self.chat_navigation.automations.as_deref())
                .is_some_and(|p| p.mutation_pending()) => return,
            TabKind::Skills if self.skills_page().or(self.chat_navigation.skills.as_deref())
                .and_then(|p| p.skill_form.as_ref()).is_some_and(|f| f.busy()) => return,
            TabKind::Editor { path } => (self.buffers.get(path).is_some_and(|b| b.dirty()), true),
            TabKind::Database { path } => {
                if let Some(db) = self.databases.get_mut(path) {
                    if db.pending.is_some() { db.error = Some("Wait for the current database request before closing".into()); return; }
                    (db.cell.is_some() || !db.changes().is_empty(), false)
                } else { (false, false) }
            }
            _ => (false, false),
        };
        if dirty {
            self.modal = Some(crate::ui::modal::Modal::unsaved(tab.id, &self.tab_title(tab), can_save));
            return;
        }
        self.close_tab_now(index);
    }

    pub(crate) fn close_tab_now(&mut self, index: usize) {
        if index >= self.tabs.len() { return; }
        if self.active == index { self.park_management_tab(); }
        let removed = self.tabs.remove(index);
        match removed.kind {
            TabKind::Skills => {
                self.chat_navigation.skills = None;
                self.chat_navigation.skill_history = Default::default();
            }
            TabKind::Automations => self.chat_navigation.automations = None,
            _ => {}
        }
        if self.active == index { self.discard_build_link(); }
        if self.active > index { self.active -= 1; }
        if self.chat_navigation.view == Some(removed.id) { self.chat_navigation.view = None; }
        self.attach.pending.remove(&removed.id);
        self.clear_draft_attachment_images(removed.id);
        if matches!(removed.kind, TabKind::Image { .. }) { self.forget_image_viewer(removed.id); }
        if removed.kind == TabKind::GitDiff { self.clear_git_review(); }
        self.close_terminal(removed.id);
        self.forget_table_state(removed.id);
        if let TabKind::Agent { session: Some(id) } = &removed.kind { self.release_closed_agent(id); }
        if let TabKind::Editor { path } = &removed.kind {
            if !self.tabs.iter().any(|t| t.kind == removed.kind) { self.lsp_close(path); }
        }
        if let TabKind::Database { path } = &removed.kind {
            if !self.tabs.iter().any(|t| t.kind == removed.kind) { self.databases.remove(path); }
        }
        if !self.layout.remove(removed.id) {
            self.open_starting_tab();
            return;
        }
        self.show_focused_pane();
    }

    pub(crate) fn forget_table_state(&mut self, tab_id: u64) {
        let prefix = format!("table-x:{tab_id}:");
        self.table_offsets.borrow_mut().retain(|key, _| !key.starts_with(&prefix));
        if self.table_hover.as_ref().is_some_and(|key| key.starts_with(&prefix)) { self.table_hover = None; }
    }

    /// The tab being drawn: the focused pane's active tab, or an unfocused pane's while its
    /// content is built (`render_tab`).
    pub fn active_tab(&self) -> &Tab { &self.tabs[self.render_tab.get().unwrap_or(self.active)] }

    /// The agent TUI a Home/Terminal tab is running, if any.
    pub fn tab_program(&self, tab: u64) -> Option<&'static str> {
        self.terminals.get(&tab).and_then(|t| t.program)
    }

    pub fn tab_title(&self, tab: &Tab) -> String {
        match &tab.kind {
            TabKind::Home | TabKind::Terminal if let Some(program) = self.tab_program(tab.id) => crate::home::program_title(program).into(),
            TabKind::Home => "Home".into(),
            TabKind::Terminal => "Terminal".into(),
            TabKind::Skills => "Skills".into(),
            TabKind::Automations => "Automations".into(),
            TabKind::GitDiff => match (self.git_panel.pulls.viewing, self.git_panel.issues.open) {
                (Some(n), _) => format!("Pull request #{n}"),
                (_, Some(n)) => format!("Issue #{n}"),
                _ => "Git Diff".into(),
            },
            TabKind::Database { path } if path.is_empty() => "Database".into(),
            TabKind::Database { path } | TabKind::Editor { path } => path.rsplit('/').next().unwrap_or(path).to_owned(),
            TabKind::Image { path } => crate::image_viewer::title(path).to_owned(),
            TabKind::Agent { session: None } => "Neoism".into(),
            TabKind::Agent { session: Some(id) } if self.is_neo_session(id) => self.neo_lights.name.clone(),
            TabKind::Agent { session: Some(id) } if let Some(profile) = self.cabinet_profile(id) => profile.name.clone(),
            TabKind::Agent { session: Some(id) } => self.threads.iter().find(|t| &t.session_id == id)
                .map(|t| t.title.clone())
                .or_else(|| self.families.member(id).map(|m| m.title.clone()))
                .unwrap_or_else(|| "Neoism".into()),
        }
    }

    pub fn submit(&mut self) {
        let index = self.active;
        let text = self.expanded_composer_text(index).trim().to_owned();
        if text.is_empty() { self.replay_empty_wordmark(); return; }
        if matches!(self.tabs[index].kind, TabKind::Agent { .. }) {
            if self.tabs[index].pending_prompt.is_some() { return; }
            if matches!(self.tabs[index].kind, TabKind::Agent { session: None }) && self.waiting_for_remote_project() {
                self.modal = Some(crate::ui::modal::Modal::notice("Waiting for remote folder", "Your draft is still here. Send it once the host confirms the folder."));
                return;
            }
            let paired = self.paired_chat_device() && matches!(self.tabs[index].kind, TabKind::Agent { session: Some(_) });
            if !paired && !self.recovering_chat() && (!matches!(self.connection, crate::app::Connection::Connected) || !self.workspace_ready) {
                self.modal = Some(crate::ui::modal::Modal::notice("Not connected", "Your message is still in the composer. Connect to a Neoism host before sending."));
                return;
            }
        }
        if matches!(self.tabs[index].kind, TabKind::Agent { .. }) && self.gate_agent_send() { return; }
        if !self.check_attachment_budget(index) { return; }
        self.prepare_composer_submit(index);
        self.tabs[index].draft.clear();
        self.tabs[index].pastes.clear();
        match self.tabs[index].kind.clone() {
            TabKind::Home | TabKind::Terminal => self.run_command(index, text),
            TabKind::Agent { session: Some(session_id) } => {
                // A reply quotes what it answers, so the model sees which part is meant.
                let text = match self.reply_to.take_if(|(session, _)| *session == session_id) {
                    Some((_, quoted)) => format!("> {quoted}\n\n{text}"),
                    None => text,
                };
                self.submit_prompt(&session_id, text)
            }
            TabKind::Agent { session: None } => self.create_thread(index, text),
            TabKind::Skills | TabKind::Automations | TabKind::Editor { .. } | TabKind::Image { .. } | TabKind::Database { .. } | TabKind::GitDiff => {}
        }
    }

    pub fn run_close_command(&mut self, command: CloseCommand) {
        if command.workspace {
            self.close_workspace_with_discard(self.workspace_active, command.discard);
        } else if command.discard {
            self.close_tab_now(self.active);
        } else {
            self.close_tab(self.active);
        }
    }

    /// Empty Enter on a welcome surface behaves like clicking its logo, never starting a chat.
    pub(crate) fn replay_empty_wordmark(&mut self) -> bool {
        if !self.expanded_composer_text(self.active).trim().is_empty() { return false; }
        let tab = self.active_tab();
        let kind = match tab.kind {
            TabKind::Home if self.splash_on_screen() && self.terminals.get(&tab.id).is_none_or(|t| !t.direct() && !t.shell.busy()) => "splash",
            TabKind::Agent { session: None } => "agent",
            _ => return false,
        };
        let key = crate::wordmark::host_key(kind, tab.id);
        self.wordmark.replay(&key);
        true
    }

    /// Animate every visible pane's wordmark using the exact key its view draws.
    pub fn visible_wordmarks(&self) -> Vec<String> {
        if let Some(key) = crate::shells::chat_first::pairing_wordmark(self) { return vec![key]; }
        self.layout.panes().iter().filter_map(|pane| {
            let id = pane.active_tab()?;
            let tab = self.tabs.iter().find(|tab| tab.id == id)?;
            match &tab.kind {
                TabKind::Home if !self.splash.hidden.contains(&id) && self.terminals.get(&id).is_none_or(|t| !t.raw()) => Some(crate::wordmark::host_key("splash", id)),
                TabKind::Terminal if self.terminal_wordmark(id) && !self.splash.hidden.contains(&id) => Some(crate::wordmark::host_key("splash", id)),
                TabKind::Agent { session: None } => Some(crate::wordmark::host_key("agent", id)),
                _ => None,
            }
        }).collect()
    }

    /// Whether the active tab shows user messages (and so presence orbs).
    pub fn orbs_on_screen(&self) -> bool {
        // In company, the rail (and any file a peer is in) shows presence orbs.
        if self.collab.anyone() { return true; }
        match &self.active_tab().kind {
            // A user row laid out within (or just above) the visible transcript: its orb sits
            // at the bubble's top, a tall bubble can hang down from above the view.
            TabKind::Agent { session: Some(id) } => self.sessions.get(id).is_some_and(|s| {
                let (offset, view) = (s.scroll.get().0, s.viewport_h.max(1.0));
                s.question_tops.values().any(|top| *top >= offset - view && *top <= offset + view)
            }),
            _ => false,
        }
    }
}
