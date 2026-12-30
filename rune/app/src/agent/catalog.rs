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
        title: session["title"].as_str().unwrap_or("Untitled").to_owned(),
        directory: session["directory"].as_str().map(str::to_owned),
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
    /// Whether `directory` has chats the daemon has not been asked for yet.
    pub fn more_in(&self, directory: &str) -> bool { self.pages.get(directory).is_some_and(|p| p.next.is_some()) }
    pub fn loading(&self, directory: &str) -> bool { self.pages.get(directory).is_some_and(|p| p.loading) }
    /// Every project the daemon listed, most recent first.
    pub fn directories(&self) -> &[String] { &self.projects }
    /// Projects not asked for yet.
    pub fn more_projects(&self) -> usize { self.projects.len().saturating_sub(self.wanted) }

    /// The pins, then each loaded project's chats, each conversation once.
    fn flat(&self) -> Vec<ThreadSummary> {
        let mut seen = std::collections::HashSet::new();
        let mut threads = Vec::new();
        let pages = self.projects.iter().filter_map(|d| self.pages.get(d)).flat_map(|p| p.threads.iter());
        for thread in self.pinned.iter().chain(pages) {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn peer_sidebar_updates_survive_another_project_page() {
        use neoism_protocol::agent::AgentServerMessage::ThreadUpdated;
        let mut app = App::new();
        app.activate_project(super::super::projects::ALL_PROJECTS);
        app.apply_session_projects(IDENTITY, vec![SessionProjectSummary { directory: "/work".into(), updated_ms: 1 }],
            vec![serde_json::json!({"id":"chat", "title":"Old", "directory":"/work"})]);
        app.apply_agent(ThreadUpdated { session_id: "chat".into(), title: Some("New".into()), pinned: Some(false) });
        assert!(!app.threads[0].pinned);
        app.apply_project_page(IDENTITY, "/work", None, vec![], None);
        assert_eq!(app.threads[0].title, "New");
        assert!(!app.threads[0].pinned);
    }

    #[test]
    fn workspace_switch_restores_its_project_filter_and_options() {
        use crate::workspace::{Opening, new_id};

        let mut app = App::new();
        app.cwd = "/local/current".into();
        app.conv_query.replace_text("local chat");
        let local = app.workspace_id.clone();
        let mut link = crate::servers::flow::Link::default();
        link.current = Some(crate::servers::Selection { id: "remote".into(), ..Default::default() });
        app.open_workspace(Opening {
            id: new_id(), title: "Remote".into(), cwd: "/remote/current".into(), target: None, link,
        });
        app.daemon = Some(crate::daemon::Daemon::capture_requests().0);
        app.workspace_ready = true;
        app.activate_project(super::super::projects::ALL_PROJECTS);
        let Some(crate::workspace::DirectoryChange::Workspace { request_id, .. }) = app.pending_cd else {
            panic!("expected a remote home request");
        };
        app.workspace_reply(request_id, &serde_json::json!({"HostWorkspaceUpserted": {
            "workspace": {"id": app.workspace_id, "root_dir": "/remote/current"}
        }}));
        app.conv_query.replace_text("remote chat");
        let project = |directory: &str| vec![SessionProjectSummary { directory: directory.into(), updated_ms: 1 }];
        app.apply_session_projects(IDENTITY, project("/remote/other"), vec![serde_json::json!({
            "id": "remote", "title": "remote chat", "directory": "/remote/other",
        })]);
        app.with_workspace(&local, |app| {
            app.apply_session_projects(IDENTITY, project("/local/other"), vec![]);
            app.threads = vec![serde_json::from_value(serde_json::json!({
                "session_id": "local", "title": "local chat", "directory": "/local/current",
            })).unwrap()];
        });

        for (index, host, other, all) in [(1, "remote", "local", true), (0, "local", "remote", false), (1, "remote", "local", true)] {
            app.select_workspace(index);
            assert!(app.project_menu.is_none(), "the previous workspace's menu must close");
            assert_eq!(app.conv_query.text, format!("{host} chat"));
            let chats: Vec<_> = app.conversation_order().iter().map(|chat| chat.session_id.as_str()).collect();
            assert_eq!(chats, [host]);
            app.open_project_menu();
            let rows = app.project_menu.as_ref().unwrap().visible();
            assert_eq!(rows[0].current, all);
            assert_eq!(rows[1].description, format!("/{host}/current"));
            assert_eq!(rows[1].current, !all);
            assert!(rows.iter().any(|row| row.description == format!("/{host}/other")));
            assert!(!rows.iter().any(|row| row.description.starts_with(&format!("/{other}/"))));
        }
    }

    #[test]
    fn paired_new_chat_defaults_to_host_home_and_keeps_a_chosen_root() {
        let mut app = App::new_surface("~".into());
        app.server.link.current = Some(crate::servers::Selection {
            endpoint: "wss://mac.example/mobile-device/session".into(), ..Default::default()
        });
        let projects = || vec![
            SessionProjectSummary { directory: "/".into(), updated_ms: 3 },
            SessionProjectSummary { directory: "/projects/older".into(), updated_ms: 1 },
            SessionProjectSummary { directory: "/projects/recent".into(), updated_ms: 2 },
        ];
        app.apply_session_projects(IDENTITY, projects(), vec![]);
        crate::shells::chat_first::new_chat(&mut app);
        assert_eq!(app.new_chat_directory(), None);
        app.activate_project("project:/projects/older");
        app.apply_session_projects(IDENTITY, projects(), vec![]);
        crate::shells::chat_first::new_chat(&mut app);
        assert_eq!(app.new_chat_directory().as_deref(), Some("/projects/older"));
        app.activate_project("project:~");
        assert_eq!(app.new_chat_directory(), None);
    }

    #[test]
    fn remote_folder_label_matches_picker_not_host_title() {
        let mut app = App::new_surface("/home/parkersettle/projects/neo".into());
        app.server.link.current = Some(crate::servers::Selection {
            endpoint: "wss://host.example/mobile-device/workspace".into(), ..Default::default()
        });
        app.workspace_name = "Parker-Desktop".into();
        app.conv_all = false;
        assert_eq!(app.new_chat_folder_label(), "neo");
        assert!(app.project_rows().iter().any(|row| row.current && row.title == app.new_chat_folder_label()));
        assert_eq!(app.new_chat_directory().as_deref(), Some("/home/parkersettle/projects/neo"));
    }

    #[test]
    fn paired_project_picker_keeps_remote_paths_and_shows_folder_names() {
        let mut app = App::new_surface("~".into());
        app.server.link.current = Some(crate::servers::Selection {
            endpoint: "wss://host.example/mobile-device/session".into(), ..Default::default()
        });
        let paths = [(r"C:\Users\parker\work\windows-project", "windows-project"),
            (r"\\server\share\network-project", "network-project"), ("/home/parker/linux-project", "linux-project")];
        app.apply_session_projects(IDENTITY, paths.iter().map(|(path, _)| SessionProjectSummary { directory: (*path).into(), updated_ms: 1 }).collect(), vec![]);
        let rows = app.project_rows();
        for (path, name) in paths {
            let row = rows.iter().find(|row| row.description == path).unwrap();
            assert_eq!(row.title, name);
            app.activate_project(&row.value);
            assert_eq!(app.workspace_name, name);
            assert_eq!(app.new_chat_folder_label(), name);
            assert_eq!(app.new_chat_directory().as_deref(), Some(path));
        }
    }

    #[test]
    fn a_conversation_that_finishes_off_screen_is_unread_until_opened() {
        let mut app = App::new();
        // Nothing is marked from history: idle with no work seen before it.
        app.note_activity("old", "idle", false);
        assert!(app.finished.is_empty());
        app.note_activity("a", "running", false);
        app.note_activity("a", "permission", false);
        app.note_activity("a", "idle", false);
        assert!(app.finished.is_empty(), "an approval answered is not a finish");
        app.note_activity("a", "running", false);
        app.note_activity("a", "idle", false);
        assert!(app.finished.contains("a"));
        app.note_activity("a", "running", false);
        assert!(app.finished.is_empty(), "working again clears it");
        app.note_activity("a", "background", false);
        app.note_activity("a", "idle", false);
        app.open_conversation("a");
        assert!(app.finished.is_empty(), "opening it reads it");
    }

    fn thread(id: &str, directory: &str, at: u64) -> ThreadSummary {
        serde_json::from_value(serde_json::json!({"session_id": id, "title": id, "directory": directory, "updated_at": at})).unwrap()
    }

    #[test]
    fn latest_turn_controls_unread_across_history_and_reconnect() {
        use crate::agent::sidebar::Status;
        use neoism_protocol::agent::AgentServerMessage as M;
        let tab = crate::tabs::TabKind::Agent { session: Some("task".into()) };
        for paired in [false, true] {
            let mut app = App::new_surface(String::new());
            if paired {
                app.server.link.current = Some(crate::servers::Selection {
                    endpoint: "wss://host.example/mobile-device/session".into(), ..Default::default()
                });
            }
            app.load_fixture("visible", "Active", "[]");
            app.sessions.entry("task".into()).or_default();
            app.finished.insert("other".into());
            for delegated in [false, true, false] {
                app.apply_agent(M::CatalogActivity {
                    session_id: "task".into(), activity: "running".into(), neo_completed: false,
                });
                assert_eq!(Status::for_tab(&app, &tab), Status::Running);
                app.agent_resync(true);
                app.apply_agent(M::CatalogReset { directory: None });
                assert!(!app.thread_activity.contains_key("task"));
                let mut task = thread("task", "/project", 10);
                task.catalog_activity = Some("idle".into());
                task.neo_completed = delegated;
                if paired { app.apply_project_page(IDENTITY, "/project", None, vec![task], None); }
                else { app.apply_agent(M::ThreadList { threads: vec![task], requested_cursor: None, next_cursor: None }); }
                app.apply_agent(M::HistoryChunk {
                    session_id: "task".into(), next_cursor: None,
                    messages: vec![serde_json::from_value(serde_json::json!({
                        "id":"older", "role":"User", "kind":"User", "author":"Neo", "text":"older prompt"
                    })).unwrap()],
                });
                assert_eq!(Status::for_tab(&app, &tab), if delegated { Status::Idle } else { Status::Finished });
                assert!(app.finished.contains("other"));
            }
            for (activity, status) in [("permission", Status::NeedsYou), ("background", Status::Background)] {
                app.note_activity("task", activity, true);
                assert_eq!(Status::for_tab(&app, &tab), status);
            }
        }
    }

    #[test]
    fn neo_completion_clears_only_the_delegated_finish_without_opening_it() {
        use neoism_protocol::agent::AgentServerMessage as M;
        for paired in [false, true] {
            let mut app = App::new_surface(String::new());
            if paired {
                app.server.link.current = Some(crate::servers::Selection {
                    endpoint: "wss://host.example/mobile-device/session".into(), ..Default::default()
                });
            }
            app.load_fixture("visible", "Active", "[]");
            app.threads.push(thread("task", "/project", 10));
            let event = |activity: &str, neo_completed| M::CatalogActivity {
                session_id: "task".into(), activity: activity.into(), neo_completed,
            };
            app.apply_agent(event("running", false));
            assert!(app.sidebar_running());
            app.apply_agent(event("idle", true));
            assert!(!app.finished.contains("task"));
            app.apply_agent(event("running", false));
            app.apply_agent(event("idle", false));
            assert!(app.finished.contains("task"), "manual or unconfirmed result");
            app.finished.insert("other".into());
            let mut task = thread("task", "/project", 10);
            task.catalog_activity = Some("idle".into());
            task.neo_completed = true;
            if paired { app.apply_project_page(IDENTITY, "/project", None, vec![task], None); }
            else { app.apply_agent(M::ThreadList { threads: vec![task], requested_cursor: None, next_cursor: None }); }
            assert!(!app.finished.contains("task"), "late confirmation repairs an old badge");
            assert!(app.finished.contains("other"));
            app.apply_agent(event("permission", true));
            assert_eq!(app.thread_activity["task"], "permission");
            assert!(!app.neo_completed.contains("task"));
            app.apply_agent(event("background", false));
            app.apply_agent(event("idle", false));
            assert!(app.finished.contains("task"));
            assert_eq!(app.active_session().as_deref(), Some("visible"));
            assert!(!app.sessions.contains_key("task"));
        }
    }

    #[test]
    fn sidebar_groups_governors_and_pins_with_their_project_pages() {
        use crate::agent::sidebar::ConvRow;
        use neoism_protocol::agent::{CabinetEntry, Minister};
        let mut app = App::new_surface("/a".into());
        let entry = |id: &str, directory: &str, name: &str| CabinetEntry {
            session_id: id.into(), directory: directory.into(),
            minister: Minister { name: name.into(), responsibility: String::new(), avatar: 5 },
        };
        app.catalog.cabinet.enabled = true;
        app.catalog.cabinet.governors = vec![entry("g", "/a", "Governor of A"), entry("gp", "/a", "Governor of Ops"),
            entry("other", "/b", "Governor of B")];
        app.catalog.cabinet.items = vec![entry("mp", "/a", "Minister of Design"), entry("m", "/a", "Minister of Releases")];
        let mut page = vec![thread("mp", "/a", 5), thread("p", "/a", 30), thread("gp", "/a", 4),
            thread("new", "/a", 50), thread("m", "/a", 40), thread("g", "/a", 2)];
        for t in &mut page[..3] { t.pinned = true; }
        let order = |a: &App| a.conversation_order().iter().map(|t| t.session_id.clone()).collect::<Vec<_>>();
        app.threads = page.clone();
        assert_eq!(order(&app), ["gp", "g", "mp", "p", "new", "m"]);
        assert_eq!(app.threads, page);
        app.conv_all = true;
        let pins = [("only", "/c", 10), ("mp", "/a", 5), ("p", "/a", 30), ("gp", "/a", 4), ("bp", "/b", 7)]
            .map(|(id, directory, time)| serde_json::json!({"id":id,"directory":directory,"title":id,"time":{"updated":time}}));
        app.apply_session_projects(IDENTITY, ["/a", "/b", "/c"].map(|d| SessionProjectSummary { directory:d.into(), updated_ms:1 }).into(), pins.into());
        app.apply_project_page(IDENTITY, "/a", None, page, Some("next".into()));
        app.apply_project_page(IDENTITY, "/b", None, vec![thread("other", "/b", 20)], None);
        let rows = |a: &App| a.conversation_rows().into_iter().map(|r| match r {
            ConvRow::Project { directory, .. } => directory,
            ConvRow::Thread { thread, nested } => { assert!(nested); thread.session_id.clone() },
            ConvRow::More { directory } => format!("more:{directory}"),
            ConvRow::Child { .. } => unreachable!(),
        }).collect::<Vec<_>>();
        assert_eq!(rows(&app), ["/a", "gp", "g", "mp", "p", "new", "m", "more:/a", "/b", "other", "bp", "/c", "only"]);
        assert_eq!(order(&app), ["gp", "g", "mp", "p", "new", "m", "other", "bp", "only"]);
        app.conv_header = None;
        app.conv_selected = 0;
        for i in 1..=3 {
            assert!(app.conversation_key(&rune::Key::Down.into(), 0.0));
            assert_eq!(app.conv_selected, i);
        }
        assert_eq!(rows(&app)[app.conv_selected], "mp");
        app.toggle_project("/a");
        app.toggle_project("/c");
        assert_eq!(rows(&app), ["/a", "/b", "other", "bp", "/c"]);
        app.toggle_project("/a");
        app.conv_query.replace_text("Governor of");
        assert_eq!(rows(&app), ["/b", "other", "/a", "gp", "g"]);
        app.conv_query.replace_text("Design");
        assert_eq!(rows(&app), ["/a", "mp"]);
        app.conv_query.replace_text("");
        app.load_more_chats("/a");
        app.apply_project_page(IDENTITY, "/a", Some("next".into()), vec![thread("tail", "/a", 1)], None);
        assert_eq!(order(&app), ["gp", "g", "mp", "p", "new", "m", "tail", "other", "bp"]);
    }

    #[test]
    fn projects_load_five_at_a_time_and_a_refresh_keeps_what_was_loaded() {
        let mut app = App::new();
        app.conv_all = true;
        let projects = (0..15).map(|i| SessionProjectSummary { directory: format!("/p{i:02}"), updated_ms: 100 - i }).collect();
        app.apply_session_projects(IDENTITY, projects, vec![serde_json::json!({"id": "pin", "title": "Pinned", "directory": "/p09", "time": {"updated": 3}})]);
        assert_eq!(app.catalog.wanted, PROJECT_BATCH);
        assert_eq!(app.catalog.more_projects(), 3);
        assert_eq!(app.threads.len(), 1, "the pins show before any page lands");
        assert!(app.threads[0].pinned);

        let first: Vec<ThreadSummary> = (0..5).map(|i| thread(&format!("a{i}"), "/p00", 50 - i)).collect();
        app.apply_project_page(IDENTITY, "/p00/", None, first.clone(), Some("c1".into()));
        assert!(app.catalog.more_in("/p00"));
        app.load_more_chats("/p00");
        assert!(app.catalog.loading("/p00"));
        app.apply_project_page(IDENTITY, "/p00", Some("c1".into()), (5..8).map(|i| thread(&format!("a{i}"), "/p00", 50 - i)).collect(), None);
        assert!(!app.catalog.more_in("/p00") && !app.catalog.loading("/p00"));
        assert_eq!(app.threads.len(), 9);

        // A refresh of the first page (a new chat on top) keeps the three loaded beyond it.
        let mut refreshed = vec![thread("new", "/p00", 99)];
        refreshed.extend(first[..4].iter().cloned());
        app.apply_project_page(IDENTITY, "/p00", None, refreshed, Some("c1b".into()));
        assert_eq!(app.threads.len(), 10);
        assert_eq!(app.threads[1].session_id, "new");
        assert!(!app.catalog.more_in("/p00"), "the loaded tail's own end stands");

        // The next batch waits for the first pages still out, then loads by itself on scroll.
        app.load_more_projects();
        assert_eq!(app.catalog.more_projects(), 3);
        for i in 1..PROJECT_BATCH { app.apply_project_page(IDENTITY, &format!("/p{i:02}"), None, Vec::new(), None); }
        app.load_more_projects();
        assert_eq!(app.catalog.more_projects(), 0);
        app.apply_project_page("someone-else", "/p01", None, vec![thread("x", "/p01", 1)], None);
        assert_eq!(app.threads.len(), 10);
    }
}
