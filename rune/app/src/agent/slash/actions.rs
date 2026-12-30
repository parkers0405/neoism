//! Running `/` commands and picker choices against the daemon, and folding its replies back
//! into the pickers (`gpuix/src/agent/SlashController.ts`, `state/connect.rs`,
//! `state/pickers_state.rs`).

use super::catalog::{self, ADD_ACCOUNT, ADD_PROVIDER, DISCONNECT_PROVIDER, DONE, RETRY};
use super::effects::{self, Effect, Running};
use super::picker::{Activity, Icon, Kind, Picker, Row, Status};
use super::plan::{COMMANDS, SlashAction, plan};
use super::ConnectFlow;
use crate::app::App;
use crate::tabs::TabKind;
use neoism_protocol::agent::{AgentClientMessage as Client, AgentServerMessage as Server, HistoryMessage, HistoryMessageKind, Role};
use rune::{Key, KeyEvent, Tx};
use serde_json::Value;

/// A "Load more" row in `/sessions`, followed by its project's directory.
const MORE: &str = "more:";

/// How often a catalog that is not ready is asked for again before giving up.
const CATALOG_TRIES: u8 = 12;

/// The model card's Favourites tab, in place of a provider id.
pub(super) const FAVORITES: &str = "\u{2605}favorites";

fn favorites_path() -> Option<std::path::PathBuf> {
    let state = std::env::var_os("XDG_STATE_HOME").map(std::path::PathBuf::from).or_else(|| dirs::home_dir().map(|h| h.join(".local/state")))?;
    Some(state.join("neoism/rune/model-favorites.json"))
}

/// The whole catalog with the model in use ticked, for the model picker's search.
fn mark_current(catalog: &[Row], model: &str) -> Vec<Row> {
    catalog.iter().cloned().map(|row| { let current = !row.header && row.value == model; row.current(current) }).collect()
}

impl App {
    /// The conversation the active agent tab shows.
    pub(crate) fn active_session(&self) -> Option<String> {
        match &self.active_tab().kind {
            TabKind::Agent { session } => session.clone(),
            TabKind::Home | TabKind::Terminal | TabKind::Editor { .. } | TabKind::Image { .. } | TabKind::Database { .. } | TabKind::GitDiff | TabKind::Skills | TabKind::Automations => None,
        }
    }

    pub(super) fn agent_send(&self, message: Client) {
        #[cfg(test)]
        self.agent_sent.borrow_mut().push(serde_json::to_string(&message).unwrap_or_default());
        if let Some(daemon) = &self.daemon { daemon.agent(&message); }
    }

    /// A line in the transcript from the app itself (`notice` in the original).
    fn notice(&mut self, title: &str, body: impl Into<String>) {
        let Some(session) = self.active_session() else { return };
        let id = format!("notice-{}", self.composer.next_notice());
        self.sessions.entry(session).or_default().messages.push(HistoryMessage {
            id, role: Role::System, kind: HistoryMessageKind::System, author: None, sender: None, title: title.into(), text: body.into(),
            status: String::new(), tool: String::new(), agent_kind: None, tool_batch_id: None, mcp: None,
            composition_children: Vec::new(), output_kind: None, lang: String::new(), line_offset: None,
            detail: String::new(), todos: Vec::new(), usage: None, attachments: Vec::new(), created_at: 0,
        });
    }

    /// Ask for the catalogs the pickers list (models, agents) once connected.
    pub(crate) fn slash_connected(&mut self) {
        let request_id = self.composer.request_id("models");
        self.agent_send(Client::ListModelCatalog { request_id, directory: Some(self.cwd.clone()) });
        if !self.paired_chat_device() {
            self.agent_send(Client::ListAgents { directory: Some(self.cwd.clone()) });
        }
    }

    // -- the composer --------------------------------------------------------------------

    /// Route onboarding without consuming any part of the draft or queuing an agent turn.
    /// Missing metadata is not evidence against a restored/custom model; the server remains
    /// authoritative in that case. Empty selections always require an explicit model choice.
    pub(crate) fn gate_agent_send(&mut self) -> bool {
        let model = &self.composer.selection.model;
        if self.composer.usable_model(model) || (!model.is_empty() && !self.composer.catalog_ready) { return false; }
        if self.composer.catalog_ready && self.composer.providers.is_empty() {
            self.open_connect();
        } else {
            self.open_selection(Kind::Model);
        }
        true
    }

    /// The `/` menu follows the composer while its text is a bare command being typed.
    pub fn composer_changed(&mut self) {
        let mention = super::super::composer_tokens::skill_query(&self.tabs[self.active].draft).map(|(r, q)| (r, q.to_owned()));
        if let Some(picker) = self.composer.picker.as_mut().filter(|p| p.mention.is_some()) {
            if let Some((range, query)) = mention {
                picker.mention = Some(range);
                picker.set_query(&query);
            } else { self.composer.picker = None; }
            return;
        }
        if self.composer.picker.is_none() {
            if let Some((range, query)) = mention {
                self.open_skill_picker(Some(range));
                if let Some(picker) = &mut self.composer.picker { picker.set_query(&query); }
                return;
            }
        }
        let text = self.active_tab().draft.text.clone();
        let typing_command = text.starts_with('/') && !text.contains(char::is_whitespace);
        match &mut self.composer.picker {
            Some(picker) if picker.kind == Kind::Slash => {
                if typing_command { picker.set_query(text.trim_start_matches('/')); } else { self.composer.picker = None; }
            }
            None if typing_command && !self.composer.slash_dismissed => {
                let rows = COMMANDS.iter().map(|c| Row::new(c.title, c.description, c.footer, c.title)).collect();
                let mut picker = Picker::new(Kind::Slash, "Commands", rows);
                picker.typed_command = true;
                picker.set_query(text.trim_start_matches('/'));
                self.composer.picker = Some(picker);
            }
            _ => {}
        }
        if !text.starts_with('/') { self.composer.slash_dismissed = false; }
    }

    pub(crate) fn open_mobile_commands(&mut self) {
        let rows = COMMANDS.iter().map(|c| Row::new(c.title, c.description, c.footer, c.title)).collect();
        self.tabs[self.active].draft.focused = false;
        self.composer.picker = Some(Picker::new(Kind::Slash, "Commands", rows));
    }

    /// Keys the composer routes here first. True when the `/` menu used it.
    pub fn agent_composer_key(&mut self, event: &KeyEvent, tx: &mut Tx) -> bool {
        if self.has_prompt() { return self.prompt_key(event); }
        let Some(picker) = self.composer.picker.as_mut().filter(|p| p.kind == Kind::Slash || p.mention.is_some()) else { return false };
        if picker.mention.is_some() {
            match event.key {
                Key::Up => { tx.animated(); picker.step(-1); }
                Key::Down => { tx.animated(); picker.step(1); }
                Key::Enter | Key::Tab if !event.mods.shift => self.accept_picker_row(None, tx),
                Key::Escape => self.close_prompt_picker(),
                _ => return false,
            }
            return true;
        }
        match event.key {
            // Keys arrive through a text field (an instant commit): the slide must animate.
            Key::Up => { tx.animated(); picker.step(-1) }
            Key::Down => { tx.animated(); picker.step(1) }
            Key::Escape => {
                self.composer.picker = None;
                self.composer.slash_dismissed = true;
            }
            Key::Tab => {
                // Complete the command and keep typing its arguments.
                if let Some(row) = picker.selected_row() {
                    let text = format!("{} ", row.value);
                    let i = self.active;
                    self.tabs[i].draft.replace_text(&text);
                    self.composer.picker = None;
                }
            }
            Key::Enter if !event.mods.shift => self.accept_picker_row(None, tx),
            _ => return false,
        }
        true
    }

    /// A submitted composer line that is a command runs here instead of being sent.
    pub fn submit_command(&mut self, tx: &mut Tx) -> bool {
        let i = self.active;
        if !self.tabs[i].draft.text.trim().starts_with('/') { return false; }
        let text = self.expanded_composer_text(i).trim().to_owned();
        let action = plan(&text);
        if matches!(action, SlashAction::SetGoal(_) | SlashAction::ResumeGoal) && self.gate_agent_send() { return true; }
        self.tabs[i].draft.clear();
        if !matches!(action, SlashAction::OpenMinisterPicker) { self.tabs[i].pastes.clear(); }
        self.composer.picker = None;
        self.run_slash(&text, tx);
        true
    }

    // -- commands ------------------------------------------------------------------------

    pub fn run_slash(&mut self, text: &str, tx: &mut Tx) {
        let session = self.active_session();
        let need_session = |app: &mut App| {
            if session.is_none() { app.notice("Commands", "Open a conversation first"); }
            session.clone()
        };
        match plan(text) {
            SlashAction::Noop => {}
            SlashAction::ShowHelp => {
                let help = COMMANDS.iter().map(|c| format!("{} \u{2014} {}", c.title, c.description)).collect::<Vec<_>>().join("\n");
                self.notice("Commands", help);
            }
            SlashAction::OpenModelPicker => self.open_selection(Kind::Model),
            SlashAction::OpenAgentPicker => self.open_selection(Kind::Agent),
            SlashAction::OpenThinkingPicker => self.open_selection(Kind::Thinking),
            SlashAction::ApplyModel(model) => {
                let found = self.composer.providers.iter().flat_map(|p| p.models.iter().map(move |m| format!("{}/{}", p.id, m.id)))
                    .find(|id| *id == model || id.ends_with(&format!("/{model}")));
                match found {
                    Some(id) => self.choose_model(id),
                    None => self.notice("Model", "Model not found. Use /model to choose a server model"),
                }
            }
            SlashAction::ApplyAgent(agent) => {
                if self.composer.agents.iter().any(|a| a.name == agent) { self.set_agent(agent); } else { self.notice("Agent", "Unknown agent. Use /agent to choose"); }
            }
            SlashAction::ApplyThinking(thinking) => {
                let thinking = match thinking.as_str() { "none" | "default" | "off" => String::new(), other => other.to_owned() };
                self.set_thinking(thinking);
            }
            SlashAction::OpenConnectPicker => self.open_connect(),
            SlashAction::OpenAgentConnections(provider) => {
                self.reset_subagent_setup_return();
                self.open_agent_connections(provider.as_deref());
            }
            SlashAction::ShowMcp => self.open_mcp(),
            SlashAction::OpenSessionsPicker => {
                let rows = self.session_rows();
                self.composer.picker = Some(Picker::new(Kind::Session, "Sessions", rows).select_value(session.as_deref().unwrap_or_default()));
                self.refresh_threads();
            }
            SlashAction::SwitchSession(id) => self.open_conversation(&id),
            SlashAction::OpenSubagentPicker => {
                let Some(id) = need_session(self) else { return };
                let root = self.families.root_of(&id).to_owned();
                let rows = self.families.roster(&root).iter().map(|m| Row::new(m.title.clone(), m.status.clone(), m.agent.clone().unwrap_or_default(), m.id.clone())).collect();
                self.composer.picker = Some(Picker::new(Kind::Subagent, "Subagent sessions", rows));
            }
            SlashAction::OpenSkillPicker | SlashAction::ShowSkills => {
                self.open_skill_picker(None);
            }
            SlashAction::ShowSkill(name) => self.notice("Skill", format!("Skill {name}")),
            SlashAction::ShowSkillUsage => self.notice("Skill", "Usage: /skill info <name>"),
            SlashAction::InsertSkillMention(name) => self.insert_skill_pill(&name, None),
            SlashAction::CompactSession => {
                let Some(session_id) = need_session(self) else { return };
                let request_id = Some(self.composer.request_id("compact"));
                self.agent_send(Client::Compact { session_id, request_id });
            }
            SlashAction::UndoSession => if let Some(session_id) = need_session(self) { self.edit_agent_history(&session_id, false); },
            SlashAction::RedoSession => if let Some(session_id) = need_session(self) { self.edit_agent_history(&session_id, true); },
            SlashAction::AbortSession => if let Some(session_id) = need_session(self) { self.agent_send(Client::CancelInflight { session_id }); },
            SlashAction::HandleQueue(action) => if let Some(session_id) = need_session(self) { self.agent_send(Client::HandleQueue { session_id, action }); },
            SlashAction::ShowPermissions => if let Some(session_id) = need_session(self) { self.agent_send(Client::ShowPermissions { session_id }); },
            SlashAction::ShowQuestions => if let Some(session_id) = need_session(self) { self.agent_send(Client::ShowQuestions { session_id }); },
            SlashAction::HandlePermit(args) => if let Some(session_id) = need_session(self) {
                self.agent_send(Client::HandlePermit { session_id, reply: args.first().cloned().unwrap_or_else(|| "once".into()), request_id: args.get(1).cloned() });
            },
            SlashAction::HandleAnswer(answer) => if let Some(session_id) = need_session(self) {
                if answer.trim().is_empty() { self.notice("Question", "Usage: /answer <text>"); } else { self.agent_send(Client::HandleAnswer { session_id, answer }); }
            },
            SlashAction::HandleReject(request_id) => if let Some(session_id) = need_session(self) { self.agent_send(Client::HandleReject { session_id, request_id }); },
            SlashAction::SetGoal(_) if session.is_none() => {
                self.create_thread(self.active, text.to_owned());
            }
            SlashAction::ToggleSkipPermissions | SlashAction::ShowGoal | SlashAction::SetGoal(_) | SlashAction::ClearGoal
            | SlashAction::PauseGoal | SlashAction::ResumeGoal | SlashAction::ChangeDirectory(_) => {
                // Server-side plugins; the daemon forwards the command text.
                match session.clone() {
                    Some(session_id) => {
                        if !self.send_new_goal(&session_id, text) {
                            self.agent_send(Client::SlashCommand { session_id, text: text.to_owned() });
                        }
                    },
                    None => self.notice("Commands", "Open a conversation first"),
                }
            }
            SlashAction::OpenUsagePicker => self.open_usage(),
            SlashAction::OpenTasksPicker => self.open_tasks(),
            SlashAction::OpenGoalsPicker => self.open_goals(),
            SlashAction::OpenMinisterPicker => self.open_minister_picker(),
            SlashAction::OpenDirectoryPicker => self.open_directory_picker(),
            SlashAction::ToggleInputHelp => {
                self.composer.hints_hidden = !self.composer.hints_hidden;
                self.agent_send(Client::SetInputHelpVisible { visible: !self.composer.hints_hidden });
            }
            SlashAction::ToggleSidebar => {
                self.toggle_conversations();
                self.agent_send(Client::SetSidebarVisible { visible: self.sidebar.is_some() });
            }
            SlashAction::Effect(effect) => self.play_effect(effect),
            SlashAction::CreateNewSession => {
                let i = self.active;
                self.tabs[i].kind = TabKind::Agent { session: None };
            }
            SlashAction::RequestCloseTab => self.close_tab(self.active),
            SlashAction::RunServerCommand { .. } => match session {
                Some(session_id) => self.agent_send(Client::SlashCommand { session_id, text: text.to_owned() }),
                None => {
                    // A server command starts the conversation it runs in.
                    let i = self.active;
                    self.create_thread(i, text.to_owned());
                }
            },
        }
        let _ = tx;
    }

    pub(crate) fn open_skill_picker(&mut self, mention: Option<std::ops::Range<usize>>) {
        let mut picker = Picker::loading(Kind::Skill, "Skills");
        picker.query.focused = mention.is_none();
        picker.mention = mention;
        self.focus_picker(picker);
        self.agent_send(Client::ListSkills { directory: Some(self.cwd.clone()) });
    }

    pub(crate) fn reload_parked_skills(&mut self) {
        let mut picker = Picker::loading(Kind::Skill, "Skills");
        picker.skills_page = true;
        self.chat_navigation.skills = Some(Box::new(picker));
        self.agent_send(Client::ListSkills { directory: Some(self.cwd.clone()) });
    }

    // -- selections ----------------------------------------------------------------------

    /// Model, agent and reasoning pickers (also opened from the composer chips).
    pub fn open_selection(&mut self, kind: Kind) {
        if kind == Kind::Agent && self.is_neo() { return; }
        let selection = self.composer.selection.clone();
        let picker = match kind {
            Kind::Model => {
                let catalog = catalog::models(&self.composer.providers);
                let rows = catalog::model_root(&catalog, &selection.model, &self.composer.recent_models, &selection.thinking);
                let current = selection.model.split_once('/').map(|(p, _)| p).unwrap_or_default().to_owned();
                let mut picker = Picker::new(Kind::Model, "Select model", rows).placeholder("Search models...").search_all(mark_current(&catalog, &selection.model)).select_value(&current);
                picker.loading = !self.composer.catalog_received;
                // Opening the picker starts the retries afresh; it shows what is known meanwhile.
                self.composer.catalog_retry = None;
                picker.loading |= !self.composer.catalog_ready && self.composer.providers.is_empty();
                let request_id = self.composer.request_id("models");
                self.agent_send(Client::ListModelCatalog { request_id, directory: Some(self.cwd.clone()) });
                picker
            }
            Kind::Agent => {
                self.agent_send(Client::ListAgents { directory: Some(self.cwd.clone()) });
                let mut picker = Picker::new(Kind::Agent, "Agents", catalog::agents(&self.composer.agents, &selection.agent)).select_value(&selection.agent);
                picker.loading = self.composer.agents.is_empty();
                picker
            }
            _ => Picker::new(Kind::Thinking, if selection.model.to_lowercase().contains("claude") { "Extended thinking" } else { "Reasoning effort" }, catalog::thinking(&selection.model, &selection.thinking)).select_value(&selection.thinking),
        };
        self.focus_picker(picker);
        if kind == Kind::Model && let Some(provider) = self.default_model_provider() { self.select_model_provider(&provider); }
    }

    pub(crate) fn configured_model(&self) -> Option<&str> { self.composer.configured_default.as_deref() }

    pub(crate) fn update_default_model(&mut self, model: Option<&str>) -> bool {
        let model = model.filter(|id| !id.is_empty());
        if self.configured_model() == model { return false; }
        self.composer.configured_default = model.map(str::to_owned);
        self.composer.defaults.model = model.unwrap_or_default().to_owned();
        self.composer.defaults.connection_id = None;
        if self.is_neo() { self.sync_chips(); }
        if model.is_none() { self.composer.first_model_choice = None; }
        if self.composer.picker.as_ref().is_some_and(|p| p.kind == Kind::Model && p.provider.as_deref() == Some(FAVORITES)) {
            self.select_model_provider(FAVORITES);
        }
        true
    }

    fn default_model_provider(&self) -> Option<String> {
        if self.configured_model().is_some() { return Some(FAVORITES.into()); }
        let listed = |id: &str| self.composer.providers.iter().any(|p| p.id == id && !p.models.is_empty());
        self.composer.selection.model.split_once('/').map(|(p, _)| p.to_owned()).filter(|p| listed(p))
            .or_else(|| self.composer.providers.iter().find(|p| !p.models.is_empty()).map(|p| p.id.clone()))
    }

    /// Ask for the model catalog again once its retry time comes. Returns how long is left.
    pub fn catalog_tick(&mut self) -> Option<std::time::Duration> {
        let (at, tries) = self.composer.catalog_retry?;
        let now = std::time::Instant::now();
        if now < at { return Some(at - now); }
        // Keep the count; the reply sets the next time or clears it.
        self.composer.catalog_retry = Some((now + std::time::Duration::from_secs(30), tries));
        let request_id = self.composer.request_id("models");
        self.agent_send(Client::ListModelCatalog { request_id, directory: Some(self.cwd.clone()) });
        None
    }

    /// `/sessions` lists what the conversations sidebar lists, by the same rules: one
    /// project's chats in a project, every project's under folder headings on the
    /// all-projects view, five to a project with "Load more" under it.
    pub(super) fn session_rows(&self) -> Vec<Row> {
        use crate::agent::ConvRow;
        let home = crate::startup::home();
        let current = match &self.active_tab().kind { TabKind::Agent { session } => session.clone(), _ => None };
        self.conversation_rows().into_iter().filter_map(|entry| match entry {
            ConvRow::Project { label, open, .. } => Some(Row::header(label).icon(Some(Icon::Glyph(if open { crate::ui::icons::FOLDER_OPEN } else { crate::ui::icons::FOLDER_CLOSED })))),
            ConvRow::Thread { thread: t, .. } => {
                let directory = t.directory.as_deref().unwrap_or_default().trim_end_matches('/');
                let project = if directory.is_empty() { "No project".to_owned() } else if directory == home.trim_end_matches('/') { "~".to_owned() } else { crate::agent::sidebar::project_name(directory) };
                let (state, status) = match self.activity_of(t) {
                    "running" => ("working".to_owned(), Some(Status::Good)),
                    "background" => ("background".to_owned(), Some(Status::Error)),
                    "permission" => ("needs you".to_owned(), Some(Status::Warning)),
                    _ if self.finished.contains(&t.session_id) => ("finished".to_owned(), Some(Status::Muted)),
                    _ => (crate::agent::sidebar::ago(t.updated_at), None),
                };
                Some(Row::new(t.title.clone(), if t.pinned { format!("{project}  \u{b7}  pinned") } else { project }, state, t.session_id.clone())
                    .status(status).current(Some(&t.session_id) == current.as_ref()))
            }
            ConvRow::More { directory } => Some(Row::new(if self.catalog.loading(&directory) { "Loading\u{2026}" } else { "Load more" }, "", "", format!("{MORE}{directory}"))),
            ConvRow::Child { .. } => None,
        }).collect()
    }

    /// The open `/sessions` menu follows the catalog as pages land.
    pub(crate) fn refresh_sessions_menu(&mut self) {
        if !self.composer.picker.as_ref().is_some_and(|p| p.kind == Kind::Session) { return; }
        let rows = self.session_rows();
        if let Some(picker) = self.composer.picker.as_mut() { picker.replace(rows); }
    }

    /// Starred models, read from disk the first time they are asked for.
    pub(super) fn favorite_models(&self) -> Vec<String> {
        self.composer.favorite_models.clone().unwrap_or_else(|| {
            favorites_path().and_then(|path| std::fs::read_to_string(path).ok()).and_then(|text| serde_json::from_str(&text).ok()).unwrap_or_default()
        })
    }

    /// The star on a model row: add it to the favourites, or take it out.
    pub(super) fn toggle_favorite_model(&mut self, model: &str) {
        let mut favorites = self.favorite_models();
        if let Some(at) = favorites.iter().position(|m| m == model) { favorites.remove(at); } else { favorites.push(model.to_owned()); }
        if let Some(path) = favorites_path() {
            if let Some(parent) = path.parent() { let _ = std::fs::create_dir_all(parent); }
            let _ = std::fs::write(path, serde_json::to_string(&favorites).unwrap_or_default());
        }
        self.composer.favorite_models = Some(favorites);
        // The Favourites tab shows the change at once.
        if self.composer.picker.as_ref().is_some_and(|p| p.kind == Kind::Model && p.provider.as_deref() == Some(FAVORITES)) { self.select_model_provider(FAVORITES); }
    }

    /// The model card's Connect tab: Escape leads back to the model card.
    pub(crate) fn connect_from_model_card(&mut self) {
        self.open_connect();
        self.composer.connect_from_model = true;
    }

    fn model_rows(&self, models: &[Row], provider: &str) -> Vec<Row> {
        let current = &self.composer.selection.model;
        if provider != FAVORITES { return catalog::provider_models(models, provider, current); }
        let favorites = self.favorite_models();
        let default = self.configured_model();
        let mut rows: Vec<_> = mark_current(models, current).into_iter().filter(|row| !row.header &&
            (Some(row.value.as_str()) == default || favorites.contains(&row.value))).collect();
        rows.sort_by_key(|row| Some(row.value.as_str()) != default);
        if let Some(id) = default && self.composer.catalog_ready && !rows.iter().any(|row| row.value == id) {
            rows.insert(0, Row::header(format!("Default unavailable: {id}")));
        }
        rows
    }

    /// Show one provider's models in the open model card.
    pub(super) fn select_model_provider(&mut self, provider: &str) {
        let models = catalog::models(&self.composer.providers);
        let current = self.composer.selection.model.clone();
        let rows = self.model_rows(&models, provider);
        let Some(picker) = self.composer.picker.as_mut().filter(|p| p.kind == Kind::Model) else { return };
        picker.provider = Some(provider.to_owned());
        picker.replace(rows);
        picker.set_search(Some(mark_current(&models, &current)));
        picker.top = 0;
        picker.selected = picker.rows().iter().position(|r| r.current).or_else(|| picker.rows().iter().position(|r| !r.header)).unwrap_or(0);
    }

    /// Left/Right in the model card: the provider before or after the one shown.
    fn step_model_provider(&mut self, delta: isize) {
        let ids: Vec<String> = std::iter::once(FAVORITES.to_owned()).chain(self.composer.providers.iter().filter(|p| !p.models.is_empty()).map(|p| p.id.clone())).collect();
        if ids.is_empty() { return; }
        let shown = self.composer.picker.as_ref().and_then(|p| p.provider.clone());
        let at = shown.and_then(|id| ids.iter().position(|p| *p == id)).unwrap_or(0) as isize;
        let next = (at + delta).rem_euclid(ids.len() as isize) as usize;
        self.select_model_provider(&ids[next]);
    }

    pub(super) fn focus_picker(&mut self, mut picker: Picker) {
        let i = self.active;
        if cfg!(target_os = "ios") && picker.kind != Kind::Slash && picker.mention.is_none() { picker.query.focused = false; }
        self.tabs[i].draft.focused = picker.kind == Kind::Slash || picker.mention.is_some();
        self.composer.picker = Some(picker);
    }

    pub(super) fn toggle_picker_modal(&mut self, tx: &mut Tx) {
        self.composer.card_modal = !self.composer.card_modal;
        if let Some(picker) = &mut self.composer.picker { picker.query.focused = false; }
        self.tabs[self.active].draft.focused = false;
        tx.blur();
    }

    /// Close any picker and give the composer its focus back.
    pub fn close_prompt_picker(&mut self) {
        // Sidebar, palette and chrome focus changes dismiss popovers, not an editor tab.
        if self.skills_page().is_some() && self.tabs.get(self.active).is_some_and(|t| t.kind == TabKind::Skills) { return; }
        self.composer.picker = None;
        self.composer.card_modal = false;
        self.composer.connect_from_model = false;
        self.reset_subagent_setup_return();
        self.composer.pending_model = None;
        self.composer.connect = None;
        self.composer.mcp_server = None;
        self.composer.mcp_authorizing = false;
        self.composer.mcp_refresh_requested = false;
        self.composer.mcp_oauth_check = None;
        let i = self.active;
        self.tabs[i].draft.focused = self.settings.is_none() && !cfg!(target_os = "ios");
    }

    fn choose_model(&mut self, model: String) {
        let Some((provider, _)) = model.split_once('/') else {
            self.set_model(model);
            return self.close_prompt_picker();
        };
        let provider_id = provider.to_owned();
        self.composer.pending_model = Some((model, self.active_tab().id, self.active_session()));
        self.focus_picker(Picker::loading(Kind::ModelAccount, "Choose an account"));
        self.agent_send(Client::ConnectListConnections { provider_id });
    }

    fn set_model(&mut self, model: String) {
        self.set_model_account(model, None);
    }

    pub(in crate::agent) fn set_model_account(&mut self, model: String, connection_id: Option<String>) {
        let personal = self.active_session().filter(|id| self.workspace_neo_target(id).is_some());
        if let Some(id) = personal.clone() {
            self.sessions.entry(id).or_default().personal_model_chosen = true;
        }
        if let Some((provider, _)) = model.split_once('/') {
            if let Some(id) = &connection_id { self.composer.account_choices.insert(provider.into(), id.clone()); }
        }
        if personal.is_none() && self.composer.usable_model(&model) && self.composer.first_model_choice.is_none() {
            self.composer.first_model_choice = Some(model.clone());
            // The daemon atomically writes only when absent; never replace an explicit
            // preference, even if it is temporarily disconnected or no longer in metadata.
            self.agent_send(Client::PersistConfigChoice { directory: Some(self.cwd.clone()), model: Some(model.clone()), thinking: None });
            if self.composer.configured_default.is_none() {
                self.composer.defaults.model = model.clone();
                self.composer.configured_default = Some(model.clone());
            }
        }
        self.composer.recent_models.retain(|m| *m != model);
        self.composer.recent_models.insert(0, model.clone());
        self.composer.recent_models.truncate(8);
        // Grok's explicit off is not the empty default stop on other sliders.
        if self.composer.selection.thinking == "none" && catalog::supports_off(&self.composer.selection.model)
            && !catalog::supports_off(&model) {
            self.composer.selection.thinking.clear();
        }
        self.composer.selection.model = model.clone();
        self.composer.selection.connection_id = connection_id.clone();
        // Resolve inherited Neo effort against the destination before sending SetModel.
        self.sync_chips();
        // Personal overrides travel on SubmitPrompt, not the project socket.
        if personal.is_none() && let Some(session_id) = self.active_session() {
            let thinking = Some(self.composer.selection.thinking.clone()).filter(|t| !t.is_empty());
            self.agent_send(Client::SetModel { session_id, model, connection_id, thinking });
        }
        self.remember_composer_selection();
    }

    fn set_agent(&mut self, agent: String) {
        if self.is_neo() { return; }
        self.composer.selection.agent = agent.clone();
        if let Some(session_id) = self.active_session() { self.agent_send(Client::SetAgent { session_id, agent }); }
        self.remember_composer_selection();
        self.sync_chips();
    }

    pub(in crate::agent) fn set_thinking(&mut self, mut thinking: String) {
        catalog::normalize_thinking(&self.composer.selection.model, &mut thinking);
        self.composer.selection.thinking = thinking.clone();
        if let Some(session_id) = self.active_session() {
            if self.is_neo_session(&session_id) {
                self.sessions.entry(session_id.clone()).or_default().neo_effort_chosen = true;
            }
            if self.workspace_neo_target(&session_id).is_none() {
                self.agent_send(Client::SetThinkingMode { session_id, thinking });
            }
        }
        self.remember_composer_selection();
        self.sync_chips();
    }

    /// Selection belongs to a conversation, or to an unsent tab until it gets one.
    fn remember_composer_selection(&mut self) {
        let personal = self.active_session().is_some_and(|id| self.workspace_neo_target(&id).is_some());
        let Some(tab) = self.tabs.get_mut(self.active) else { return };
        if let TabKind::Agent { session: Some(id) } = &tab.kind {
            let session = self.sessions.entry(id.clone()).or_default();
            let mut selection = self.composer.selection.clone();
            if personal && !session.personal_model_chosen && session.selection.as_ref().is_none_or(|s| s.model.is_empty()) {
                selection.model.clear();
            }
            // Changing models must not pin the current inherited effort.
            if selection.agent == "neo" && session.inherits_neo_effort() {
                selection.thinking.clear();
            }
            session.selection = Some(selection);
        } else if matches!(tab.kind, TabKind::Agent { session: None }) {
            tab.selection = Some(self.composer.selection.clone());
        }
    }

    pub(crate) fn restore_composer_selection(&mut self) -> bool {
        let Some(tab) = self.tabs.get(self.active) else { return false };
        let TabKind::Agent { session } = &tab.kind else { self.composer.selection_owner = None; return false };
        let owner = (tab.id, session.clone());
        if self.composer.selection_owner.as_ref() == Some(&owner) { return false; }
        let mut selection = match session {
            Some(id) => self.sessions.get(id).and_then(|s| s.selection.clone()).unwrap_or_default(),
            None => tab.selection.clone().unwrap_or_else(|| self.composer.defaults.clone()),
        };
        if session.as_deref().is_some_and(|id| self.is_neo_session(id)) { selection.agent = "neo".into(); }
        let session = session.clone();
        self.composer.selection = selection;
        self.composer.selection_owner = Some(owner);
        if !self.authentication_picker_open() { self.composer.picker = None; self.composer.pending_model = None; }
        self.sync_chips();
        // The conversation's own settings come back with the switch. A sub-agent has no input
        // bar, and switching the daemon to it binds a second stream to it beside its
        // conversation's: every word of its reply then streamed twice.
        if let Some(session_id) = session.filter(|id| !self.families.is_child(id)) { self.switch_conversation(&session_id); }
        true
    }

    /// The chip labels: title-cased ids (`Openai/Gpt-6.1-Sol`, `Build`, `Medium`).
    pub(crate) fn sync_chips(&mut self) {
        // Neo opens as a persistent session even before it has a saved model.
        if self.composer.selection.agent == "neo" {
            let id = self.active_session();
            let session = id.as_ref().and_then(|id| self.sessions.get(id));
            let personal = id.as_ref().is_some_and(|id| self.workspace_neo_target(id).is_some());
            let defaults = self.neo.defaults.as_ref().filter(|_| personal).unwrap_or(&self.composer.defaults);
            if self.composer.selection.model.is_empty() || (personal && session.is_some_and(|s| !s.personal_model_chosen
                && s.selection.as_ref().is_none_or(|raw| raw.model.is_empty() && raw.connection_id.is_none()))) {
                self.composer.selection.model.clone_from(&defaults.model);
            }
            // Resolve from the raw session on each refresh: ConfigDefaults can arrive
            // after ProviderState. The picker and outgoing prompts use this same value.
            if session.is_none_or(|s| s.inherits_neo_effort()) {
                self.composer.selection.thinking.clone_from(&defaults.thinking);
            }
        }
        let s = &mut self.composer.selection;
        catalog::normalize_thinking(&s.model, &mut s.thinking);
        self.model = if s.model.is_empty() { "Select model".into() } else { crate::agent::title_case(&s.model) };
        self.agent = crate::agent::title_case(if s.agent.is_empty() { "build" } else { &s.agent });
        self.effort = crate::agent::title_case(match s.thinking.as_str() {
            "" => "default",
            "none" if catalog::supports_off(&s.model) => "off",
            level => level,
        });
    }

    // -- picker choices ------------------------------------------------------------------

    pub(super) fn finish_connection(&mut self) {
        let Some(picker) = self.composer.picker.as_ref().filter(|p| p.connected()) else { return };
        if picker.kind == Kind::McpActions { return self.close_prompt_picker(); }
        let provider = self.composer.connect.take().and_then(|flow| flow.provider);
        self.composer.connect_from_model = false;
        self.open_selection(Kind::Model);
        if let Some(provider) = provider { self.select_model_provider(&provider.id); }
    }

    /// Run the selected row (or row `index`, when clicked).
    pub fn accept_picker_row(&mut self, index: Option<usize>, tx: &mut Tx) {
        let Some(picker) = self.composer.picker.as_mut() else { return };
        if picker.skill_form.is_some() { return; }
        if picker.oauth_wait().is_some() { return; }
        if picker.connected() { return self.finish_connection(); }
        if let Some(index) = index { picker.selected = index; }
        let kind = picker.kind;
        if kind == Kind::Minister { return self.appoint_from_picker(); }
        if kind == Kind::Usage { self.open_usage(); return; }
        if kind.is_entry() {
            let text = picker.query.text.trim().to_owned();
            return self.submit_entry(kind, text);
        }
        let Some(row) = picker.selected_row().cloned() else { return };
        if picker.skills_page {
            self.open_managed_skill(&row.footer);
            return;
        }
        match kind {
            Kind::Slash => {
                let i = self.active;
                let consume = row.value != "/minister" || picker.typed_command;
                self.composer.picker = None;
                if row.value == "/goal" {
                    self.tabs[i].draft.replace_text("/goal ");
                    return;
                }
                if consume { self.tabs[i].draft.clear(); }
                let original = self.active_session();
                self.run_slash(&row.value, tx);
                // A picker can dismiss the keyboard and resize the transcript. Keep the
                // reader's place rather than re-centering on another part of the chat.
                if self.composer.picker.is_some() && let Some(id) = original.filter(|id| self.active_session().as_ref() == Some(id))
                    && let Some(session) = self.sessions.get_mut(&id)
                {
                    if session.following_bottom.get() {
                        tx.scroll_to_bottom_instant(format!("conversation:{id}"));
                    } else if let Some((row, _)) = session.anchor(0.0, std::time::Instant::now()) {
                        tx.keep_on_screen(row);
                    }
                }
            }
            Kind::Model => {
                if row.value == ADD_PROVIDER { return self.connect_from_model_card(); }
                // A thinking level: set it and stay, with the list showing the new choice.
                if let Some(level) = row.value.strip_prefix(catalog::THINK) {
                    self.set_thinking(level.to_owned());
                    let models = catalog::models(&self.composer.providers);
                    let selection = self.composer.selection.clone();
                    let rows = catalog::model_root(&models, &selection.model, &self.composer.recent_models, &selection.thinking);
                    if let Some(picker) = self.composer.picker.as_mut() { picker.replace(rows); }
                    return;
                }
                let on_providers = self.composer.picker.as_ref().is_some_and(|p| p.provider.is_none());
                if on_providers && !row.value.is_empty() && !row.value.contains('/') {
                    return self.open_provider_models(&row.value, &row.title);
                }
                if self.settings.is_some() {
                    self.write_setting("agent.model", serde_json::json!(row.value));
                    self.close_prompt_picker();
                } else { self.choose_model(row.value); }
            }
            Kind::ModelAccount => {
                let Some((model, tab, session)) = self.composer.pending_model.clone() else { return };
                if tab != self.active_tab().id || session != self.active_session() { return self.close_prompt_picker(); }
                if row.value == RETRY { return self.choose_model(model); }
                self.set_model_account(model, Some(row.value));
                self.close_prompt_picker();
            }
            Kind::Agent => { self.set_agent(row.value); self.close_prompt_picker(); }
            Kind::Thinking => { self.set_thinking(row.value); self.close_prompt_picker(); }
            Kind::Session => match row.value.strip_prefix(MORE) {
                // "Load more": the project's next five; the menu stays open and fills in.
                Some(directory) => { self.load_more_chats(directory); self.refresh_sessions_menu(); }
                None => { self.close_prompt_picker(); self.open_conversation(&row.value); }
            },
            Kind::Usage => { if row.value == "refresh" { self.open_usage(); } },
            Kind::Tasks | Kind::Goals | Kind::Context | Kind::Minister => {},
            Kind::Subagent => { self.close_prompt_picker(); self.view_session(&row.value); }
            Kind::Skill => {
                let inline = picker.mention.is_some();
                let range = if inline { super::super::composer_tokens::skill_query(&self.tabs[self.active].draft).map(|(r, _)| r) } else { None };
                self.close_prompt_picker();
                if !inline || range.is_some() { self.insert_skill_pill(&row.value, range); }
            }
            Kind::Mcp => self.open_mcp_actions(&row.value),
            Kind::McpActions => self.run_mcp_action(&row.value),
            Kind::Connect => self.choose_connect_provider(&row.value),
            Kind::AgentConnections => super::agent_connections::start_sign_in(self, &row.value),
            Kind::SubagentModels => self.load_subagent_models(&row.value),
            Kind::ConnectAccount => self.choose_account(&row.value),
            Kind::ConnectAccountActions => self.run_account_action(&row.value),
            Kind::ConnectAuth => self.choose_auth_method(&row.value),
            Kind::ConnectConfirm => self.confirm_disconnect(row.value == "confirm_disconnect"),
            Kind::ConnectSecret | Kind::ConnectLabel => {}
            Kind::Directory => {
                self.close_prompt_picker();
                self.change_session_directory(&row.value);
            }
        }
    }

    // -- /cd -----------------------------------------------------------------------------

    /// `/cd` with no path (`open_directory_picker`): the session directory, home, then the
    /// daemon's fuzzy directory search as the query changes.
    fn open_directory_picker(&mut self) {
        let picker = Picker::new(Kind::Directory, "Change directory", self.directory_rows(Vec::new()))
            .placeholder("Path or fuzzy directory");
        self.focus_picker(picker);
    }

    fn directory_rows(&self, hits: Vec<String>) -> Vec<Row> {
        let query = self.composer.picker.as_ref().filter(|p| p.kind == Kind::Directory)
            .map(|p| p.query.text.trim().to_owned()).unwrap_or_default();
        let mut rows = Vec::new();
        if query.is_empty() {
            rows.push(Row::new(self.display_cwd(), "Current session directory", "current", self.cwd.clone()).current(true));
            rows.push(Row::new("~/", "Home directory", "directory", "~"));
        } else {
            // A typed path is always offered as-is first, then the matches.
            rows.push(Row::new(query.clone(), "Go to this path", "path", query.clone()));
        }
        rows.extend(hits.into_iter().filter(|h| *h != query).map(|h| Row::new(h.clone(), "", "directory", h)));
        rows
    }

    /// The `/cd` query changed: ask the daemon for directories matching it.
    pub(crate) fn directory_query_changed(&mut self) {
        let Some(picker) = self.composer.picker.as_ref().filter(|p| p.kind == Kind::Directory) else { return };
        let query = picker.query.text.trim().to_owned();
        let rows = self.directory_rows(Vec::new());
        if let Some(picker) = self.composer.picker.as_mut() { picker.replace(rows); }
        if query.is_empty() { return; }
        // Composer searches use their own id range so the palette's replies never cross.
        self.composer.directory_request += 1;
        let req_id = (1u64 << 40) + self.composer.directory_request;
        let message = serde_json::json!({"SearchDirectories": {"req_id": req_id, "query": query, "cwd": ""}});
        if let Some(daemon) = &self.daemon { daemon.send_scoped(crate::daemon::Family::Search, message, &self.cwd); }
    }

    /// Directory hits for the `/cd` picker; false when they belong to someone else.
    pub(crate) fn apply_composer_directory_hits(&mut self, req_id: u64, hits: &[String]) -> bool {
        if req_id != (1u64 << 40) + self.composer.directory_request { return false; }
        if !self.composer.picker.as_ref().is_some_and(|p| p.kind == Kind::Directory) { return true; }
        let rows = self.directory_rows(hits.to_vec());
        if let Some(picker) = self.composer.picker.as_mut() { picker.replace(rows); }
        true
    }

    /// Point the conversation at `directory` (the daemon PATCHes the session and reports back).
    fn change_session_directory(&mut self, directory: &str) {
        let session = match &self.active_tab().kind { TabKind::Agent { session } => session.clone(), _ => None };
        match session {
            Some(session_id) => self.agent_send(Client::SlashCommand { session_id, text: format!("/cd {directory}") }),
            None => self.notice("Directory", "Open a conversation first"),
        }
    }

    /// Back out one screen (Esc on a nested screen, Backspace on an empty query).
    /// Escape (and Backspace on an empty query) step back one level where there is one:
    /// a modal card folds, a typed query clears, a connect step returns to the step before
    /// it, and the connect flow returns to the model card it was opened from.
    pub fn picker_back(&mut self) -> bool {
        let Some(picker) = self.composer.picker.as_mut() else { return false };
        let kind = picker.kind;
        // A menu opened out as a modal folds back first.
        if self.composer.card_modal && kind != Kind::Slash { self.composer.card_modal = false; return true; }
        if kind == Kind::Minister { return false; }
        if kind == Kind::Model {
            if !picker.query.text.is_empty() { picker.set_query(""); return true; }
            return false;
        }
        let connect_provider = self.composer.connect.as_ref().and_then(|flow| flow.provider.as_ref().map(|p| p.id.clone()));
        match kind {
            Kind::AgentConnections if picker.query.text.is_empty() => return self.return_to_subagent_models(),
            Kind::SubagentModels if picker.query.text.is_empty() => self.open_selection(Kind::Model),
            Kind::McpActions => self.open_mcp(),
            // Back out of choosing an account: the model waiting on it is dropped, so a late
            // reply cannot select it.
            Kind::ModelAccount => { self.composer.pending_model = None; self.open_selection(Kind::Model); }
            Kind::Connect if self.composer.connect_from_model => {
                self.composer.connect_from_model = false;
                self.composer.connect = None;
                self.open_selection(Kind::Model);
            }
            Kind::ConnectAccount => self.open_connect(),
            Kind::ConnectAccountActions | Kind::ConnectAuth | Kind::ConnectSecret | Kind::ConnectLabel | Kind::ConnectConfirm => match connect_provider {
                Some(provider) => self.choose_connect_provider(&provider),
                None => self.open_connect(),
            },
            _ => return false,
        }
        true
    }

    fn open_provider_models(&mut self, provider: &str, name: &str) {
        let catalog = catalog::models(&self.composer.providers);
        let rows = catalog::provider_models(&catalog, provider, &self.composer.selection.model);
        let mut picker = Picker::new(Kind::Model, name, rows).placeholder("Search models").select_value(&self.composer.selection.model);
        picker.provider = Some(provider.to_owned());
        picker.last_provider = Some(provider.to_owned());
        self.focus_picker(picker);
    }

    /// A picker key from its own query field.
    pub fn picker_key(&mut self, event: &KeyEvent, tx: &mut Tx) -> bool {
        if event.key == Key::Escape && self.active_tab().kind == TabKind::Skills
            && self.skills_page().is_some_and(|p| p.skill_form.is_none()) {
            self.close_tab(self.active);
            return true;
        }
        let Some(picker) = self.composer.picker.as_mut() else { return false };
        if event.key == Key::Tab && let Some(draft) = &mut picker.appointment {
            let to_description = picker.query.focused;
            picker.query.focused = !to_description;
            draft.description.focused = to_description;
            let field = if to_description { &mut draft.description } else { &mut picker.query };
            field.anchor = 0;
            field.focus = field.text.len();
            return true;
        }
        if picker.skill_form.is_some() {
            if event.key == Key::Escape { self.cancel_skill_form(); return true; }
            return false;
        }
        if matches!(picker.kind, Kind::Usage | Kind::Tasks | Kind::Goals | Kind::Context) {
            match event.key {
                Key::Enter if picker.kind == Kind::Usage => self.open_usage(),
                Key::Enter if picker.kind == Kind::Goals => self.open_goals(),
                Key::Escape => self.close_prompt_picker(),
                Key::Up | Key::Down => {
                    let delta = if event.key == Key::Down { 60.0 } else { -60.0 } * self.ty.scale();
                    picker.usage_scroll = (picker.usage_scroll + delta).clamp(0.0, picker.usage_max_scroll.get());
                    tx.animated();
                }
                _ => return crate::keys::shortcut(self, event, tx),
            }
            return true;
        }
        // The model card: Left and Right walk the providers while nothing is typed.
        if picker.kind == Kind::Model && picker.query.text.is_empty() && matches!(event.key, Key::Left | Key::Right) {
            self.step_model_provider(if event.key == Key::Right { 1 } else { -1 });
            return true;
        }
        let Some(picker) = self.composer.picker.as_mut() else { return false };
        match event.key {
            // Keys arrive through a text field (an instant commit): the slide must animate.
            Key::Up | Key::Down => {
                tx.animated();
                picker.step(if event.key == Key::Up { -1 } else { 1 });
                if picker.kind == Kind::Model && picker.activity.is_none() {
                    tx.scroll_into_view_in(picker.model_scroll_key(), format!("picker-row:{}", picker.selected));
                }
                self.sync_subagent_models();
            }
            Key::Escape => { if !self.picker_back() { self.close_prompt_picker(); } }
            Key::Backspace if picker.query.text.is_empty() => { if !self.picker_back() { return false; } }
            Key::Enter => self.accept_picker_row(None, tx),
            _ => return crate::keys::shortcut(self, event, tx),
        }
        true
    }

    // -- MCP -----------------------------------------------------------------------------

    pub(crate) fn open_mcp(&mut self) {
        let rows = catalog::mcp_servers(&self.composer.mcp_status);
        let mut picker = Picker::new(Kind::Mcp, "MCP servers", rows);
        picker.loading = true;
        self.composer.mcp_server = None;
        self.composer.mcp_authorizing = false;
        self.composer.mcp_refresh_requested = false;
        self.composer.mcp_oauth_check = None;
        self.focus_picker(picker);
        self.agent_send(Client::ShowMcp { directory: Some(self.cwd.clone()) });
    }

    fn open_mcp_actions(&mut self, value: &str) {
        let Ok(entry) = serde_json::from_str::<Value>(value) else { return };
        let name = entry["name"].as_str().unwrap_or("MCP").to_owned();
        self.composer.mcp_server = Some(name.clone());
        self.focus_picker(Picker::new(Kind::McpActions, format!("{name} actions"), catalog::mcp_actions(&entry)));
    }

    fn run_mcp_action(&mut self, value: &str) {
        if value == DONE { return self.close_prompt_picker(); }
        let Ok(action) = serde_json::from_str::<Value>(value) else { return };
        let name = action["name"].as_str().unwrap_or_default().to_owned();
        let directory = Some(self.cwd.clone());
        let (message, body) = match action["action"].as_str().unwrap_or_default() {
            "enable" => (Client::McpSetEnabled { name: name.clone(), enabled: true, directory }, "Enabling"),
            "disable" => (Client::McpSetEnabled { name: name.clone(), enabled: false, directory }, "Disabling"),
            "connect" => (Client::McpConnect { name: name.clone(), directory, redirect_uri: None }, "Connecting"),
            "disconnect" => (Client::McpDisconnect { name: name.clone(), directory }, "Disconnecting"),
            "authenticate" => (Client::McpOauthAuthorize { name: name.clone(), directory, redirect_uri: None }, "Preparing authorization for"),
            "logout" => (Client::McpRemoveAuth { name: name.clone(), directory }, "Logging out of"),
            _ => return,
        };
        self.composer.mcp_authorizing = matches!(action["action"].as_str(), Some("authenticate" | "connect"));
        self.composer.mcp_refresh_requested = false;
        self.composer.mcp_oauth_check = None;
        self.agent_send(message);
        if let Some(picker) = self.composer.picker.as_mut() {
            picker.activity = Some(Activity { body: format!("{body} {name}"), status: "Working".into(), busy: true, show_input: false, url: None });
        }
    }

    // -- /connect ------------------------------------------------------------------------

    pub(crate) fn open_connect(&mut self) {
        self.composer.connect = Some(ConnectFlow { waiting: true, ..ConnectFlow::default() });
        self.focus_picker(Picker::loading(Kind::Connect, if self.paired_chat_device() { "Host providers" } else { "Model providers" }).placeholder("Search model providers"));
        let request_id = Some(self.composer.request_id("connect"));
        self.agent_send(Client::ConnectListProviders { directory: Some(self.cwd.clone()), request_id });
    }

    fn connect_activity(&mut self, body: impl Into<String>, status: &str, busy: bool) {
        if let Some(picker) = self.composer.picker.as_mut() {
            picker.activity = Some(Activity { body: body.into(), status: status.into(), busy, show_input: false, url: None });
        }
    }

    fn choose_connect_provider(&mut self, value: &str) {
        let paired = self.paired_chat_device();
        match value {
            DONE => return self.close_prompt_picker(),
            RETRY => {
                let method = self.composer.connect.as_ref().and_then(|f| f.method.clone());
                if let Some(method) = method { return self.choose_auth_method(&method.index.to_string()); }
                return self.open_connect();
            }
            _ => {}
        }
        let Some(flow) = self.composer.connect.as_mut() else { return };
        let Some(provider) = flow.providers.iter().find(|p| p.id == value).cloned() else { return };
        if paired && !provider.connected {
            self.modal = Some(crate::ui::modal::Modal::notice("Provider not connected", "Connect this provider in Neoism on the host Mac."));
            return;
        }
        flow.provider = Some(provider.clone());
        flow.waiting = true;
        self.focus_picker(Picker::loading(Kind::ConnectAccount, "Choose an account"));
        self.agent_send(Client::ConnectListConnections { provider_id: provider.id });
    }

    fn choose_account(&mut self, value: &str) {
        if self.paired_chat_device() && value == ADD_ACCOUNT {
            self.modal = Some(crate::ui::modal::Modal::notice("Host account", "Add accounts in Neoism on the host Mac."));
            return;
        }
        let paired = self.paired_chat_device();
        let Some(flow) = self.composer.connect.as_mut() else { return };
        if value == ADD_ACCOUNT {
            flow.adding = true;
            flow.connection = None;
            return self.focus_picker(Picker::new(Kind::ConnectLabel, "Add account", Vec::new()).placeholder("Name your account here"));
        }
        let Some(account) = flow.connections.iter().find(|c| c.connection_id == value).cloned() else { return };
        flow.connection = Some(account.clone());
        if paired {
            self.focus_picker(Picker::new(Kind::ConnectAccountActions, "Host account", vec![Row::new("Select account", account.label, "use", "select")]));
            return;
        }
        let mut rows = vec![Row::new("Select account", account.label.clone(), "use", "select"), Row::new("Rename", account.label.clone(), "edit label", "rename")];
        if !account.is_default { rows.push(Row::new("Make default", account.label.clone(), "default", "default")); }
        rows.push(Row::new("Disconnect", account.label.clone(), "remove", "disconnect"));
        self.focus_picker(Picker::new(Kind::ConnectAccountActions, "Account actions", rows));
    }

    pub(super) fn make_default_account(&mut self, id: &str) {
        if self.paired_chat_device() { return; }
        let Some(flow) = self.composer.connect.as_mut().filter(|f| !f.waiting) else { return };
        let Some(account) = flow.connections.iter().find(|c| c.connection_id == id && !c.is_default) else { return };
        flow.connection = Some(account.clone());
        flow.adding = false;
        self.run_account_action("default");
    }

    fn run_account_action(&mut self, action: &str) {
        let Some(flow) = self.composer.connect.as_mut() else { return };
        let (Some(provider), Some(account)) = (flow.provider.clone(), flow.connection.clone()) else { return };
        match action {
            "select" => {
                self.composer.account_choices.insert(provider.id.clone(), account.connection_id.clone());
                let model = self.composer.selection.model.clone();
                if model.starts_with(&format!("{}/", provider.id)) {
                    self.set_model_account(model, Some(account.connection_id.clone()));
                }
                self.close_prompt_picker();
                self.notice("Account", format!("Using {}.", account.label));
            }
            "rename" => {
                flow.adding = false;
                let mut picker = Picker::new(Kind::ConnectLabel, "Rename account", Vec::new()).placeholder(account.label.clone());
                picker.query.replace_text(&account.label);
                self.focus_picker(picker);
            }
            "default" => {
                flow.waiting = true;
                self.agent_send(Client::ConnectSetDefault { provider_id: provider.id, connection_id: account.connection_id });
                self.connect_activity("Updating the default account", "Updating account", true);
            }
            "disconnect" => {
                let rows = vec![Row::new("Disconnect", account.label.clone(), "cannot be undone", "confirm_disconnect"), Row::new("Cancel", "", "keep account", "cancel")];
                let mut picker = Picker::new(Kind::ConnectConfirm, "Disconnect account?", rows);
                picker.step(1);
                self.focus_picker(picker);
            }
            _ => {}
        }
    }

    fn confirm_disconnect(&mut self, confirm: bool) {
        let Some(flow) = self.composer.connect.as_mut() else { return };
        let (Some(provider), Some(account)) = (flow.provider.clone(), flow.connection.clone()) else { return };
        if !confirm { return self.close_prompt_picker(); }
        flow.waiting = true;
        self.agent_send(Client::ConnectDisconnect { provider_id: provider.id, connection_id: Some(account.connection_id) });
        self.connect_activity("Disconnecting the account", "Updating account", true);
    }

    fn open_auth_methods(&mut self) {
        let Some(flow) = self.composer.connect.as_ref() else { return };
        let Some(provider) = flow.provider.clone() else { return };
        let methods = flow.methods.get(&provider.id).cloned().unwrap_or_default();
        if methods.is_empty() {
            self.close_prompt_picker();
            return self.notice("Connect", format!("{} exposes no auth methods", provider.name));
        }
        let mut provider = provider;
        provider.connected &= !flow.adding;
        let title = format!("{} \u{2014} select auth method", provider.name);
        self.focus_picker(Picker::new(Kind::ConnectAuth, title, catalog::connect_methods(&provider, &methods)));
    }

    fn choose_auth_method(&mut self, value: &str) {
        let Some(flow) = self.composer.connect.as_mut() else { return };
        let Some(provider) = flow.provider.clone() else { return };
        if value == DISCONNECT_PROVIDER {
            flow.waiting = true;
            let connection_id = flow.connection.as_ref().map(|c| c.connection_id.clone());
            self.agent_send(Client::ConnectDisconnect { provider_id: provider.id, connection_id });
            return self.connect_activity("Disconnecting the provider", "Updating account", true);
        }
        let Ok(index) = value.parse::<usize>() else { return };
        let methods = flow.methods.get(&provider.id).cloned().unwrap_or_default();
        let Some(mut method) = methods.iter().find(|m| m.index == index).cloned() else { return };
        // xAI's browser OAuth runs its headless variant. OpenAI's does not: device codes only work
        // for accounts that enabled them in ChatGPT security settings, so the browser method must
        // stay a real browser sign-in and the device-code method an explicit choice.
        let wants_headless = provider.id == "xai" && !method.api && !method.label.contains("Headless");
        if wants_headless {
            if let Some(headless) = methods.iter().find(|m| m.label.to_lowercase().contains("headless")) { method = headless.clone(); }
        }
        flow.method = Some(method.clone());
        let (label, connection_id) = (flow.label.clone(), flow.connection.as_ref().map(|c| c.connection_id.clone()));
        if method.api { return self.open_secret_entry(true); }
        flow.waiting = true;
        self.agent_send(Client::ConnectOauthAuthorize { provider_id: provider.id, method_index: method.index, label, connection_id });
        self.connect_activity(format!("Preparing sign-in to {}", provider.name), "Preparing authorization", true);
    }

    fn open_secret_entry(&mut self, api: bool) {
        let (title, placeholder) = if api { ("Manually enter API Key", "API key") } else { ("Paste OAuth token", "OAuth token") };
        self.focus_picker(Picker::new(Kind::ConnectSecret, title, Vec::new()).placeholder(placeholder));
    }

    fn submit_entry(&mut self, kind: Kind, text: String) {
        let Some(flow) = self.composer.connect.as_mut() else { return };
        let Some(provider) = flow.provider.clone() else { return };
        if kind == Kind::ConnectLabel {
            if text.is_empty() { return; }
            if flow.adding {
                flow.label = Some(text);
                return self.open_auth_methods();
            }
            let Some(account) = flow.connection.clone() else { return };
            flow.waiting = true;
            self.agent_send(Client::ConnectRename { provider_id: provider.id, connection_id: account.connection_id, label: text });
            return self.connect_activity("Renaming the account", "Updating account", true);
        }
        if text.is_empty() { return; }
        let Some(method) = flow.method.clone() else { return };
        flow.waiting = true;
        let (label, connection_id, attempt_id) = (flow.label.clone(), flow.connection.as_ref().map(|c| c.connection_id.clone()), flow.attempt_id.clone());
        if method.api {
            self.agent_send(Client::ConnectStoreApiKey { provider_id: provider.id, key: text, label, connection_id });
            self.connect_activity(format!("Saving the connection to {}", provider.name), "Connecting", true);
        } else {
            self.agent_send(Client::ConnectOauthCallback { provider_id: provider.id, method_index: method.index, code: Some(text), attempt_id });
            self.connect_activity(format!("Finishing sign-in to {}", provider.name), "Connecting", true);
        }
    }

    fn connect_finished(&mut self, provider_id: &str, ok: Result<(), String>) {
        let Some(flow) = self.composer.connect.as_mut() else { return };
        if !flow.waiting || flow.provider.as_ref().is_none_or(|p| p.id != provider_id) { return; }
        let name = flow.provider.as_ref().filter(|p| p.id == provider_id).map(|p| p.name.clone()).unwrap_or_else(|| provider_id.to_owned());
        flow.waiting = false;
        match ok {
            Ok(()) => {
                let authenticating = flow.method.is_some();
                let rows = vec![Row::new("Done", "", "", DONE)];
                self.focus_picker(Picker::new(Kind::Connect, "Provider connection", rows));
                let (body, status) = if authenticating { (format!("{name} connected."), "Connected") } else { (format!("{name} account updated."), "Updated") };
                self.connect_activity(body.clone(), status, false);
                self.notice(status, body);
                let request_id = self.composer.request_id("models");
                self.agent_send(Client::ListModelCatalog { request_id, directory: Some(self.cwd.clone()) });
            }
            Err(error) => {
                let api = flow.method.as_ref().map(|m| m.api);
                if api == Some(true) {
                    self.open_secret_entry(true);
                } else {
                    let first = if api.is_some() { Row::new("Retry authorization", "", "", RETRY) } else { Row::new("Back to accounts", "", "", RETRY) };
                    self.focus_picker(Picker::new(Kind::Connect, "Provider connection", vec![first, Row::new("Cancel", "", "", DONE)]));
                }
                self.connect_activity(error.clone(), "Connection failed", false);
                self.notice(&name, error);
            }
        }
    }

    // -- daemon replies ------------------------------------------------------------------

    /// Fold catalogs, selection state and connect/MCP replies in. True when the message was
    /// only for the slash system.
    pub(crate) fn apply_slash_event(&mut self, message: &Server) -> bool {
        if self.apply_subagent_model_event(message) { return true; }
        match message {
            Server::ProviderCatalog { providers, catalog_status, .. } => {
                self.composer.catalog_received = true;
                self.composer.catalog_ready = catalog_status.as_ref().and_then(|s| s["state"].as_str()).is_none_or(|s| s == "ready");
                // A catalog still being built (or a server that could not be reached) is asked
                // for again after the wait it names, a bounded number of times.
                let tries = self.composer.catalog_retry.map_or(0, |(_, tries)| tries);
                let retrying = !self.composer.catalog_ready && tries < CATALOG_TRIES;
                self.composer.catalog_retry = retrying.then(|| {
                    let wait = catalog_status.as_ref().and_then(|s| s["retryAfterMs"].as_u64()).unwrap_or(1000).clamp(250, 5000);
                    (std::time::Instant::now() + std::time::Duration::from_millis(wait), tries + 1)
                });
                // A not-ready reply never throws away models already known.
                if !self.composer.catalog_ready && providers.is_empty() && !self.composer.providers.is_empty() { return true; }
                self.composer.providers = providers.clone();
                if let Some(picker) = self.composer.picker.as_ref().filter(|p| p.kind == Kind::Model) {
                    let catalog = catalog::models(providers);
                    let selection = &self.composer.selection;
                    let rows = match picker.provider.clone() {
                        Some(provider) => self.model_rows(&catalog, &provider),
                        None => catalog::model_root(&catalog, &selection.model, &self.composer.recent_models, &selection.thinking),
                    };
                    let picker = self.composer.picker.as_mut().unwrap();
                    picker.replace(rows);
                    picker.set_search(Some(mark_current(&catalog, &selection.model)));
                    picker.activity = None;
                    // Not ready yet: it is asked for again by itself (`catalog_tick`); the card
                    // shows what there is, or keeps loading. Only a catalog that stays
                    // unavailable after every try says so.
                    picker.loading = !self.composer.catalog_ready && providers.is_empty() && retrying;
                    if !self.composer.catalog_ready && providers.is_empty() && !retrying {
                        picker.activity = Some(Activity { status: "Model catalog unavailable".into(), body: "The agent server could not list models. Open the picker again to retry. Your draft is preserved.".into(), busy: false, show_input: false, url: None });
                    }
                }
                if self.composer.picker.as_ref().is_some_and(|p| p.kind == Kind::Model && p.provider.is_none())
                    && let Some(provider) = self.default_model_provider() { self.select_model_provider(&provider); }
                true
            }
            Server::AgentCatalog { agents } => {
                self.composer.agents = agents.clone();
                if let Some(picker) = self.composer.picker.as_mut().filter(|p| p.kind == Kind::Agent) {
                    picker.replace(catalog::agents(agents, &self.composer.selection.agent));
                }
                true
            }
            Server::SkillCatalog { skills } => {
                for picker in self.composer.picker.iter_mut().filter(|p| p.kind == Kind::Skill)
                    .chain(self.chat_navigation.skills.as_deref_mut().filter(|p| p.loading)) {
                    picker.replace(skills.iter().map(|s| {
                        let footer = if picker.skills_page { s.path.as_deref().unwrap_or_default() } else { "skill" };
                        Row::new(s.name.clone(), s.description.clone(), footer, s.name.clone())
                    }).collect());
                }
                true
            }
            Server::ConfigDefaults { agent, model, thinking, input_help_visible, .. } => {
                let s = &mut self.composer.defaults;
                if let Some(agent) = agent { s.agent = agent.clone(); }
                if let Some(model) = model.as_ref().filter(|_| s.model.is_empty()) { s.model = model.clone(); }
                if let Some(thinking) = thinking { s.thinking = thinking.clone(); }
                if let Some(visible) = input_help_visible { self.composer.hints_hidden = !visible; }
                if self.active_session().is_none() && self.tabs.get(self.active).is_some_and(|t| t.selection.is_none()) {
                    self.composer.selection = self.composer.defaults.clone();
                    self.sync_chips();
                } else if self.is_neo() {
                    self.sync_chips();
                }
                true
            }
            Server::ProviderState { session_id, model, provider_id, connection_id, agent, thinking, authoritative, .. } => {
                let personal = self.workspace_neo_target(session_id).is_some();
                let neo = self.is_neo_session(session_id) || agent.as_deref() == Some("neo");
                let session = self.sessions.entry(session_id.clone()).or_default();
                let s = session.selection.get_or_insert_with(Default::default);
                let pinned = personal && session.personal_model_chosen;
                if !pinned && let Some(model) = model {
                    let provider = provider_id.clone().unwrap_or_default();
                    s.model = if provider.is_empty() || model.starts_with(&format!("{provider}/")) { model.clone() } else { format!("{provider}/{model}") };
                } else if personal && !pinned && *authoritative { s.model.clear(); }
                if neo { s.agent = "neo".into(); } else if let Some(agent) = agent { s.agent = agent.clone(); }
                if !pinned && (connection_id.is_some() || *authoritative) { s.connection_id = connection_id.clone(); }
                if !pinned && !(personal && session.neo_effort_chosen) {
                    if let Some(thinking) = thinking { s.thinking = thinking.clone(); } else if *authoritative && !session.neo_effort_chosen { s.thinking.clear(); }
                }
                let selection = s.clone();
                if neo { self.hide_neo_session(session_id); }
                if self.active_session().as_deref() == Some(session_id.as_str()) {
                    self.composer.selection = selection;
                    self.sync_chips();
                }
                false
            }
            Server::McpCatalog { status, directory } => {
                if directory.as_ref().is_some_and(|dir| dir != &self.cwd) { return false; }
                if let Some(servers) = status.as_object() { for entry in servers.values() { self.mcp_icons.prepare(entry); } }
                self.composer.mcp_status = status.clone();
                self.refresh_mcp_activity(directory.as_deref());
                if let Some(picker) = self.composer.picker.as_mut().filter(|p| p.kind == Kind::Mcp) {
                    picker.replace(catalog::mcp_servers(status));
                    picker.activity = None;
                }
                true
            }
            Server::McpChanged { name } => {
                if self.composer.mcp_authorizing {
                    if name.is_empty() || self.current_mcp_picker(Some(name)) {
                        self.composer.mcp_refresh_requested = true;
                        self.agent_send(Client::ShowMcp { directory: Some(self.cwd.clone()) });
                    }
                } else if self.current_mcp_picker(None) { self.open_mcp(); }
                true
            }
            Server::McpOauthUrl { name, url } => {
                if !self.current_mcp_picker(Some(name)) || !self.composer.picker.as_ref().is_some_and(|p| p.activity.as_ref().is_some_and(|a| a.busy)) { return true; }
                self.composer.mcp_authorizing = true;
                self.composer.mcp_refresh_requested = false;
                self.begin_mcp_oauth_check(name);
                if let Err(error) = self.prepare_mcp_callback(name, url) {
                    return self.apply_slash_event(&Server::McpFailed { name: Some(name.clone()), error: format!("Cannot receive browser approval on this device: {error}") });
                }
                open_in_browser(url);
                if let Some(picker) = self.composer.picker.as_mut() {
                    picker.activity = Some(Activity { body: String::new(), status: "Waiting for browser approval".into(), busy: true, show_input: false, url: Some(url.clone()) });
                }
                true
            }
            Server::McpFailed { name, error } => {
                if !self.current_mcp_picker(name.as_deref()) { return true; }
                // A read-only catalog check can fail while browser authorization is still pending.
                if name.is_none() && self.composer.mcp_oauth_check.is_some() { return true; }
                self.composer.mcp_authorizing = false;
                self.composer.mcp_refresh_requested = false;
                self.composer.mcp_oauth_check = None;
                if let Some(picker) = self.composer.picker.as_mut() {
                    picker.activity = Some(Activity { body: error.clone(), status: format!("{} failed", name.as_deref().unwrap_or("MCP")), busy: false, show_input: false, url: None });
                    picker.loading = false;
                }
                true
            }
            Server::ConnectProviderCatalog { providers, auth, .. } => {
                let Some(flow) = self.composer.connect.as_mut() else { return true };
                let (list, methods) = catalog::parse_connect(providers, auth);
                flow.providers = list;
                flow.methods = methods;
                flow.waiting = false;
                if let Some(picker) = self.composer.picker.as_mut().filter(|p| p.kind == Kind::Connect) {
                    picker.replace(catalog::connect_providers(&flow.providers));
                }
                true
            }
            Server::ConnectProviderCatalogFailed { error, .. } => {
                if let Some(picker) = self.composer.picker.as_mut().filter(|p| p.kind == Kind::Connect) {
                    picker.replace(vec![Row::new("Retry", "", "", RETRY), Row::new("Cancel", "", "", DONE)]);
                }
                self.connect_activity(error.clone(), "Catalog unavailable", false);
                true
            }
            Server::ConnectConnections { provider, connections } => {
                if self.composer.picker.as_ref().is_some_and(|p| p.kind == Kind::ModelAccount && p.loading) {
                    let Some((model, tab, session)) = self.composer.pending_model.clone() else { return true };
                    if tab != self.active_tab().id || session != self.active_session() { self.close_prompt_picker(); return true; }
                    if model.split_once('/').map(|(p, _)| p) != Some(provider.as_str()) { return true; }
                    if connections.len() <= 1 {
                        self.set_model_account(model, connections.first().map(|c| c.connection_id.clone()));
                        self.close_prompt_picker();
                    } else {
                        let current = self.composer.selection.model.starts_with(&format!("{provider}/"))
                            .then_some(self.composer.selection.connection_id.as_ref()).flatten()
                            .or_else(|| self.composer.account_choices.get(provider))
                            .filter(|id| connections.iter().any(|c| &c.connection_id == *id))
                            .cloned().or_else(|| connections.iter().find(|c| c.is_default).map(|c| c.connection_id.clone()));
                        let mut rows = vec![Row::header(model)];
                        rows.extend(connections.iter().map(|c| Row::new(c.label.clone(), c.auth_type.clone(), if c.is_default { "default" } else { "account" }, c.connection_id.clone())
                            .current(current.as_ref() == Some(&c.connection_id))));
                        self.focus_picker(Picker::new(Kind::ModelAccount, "Choose an account", rows).select_value(current.as_deref().unwrap_or_default()));
                    }
                    return true;
                }
                let Some(flow) = self.composer.connect.as_mut() else { return true };
                if flow.provider.as_ref().map(|p| p.id.as_str()) != Some(provider.as_str()) { return true; }
                flow.connections = connections.clone();
                flow.waiting = false;
                let name = flow.provider.as_ref().map(|p| p.name.clone()).unwrap_or_default();
                self.focus_picker(Picker::new(Kind::ConnectAccount, name, catalog::connect_accounts(connections)));
                true
            }
            Server::ConnectOauthUrl { url, auto, instructions, attempt_id } => {
                let Some(flow) = self.composer.connect.as_mut() else { return true };
                flow.attempt_id = attempt_id.clone();
                let (Some(provider), Some(method)) = (flow.provider.clone(), flow.method.clone()) else { return true };
                open_in_browser(url);
                if *auto {
                    // The daemon waits for the browser redirect; Neoism connects on its own.
                    self.agent_send(Client::ConnectOauthCallback { provider_id: provider.id, method_index: method.index, code: None, attempt_id: attempt_id.clone() });
                    if let Some(picker) = self.composer.picker.as_mut() {
                        picker.activity = Some(Activity { body: instructions.trim().into(), status: "Waiting for browser sign-in".into(), busy: true, show_input: false, url: Some(url.clone()) });
                    }
                } else {
                    self.open_secret_entry(false);
                    let body = if instructions.trim().is_empty() { "Authorize in your browser, then paste the token below.".to_owned() } else { instructions.clone() };
                    if let Some(picker) = self.composer.picker.as_mut() {
                        picker.activity = Some(Activity { body, status: "Awaiting token".into(), busy: false, show_input: true, url: Some(url.clone()) });
                    }
                }
                true
            }
            Server::ConnectFinished { provider, .. } => {
                // A rename / default change returns to the account list; sign-ins finish.
                let back_to_accounts = self.composer.connect.as_ref().is_some_and(|f| f.method.is_none() && !f.adding && f.connection.is_some())
                    && self.composer.picker.as_ref().is_some_and(|p| p.activity.as_ref().is_some_and(|a| a.status == "Updating account"));
                if back_to_accounts {
                    if let Some(flow) = self.composer.connect.as_mut() { flow.waiting = true; }
                    self.agent_send(Client::ConnectListConnections { provider_id: provider.clone() });
                } else {
                    self.connect_finished(provider, Ok(()));
                }
                true
            }
            Server::ConnectFailed { provider, error } => {
                if self.composer.picker.as_ref().is_some_and(|p| p.kind == Kind::ModelAccount)
                    && self.composer.pending_model.as_ref().is_some_and(|(m, _, _)| m.split_once('/').is_some_and(|(p, _)| p == provider)) {
                    let mut picker = Picker::new(Kind::ModelAccount, "Choose an account", vec![Row::new("Retry", "", "", RETRY)]);
                    picker.activity = Some(Activity { body: error.clone(), status: "Accounts unavailable".into(), busy: false, show_input: false, url: None });
                    self.focus_picker(picker);
                } else { self.connect_finished(provider, Err(error.clone())); }
                true
            }
            Server::Notice { session_id, title, body, .. } => {
                if self.active_session().as_deref() == Some(session_id.as_str()) { self.notice(title, body.clone()); }
                true
            }
            Server::CommandOutput { title, body, .. } => { self.notice(title, body.clone()); true }
            _ => false,
        }
    }

    // -- skits ---------------------------------------------------------------------------

    fn play_effect(&mut self, effect: Effect) {
        self.composer.effect = Some(Running::new(effect, self.active_session()));
    }

    /// Advance a playing skit: send its follow-up prompt when due, end it when done.
    /// Returns whether it still needs frames.
    pub fn tick_effect(&mut self) -> bool {
        let Some(running) = self.composer.effect.as_mut() else { return false };
        let elapsed = running.elapsed();
        if !running.prompted && elapsed >= effects::prompt_at(running.effect) {
            running.prompted = true;
            let (session, text) = (running.session.clone(), effects::followup_prompt(running.effect).to_owned());
            match session {
                Some(session_id) => self.submit_prompt(&session_id, text),
                None => { let i = self.active; self.create_thread(i, text); }
            }
        }
        let done = self.composer.effect.as_ref().is_some_and(|r| r.elapsed() > effects::total_seconds(r.effect));
        if done { self.composer.effect = None; }
        !done
    }
}

/// Open a sign-in page in the default browser, as GPUiX's `openExternal` does.
pub(crate) fn open_in_browser(url: &str) {
    if url.starts_with("http://") || url.starts_with("https://") || url.starts_with("mailto:") {
        let _ = crate::cli::open_external(url);
    }
}

#[cfg(test)]
mod selection_tests {
    use super::*;

    #[test]
    fn neo_agent_mode_cannot_be_changed_by_a_picker_or_command() {
        let mut app = App::new();
        app.load_fixture("neo-mode", "Neo", "[]");
        app.sessions.get_mut("neo-mode").unwrap().selection = Some(Default::default());
        app.sessions.get_mut("neo-mode").unwrap().selection.as_mut().unwrap().agent = "neo".into();
        app.composer.selection.agent = "neo".into();
        app.agent_sent.borrow_mut().clear();
        app.set_agent("plan".into());
        app.open_selection(Kind::Agent);
        assert_eq!(app.composer.selection.agent, "neo");
        assert!(app.composer.picker.is_none());
        assert!(app.agent_sent.borrow().is_empty());
    }
    fn accounts(count: usize) -> Server {
        Server::ConnectConnections { provider: "local".into(), connections: (0..count).map(|i| neoism_protocol::agent::ProviderConnectionInfo {
            provider_id: "local".into(), connection_id: format!("account-{i}"), label: format!("Account {i}"), auth_type: "oauth".into(), is_default: i == 0,
        }).collect() }
    }

    #[test]
    fn model_accounts_prompt_before_applying_and_follow_new_conversations() {
        let mut app = onboarding_app();
        onboarding_catalog(&mut app, "ready", &["one"]);
        app.run_slash("/model local/one", &mut Tx::default());
        assert!(app.composer.selection.model.is_empty());
        app.apply_slash_event(&accounts(2));
        let picker = app.composer.picker.as_ref().unwrap();
        assert_eq!(picker.kind, Kind::ModelAccount);
        assert_eq!(picker.selected_row().unwrap().value, "account-0");
        let index = picker.rows().iter().position(|r| r.value == "account-1").unwrap();
        app.accept_picker_row(Some(index), &mut Tx::default());
        assert_eq!(app.composer.selection.connection_id.as_deref(), Some("account-1"));
        assert!(app.composer.picker.is_none());
        app.tabs[app.active].draft.replace_text("Hello");
        app.submit();
        app.apply_agent(serde_json::from_value(serde_json::json!({"ThreadCreated":{"session_id":"account-chat"}})).unwrap());
        let sent: Vec<Client> = app.agent_sent.borrow().iter().map(|s| serde_json::from_str(s).unwrap()).collect();
        assert!(sent.iter().any(|m| matches!(m, Client::CreateThread { connection_id: Some(id), .. } if id == "account-1")));
        assert!(sent.iter().any(|m| matches!(m, Client::SubmitPrompt { connection_id: Some(id), .. } if id == "account-1")));
        assert!(!sent.iter().any(|m| matches!(m, Client::ConnectSetDefault { .. })));
        app.choose_model("local/one".into());
        app.apply_slash_event(&accounts(2));
        assert_eq!(app.composer.picker.as_ref().unwrap().selected_row().unwrap().value, "account-1");
    }

    #[test]
    fn model_accounts_zero_or_one_apply_directly_and_switch_existing_conversation() {
        for count in [0, 1] {
            let mut app = onboarding_app();
            app.load_fixture("existing-account", "Existing", "[]");
            app.choose_model("local/one".into());
            app.apply_slash_event(&accounts(count));
            let expected = (count == 1).then(|| "account-0".to_owned());
            assert_eq!(app.composer.selection.model, "local/one");
            assert_eq!(app.composer.selection.connection_id, expected);
            assert!(app.composer.picker.is_none());
            assert!(app.agent_sent.borrow().iter().map(|s| serde_json::from_str::<Client>(s).unwrap())
                .any(|m| matches!(m, Client::SetModel { connection_id, .. } if connection_id == expected)));
        }
    }

    #[test]
    fn model_accounts_cancel_and_late_replies_do_not_change_selection() {
        let mut app = onboarding_app();
        app.set_model_account("other/old".into(), Some("old-account".into()));
        let before = app.composer.selection.clone();
        app.choose_model("local/one".into());
        app.picker_key(&KeyEvent { key: Key::Escape, mods: Default::default() }, &mut Tx::default());
        app.apply_slash_event(&accounts(2));
        assert_eq!(app.composer.selection, before);
        // Escape steps back to the model card; the late reply opens no account picker.
        assert_eq!(app.composer.picker.as_ref().map(|p| p.kind), Some(Kind::Model));
        app.close_prompt_picker();
        app.choose_model("local/one".into());
        app.open_tab(TabKind::Agent { session: None });
        let other = app.composer.selection.clone();
        app.apply_slash_event(&accounts(1));
        assert_eq!(app.composer.selection, other);
        assert!(app.composer.picker.is_none());
    }

    #[test]
    fn model_accounts_failure_can_retry_without_losing_the_model() {
        let mut app = onboarding_app();
        app.choose_model("local/one".into());
        app.apply_slash_event(&Server::ConnectFailed { provider: "local".into(), error: "Offline".into() });
        assert!(!app.composer.picker.as_ref().unwrap().loading);
        app.accept_picker_row(None, &mut Tx::default());
        assert!(app.composer.picker.as_ref().unwrap().loading);
        app.apply_slash_event(&accounts(1));
        assert_eq!(app.composer.selection.model, "local/one");
        assert_eq!(app.composer.selection.connection_id.as_deref(), Some("account-0"));
    }

    #[test]
    fn connect_account_selection_applies_and_server_state_restores_it() {
        let mut app = onboarding_app();
        app.load_fixture("existing-account", "Existing", "[]");
        app.set_model("local/one".into());
        app.open_connect();
        app.apply_slash_event(&Server::ConnectProviderCatalog { providers: serde_json::json!({"all":[{"id":"local","name":"Local"}]}), auth: serde_json::json!({}), request_id: None });
        app.choose_connect_provider("local");
        app.apply_slash_event(&accounts(2));
        app.choose_account("account-1");
        app.run_account_action("select");
        assert_eq!(app.composer.selection.connection_id.as_deref(), Some("account-1"));
        let mut state = provider("existing-account", "local", "one", None);
        if let Server::ProviderState { connection_id, .. } = &mut state { *connection_id = Some("account-0".into()); }
        app.apply_slash_event(&state);
        assert_eq!(app.composer.selection.connection_id.as_deref(), Some("account-0"));
        app.apply_slash_event(&provider("existing-account", "local", "one", None));
        assert!(app.composer.selection.connection_id.is_none(), "authoritative state clears a removed account");
    }

    #[test]
    fn goal_picker_replaces_the_slash_and_leaves_room_for_the_description() {
        let mut app = App::new();
        app.open_tab(TabKind::Agent { session: None });
        app.tabs[app.active].draft.replace_text("/goal");
        app.composer_changed();
        let index = app.composer.picker.as_ref().unwrap().rows().iter().position(|row| row.value == "/goal").unwrap();
        app.accept_picker_row(Some(index), &mut Tx::default());
        assert_eq!(app.active_tab().draft.text, "/goal ");
        assert!(app.composer.picker.is_none());
        assert!(app.active_tab().pending_prompt.is_none());
    }

    #[test]
    fn goal_on_a_new_tab_creates_a_conversation_without_losing_the_command() {
        let mut app = onboarding_app();
        app.composer.selection.model = "local/one".into();
        app.tabs[app.active].draft.replace_text("/goal ship it");
        assert!(app.submit_command(&mut Tx::default()));
        assert_eq!(app.active_tab().pending_prompt.as_deref(), Some("/goal ship it"));
        assert!(app.agent_sent.borrow().iter().any(|message| message.contains("CreateThread")));
        app.apply_agent(serde_json::from_value(serde_json::json!({"ThreadCreated":{"session_id":"new-goal"}})).unwrap());
        let sent = app.agent_sent.borrow();
        assert!(sent.iter().any(|message| message.contains("SubmitPrompt") && message.contains("/goal ship it")));
        assert!(!sent.iter().any(|message| message.contains("SlashCommand")));
    }

    fn onboarding_app() -> App {
        let mut app = App::new();
        app.connection = crate::app::Connection::Connected;
        app.workspace_ready = true;
        app.composer = super::super::Composer::new(None, None);
        app.open_tab(TabKind::Agent { session: None });
        app.agent_sent.borrow_mut().clear();
        app
    }
    fn onboarding_catalog(app: &mut App, state: &str, models: &[&str]) {
        let providers = if models.is_empty() { vec![] } else { vec![neoism_protocol::agent::ProviderInfo {
            id: "local".into(), name: "Local".into(), models: models.iter().map(|id| neoism_protocol::agent::ModelInfo { id: (*id).into(), name: (*id).into(), context_limit: None }).collect(),
        }] };
        app.apply_slash_event(&Server::ProviderCatalog { providers, catalog_status: Some(serde_json::json!({"state":state})), request_id: None });
    }
    #[test]
    fn onboarding_send_preserves_draft_attachments_and_never_queues_a_turn() {
        let mut app = onboarding_app();
        onboarding_catalog(&mut app, "ready", &[]);
        let tab = app.active_tab().id;
        app.tabs[app.active].draft.replace_text("Explain [file1]");
        app.tabs[app.active].pastes.insert("paste".into(), "saved paste".into());
        app.attach.pending.insert(tab, vec![crate::agent::attach::Attached { token: "[file1]".into(), name: "a.txt".into(), mime: "text/plain".into(), bytes: std::sync::Arc::from(&b"abc"[..]) }]);
        let sessions = app.sessions.len();
        app.submit();
        assert_eq!(app.composer.picker.as_ref().unwrap().kind, Kind::Connect);
        assert_eq!(app.active_tab().draft.text, "Explain [file1]");
        assert_eq!(app.active_tab().pastes.len(), 1);
        assert_eq!(app.attach.pending[&tab][0].bytes.as_ref(), b"abc");
        assert!(app.active_tab().pending_prompt.is_none());
        assert_eq!(app.sessions.len(), sessions);
        assert!(!app.agent_sent.borrow().iter().any(|m| m.contains("CreateThread") || m.contains("SubmitPrompt")));
        onboarding_catalog(&mut app, "ready", &["one"]);
        app.set_model("local/one".into());
        assert!(app.active_tab().pending_prompt.is_none(), "login/model selection never auto-sends");
        app.close_prompt_picker();
        app.submit();
        assert_eq!(app.active_tab().pending_prompt.as_deref(), Some("Explain [file1]"));
        assert_eq!(app.agent_sent.borrow().iter().filter(|m| m.contains("CreateThread")).count(), 1, "only a fresh user Send starts the conversation");
    }
    #[test]
    fn onboarding_catalog_uncertainty_does_not_reject_restored_models() {
        let mut app = onboarding_app();
        for state in ["loading", "retryable-error"] {
            onboarding_catalog(&mut app, state, &[]);
            app.composer.selection.model = "custom/restored".into();
            assert!(!app.gate_agent_send());
            app.composer.selection.model.clear();
            assert!(app.gate_agent_send());
            assert_eq!(app.composer.picker.as_ref().unwrap().kind, Kind::Model);
        }
        onboarding_catalog(&mut app, "ready", &["one"]);
        assert!(app.composer.picker.as_ref().unwrap().activity.is_none(), "ready data clears a previous catalog warning");
        app.composer.selection.model = "disconnected/old".into();
        assert!(app.gate_agent_send());
        assert_eq!(app.composer.picker.as_ref().unwrap().kind, Kind::Model);
        app.composer.selection.model = "local/one".into();
        assert!(!app.gate_agent_send(), "local models need no OAuth account");
    }
    #[test]
    fn reloaded_default_applies_to_new_tabs_and_survives_picker_refresh() {
        let mut app = onboarding_app();
        onboarding_catalog(&mut app, "ready", &["one", "two"]);
        app.set_model("local/one".into());
        app.apply_config_reply(0, &serde_json::json!({"Config":{"value":{"agent":{"model":"local/two"}}}}));
        assert_eq!(app.composer.selection.model, "local/one");
        app.open_tab(TabKind::Agent { session: None });
        assert_eq!(app.composer.selection.model, "local/two");
        app.composer.favorite_models = Some(vec!["local/one".into()]);
        app.open_selection(Kind::Model);
        onboarding_catalog(&mut app, "ready", &["one", "two"]);
        let picker = app.composer.picker.as_ref().unwrap();
        assert_eq!(picker.provider.as_deref(), Some(FAVORITES));
        assert_eq!(picker.rows()[0].value, "local/two");
    }

    #[test]
    fn settings_model_choice_changes_only_the_new_chat_default() {
        let mut app = onboarding_app();
        let (daemon, _requests) = crate::daemon::Daemon::capture_requests();
        app.daemon = Some(daemon);
        onboarding_catalog(&mut app, "ready", &["one", "two"]);
        app.set_model("local/one".into());
        app.settings = Some(crate::settings::Settings::default());
        app.open_selection(Kind::Model);
        app.select_model_provider("local");
        let index = app.composer.picker.as_ref().unwrap().rows().iter().position(|row| row.value == "local/two").unwrap();
        app.accept_picker_row(Some(index), &mut Tx::default());
        assert_eq!(app.configured_model(), Some("local/two"));
        assert_eq!(app.composer.selection.model, "local/one");
        assert!(app.settings.is_some());
        assert!(app.composer.picker.is_none());
        assert!(!app.active_tab().draft.focused);
        app.settings = None;
        app.open_tab(TabKind::Agent { session: None });
        assert_eq!(app.composer.selection.model, "local/two");
    }

    #[test]
    fn onboarding_first_usable_explicit_choice_is_default_not_later_choices() {
        let mut app = onboarding_app();
        onboarding_catalog(&mut app, "ready", &["one", "two"]);
        app.set_model("unknown/not-usable".into());
        assert!(!app.agent_sent.borrow().iter().any(|m| m.contains("PersistConfigChoice")));
        app.set_model("local/one".into());
        app.set_model("local/two".into());
        assert_eq!(app.composer.defaults.model, "local/one");
        assert_eq!(app.agent_sent.borrow().iter().filter(|m| m.contains("PersistConfigChoice")).count(), 1);
        app.open_tab(TabKind::Agent { session: None });
        assert_eq!(app.composer.selection.model, "local/one");
        // A restarted client receives the persisted preference via its normal constructor.
        app.composer = super::super::Composer::new(Some("local/two"), None);
        onboarding_catalog(&mut app, "ready", &["one", "two"]);
        app.set_model("local/one".into());
        assert_eq!(app.composer.defaults.model, "local/two");
    }
    fn provider(id: &str, provider: &str, model: &str, thinking: Option<&str>) -> Server {
        Server::ProviderState { session_id: id.into(), authoritative: true, provider_id: Some(provider.into()),
            model: Some(model.into()), connection_id: None, agent: Some("build".into()), thinking: thinking.map(str::to_owned), context_limit: Some(200000) }
    }
    fn effort_default(level: &str) -> Server {
        Server::ConfigDefaults { agent: None, model: None, thinking: Some(level.into()), input_help_visible: None, sidebar_visible: None }
    }

    #[test]
    fn xai_regular_model_change_and_explicit_off_reach_wire() {
        let mut app = App::new();
        app.open_tab(TabKind::Agent { session: Some("chat".into()) });
        app.apply_agent(provider("chat", "openai", "gpt-6.3-astra", Some("max")));
        app.set_model("xai/grok-4.3".into());
        assert_eq!(app.effort, "Default");
        app.set_thinking("none".into());
        assert_eq!(app.effort, "Off");
        app.submit_prompt("chat", "hello".into());
        let sent = app.agent_sent.borrow();
        assert!(sent.iter().any(|m| matches!(serde_json::from_str::<Client>(m), Ok(Client::SetModel { thinking: None, model, .. }) if model == "xai/grok-4.3")));
        assert!(sent.iter().any(|m| matches!(serde_json::from_str::<Client>(m), Ok(Client::SetThinkingMode { thinking, .. }) if thinking == "none")));
        assert!(sent.iter().any(|m| matches!(serde_json::from_str::<Client>(m), Ok(Client::SubmitPrompt { thinking: Some(t), .. }) if t == "none")));
    }

    #[test]
    fn xai_neo_inherited_effort_recomputed_before_model_send() {
        let mut app = App::new();
        app.sessions.entry("neo".into()).or_default().selection = Some(super::super::Selection { agent: "neo".into(), ..Default::default() });
        app.open_tab(TabKind::Agent { session: Some("neo".into()) });
        app.apply_agent(provider("neo", "xai", "grok-4.3", None));
        app.apply_agent(effort_default("xhigh"));
        assert_eq!(app.effort, "Default");
        app.set_model("xai/grok-4.7".into());
        assert_eq!(app.composer.selection.thinking, "xhigh");
        assert!(app.agent_sent.borrow().iter().any(|m| matches!(serde_json::from_str::<Client>(m), Ok(Client::SetModel { thinking: Some(t), .. }) if t == "xhigh")));
        app.set_model("xai/grok-4.3".into());
        app.set_thinking("none".into());
        app.apply_agent(effort_default("low"));
        app.submit_prompt("neo", "hello".into());
        assert!(app.agent_sent.borrow().iter().any(|m| matches!(serde_json::from_str::<Client>(m), Ok(Client::SubmitPrompt { thinking: Some(t), .. }) if t == "none")));
    }

    #[test]
    fn neo_effort_follows_late_defaults_in_models_and_prompts() {
        let mut app = App::new();
        app.sessions.entry("neo".into()).or_default().selection = Some(super::super::Selection { agent: "neo".into(), ..Default::default() });
        app.open_tab(TabKind::Agent { session: Some("neo".into()) });
        app.apply_agent(provider("neo", "openai", "gpt-6.3-astra", None));
        app.set_model("openai/gpt-6.3-astra".into());
        app.apply_agent(effort_default("max"));
        app.open_selection(Kind::Model);
        let s = &app.composer.selection;
        assert_eq!(catalog::thinking(&s.model, &s.thinking).iter().find(|r| r.current).unwrap().value, "max");
        assert_eq!(app.effort, "Max");
        app.submit_prompt("neo", "hello".into());
        assert!(app.agent_sent.borrow().iter().any(|m| matches!(serde_json::from_str::<Client>(m), Ok(Client::SubmitPrompt { thinking: Some(t), .. }) if t == "max")));
    }

    #[test]
    fn neo_effort_preserves_saved_and_local_choices_including_off() {
        let mut app = App::new();
        app.sessions.entry("neo".into()).or_default().selection = Some(super::super::Selection { agent: "neo".into(), ..Default::default() });
        let index = app.open_tab(TabKind::Agent { session: Some("neo".into()) });
        let tab = app.tabs[index].id;
        app.apply_agent(provider("neo", "anthropic", "claude-sonnet-5", Some("low")));
        app.apply_agent(effort_default("medium"));
        assert_eq!(app.effort, "Low");
        for choice in ["high", ""] {
            app.set_thinking(choice.into());
            app.apply_agent(effort_default("medium"));
            app.open_tab(TabKind::Agent { session: None });
            app.apply_agent(provider("neo", "anthropic", "claude-sonnet-5", None));
            app.select_tab(tab);
            assert_eq!(app.composer.selection.thinking, choice);
        }
    }
    #[test]
    fn tab_selection_and_late_provider_replies_remain_session_scoped() {
        let mut app = App::new();
        let a = app.open_tab(TabKind::Agent { session: Some("a".into()) });
        let a = app.tabs[a].id;
        app.apply_agent(provider("a", "openai", "gpt-6.1-sol", Some("high")));
        let b = app.open_tab(TabKind::Agent { session: Some("b".into()) });
        let b = app.tabs[b].id;
        app.apply_agent(provider("b", "openrouter", "anthropic/claude-sonnet-4.5", Some("low")));
        assert_eq!(app.composer.selection.model, "openrouter/anthropic/claude-sonnet-4.5");
        app.select_tab(a);
        assert_eq!(app.composer.selection.model, "openai/gpt-6.1-sol");
        assert_eq!(app.effort, "High");
        app.apply_agent(provider("b", "openrouter", "anthropic/claude-sonnet-4.5", None));
        assert_eq!(app.model, "Openai/Gpt-6.1-Sol");
        assert_eq!(app.effort, "High");
        app.set_thinking("medium".into());
        app.select_tab(b);
        assert_eq!(app.effort, "Default");
        app.select_tab(a);
        assert_eq!(app.effort, "Medium");
        app.new_workspace();
        app.open_tab(TabKind::Agent { session: Some("c".into()) });
        app.apply_agent(provider("c", "openrouter", "anthropic/claude-sonnet-4.5", Some("low")));
        app.select_workspace(0);
        app.sync_field_focus();
        app.sync_panes();
        assert_eq!(app.active_tab().id, a);
        assert_eq!(app.composer.selection.model, "openai/gpt-6.1-sol");
        assert_eq!(app.effort, "Medium");
        app.open_selection(Kind::Thinking);
        assert_eq!(app.composer.picker.as_ref().unwrap().selected_row().unwrap().value, "medium");
    }
    #[test]
    fn unsent_tabs_keep_their_own_prompt_settings() {
        let mut app = App::new();
        let a = app.open_tab(TabKind::Agent { session: None });
        let a = app.tabs[a].id;
        app.set_model("openai/gpt-6.1-sol".into());
        app.set_thinking("high".into());
        let b = app.open_tab(TabKind::Agent { session: None });
        let b = app.tabs[b].id;
        app.set_model("openrouter/anthropic/claude-sonnet-4.5".into());
        app.set_agent("plan".into());
        app.select_tab(a);
        assert_eq!(app.composer.selection.model, "openai/gpt-6.1-sol");
        assert_eq!(app.effort, "High");
        app.select_tab(b);
        assert_eq!(app.agent, "Plan");
        assert_eq!(app.composer.selection.model, "openrouter/anthropic/claude-sonnet-4.5");
    }
}
