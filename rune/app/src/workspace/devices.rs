//! A device catalog has an ordinary, independently reconnecting transport but no
//! registered workspace, terminal, or outbox until the user opens a conversation.
use super::{App, Connection, State, ThreadSummary};
use crate::{agent::{Catalog, Families, sidebar::Status}, daemon::Inbound, tabs::TabKind};
use neoism_protocol::agent::{AgentServerMessage as Reply, Minister};
use std::time::Instant;

#[derive(Clone, Copy)]
pub(crate) struct Source<'a> {
    pub id: &'a str,
    pub host: &'a str,
    pub name: &'a str,
    pub online: bool,
    pub daemon: Option<&'a crate::daemon::Daemon>,
    pub cwd: &'a str,
    pub selection: Option<&'a crate::servers::Selection>,
    pub personal_id: Option<&'a str>,
    pub host_id: Option<&'a str>,
    pub preview_resolution: Option<&'static str>,
    pub look: neoism_protocol::agent::NeoLook,
    pub threads: &'a [ThreadSummary],
    pub catalog: &'a Catalog,
    pub families: &'a Families,
    pub neo: &'a str,
    pub neo_status: Status,
    tabs: &'a [crate::tabs::Tab],
    cabinet: bool,
    parked: Option<&'a State>,
}

impl<'a> Source<'a> {
    pub fn summaries(self) -> impl Iterator<Item = &'a ThreadSummary> {
        self.threads.iter().chain(self.catalog.summaries())
    }

    pub fn offices(self) -> impl Iterator<Item = &'a ThreadSummary> {
        self.catalog.offices.iter().filter(move |t| self.cabinet && !self.families.is_child(&t.session_id))
    }

    pub fn has_tab(self, id: &str) -> bool {
        self.tabs.iter().any(|t| matches!(&t.kind, TabKind::Agent { session: Some(s) } if self.families.root_of(s) == id))
    }

    pub(crate) fn creating(self) -> bool { self.tabs.iter().any(|t| t.pending_prompt.is_some()) }

    fn appointment(self, id: &str, directory: &str) -> Option<(bool, &'a neoism_protocol::agent::CabinetEntry)> {
        if !self.cabinet { return None; }
        let roles = &self.catalog.cabinet;
        roles.governors.iter().filter(|e| !e.directory.is_empty()).map(|e| (true, e))
            .chain(roles.items.iter().map(|e| (false, e)))
            .find(|(_, e)| e.session_id == id && e.directory == directory)
    }

    pub fn office(self, id: &str, directory: &str) -> Option<(bool, &'a Minister)> {
        self.appointment(id, directory).map(|(g, e)| (g, &e.minister))
    }

    pub fn office_identity(self, id: &str, directory: &str) -> Option<(bool, &'a str)> {
        let (governor, entry) = self.appointment(id, directory)?;
        Some((governor, entry.office_id.as_deref().filter(|id| !id.trim().is_empty())?))
    }

    pub fn status(self, app: &App, t: &ThreadSummary) -> Status {
        match self.parked {
            None => Status::for_conversation(app, &t.session_id, Some(app.activity_of(t))),
            Some(state) => state.device_status(&t.session_id, t.catalog_activity.as_deref(), t.busy),
        }
    }
}

impl State {
    fn device_status(&self, id: &str, activity: Option<&str>, busy: bool) -> Status {
        let session = self.sessions.get(id);
        let live = session.is_some_and(|s| s.streaming) || (self.families.working_now(id)
            && self.families.member(id).is_some_and(|m| m.status == "running"));
        match self.thread_activity.get(id).map(String::as_str).or(activity) {
            _ if self.composer.prompts.direct(id) || self.neo.attention.as_deref() == Some(id) => Status::NeedsYou,
            _ if session.is_some_and(|s| s.compacting) => Status::Compacting,
            Some("running") => Status::Running,
            Some("permission" | "attention" | "error") => Status::NeedsYou,
            Some("background") => Status::Background,
            None if busy => Status::Running,
            _ if live => Status::Running,
            _ if self.background_jobs.get(self.families.root_of(id)).copied().unwrap_or(0) > 0 => Status::Background,
            _ if self.finished.contains(id) => Status::Finished,
            _ => Status::Idle,
        }
    }
}

impl App {
    /// Preview duplicate local tabs and Studio outside the strip through the real inbox drain.
    pub(crate) fn preview_device_catalog(&mut self) {
        let mut studio = self.workspaces.remove(1).state.unwrap();
        let pages = std::mem::take(&mut studio.threads);
        let items = pages.iter().map(|t| neoism_protocol::agent::SessionProjectSummary {
            directory: t.directory.clone().unwrap(), updated_ms: t.updated_at,
        }).collect();
        let mut events = std::collections::VecDeque::from([
            Inbound::Connected { again: false }, Inbound::Woke,
            Inbound::Agent(Box::new(Reply::SessionProjects { catalog_identity: "rune-sidebar".into(), generation: 2, items, pinned_sessions: Vec::new() })),
        ]);
        for t in pages {
            events.push_back(Inbound::Agent(Box::new(Reply::ProjectSessionPage { catalog_identity: "rune-sidebar".into(),
                generation: 2, directory: t.directory.clone().unwrap(), requested_cursor: None, threads: vec![t], next_cursor: None })));
        }
        studio.inbox = Some(std::sync::Arc::new(std::sync::Mutex::new(events)));
        self.mobile_pairing.catalogs.push(studio);
        let local = self.workspace_active;
        self.new_workspace();
        self.connection = Connection::Connected;
        self.workspace_ready = true;
        self.threads = self.workspaces[local].state.as_ref().unwrap().threads.clone();
        self.select_workspace(local);
        self.drain_budgeted(Instant::now() + std::time::Duration::from_secs(1), 16);
    }

    pub(crate) fn device_sources(&self) -> impl Iterator<Item = Source<'_>> {
        // Prefer the visible workspace on ties. Never use the display name as identity.
        std::iter::once(None).chain(self.workspaces.iter().filter_map(|e| e.state.as_ref()).chain(&self.mobile_pairing.catalogs).map(Some))
            .filter_map(|parked| {
                let link = parked.map_or(&self.server.link, |s| &s.link);
                let current = link.current.as_ref();
                let name = self.device_name(current)?;
                let daemon = parked.map_or(&self.daemon, |s| &s.daemon);
                let catalog = parked.map_or(&self.catalog, |s| &s.catalog);
                let neo_status = match parked {
                    None => Status::for_neo(self),
                    Some(state) => state.neo.catalog_session().map_or(Status::Idle, |id| state.device_status(id, None, false)),
                };
                Some(Source {
                    daemon: daemon.as_ref(), selection: current,
                    cwd: parked.map_or(&self.cwd, |s| &s.cwd),
                    personal_id: parked.map_or_else(|| self.neo_sidebar_id(), |s| s.neo.catalog_session()),
                    host_id: parked.map_or(&self.neo, |s| &s.neo).host_id.as_deref(),
                    preview_resolution: parked.map_or(&self.neo, |s| &s.neo).preview_resolution,
                    id: parked.map_or(&self.workspace_id, |s| &s.workspace_id),
                    host: current.map_or("local", |c| c.id.as_str()), name,
                    online: parked.map_or(self.connection == Connection::Connected && self.workspace_ready,
                        |s| s.server_connected() && s.workspace_ready) && !link.verifying_reconnect,
                    threads: parked.map_or(&self.threads, |s| &s.threads), catalog,
                    families: parked.map_or(&self.families, |s| &s.families),
                    tabs: parked.map_or(&self.tabs, |s| &s.tabs),
                    neo: if current.is_none() { self.neo_lights.local_profile().0 } else {
                        parked.map_or(self.neo_lights.name.as_str(), |s| s.paired_avatar.as_ref().map_or("Neo", |a| &a.name))
                    },
                    look: if current.is_none() { self.neo_lights.local_profile().1 } else {
                        parked.map_or(self.neo_lights.look, |s| s.paired_avatar.as_ref().map_or_else(Default::default, |a| a.look))
                    },
                    neo_status, parked,
                    cabinet: catalog.cabinet.enabled && catalog.cabinet_link == daemon.as_ref().map(|d| (d.link_number, d.target_epoch())),
                })
            })
    }

    pub(crate) fn sync_device_catalogs(&mut self, refresh: bool) {
        if !self.mobile_pairing.all { return; }
        let saved: Vec<_> = self.saved_selections().collect();
        let mut catalogs = std::mem::take(&mut self.mobile_pairing.catalogs);
        let open: Vec<_> = self.device_sources().map(|s| (s.host.to_owned(), s.id.to_owned(), s.online)).collect();
        if refresh {
            for (_, id, online) in &open {
                if *online { self.with_workspace(id, |a| a.refresh_catalog()); }
            }
        }
        if self.device_name(None).is_some() && !open.iter().any(|(host, ..)| host == "local") {
            if let Some(i) = catalogs.iter().position(|s| s.link.current.is_none()) {
                self.mobile_pairing.catalogs.push(catalogs.swap_remove(i));
            } else if self.waker.is_some() && std::env::var_os("NEOISM_RUNE_OFFLINE").is_none() {
                let state = self.new_connection(super::Opening { id: super::new_id(), title: "~".into(),
                    cwd: crate::startup::home(), target: None, link: Default::default() });
                self.mobile_pairing.catalogs.push(state);
            }
        }
        for selection in saved {
            if open.iter().any(|(host, ..)| host == &selection.id)
                || self.mobile_pairing.catalogs.iter().any(|s| s.link.current.as_ref().is_some_and(|c| c.id == selection.id)) { continue; }
            if let Some(i) = catalogs.iter().position(|s| s.link.current.as_ref().is_some_and(|c|
                c.endpoint == selection.endpoint && c.auth_token == selection.auth_token)) {
                self.mobile_pairing.catalogs.push(catalogs.swap_remove(i));
            } else if self.waker.is_some() && std::env::var_os("NEOISM_RUNE_OFFLINE").is_none() {
                let state = self.new_connection(crate::shells::chat_first::device_opening(selection));
                self.mobile_pairing.catalogs.push(state);
            }
        }
    }

    pub(crate) fn with_catalog(&mut self, id: &str, apply: impl FnOnce(&mut Self)) {
        if let Some(i) = self.mobile_pairing.catalogs.iter().position(|s| s.workspace_id == id) {
            let mut state = self.mobile_pairing.catalogs.swap_remove(i);
            state.swap(self);
            let background = std::mem::replace(&mut self.mobile_pairing.background, true);
            apply(self);
            self.mobile_pairing.background = background;
            state.swap(self);
            self.mobile_pairing.catalogs.push(state);
            let last = self.mobile_pairing.catalogs.len() - 1;
            self.mobile_pairing.catalogs.swap(i, last);
        } else { self.with_workspace(id, apply); }
    }

    pub(super) fn drain_device_catalog(&mut self, id: &str, deadline: Instant, limit: usize) -> usize {
        let Some(inbox) = self.mobile_pairing.catalogs.iter().find(|s| s.workspace_id == id).and_then(|s| s.inbox.clone()) else { return 0 };
        if inbox.lock().unwrap().is_empty() { return 0; }
        let mut count = 0;
        self.with_catalog(id, |a| {
            while count < limit && (count == 0 || Instant::now() < deadline) {
                let Some(event) = inbox.lock().unwrap().pop_front() else { break };
                count += 1;
                match event {
                    Inbound::Connected { .. } => {
                        a.invalidate_compute();
                        a.connection = Connection::Connected;
                        a.workspace_ready = false;
                        a.reset_catalog_requests();
                        a.refresh_catalog();
                    }
                    Inbound::Reply { family, message, .. } if family == "Workspace" && message.get("HelloAck").is_some() => {
                        a.neo.host_id = message["HelloAck"]["connected_host_id"].as_str().map(str::to_owned);
                    }
                    Inbound::Woke if a.connection == Connection::Connected => a.refresh_catalog(),
                    Inbound::Disconnected(_) | Inbound::Connecting => {
                        a.invalidate_compute();
                        a.connection = Connection::Connecting;
                        a.workspace_ready = false;
                    }
                    Inbound::Agent(m) if a.connection == Connection::Connected && matches!(&*m, Reply::SessionProjects { .. } | Reply::ProjectSessionPage { .. }
                        | Reply::ProjectSessionPageFailed { .. } | Reply::SessionProjectsChanged | Reply::Cabinet(_)
                        | Reply::CatalogActivity { .. } | Reply::NeoAppearance(_) | Reply::NeoProfile { .. } | Reply::ProjectSyncStatus { .. }
                        | Reply::NeoResolved { .. } | Reply::OfficeReplicas { .. } | Reply::OfficeHistory { .. } | Reply::SyncProgress { .. }
                        | Reply::ComputeCapabilities { .. } | Reply::MobilePromptReady) => {
                        if matches!(&*m, Reply::SessionProjects { catalog_identity, .. } if catalog_identity == "rune-sidebar") { a.workspace_ready = true; }
                        a.apply_agent(*m);
                    }
                    _ => {}
                }
            }
        });
        count
    }

    pub(crate) fn load_device_projects(&mut self) {
        let ids: Vec<_> = self.device_sources().filter(|s| s.online && s.catalog.more_projects() > 0).map(|s| s.id.to_owned()).collect();
        for id in ids { self.with_catalog(&id, App::load_more_projects); }
    }

    #[cfg(target_os = "ios")]
    pub(crate) fn activate_device_chats(&mut self, generation: usize) {
        self.chat_activation(generation);
        if !self.mobile_pairing.all { return; }
        let ids: Vec<_> = self.device_sources().filter(|s| s.id != self.workspace_id && s.online).map(|s| s.id.to_owned()).collect();
        for id in ids {
            if self.workspace_index(&id).is_some() {
                self.with_workspace(&id, |a| a.chat_activation(generation));
            } else {
                self.with_catalog(&id, |a| a.refresh_catalog());
            }
        }
    }

    pub(crate) fn load_device_chats(&mut self, id: &str, directory: &str) {
        if self.device_sources().any(|s| s.id == id && s.online) {
            self.with_catalog(id, |a| a.load_more_chats(directory));
        }
    }

    // A catalog can become a real chat workspace without selecting it or touching
    // the sender's explorer, terminal, navigation, or pinned project filter.
    pub(crate) fn park_compute_target(&mut self, id: &str) -> bool {
        if self.workspace_closing.is_some() { return false; }
        if self.workspace_index(id).is_some() { return true; }
        let Some(i) = self.mobile_pairing.catalogs.iter().position(|s| s.workspace_id == id) else { return false };
        let state = self.mobile_pairing.catalogs.remove(i);
        self.workspaces.push(super::Entry { id: id.into(), title: state.workspace_name.clone(),
            server: state.link.current.as_ref().map(|s| s.id.clone()), state: Some(state) });
        self.with_workspace(id, |a| {
            if let Some(c) = &a.server.link.current && let Some(token) = &c.auth_token {
                let outbox = crate::config::state_tree("mobile-outbox");
                a.mobile_outbox.bind(&c.endpoint, token, outbox.parent().unwrap());
            }
            a.apply(Inbound::Connected { again: false });
        });
        true
    }

    pub(crate) fn select_chat_owner(&mut self, id: &str) -> bool {
        if !self.mobile_pairing.all || self.workspace_closing.is_some() || !self.device_sources().any(|s| s.id == id && s.online) {
            self.modal = Some(crate::ui::modal::Modal::notice("Device unavailable", "Reconnect the original device to open this chat."));
            return false;
        }
        if self.workspace_id == id { return true; }
        if let Some(i) = self.workspace_index(id) {
            self.select_workspace(i);
        } else if let Some(i) = self.mobile_pairing.catalogs.iter().position(|s| s.workspace_id == id) {
            let state = self.mobile_pairing.catalogs.remove(i);
            self.activate_connection(state);
            if self.workspace_id != id { return false; }
            if self.paired_chat_device() && let Some(c) = &self.server.link.current && let Some(token) = &c.auth_token {
                let outbox = crate::config::state_tree("mobile-outbox");
                self.mobile_outbox.bind(&c.endpoint, token, outbox.parent().unwrap());
            }
            self.apply(Inbound::Connected { again: false });
        }
        if self.workspace_id != id { return false; }
        self.sidebar = Some(crate::app::Sidebar::Conversations);
        true
    }
}