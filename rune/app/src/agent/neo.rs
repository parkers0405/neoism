//! Root Neo identity and transport only; its presentation belongs to the shell.
use crate::{app::{App, Connection}, daemon::Target};
#[cfg(test)]
use crate::daemon;
use std::time::{Duration, Instant};
use serde_json::Value;
use tokio::sync::oneshot;

const CHAT_ACCESS: &str = "Could not open personal chat on this system. Check that the host is online. If you only have workspace access, ask the host to share a chat pairing QR and connect to that same system from Devices.";

fn paired_workspace(target: &Target) -> bool {
    url::Url::parse(&target.url).is_ok_and(|u| u.scheme() == "wss" && u.path() == crate::device_pair::WORKSPACE)
}

#[derive(Default)]
pub(crate) struct State {
    target: Option<Target>,
    id: Option<String>,
    catalog_id: Option<String>,
    pub(super) attention: Option<String>,
    pending: Option<oneshot::Receiver<Result<Value, String>>>,
    paired_pending: Option<PairedOpen>,
    watches: std::cell::RefCell<std::collections::HashMap<String, (std::rc::Weak<()>, Option<Instant>)>>,
    workspace: String,
}

struct PairedOpen {
    loading: super::skeleton::FirstHistory,
    tab: u64,
    request: Option<u64>, // None while waiting for the paired socket.
    chat: Option<oneshot::Receiver<Option<String>>>,
    deadline: Instant,
}

pub(crate) fn session_is_neo(session: &Value) -> bool {
    ["agent", "mode", "sessionRole"].iter().any(|key| session[*key].as_str() == Some("neo"))
}

impl App {
    pub(super) fn neo_sidebar_id(&self) -> Option<&str> {
        self.neo.id.as_deref().or_else(|| self.tabs.iter().find_map(|tab| {
            let crate::tabs::TabKind::Agent { session: Some(id) } = &tab.kind else { return None };
            (self.is_neo_session(id) && !self.families.is_child(id)).then_some(id.as_str())
        })).or(self.neo.catalog_id.as_deref())
    }

    pub(super) fn sidebar_neo(&self, id: &str) -> bool {
        self.chat_first && self.neo_sidebar_id() == Some(id)
    }

    pub(super) fn note_neo_reply(&mut self, id: &str) {
        if self.sidebar_neo(id) && !self.neo_seen(id) && !self.finished.contains(id) {
            self.finished.insert(id.to_owned());
        }
    }

    // Neo isn't a regular list row, but its catalog status still matters before first open.
    pub(super) fn note_neo_summary(&mut self, id: &str, activity: Option<&str>) {
        if !self.chat_first || self.families.is_child(id) { return; }
        self.neo.catalog_id = Some(id.to_owned());
        if let Some(activity) = activity {
            self.set_streaming(id, activity == "running");
            self.note_activity(id, activity, false);
        }
    }

    pub(super) fn neo_seen(&self, id: &str) -> bool {
        matches!(&self.active_tab().kind, crate::tabs::TabKind::Agent { session: Some(s) } if s == id)
            && !crate::shells::chat_first::drawer_covers_chat(self)
            && self.settings.is_none() && self.workflows.is_none() && self.skills_page().is_none()
            && self.modal.is_none() && self.browser.is_none()
            && self.sessions.get(id).is_some_and(|s| {
                let (y, max) = s.scroll.get();
                s.shown && s.loaded && !s.resync && !s.arriving() && s.viewport_h > 0.0 && max - y <= 2.0
                    // Identical short transcripts can swap hosts without changing the visible range.
                    && (!s.visible_rows.is_empty() || (max == 0.0 && !s.messages.is_empty()))
            })
    }

    pub(crate) fn read_neo_reply(&mut self) -> bool {
        if !self.chat_first || (self.finished.is_empty() && self.neo.attention.is_none()) { return false; }
        let Some(id) = self.neo_sidebar_id() else { return false };
        let error = self.neo.attention.as_deref() == Some(id);
        if (!error && !self.finished.contains(id)) || !self.neo_seen(id) { return false; }
        let id = id.to_owned();
        if error { self.neo.attention = None; }
        self.finished.remove(&id);
        true
    }

    /// Whether the active conversation is Neo. Identity comes from agent/mode, never title.
    pub fn is_neo(&self) -> bool {
        matches!(&self.active_tab().kind, crate::tabs::TabKind::Agent { session: Some(id) } if self.is_neo_session(id))
    }

    pub(crate) fn is_neo_session(&self, id: &str) -> bool {
        self.sessions.get(id).and_then(|s| s.selection.as_ref()).is_some_and(|s| s.agent == "neo")
            || self.neo.id.as_deref() == Some(id)
    }

    /// Open/resume the server's persistent root assistant; repeated clicks are single-flight.
    pub fn open_neo(&mut self) {
        let Some(daemon) = &self.daemon else { return self.neo_error("Reconnect to this system before opening Neo.".into()); };
        let target = daemon.http_target();
        if let Some(current) = &self.server.link.current
            && crate::device_pair::is_session(&current.endpoint)
            && !target.as_ref().is_some_and(|t| t.url == current.endpoint && t.auth_token == current.auth_token) {
            self.cancel_paired_neo();
            return self.neo_error(CHAT_ACCESS.into());
        }
        if self.neo.target != target { self.neo = State { target: target.clone(), ..Default::default() }; }
        if target.as_ref().is_some_and(|t| crate::device_pair::is_session(&t.url)) {
            if !self.paired_open_current() {
                if crate::shells::chat_first::drawer_covers_chat(self) {
                    crate::shells::chat_first::close_history(self);
                }
                let loading = super::skeleton::FirstHistory::default();
                loading.request();
                self.neo.workspace = self.workspace_id.clone();
                self.neo.paired_pending = Some(PairedOpen {
                    loading,
                    tab: self.active_tab().id, request: None, chat: None, deadline: Instant::now() + Duration::from_secs(35),
                });
            }
            self.advance_paired_neo();
            return;
        }
        if let Some(id) = self.neo.id.clone() {
            self.open_neo_session(&id);
            return;
        }
        if self.neo.pending.is_some() {
            // A second click after switching local workspaces is still the same request,
            // but its eventual navigation belongs to the workspace just clicked.
            self.neo.workspace = self.workspace_id.clone();
            return;
        }
        let base = match daemon.neo_endpoint(target.as_ref()) {
            Ok(base) => base,
            Err(error) => return self.neo_error(error),
        };
        let (send, receive) = oneshot::channel();
        let wake = self.waker.clone();
        match std::thread::Builder::new().name("rune-neo".into()).spawn(move || {
            let result = tokio::runtime::Builder::new_current_thread().enable_all().build()
                .map_err(|_| "Could not start the Neo client".to_owned()).and_then(|runtime| runtime.block_on(async {
                    let (mut url, token) = base;
                    url.path_segments_mut().map_err(|_| "Invalid daemon address")?.pop_if_empty().extend(["v2", "neo", "session"]);
                    let client = reqwest::Client::builder().timeout(std::time::Duration::from_secs(30))
                        .redirect(reqwest::redirect::Policy::none()).build().map_err(|e| e.to_string())?;
                    let request = client.post(url);
                    let request = match token { Some(token) => request.bearer_auth(token), None => request };
                    let response = request.send().await.map_err(|e| e.to_string())?;
                    if !response.status().is_success() { return Err(format!("Neo could not be opened ({})", response.status())); }
                    response.json::<Value>().await.map_err(|e| e.to_string())
                }));
            if send.send(result).is_ok() && let Some(wake) = wake { wake(); }
        }) {
            Ok(_) => { self.neo.pending = Some(receive); self.neo.workspace = self.workspace_id.clone(); }
            Err(_) => self.neo_error("Could not start the Neo worker".into()),
        }
    }

    pub(crate) fn cancel_paired_neo(&mut self) {
        self.neo.paired_pending = None;
    }

    pub(super) fn resolving_neo(&self) -> Option<&super::skeleton::FirstHistory> {
        let open = self.neo.paired_pending.as_ref()?;
        if self.active_tab().id != open.tab || self.workspace_id != self.neo.workspace { return None; }
        Some(&open.loading)
    }

    pub(crate) fn paired_neo_disconnected(&mut self) {
        // A whole disconnect/reconnect can drain before the next poll.
        if self.workspace_id == self.neo.workspace && let Some(open) = &mut self.neo.paired_pending {
            open.request = None;
            open.chat = None;
        }
    }

    fn paired_open_current(&self) -> bool {
        self.neo.paired_pending.as_ref().is_some_and(|open| self.workspace_id == self.neo.workspace
            && self.active_tab().id == open.tab && self.daemon.as_ref().and_then(|d| d.http_target()) == self.neo.target)
    }

    fn advance_paired_neo(&mut self) -> bool {
        if !self.paired_open_current() {
            self.cancel_paired_neo();
            return false;
        }
        let open = self.neo.paired_pending.as_mut().unwrap();
        if Instant::now() >= open.deadline {
            let message = if open.chat.is_some() { CHAT_ACCESS }
                else if open.request.is_none() { "Could not reconnect to the paired host. Check that it is online and retry." }
                else { "Neo timed out. Update Neoism on the paired host and retry." };
            self.cancel_paired_neo();
            self.neo_error(message.into());
            return true;
        }
        let cached = self.neo.id.as_ref().is_some_and(|id| self.sessions.get(id).is_some_and(|s| s.loaded || !s.messages.is_empty()));
        if self.connection != Connection::Connected || !self.workspace_ready || self.agent_resync_due {
            open.request = None;
            open.chat = None;
            if cached && self.active_session().as_deref() == self.neo.id.as_deref() {
                self.cancel_paired_neo();
                return true;
            }
            if cached && let Some(id) = self.neo.id.clone() {
                self.cancel_paired_neo();
                self.open_neo_session(&id);
                return true;
            }
            return false;
        }
        if open.request.is_some() { return false; }
        if let Some(id) = self.neo.id.clone() {
            let loading = self.neo.paired_pending.take().unwrap().loading;
            let cached = self.sessions.get(&id).is_some_and(|s| s.loaded);
            self.open_neo_session(&id);
            self.continue_neo_loading(&id, loading);
            // A reconnect may already have subscribed and requested this head.
            if cached && !self.prefetching.contains(&id) {
                if self.stream_owner.get(&id) == Some(&id) {
                    self.send_agent(neoism_protocol::agent::AgentClientMessage::ResumeStream { session_id: id.clone() });
                } else {
                    self.follow_family(&id);
                }
                self.refresh_transcript(&id);
            }
            return true;
        }
        // The workspace dispatcher cannot open a personal session. Resolve its
        // identity on an independently authenticated socket, not the project inbox.
        if let Some(target) = self.neo.target.as_ref().filter(|t| paired_workspace(t)) {
            let chat = open.chat.get_or_insert_with(|| crate::daemon::workspace_neo(target, open.deadline, self.waker.clone()));
            return match chat.try_recv() {
                Err(oneshot::error::TryRecvError::Empty) => false,
                Ok(Some(id)) if !self.families.is_child(&id) && !self.threads.iter().any(|t| t.session_id == id)
                    && (!self.sessions.contains_key(&id) || self.is_neo_session(&id)) => {
                    self.finish_paired_neo(id);
                    true
                }
                _ => {
                    self.cancel_paired_neo();
                    self.neo_error(CHAT_ACCESS.into());
                    true
                }
            };
        }
        let request_id = uuid::Uuid::new_v4().as_u64_pair().0;
        open.request = Some(request_id);
        self.send_agent(neoism_protocol::agent::AgentClientMessage::OpenNeo { request_id });
        false
    }

    pub(super) fn paired_neo_reply(&mut self, request_id: u64, session_id: Option<String>) -> bool {
        if !self.neo.paired_pending.as_ref().is_some_and(|open| open.request == Some(request_id)) { return false; }
        if !self.paired_open_current() { self.cancel_paired_neo(); return false; }
        if let Some(id) = session_id.filter(|id| !id.is_empty()) {
            self.finish_paired_neo(id);
        } else {
            self.cancel_paired_neo();
            self.neo_error("The paired host could not open Neo. Check the host and retry.".into());
        }
        true
    }

    fn finish_paired_neo(&mut self, id: String) {
        let loading = self.neo.paired_pending.take().unwrap().loading;
        self.neo.id = Some(id.clone());
        self.open_neo_session(&id);
        self.continue_neo_loading(&id, loading);
    }

    // Like the sidebar spinner, a watch lives only as long as its mounted link.
    pub(super) fn watch_neo_task(&self, id: &str) -> std::rc::Rc<()> {
        let mut watches = self.neo.watches.borrow_mut();
        let (weak, _) = watches.entry(id.into()).or_default();
        if let Some(watch) = weak.upgrade() { return watch; }
        let watch = std::rc::Rc::new(());
        *weak = std::rc::Rc::downgrade(&watch);
        watch
    }

    pub(crate) fn refresh_neo_tasks(&mut self) {
        for (_, due) in self.neo.watches.get_mut().values_mut() { *due = None; }
    }

    pub(super) fn poll_neo_tasks(&self, tx: &mut rune::Tx) {
        if self.connection != Connection::Connected || !self.workspace_ready || !self.is_neo() { return; }
        let now = Instant::now();
        let mut budget = 3;
        self.neo.watches.borrow_mut().retain(|id, (watch, due)| {
            if watch.strong_count() == 0 { return false; }
            if due.is_none_or(|at| at <= now) && budget > 0 {
                budget -= 1;
                self.send_agent(neoism_protocol::agent::AgentClientMessage::GetNeoTaskActivity { session_id: id.clone() });
                let idle = self.thread_activity.get(id).is_some_and(|v| v == "idle");
                *due = Some(now + Duration::from_secs(if idle { 30 } else { 5 }));
            }
            tx.wake_after(due.and_then(|at| at.checked_duration_since(now)).unwrap_or(Duration::from_millis(500)));
            true
        });
    }

    pub(crate) fn poll_neo(&mut self, tx: &mut rune::Tx) -> bool {
        self.poll_neo_tasks(tx);
        if self.neo.paired_pending.is_some() {
            let changed = self.advance_paired_neo();
            if let Some(open) = &self.neo.paired_pending { tx.wake_after(open.deadline.saturating_duration_since(Instant::now())); }
            return changed;
        }
        let Some(pending) = &mut self.neo.pending else { return false; };
        let result = match pending.try_recv() {
            Ok(result) => result,
            Err(oneshot::error::TryRecvError::Empty) => return false,
            Err(oneshot::error::TryRecvError::Closed) => Err("The Neo worker stopped unexpectedly".into()),
        };
        self.neo.pending = None;
        if self.daemon.as_ref().and_then(|d| d.http_target()) != self.neo.target { self.neo = State::default(); return false; }
        match result {
            Ok(session) if session_is_neo(&session) => {
                if let Some(id) = session["id"].as_str().filter(|id| !id.is_empty()) {
                    self.neo.id = Some(id.to_owned());
                    if self.workspace_id == self.neo.workspace { self.open_neo_session(id); }
                } else { self.neo_error("Neo returned no session ID".into()); }
            }
            Ok(_) => self.neo_error("The daemon returned a non-Neo session".into()),
            Err(error) => self.neo_error(error),
        }
        true
    }

    fn continue_neo_loading(&mut self, id: &str, loading: super::skeleton::FirstHistory) {
        if let Some(s) = self.sessions.get_mut(id) && !s.loaded {
            s.first_history.continue_from(loading);
        }
    }

    fn open_neo_session(&mut self, id: &str) {
        self.hide_neo_session(id);
        let selection = self.sessions.entry(id.to_owned()).or_default().selection.get_or_insert_with(Default::default);
        selection.agent = "neo".into();
        if self.neo.target.as_ref().is_some_and(paired_workspace) {
            self.open_linked_chat(id);
        } else {
            self.open_conversation(id);
        }
        self.restore_composer_selection();
    }

    fn neo_error(&mut self, error: String) {
        self.modal = Some(crate::ui::modal::Modal::notice("Cannot open Neo", &error));
    }

    pub(super) fn workspace_neo_target(&self, id: &str) -> Option<&Target> {
        self.neo.target.as_ref().filter(|t| self.neo.id.as_deref() == Some(id) && paired_workspace(t))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use daemon::Inbound;

    fn reconnecting() -> (App, impl Fn() -> Vec<u64>) {
        let mut app = App::new();
        let (daemon, requests) = daemon::Daemon::capture_requests();
        let endpoint = "wss://phone.test/mobile-device/session".to_owned();
        daemon.retarget(Target { url: endpoint.clone(), ..Default::default() });
        app.server.link.current = Some(crate::servers::Selection { endpoint, ..Default::default() });
        app.daemon = Some(daemon);
        app.chat_first = true;
        app.connection = Connection::Reconnecting { since: Instant::now(), visible: false };
        app.sidebar = Some(crate::app::Sidebar::Conversations);
        (app, move || requests().into_iter().filter_map(|(_, v)| v["OpenNeo"]["request_id"].as_u64()).collect())
    }

    #[test]
    fn workspace_neo_uses_personal_id_on_original_project_socket() {
        let mut app = App::new();
        let (daemon, requests) = daemon::Daemon::capture_requests();
        let target = Target { url: "wss://desktop.test:8443/mobile-device/workspace#pin".into(), auth_token: Some("device".into()), ..Default::default() };
        daemon.retarget(target.clone());
        app.daemon = Some(daemon.clone());
        app.chat_first = true;
        app.open_conversation("build");
        app.tabs[app.active].draft.text = "unfinished".into();
        let workspace = app.workspace_id.clone();
        app.workspace_ready = false;
        app.open_neo();
        let (send, receive) = oneshot::channel();
        app.neo.paired_pending.as_mut().unwrap().chat = Some(receive);
        app.connection = Connection::Connected;
        app.workspace_ready = true;
        send.send(Some("personal".into())).unwrap();
        assert!(app.advance_paired_neo());
        assert!(app.is_neo());
        assert_eq!(app.workspace_id, workspace);
        assert!(app.sessions.contains_key("build"));
        assert!(daemon.http_target() == Some(target));
        app.submit_prompt("personal", "Hello".into());
        let sent = requests();
        assert!(sent.iter().all(|(_, m)| m.get("OpenNeo").is_none()));
        assert!(sent.iter().any(|(_, m)| m["GetHistory"]["session_id"] == "personal"));
        assert!(sent.iter().any(|(f, m)| *f == daemon::Family::Agent && m["SubmitPrompt"]["mode"] == "neo"
            && m["SubmitPrompt"]["session_id"] == "personal"));
        daemon.retarget(Target { url: "wss://other.test/mobile-device/workspace".into(), ..Default::default() });
        app.submit_prompt("personal", "private".into());
        assert!(requests().is_empty());
        daemon.retarget(app.neo.target.clone().unwrap());
        app.open_conversation("build");
        assert_eq!(app.active_tab().draft.text, "unfinished");
        assert!(!app.is_neo());
    }

    #[test]
    fn workspace_neo_denial_and_target_change_leave_project_alone() {
        for stale in [false, true] {
            let mut app = App::new();
            let (daemon, requests) = daemon::Daemon::capture_requests();
            daemon.retarget(Target { url: "wss://desktop.test/mobile-device/workspace".into(), ..Default::default() });
            app.daemon = Some(daemon.clone());
            app.connection = Connection::Connected;
            app.workspace_ready = !stale;
            let tab = app.active_tab().id;
            app.open_neo();
            if stale {
                let (send, receive) = oneshot::channel();
                app.neo.paired_pending.as_mut().unwrap().chat = Some(receive);
                send.send(Some("wrong".into())).unwrap();
                daemon.retarget(Target { url: "wss://other.test/mobile-device/workspace".into(), ..Default::default() });
                app.workspace_ready = true;
                assert!(!app.advance_paired_neo());
            }
            assert_eq!(app.modal.is_some(), !stale);
            assert!(app.neo.paired_pending.is_none() && app.neo.id.is_none());
            assert_eq!(app.active_tab().id, tab);
            assert!(requests().is_empty());
        }
    }

    #[test]
    fn paired_tap_waits_for_ready_and_retries_only_a_lost_request() {
        let (mut app, opens) = reconnecting();
        let mut tx = rune::Tx::default();
        app.open_neo();
        app.open_neo();
        app.poll_neo(&mut tx);
        assert!(opens().is_empty() && app.modal.is_none());
        app.apply_inbound(Inbound::Connected { again: true });
        app.poll_neo(&mut tx);
        app.poll_neo(&mut tx);
        let [first] = opens()[..] else { panic!("expected one open") };
        app.apply_inbound(Inbound::Disconnected("lost".into()));
        app.apply_inbound(Inbound::Connected { again: true });
        app.poll_neo(&mut tx);
        let [second] = opens()[..] else { panic!("expected one retry") };
        assert!(!app.paired_neo_reply(first, Some("stale".into())));
        assert!(app.paired_neo_reply(second, Some("personal".into())));
        assert_eq!(app.active_session().as_deref(), Some("personal"));
        assert!(app.modal.is_none());
    }

    #[test]
    fn paired_open_cancels_on_sidebar_exit_host_change_or_chat_selection() {
        let (mut app, opens) = reconnecting();
        app.open_neo();
        crate::shells::chat_first::close_history(&mut app);
        app.apply_inbound(Inbound::Connected { again: true });
        app.poll_neo(&mut rune::Tx::default());
        assert!(opens().is_empty());
        app.open_neo();
        let request = opens()[0];
        app.open_conversation("other");
        assert!(!app.paired_neo_reply(request, Some("late".into())));
        app.apply_inbound(Inbound::Disconnected("lost".into()));
        app.open_neo();
        app.daemon.as_ref().unwrap().retarget(Target { url: "wss://other.test/mobile-device/session".into(), ..Default::default() });
        app.apply_inbound(Inbound::Connected { again: true });
        app.poll_neo(&mut rune::Tx::default());
        assert!(opens().is_empty() && app.modal.is_none());
        assert_eq!(app.active_session().as_deref(), Some("other"));
    }

    #[test]
    fn paired_open_reports_timeout_and_host_refusal() {
        let (mut app, opens) = reconnecting();
        app.open_neo();
        app.neo.paired_pending.as_mut().unwrap().deadline = Instant::now();
        assert!(app.poll_neo(&mut rune::Tx::default()));
        assert!(app.modal.take().is_some());
        app.apply_inbound(Inbound::Connected { again: true });
        app.poll_neo(&mut rune::Tx::default());
        assert!(opens().is_empty());
        app.open_neo();
        assert!(app.paired_neo_reply(opens()[0], None));
        assert!(app.modal.is_some() && !app.is_neo());
    }

    #[test]
    fn paired_neo_reopen_refreshes_the_existing_tab() {
        use neoism_protocol::agent::AgentServerMessage as M;
        let mut app = App::new();
        let (daemon, requests) = daemon::Daemon::capture_requests();
        daemon.retarget(Target { url: "wss://phone.test/mobile-device/session".into(), ..Default::default() });
        app.daemon = Some(daemon);
        app.connection = crate::app::Connection::Connected;
        app.workspace_ready = true;
        app.chat_first = true;
        app.open_neo();
        let request_id = requests()[0].1["OpenNeo"]["request_id"].as_u64().unwrap();
        app.apply_agent(M::NeoOpened { request_id, session_id: Some("personal".into()) });
        let count = |kind: &str| requests().iter().filter(|(_, v)| v[kind]["session_id"] == "personal").count();
        assert_eq!(count("GetHistory"), 1);
        app.apply_agent(M::HistoryChunk { session_id: "personal".into(), messages: vec![], next_cursor: None });
        let tab = app.active_tab().id;
        app.tabs[app.active].draft.text = "unsent".into();
        app.open_neo();
        assert_eq!(count("GetHistory"), 1, "cached identity isn't a fresh transcript");
        assert_eq!(app.active_tab().id, tab);
        assert_eq!(app.active_tab().draft.text, "unsent");
        app.apply_agent(M::HistoryChunk { session_id: "personal".into(), messages: vec![], next_cursor: None });
        app.apply_inbound(Inbound::Disconnected("lost".into()));
        app.open_neo();
        assert!(requests().is_empty() && app.modal.is_none());
        app.agent_resync_due = true;
        app.connection = Connection::Connected;
        app.workspace_chat_ready();
        app.poll_neo(&mut rune::Tx::default());
        assert_eq!(count("GetHistory"), 1, "reuse the reconnect refresh");
        assert_eq!(app.active_tab().draft.text, "unsent");
    }

    #[test]
    fn paired_neo_resumes_once_and_ignores_stale_replies() {
        use neoism_protocol::agent::AgentServerMessage::NeoOpened;
        let mut app = App::new();
        let (daemon, requests) = daemon::Daemon::capture_requests();
        daemon.retarget(Target { url: "wss://phone.test:8443/mobile-device/session".into(), ..Default::default() });
        app.daemon = Some(daemon.clone());
        app.connection = crate::app::Connection::Connected;
        app.workspace_ready = true;
        app.open_neo();
        app.open_neo();
        let sent = requests();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].0, daemon::Family::Agent);
        let request_id = sent[0].1["OpenNeo"]["request_id"].as_u64().unwrap();
        assert!(!app.apply_agent(NeoOpened { request_id: request_id ^ 1, session_id: Some("wrong".into()) }));
        assert!(app.apply_agent(NeoOpened { request_id, session_id: Some("root-neo".into()) }));
        assert!(app.is_neo());
        let tab = app.active_tab().id;
        app.open_neo();
        assert_eq!(app.active_tab().id, tab);
        assert!(requests().iter().all(|(_, v)| v.get("OpenNeo").is_none()));
        daemon.retarget(Target { url: "wss://second.test/mobile-device/session".into(), ..Default::default() });
        app.open_neo();
        let request_id = requests()[0].1["OpenNeo"]["request_id"].as_u64().unwrap();
        daemon.retarget(Target { url: "wss://third.test/mobile-device/session".into(), ..Default::default() });
        assert!(!app.apply_agent(NeoOpened { request_id, session_id: Some("stale".into()) }));
        assert!(!app.sessions.contains_key("stale"));
    }
    #[test]
    fn neo_connection_commands_open_local_pickers_without_sending_prompts() {
        use crate::agent::slash::Kind;
        use neoism_protocol::agent::AgentClientMessage as Client;
        let mut app = App::new();
        app.chat_first = true;
        app.open_neo_session("root-neo");
        for (command, kind) in [("/connect", Kind::Connect), ("/mcp", Kind::Mcp)] {
            app.agent_sent.borrow_mut().clear();
            app.tabs[app.active].draft.text = command.into();
            assert!(app.submit_command(&mut rune::Tx::default()));
            assert_eq!(app.composer.picker.as_ref().unwrap().kind, kind);
            let sent = app.agent_sent.borrow();
            assert_eq!(sent.len(), 1);
            assert!(matches!(serde_json::from_str::<Client>(&sent[0]).unwrap(),
                Client::ConnectListProviders { .. } | Client::ShowMcp { .. }));
        }
    }
    #[test]
    fn typing_hands_off_to_first_visible_reply_during_streaming() {
        let mut app = App::new();
        app.neo_lights.reduced = false;
        app.load_fixture("root-neo", "Neo", r#"[
            {"id":"q","kind":"User","role":"User","text":"Hello"},
            {"id":"a","kind":"Assistant","role":"Assistant","text":"Hi","usage":{"input":2717,"output":0,"total":2717}}
        ]"#);
        app.neo.id = Some("root-neo".into());
        let session = app.sessions.get_mut("root-neo").unwrap();
        session.context_limit = Some(1_000_000);
        session.streaming = true;
        let reply = session.messages.pop().unwrap();
        assert!(app.tick_activity().0);
        for i in 0..60 { app.tick_neo_lights(i as f64 / 60.0, true); }
        app.sessions.get_mut("root-neo").unwrap().messages.push(reply);
        assert!(!app.tick_activity().0);
        app.tick_neo_lights(1.0, false);
        assert_eq!(app.neo_lights.arriving.as_deref(), Some("a"));
        assert_eq!(app.context_label().as_deref(), Some("2717 (<1%)"));
    }
    #[test]
    fn neo_uses_default_until_a_session_model_is_selected() {
        let mut app = App::new();
        app.update_default_model(Some("local/one"));
        app.open_neo_session("root-neo");
        assert_eq!(app.composer.selection.model, "local/one");
        assert_ne!(app.model, "Select model");
        app.composer.selection.model = "local/two".into();
        app.update_default_model(Some("local/three"));
        assert_eq!(app.composer.selection.model, "local/two");
    }
    #[test]
    fn identity_is_metadata_not_title_or_delegation() {
        for key in ["agent", "mode", "sessionRole"] { assert!(session_is_neo(&serde_json::json!({(key): "neo"}))); }
        assert!(!session_is_neo(&serde_json::json!({"title":"Neo", "neoSessionId":"parent"})));
    }

    #[test]
    fn root_endpoint_retains_daemon_origin_but_never_a_workspace_scope() {
        let target = Target { url: "ws://127.0.0.1:9878/proxy/session".into(), auth_token: Some("operator".into()), pairing_token: None };
        let (url, token) = daemon::root_agent_http_endpoint(Some(&target)).unwrap();
        assert_eq!(url.as_str(), "http://127.0.0.1:9878/proxy/agent/system");
        assert_eq!(token.as_deref(), Some("operator"));
        assert!(url.query().is_none());
        assert!(!url.path().contains("workspaces"));
    }

    #[test]
    fn reopening_reuses_the_tab_and_posts_neo_despite_a_stale_composer_mode() {
        let mut app = App::new();
        app.neo.id = Some("root-neo".into());
        app.open_neo_session("root-neo");
        let tab = app.active_tab().id;
        let count = app.tabs.len();
        app.open_neo_session("root-neo");
        assert_eq!(app.tabs.len(), count);
        assert_eq!(app.active_tab().id, tab);
        assert!(app.is_neo());
        assert_eq!(app.tab_title(app.active_tab()), "Neo");
        app.composer.selection.agent = "plan".into();
        app.submit_prompt("root-neo", "Hello".into());
        assert!(app.agent_sent.borrow().iter().filter_map(|s| serde_json::from_str::<neoism_protocol::agent::AgentClientMessage>(s).ok())
            .any(|m| matches!(m, neoism_protocol::agent::AgentClientMessage::SubmitPrompt { mode: Some(mode), .. } if mode == "neo")));
        assert!(app.threads.iter().all(|t| t.session_id != "root-neo"));
    }

    #[test]
    fn fixtures_can_select_neo_using_session_agent_mode() {
        let mut app = App::new();
        app.load_fixture("fixture", "Not an identity", "[]");
        app.sessions.get_mut("fixture").unwrap().selection.get_or_insert_with(Default::default).agent = "neo".into();
        assert!(app.is_neo());
        assert_eq!(app.tab_title(app.active_tab()), "Neo");
    }
}