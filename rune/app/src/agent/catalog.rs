//! The all-projects conversation catalog: the daemon lists the projects that have chats
//! (`ListSessionProjects`) and serves each one's chats five at a time
//! (`ListProjectSessions`). The sidebar loads the first page of a dozen projects and the next
//! dozen as the list is scrolled toward its end; "Load more" under a project fetches more of
//! that project's chats. `App::threads` stays the flat
//! list everything else reads: the pins, then every loaded page.

use crate::app::App;
use neoism_protocol::agent::{AgentClientMessage, SessionProjectSummary, ThreadSummary};
use serde_json::Value;
use std::collections::HashMap;

const IDENTITY: &str = "rune-sidebar";
/// Projects whose first page is asked for at once, and per "Load more projects".
const PROJECT_BATCH: usize = 12;

#[derive(Default)]
struct Page {
    threads: Vec<ThreadSummary>,
    next: Option<String>,
    /// A further page was loaded: a refreshed first page must not forget where it got to.
    extended: bool,
    loading: bool,
}

#[derive(Default)]
pub struct Catalog {
    pub(crate) offices: Vec<ThreadSummary>,
    pub(crate) cabinet: neoism_protocol::agent::CabinetCatalog,
    pub(crate) cabinet_link: Option<(u32, u64)>,
    pub(crate) minister_saves: HashMap<String, crate::ui::context::MinisterSave>,
    pub(crate) cabinet_error: Option<&'static str>,
    generation: std::cell::Cell<u64>,
    /// Every project with chats, most recent first.
    projects: Vec<String>,
    /// How many of them have been asked for.
    wanted: usize,
    pages: HashMap<String, Page>,
    pinned: Vec<ThreadSummary>,
    /// First pages asked for and not yet answered: the next batch waits for them.
    pending: usize,
}

fn trimmed(directory: &str) -> String { directory.trim_end_matches('/').to_owned() }

/// A pinned session as the agent server lists it (`thread_summary_from_session`).
fn pinned_summary(session: &Value) -> Option<ThreadSummary> {
    if super::neo::session_is_neo(session) { return None; }
    Some(ThreadSummary {
        session_id: session["id"].as_str()?.to_owned(),
        source_id: session["sourceId"].as_str().map(str::to_owned),
        title: session["title"].as_str().unwrap_or("Untitled").to_owned(),
        directory: session["directory"].as_str().map(str::to_owned),
        git_repo_key: session["git_repo_key"].as_str().map(str::to_owned),
        model: session["model"].as_str().map(str::to_owned),
        agent: session["agent"].as_str().map(str::to_owned),
        external_provider: session["parentId"].is_null().then(|| session["externalAgent"]["provider"].as_str().map(str::to_owned)).flatten(),
        updated_at: session["time"]["updated"].as_u64().unwrap_or(0),
        message_count: 0,
        catalog_activity: session["catalogActivity"].as_str().map(str::to_owned),
        neo_completed: session["neoCompleted"] == true,
        busy: false,
        pinned: true,
    })
}

impl Catalog {
    // Cabinet snapshots can include authorized chats outside the first history page.
    // Retain the host's exact directory and session, never infer identity from a title.
    pub(super) fn update_offices(&mut self) {
        self.offices = self.cabinet.governors.iter().chain(&self.cabinet.items).filter_map(|entry| {
            if entry.directory.is_empty() || entry.session_id.is_empty() { return None; }
            let mut row = pinned_summary(&serde_json::json!({ "id":entry.session_id, "directory":entry.directory, "title":entry.minister.name }))?;
            row.pinned = false;
            Some(row)
        }).collect();
    }

    /// Whether `directory` has chats the daemon has not been asked for yet.
    pub fn more_in(&self, directory: &str) -> bool { self.pages.get(directory).is_some_and(|p| p.next.is_some()) }
    pub fn loading(&self, directory: &str) -> bool { self.pages.get(directory).is_some_and(|p| p.loading) }
    /// Every project the daemon listed, most recent first.
    pub fn directories(&self) -> &[String] { &self.projects }
    /// Projects not asked for yet.
    pub fn more_projects(&self) -> usize { self.projects.len().saturating_sub(self.wanted) }

    /// The pins, then each loaded project's chats, each conversation once.
    pub(crate) fn summaries(&self) -> impl Iterator<Item = &ThreadSummary> {
        self.pinned.iter().chain(self.projects.iter().filter_map(|d| self.pages.get(d)).flat_map(|p| p.threads.iter()))
    }

    fn flat(&self) -> Vec<ThreadSummary> {
        let mut seen = std::collections::HashSet::new();
        let mut threads = Vec::new();
        for thread in self.summaries() {
            if seen.insert(thread.session_id.clone()) { threads.push(thread.clone()); }
        }
        threads
    }
}

impl App {
    /// Drop a newly recognized root assistant from every cached ordinary-chat page.
    pub(crate) fn hide_neo_session(&mut self, id: &str) {
        self.threads.retain(|t| t.session_id != id);
        self.catalog.pinned.retain(|t| t.session_id != id);
        for page in self.catalog.pages.values_mut() { page.threads.retain(|t| t.session_id != id); }
    }

    /// Keep the visible list and its backing rows in sync across page arrivals.
    pub(crate) fn update_thread_metadata(&mut self, id: &str, title: Option<&str>, pinned: Option<bool>) -> bool {
        let update = |thread: &mut ThreadSummary| {
            if let Some(title) = title { title.clone_into(&mut thread.title); }
            if let Some(pinned) = pinned { thread.pinned = pinned; }
        };
        let pages = self.catalog.pages.values_mut().flat_map(|page| &mut page.threads);
        for thread in self.catalog.pinned.iter_mut().chain(pages).filter(|t| t.session_id == id) {
            update(thread);
        }
        let Some(thread) = self.threads.iter_mut().find(|t| t.session_id == id) else { return false; };
        update(thread);
        true
    }

    /// Ask for the project list; its reply asks for the pages.
    pub fn refresh_catalog(&self) {
        self.catalog.generation.set(self.catalog.generation.get() + 1);
        let generation = self.catalog.generation.get();
        self.send_agent(AgentClientMessage::ListSessionProjects { catalog_identity: IDENTITY.into(), generation });
    }

    pub(crate) fn reset_catalog_requests(&mut self) {
        self.catalog.pending = 0;
        for page in self.catalog.pages.values_mut() { page.loading = false; }
    }

    fn request_project_page(&mut self, directory: &str, cursor: Option<String>) {
        let page = self.catalog.pages.entry(directory.to_owned()).or_default();
        if cursor.is_some() { page.loading = true; } else { self.catalog.pending += 1; }
        let generation = self.catalog.generation.get();
        self.send_agent(AgentClientMessage::ListProjectSessions { catalog_identity: IDENTITY.into(), directory: directory.to_owned(), cursor, generation });
    }

    /// "Load more" under a project: its next five chats.
    pub fn load_more_chats(&mut self, directory: &str) {
        let Some(page) = self.catalog.pages.get(directory).filter(|p| !p.loading) else { return };
        let Some(cursor) = page.next.clone() else { return };
        self.request_project_page(directory, Some(cursor));
    }

    /// The next dozen projects' first pages, as the list is scrolled toward its end
    /// (`conversation_autoload`); one batch at a time.
    pub fn load_more_projects(&mut self) {
        if self.catalog.pending > 0 { return; }
        let from = self.catalog.wanted;
        let to = (from + PROJECT_BATCH).min(self.catalog.projects.len());
        self.catalog.wanted = to;
        for directory in self.catalog.projects[from..to].to_vec() { self.request_project_page(&directory, None); }
    }

    pub(crate) fn apply_session_projects(&mut self, identity: &str, items: Vec<SessionProjectSummary>, pinned: Vec<Value>) {
        if identity != IDENTITY { return; }
        for row in &pinned {
            if super::neo::session_is_neo(row) && let Some(id) = row["id"].as_str() {
                self.note_neo_summary(id, row["catalogActivity"].as_str());
            }
        }
        let mut items = items;
        items.sort_by(|a, b| b.updated_ms.cmp(&a.updated_ms).then_with(|| a.directory.cmp(&b.directory)));
        self.catalog.projects = items.into_iter().map(|p| trimmed(&p.directory)).collect();
        self.catalog.pinned = pinned.iter().filter_map(pinned_summary).collect();
        let listed: std::collections::HashSet<&String> = self.catalog.projects.iter().collect();
        self.catalog.pages.retain(|directory, _| listed.contains(directory));
        // Refresh what was already asked for (at least the first batch), newest projects first.
        let wanted = self.catalog.wanted.max(PROJECT_BATCH).min(self.catalog.projects.len());
        self.catalog.wanted = wanted;
        self.catalog.pending = 0;
        for directory in self.catalog.projects[..wanted].to_vec() { self.request_project_page(&directory, None); }
        if self.conversations_dashboard() { self.threads = self.catalog.flat(); }
        self.refresh_sessions_menu();
    }

    pub(super) fn separate_neo_threads(&mut self, threads: Vec<ThreadSummary>) -> Vec<ThreadSummary> {
        threads.into_iter().filter(|t| {
            if t.agent.as_deref() != Some("neo") { return true; }
            self.note_neo_summary(&t.session_id, t.catalog_activity.as_deref());
            false
        }).collect()
    }

    pub(crate) fn apply_project_page(&mut self, identity: &str, directory: &str, requested: Option<String>, threads: Vec<ThreadSummary>, next: Option<String>) {
        if identity != IDENTITY { return; }
        let threads = self.separate_neo_threads(threads);
        for thread in &threads {
            if let Some(activity) = &thread.catalog_activity {
                self.set_streaming(&thread.session_id, activity == "running");
                self.note_activity(&thread.session_id, activity, thread.neo_completed);
            }
        }
        if requested.is_none() { self.catalog.pending = self.catalog.pending.saturating_sub(1); }
        let page = self.catalog.pages.entry(trimmed(directory)).or_default();
        if requested.is_some() {
            // A further page: after what is loaded.
            page.loading = false;
            page.extended = true;
            page.threads.retain(|t| !threads.iter().any(|n| n.session_id == t.session_id));
            page.threads.extend(threads);
            page.next = next;
        } else if page.extended {
            // A refreshed first page keeps the chats loaded beyond it, and their cursor.
            let older: Vec<ThreadSummary> = page.threads.drain(..).filter(|t| !threads.iter().any(|n| n.session_id == t.session_id)).collect();
            page.threads = threads;
            page.threads.extend(older);
        } else {
            page.threads = threads;
            page.next = next;
        }
        if self.conversations_dashboard() { self.threads = self.catalog.flat(); }
        self.refresh_sessions_menu();
    }

    pub(crate) fn project_page_failed(&mut self, identity: &str, directory: &str, requested: Option<String>) {
        if identity != IDENTITY { return; }
        if requested.is_none() { self.catalog.pending = self.catalog.pending.saturating_sub(1); }
        if let Some(page) = self.catalog.pages.get_mut(&trimmed(directory)) { page.loading = false; }
    }
}
