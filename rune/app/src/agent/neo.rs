//! Root Neo identity and transport only; its presentation belongs to the shell.
use crate::{app::{App, Connection}, daemon::Target};
use crate::daemon;
use neoism_protocol::agent::{AgentClientMessage as Request, AgentServerMessage as Reply};
use std::time::{Duration, Instant};
use serde_json::Value;
use tokio::sync::oneshot;

const CHAT_ACCESS: &str = "Could not open personal chat on this system. Check that the host is online. If you only have workspace access, ask the host to share a chat pairing QR and connect to that same system from Devices.";

fn paired_workspace(target: &Target) -> bool {
    url::Url::parse(&target.url).is_ok_and(|u| u.scheme() == "wss" && u.path() == crate::device_pair::WORKSPACE)
}

#[derive(Default)]
pub(crate) struct State {
    pub(crate) host_id: Option<String>,
    pub(crate) preview_resolution: Option<&'static str>,
    pub(crate) greeting: crate::ui::neo::Greeting,
    target: Option<Target>,
    id: Option<String>,
    catalog_id: Option<String>,
    pub(crate) attention: Option<String>,
    pending: Option<oneshot::Receiver<Result<Value, String>>>,
    paired_pending: Option<PairedOpen>,
    chat: Option<PersonalChat>,
    pub(super) defaults: Option<super::slash::Selection>,
    rejected: std::collections::VecDeque<(u64, String, Vec<super::attach::Attached>)>,
    watches: std::cell::RefCell<std::collections::HashMap<String, (std::rc::Weak<()>, Option<Instant>)>>,
    workspace: String,
}

impl State {
    pub(crate) fn catalog_session(&self) -> Option<&str> { self.id.as_deref().or(self.catalog_id.as_deref()) }
}

mod leader;
pub(crate) use leader::{Continuity, Journal, Owner, Resolution};

struct PairedOpen {
    loading: super::skeleton::FirstHistory,
    tab: u64,
    request: Option<u64>, // None while waiting for the paired socket.
    deadline: Instant,
}

struct PersonalChat {
    client: daemon::Daemon,
    inbox: daemon::Inbox,
    connected: bool,
}

#[cfg(test)]
mod switch_cost;

impl State {
    pub(crate) fn personal_backlog(&self) -> usize {
        self.chat.as_ref().map_or(0, |chat| chat.inbox.lock().unwrap().len())
    }
}

impl PersonalChat {
    fn start(target: Target, wake: Option<rune::Waker>) -> Self {
        let (client, inbox) = daemon::Daemon::start_to(Some(target), move || if let Some(w) = &wake { w(); });
        Self { client, inbox, connected: false }
    }
}

pub(crate) fn session_is_neo(session: &Value) -> bool {
    ["agent", "mode", "sessionRole"].iter().any(|key| session[*key].as_str() == Some("neo"))
}

impl App {
    pub(crate) fn neo_sidebar_id(&self) -> Option<&str> {
        self.neo.id.as_deref().or_else(|| self.tabs.iter().find_map(|tab| {
            let crate::tabs::TabKind::Agent { session: Some(id) } = &tab.kind else { return None };
            (self.is_neo_session(id) && !self.families.is_child(id)).then_some(id.as_str())
        })).or(self.neo.catalog_id.as_deref())
    }

    pub(super) fn sidebar_neo(&self, id: &str) -> bool {
        self.neo_sidebar_id() == Some(id)
    }

    pub(super) fn note_neo_reply(&mut self, id: &str) {
        if self.sidebar_neo(id) && !self.neo_seen(id) && !self.finished.contains(id) {
            self.finished.insert(id.to_owned());
        }
    }

    // Neo isn't a regular list row, but its catalog status still matters before first open.
    pub(super) fn note_neo_summary(&mut self, id: &str, activity: Option<&str>) {
        if self.families.is_child(id) { return; }
        self.neo.catalog_id = Some(id.to_owned());
        if let Some(activity) = activity {
            self.apply_catalog_activity(id, activity, false);
        }
    }

    pub(super) fn neo_seen(&self, id: &str) -> bool {
        !self.mobile_pairing.background && matches!(&self.active_tab().kind, crate::tabs::TabKind::Agent { session: Some(s) } if s == id)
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
        if self.finished.is_empty() && self.neo.attention.is_none() { return false; }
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

    pub(crate) fn press_neo(&mut self, clock: f64, poke: bool) {
        if self.mobile_pairing.all { return self.request_leader(); }
        self.conv_query.focused = false;
        let drawer = crate::shells::chat_first::drawer_covers_chat(self);
        let selected = self.is_neo() && self.active_session().is_some_and(|id| self.sidebar_neo(&id));
        // A poke on the selected root is not another open, history load or tab switch.
        if selected && self.resolving_neo().is_none() && self.neo.pending.is_none() {
            crate::shells::chat_first::select_chat_from_history(self);
        } else if !self.paired_open_current() {
            self.open_neo();
        }
        if !self.neo_lights.reduced {
            self.neo.greeting.press(clock, poke && !drawer, drawer);
        }
    }

    /// Open/resume the server's persistent root assistant; repeated clicks are single-flight.
    pub fn open_neo(&mut self) {
        if self.mobile_pairing.all { return self.request_leader(); }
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
                    tab: self.active_tab().id, request: None, deadline: Instant::now() + Duration::from_secs(35),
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
        // The profile subscription outlives an open request, including cancellation.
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
            let message = if self.neo.chat.is_some() { CHAT_ACCESS }
                else if open.request.is_none() { "Could not reconnect to the paired host. Check that it is online and retry." }
                else { "Neo timed out. Update Neoism on the paired host and retry." };
            self.cancel_paired_neo();
            self.neo_error(message.into());
            return true;
        }
        let cached = self.neo.id.as_ref().is_some_and(|id| self.sessions.get(id).is_some_and(|s| s.loaded || !s.messages.is_empty()));
        if self.connection != Connection::Connected || !self.workspace_ready || self.agent_resync_due {
            open.request = None;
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
        // Keep the authenticated chat link for the lifetime of the personal stream.
        if let Some(target) = self.neo.target.as_ref().filter(|t| paired_workspace(t)) {
            let Some(chat_target) = daemon::workspace_chat(target) else {
                self.cancel_paired_neo();
                self.neo_error(CHAT_ACCESS.into());
                return true;
            };
            let wake = self.waker.clone();
            let chat = self.neo.chat.get_or_insert_with(|| PersonalChat::start(chat_target, wake));
            if chat.connected {
                let request_id = uuid::Uuid::new_v4().as_u64_pair().0;
                open.request = Some(request_id);
                chat.client.agent(&Request::OpenNeo { request_id });
            }
            return false;
        }
        let request_id = uuid::Uuid::new_v4().as_u64_pair().0;
        open.request = Some(request_id);
        self.send_agent(neoism_protocol::agent::AgentClientMessage::OpenNeo { request_id });
        false
    }

    pub(super) fn paired_neo_reply(&mut self, request_id: u64, session_id: Option<String>) -> bool {
        if self.neo.chat.is_some() { return false; }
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
        if self.mobile_pairing.all { return; }
        self.neo.id = Some(id.clone());
        self.open_neo_session(&id);
        if let Some(client) = self.personal_client() {
            client.agent(&Request::GetConfigDefaults { directory: None });
        }
        self.continue_neo_loading(&id, loading);
    }

    pub(crate) fn refresh_personal_selection(&self) {
        let Some(id) = self.neo.id.as_ref().filter(|id| self.workspace_neo_target(id).is_some() && self.sessions.contains_key(*id)) else { return };
        if let Some(client) = self.personal_client() {
            client.agent(&Request::GetConfigDefaults { directory: None });
            client.agent(&Request::SwitchThread { session_id: id.clone() });
        }
    }

    // Never merge two drafts or replay a rejection. If the user has already
    // started another message, restore this one after they send that draft.
    pub(super) fn recover_personal_draft(&mut self, id: &str, rejected: Option<(u64, String, Vec<super::attach::Attached>)>) {
        if self.workspace_neo_target(id).is_none() || !self.personal_current() { return; }
        let Some(tab) = self.tabs.iter_mut().find(|tab| matches!(&tab.kind,
            crate::tabs::TabKind::Agent { session: Some(s) } if s == id)) else { return };
        if let Some(draft) = rejected.filter(|draft| draft.0 == tab.id) { self.neo.rejected.push_back(draft); }
        if !tab.draft.text.is_empty() || self.attach.pending.get(&tab.id).is_some_and(|v| !v.is_empty()) { return; }
        let Some(at) = self.neo.rejected.iter().position(|draft| draft.0 == tab.id) else { return };
        let (_, text, files) = self.neo.rejected.remove(at).unwrap();
        tab.draft.replace_text(&text);
        for file in &files {
            if let Some(start) = text.find(&file.token) {
                tab.draft.replace_with_pill(start..start + file.token.len(), format!("attachment:{}", file.token), &file.token);
            }
        }
        if !files.is_empty() { self.attach.pending.insert(tab.id, files); }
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

    pub(crate) fn poll_neo_until(&mut self, tx: &mut rune::Tx, deadline: Instant) -> bool {
        let personal = self.sync_workspace_profile() | self.poll_personal_until(deadline);
        if self.neo.personal_backlog() != 0 {
            tx.wake_after(Duration::ZERO);
        }
        self.poll_neo_tasks(tx);
        if self.neo.paired_pending.is_some() {
            let changed = self.advance_paired_neo();
            if let Some(open) = &self.neo.paired_pending { tx.wake_after(open.deadline.saturating_duration_since(Instant::now())); }
            return changed || personal;
        }
        let Some(pending) = &mut self.neo.pending else { return personal; };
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
                    if self.mobile_pairing.all { return true; }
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

    fn personal_current(&self) -> bool {
        self.workspace_id == self.neo.workspace && self.daemon.as_ref().and_then(|d| d.http_target()) == self.neo.target
            && self.server.link.current.as_ref().is_none_or(|s| self.neo.target.as_ref().is_some_and(|t| s.endpoint == t.url && s.auth_token == t.auth_token))
    }

    pub(super) fn paired_neo_stream(&self, id: &str) -> bool {
        self.workspace_neo_target(id).is_some() || (self.paired_chat_device() && self.is_neo_session(id))
    }

    pub(crate) fn personal_client(&self) -> Option<&daemon::Daemon> {
        self.neo.chat.as_ref().filter(|c| c.connected && self.personal_current()).map(|c| &c.client)
    }

    // Keep the link identity while offline, but never substitute the Build link.
    pub(super) fn image_link(&self, id: &str) -> Option<(&daemon::Daemon, bool, bool)> {
        let main = self.daemon.as_ref()?;
        if paired_workspace(&main.http_target()?) && self.is_neo_session(id) {
            self.workspace_neo_target(id)?;
            let chat = self.neo.chat.as_ref().filter(|_| self.personal_current())?;
            Some((&chat.client, true, chat.connected))
        } else {
            if self.workspace_neo_target(id).is_some() { return None; }
            Some((main, false, self.connection == Connection::Connected))
        }
    }

    pub(super) fn route_personal(&self, message: &Request) -> bool {
        let id = match message {
            Request::SwitchThread { session_id } | Request::ResumeStream { session_id }
            | Request::StopStream { session_id } | Request::GetHistory { session_id, .. }
            | Request::GetChatImage { session_id, .. } | Request::CancelInflight { session_id, .. }
            | Request::GetNeoTaskActivity { session_id } => session_id,
            _ => return false,
        };
        if self.workspace_neo_target(id).is_none() { return false; }
        // A disconnected personal link must never fall through to Build.
        if let Some(client) = self.personal_client() { client.agent(message); }
        true
    }

    // The sidebar needs the host identity even when the active tab is Build.
    fn sync_workspace_profile(&mut self) -> bool {
        if self.mobile_pairing.all { return false; }
        let Some(selection) = self.server.link.current.as_ref() else { return false };
        if !self.workspace_profile_device() { return false; }
        let mut changed = false;
        if !self.neo_lights.follows_host() {
            self.neo_lights.set_paired(Some(Default::default()));
            changed = true;
        }
        if self.neo.chat.is_some() { return changed; }
        let Some(target) = self.daemon.as_ref().and_then(|d| d.http_target()) else { return changed };
        if target.url != selection.endpoint || target.auth_token != selection.auth_token { return changed; }
        let Some(chat) = daemon::workspace_chat(&target) else { return changed };
        if self.neo.target.as_ref() != Some(&target) {
            self.neo = State { target: Some(target), workspace: self.workspace_id.clone(), ..Default::default() };
        }
        self.neo.chat = Some(PersonalChat::start(chat, self.waker.clone()));
        true
    }

    #[cfg(test)]
    fn poll_personal_chat(&mut self) -> bool {
        self.poll_personal_until(Instant::now() + Duration::from_secs(1))
    }

    pub(crate) fn poll_personal_until(&mut self, deadline: Instant) -> bool {
        use daemon::Inbound;
        let Some(chat) = &self.neo.chat else { return false };
        if !self.personal_current() {
            self.neo = State::default();
            self.neo_profile = Default::default();
            self.neo_lights.rename = None;
            self.neo_lights.set_paired(self.workspace_profile_device().then(Default::default));
            return true;
        }
        // A separate socket can accumulate a full backlog while UIKit is suspended.
        // Leave the tail in FIFO order and never hold its lock across a handler.
        let inbox = chat.inbox.clone();
        let mut changed = false;
        for i in 0..16 {
            if i > 0 && Instant::now() >= deadline { break; }
            let Some(chat) = &mut self.neo.chat else { break };
            if !std::sync::Arc::ptr_eq(&inbox, &chat.inbox) { break; }
            let Some(event) = inbox.lock().unwrap().pop_front() else { break };
            match event {
                Inbound::Disconnected(_) => {
                    self.neo_profile.disconnect();
                    changed = true;
                    chat.connected = false;
                    if let Some(id) = &self.neo.id && let Some(s) = self.sessions.get_mut(id) {
                        // A lost older-page request must not block the new head.
                        s.loading_older = false;
                        self.prefetching.remove(id);
                    }
                    if let Some(open) = &mut self.neo.paired_pending { open.request = None; }
                }
                Inbound::Connected { .. } | Inbound::Woke => {
                    if !chat.connected { self.neo_profile.disconnect(); }
                    chat.connected = true;
                    self.retry_personal_images();
                    changed = true;
                    if let Some(id) = self.neo.id.clone().filter(|id| self.sessions.contains_key(id)) {
                        self.refresh_personal_selection();
                        self.send_agent(Request::ResumeStream { session_id: id.clone() });
                        self.refresh_transcript(&id);
                    }
                    self.flush_chat_prompts();
                }
                Inbound::Agent(reply) if chat.connected => match *reply {
                    Reply::ConfigDefaults { model, thinking, .. } if self.neo.id.is_some() => {
                        // Host-wide defaults on the personal socket are not Build's directory defaults.
                        self.neo.defaults = Some(super::slash::Selection {
                            model: model.unwrap_or_default(), thinking: thinking.unwrap_or_default(), ..Default::default()
                        });
                        if self.is_neo() { self.sync_chips(); changed = true; }
                    }
                    msg @ Reply::ProviderState { authoritative: true, .. } => {
                        if let Reply::ProviderState { session_id, .. } = &msg
                            && self.neo.id.as_ref() == Some(session_id) && self.sessions.contains_key(session_id) {
                            self.apply_agent(msg);
                            changed = true;
                        }
                    }
                    Reply::NeoProfile { session, avatar, request_id, error } => {
                        changed |= self.accept_neo_profile(session, avatar, request_id, error);
                    }
                    Reply::NeoAppearance(avatar) if !self.neo_profile.ready() => {
                        self.neo_lights.set_paired(Some(avatar));
                        changed = true;
                    }
                    Reply::NeoOpened { request_id, session_id } if self.paired_open_current()
                        && self.neo.paired_pending.as_ref().unwrap().request == Some(request_id) => {
                        if let Some(id) = session_id.filter(|id| !id.is_empty() && id.len() <= 128
                            && id.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
                            && !self.families.is_child(id) && !self.threads.iter().any(|t| &t.session_id == id)
                            && (!self.sessions.contains_key(id) || self.is_neo_session(id))) {
                            self.finish_paired_neo(id);
                        } else {
                            self.cancel_paired_neo();
                            self.neo_error(CHAT_ACCESS.into());
                        }
                        changed = true;
                    }
                    Reply::Error { .. } => {
                        if let Some(id) = &self.neo.id {
                            self.prefetching.remove(id);
                            if let Some(s) = self.sessions.get_mut(id) {
                                s.loading_older = false;
                                if !s.loaded { s.first_history.fail(); }
                            }
                        } else if self.paired_open_current() {
                            self.cancel_paired_neo();
                            self.neo_error(CHAT_ACCESS.into());
                        }
                        changed = true;
                    }
                    Reply::ChatImage { session_id, source, bytes, preview } if self.neo.id.as_ref() == Some(&session_id) && self.sessions.contains_key(&session_id) => {
                        if preview { self.apply_chat_preview(&session_id, &source, bytes); }
                        else { self.apply_chat_image(&session_id, &source, bytes); }
                        changed = true;
                    }
                    msg if personal_event(&msg).is_some_and(|id| self.neo.id.as_deref() == Some(id) && self.sessions.contains_key(id)) => {
                        changed |= self.apply_agent(msg);
                    }
                    _ => {}
                },
                _ => {}
            }
        }
        changed
    }
}

// Profile events are socket-scoped above. Only this session's transcript belongs here.
fn personal_event(message: &Reply) -> Option<&str> {
    use Reply::*;
    match message {
        HistoryChunk { session_id, .. } | ChatImage { session_id, .. }
        | MessageStart { session_id, .. } | ContentDelta { session_id, .. } | MessageEnd { session_id, .. }
        | SessionEvent { session_id, .. } | MessageUpdated { session_id, .. } | PartRemoved { session_id, .. }
        | SessionIdle { session_id } | RuntimeSnapshot { session_id, .. } | StreamingState { session_id, .. }
        | BackgroundTasksUpdated { session_id, .. } | Notice { session_id, .. } | QueueUpdate { session_id, .. }
        | UsageUpdate { session_id, .. } | TodoUpdate { session_id, .. } | Compaction { session_id, .. }
        | SubagentUpdate { session_id, .. } | SubagentMetadata { session_id, .. }
        | ToolUseRequest { session_id, .. } | ToolUseResult { session_id, .. }
        | PermissionRemoved { session_id, .. } | QuestionRemoved { session_id, .. } | QuestionAsked { session_id, .. }
        | PermissionsUpdated { session_id, .. } | QuestionsUpdated { session_id, .. } => Some(session_id),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    #[ignore = "loopback TLS fixture requires OpenSSL 3+"]
    fn workspace_neo_profile_before_open_reconnect_and_switch() {
        use serde_json::json;
        use tungstenite::Message;
        use neoism_protocol::agent::{NeoAvatar, NeoProfileChange, NeoProfileUpdate};
        let (listener, mut target, tls) = daemon::cleanup_tests::paired_tls_fixture();
        target.url = target.url.replace("/session#", "/workspace#");
        let (advance, wait) = std::sync::mpsc::channel();
        let host = std::thread::spawn(move || {
            for pass in 0..2 {
                let tcp = listener.accept().unwrap().0;
                tcp.set_read_timeout(Some(Duration::from_secs(6))).unwrap();
                let socket = rustls::StreamOwned::new(rustls::ServerConnection::new(tls.clone()).unwrap(), tcp);
                let mut ws = tungstenite::accept(socket).unwrap();
                let hello: Value = serde_json::from_str(ws.read().unwrap().to_text().unwrap()).unwrap();
                assert_eq!(hello["Workspace"]["message"]["Hello"]["neo_profile"], true);
                ws.send(Message::text(json!({"WorkspaceReply":{"request_id":0,"message":{"HelloAck":{"accepted":true}}}}).to_string())).unwrap();
                let mut avatar = NeoAvatar::default();
                avatar.name = format!("Host{pass}");
                avatar.look.shape = 4 + pass;
                let snapshot = |session: usize, avatar: &NeoAvatar, request_id: u64| Message::text(json!({"AgentReply":{"request_id":request_id,"message":{"NeoProfile":{
                    "session":format!("link{session}"),"avatar":avatar,"request_id":request_id,"error":null
                }}}}).to_string());
                ws.send(snapshot(pass, &avatar, 0)).unwrap();
                if pass == 0 {
                    let frame: Value = serde_json::from_str(ws.read().unwrap().to_text().unwrap()).unwrap();
                    let edit: NeoProfileUpdate = serde_json::from_value(frame["NeoProfile"]["message"].clone()).unwrap();
                    assert_eq!(edit.session, "link0");
                    assert_eq!(edit.expected, avatar);
                    edit.change.apply(&mut avatar).unwrap();
                    ws.send(snapshot(pass, &avatar, frame["NeoProfile"]["request_id"].as_u64().unwrap())).unwrap();
                } else {
                    ws.send(snapshot(0, &NeoAvatar::default(), 0)).unwrap();
                }
                wait.recv_timeout(Duration::from_secs(8)).unwrap();
            }
        });
        let mut app = App::new();
        let mut local = NeoAvatar::default();
        local.name = "Local".into();
        app.neo_lights.set_local(local.clone());
        let (workspace, requests) = daemon::Daemon::capture_requests();
        workspace.retarget(target.clone());
        app.server.link.current = Some(crate::servers::Selection { endpoint: target.url, auth_token: target.auth_token, ..Default::default() });
        app.daemon = Some(workspace.clone());
        app.connection = Connection::Connected;
        app.workspace_ready = true;
        assert!(app.sync_workspace_profile());
        assert_ne!(app.neo_lights.name, "Local");
        let until = |app: &mut App, expected: &str| {
            let start = Instant::now();
            while app.neo_lights.name != expected {
                app.poll_personal_chat();
                assert!(start.elapsed() < Duration::from_secs(6));
                std::thread::sleep(Duration::from_millis(10));
            }
        };
        until(&mut app, "Host0");
        assert_eq!(app.neo_lights.look.shape, 4);
        assert!(app.neo.id.is_none());
        app.edit_neo_profile(NeoProfileChange::Name("Updated".into()));
        until(&mut app, "Updated");
        advance.send(()).unwrap();
        until(&mut app, "Host1");
        assert_eq!(app.neo_lights.look.shape, 5);
        assert!(!app.accept_neo_profile("link0".into(), local.clone(), 0, None));
        assert!(!app.apply_agent(Reply::NeoAppearance(local.clone())));
        assert_eq!(app.neo_lights.name, "Host1");
        app.server.link.current = None;
        app.daemon = None;
        app.poll_personal_chat();
        advance.send(()).unwrap();
        host.join().unwrap();
        assert!(requests().is_empty());
        assert_eq!(app.neo_lights.avatar(), local);
        assert!(!app.neo_profile.ready());
    }

    #[test]
    #[ignore = "loopback TLS fixture requires OpenSSL 3+"]
    fn workspace_neo_tls_history_denial_and_reconnect() {
        use serde_json::json;
        use tungstenite::{Message, handshake::server::{Request as Upgrade, Response}};
        let (listener, mut target, tls) = daemon::cleanup_tests::paired_tls_fixture();
        target.url = target.url.replace("/session#", "/workspace#");
        let (advance, wait) = std::sync::mpsc::channel();
        let host = std::thread::spawn(move || {
            for pass in 0..2 {
                let tcp = listener.accept().unwrap().0;
                tcp.set_read_timeout(Some(Duration::from_secs(8))).unwrap();
                let socket = rustls::StreamOwned::new(rustls::ServerConnection::new(tls.clone()).unwrap(), tcp);
                let mut ws = tungstenite::accept_hdr(socket, |req: &Upgrade, response: Response| {
                    assert_eq!(req.uri().to_string(), "/mobile-device/session");
                    assert!(req.headers()["authorization"] == "Bearer fixture");
                    Ok(response)
                }).unwrap();
                assert!(ws.read().unwrap().to_text().unwrap().contains("Hello"));
                ws.send(Message::text(json!({"WorkspaceReply":{"request_id":0,"message":{"HelloAck":{"accepted":true}}}}).to_string())).unwrap();
                let mut subscribed = false;
                let mut denied = false;
                loop {
                    let frame = ws.read().unwrap();
                    if !frame.is_text() { continue; }
                    let v: Value = serde_json::from_str(frame.to_text().unwrap()).unwrap();
                    if let Some(nonce) = v["Workspace"]["message"]["Ping"].get("nonce") {
                        ws.send(Message::text(json!({"WorkspaceReply":{"request_id":0,"message":{"Pong":{"nonce":nonce}}}}).to_string())).unwrap();
                        continue;
                    }
                    let msg = &v["Agent"]["message"];
                    if let Some(send) = msg.get("SubmitPrompt") {
                        assert_eq!(send["text"], if pass == 0 { "fixture" } else { "after drop" });
                        assert_eq!(send["author"], "Mac sender");
                        assert_eq!(send["session_id"], "personal");
                        assert_eq!(send["sender"]["name"], "Mac sender");
                        let row = json!({"id":send["message_id"],"role":"User","kind":"User","author":"Paired device","sender":send["sender"],"text":"wire echo"});
                        ws.send(Message::text(json!({"AgentReply":{"request_id":0,"message":{"HistoryChunk":{
                            "session_id":"personal","messages":[row],"next_cursor":null
                        }}}}).to_string())).unwrap();
                        wait.recv_timeout(Duration::from_secs(8)).unwrap();
                        break;
                    }
                    let reply = if let Some(open) = msg.get("OpenNeo") {
                        assert_eq!(pass, 0);
                        json!({"NeoOpened":{"request_id":open["request_id"],"session_id":"personal"}})
                    } else if msg["ResumeStream"]["session_id"] == "personal" {
                        subscribed = true;
                        continue;
                    } else if msg["GetHistory"]["session_id"] == "personal" {
                        assert!(subscribed);
                        if pass == 0 && !denied {
                            denied = true;
                            json!({"Error":{"message":"denied"}})
                        } else {
                            json!({"HistoryChunk":{"session_id":"personal","messages":[{"id":format!("row{pass}"),"role":"User","kind":"User","text":"fixture"}],"next_cursor":null}})
                        }
                    } else { continue };
                    ws.send(Message::text(json!({"AgentReply":{"request_id":0,"message":reply}}).to_string())).unwrap();
                }
            }
        });
        let mut app = App::new();
        let (workspace, requests) = daemon::Daemon::capture_requests();
        app.local_name = "Mac sender".into();
        app.server.link.current = Some(crate::servers::Selection { endpoint: target.url.clone(), auth_token: target.auth_token.clone(), ..Default::default() });
        workspace.retarget(target);
        app.daemon = Some(workspace);
        app.connection = Connection::Connected;
        app.workspace_ready = true;
        app.open_conversation("build");
        app.tabs[app.active].draft.text = "unfinished".into();
        app.open_neo();
        let start = Instant::now();
        let mut retried = false;
        for pass in 0..2 {
            loop {
                app.poll_personal_chat();
                if app.neo.paired_pending.is_some() { app.advance_paired_neo(); }
                if let Some(s) = app.sessions.get("personal") {
                    if s.loaded && s.messages.iter().any(|m| m.id == format!("row{pass}")) { break; }
                    if !retried { retried = app.retry_first_history(); }
                }
                assert!(start.elapsed() < Duration::from_secs(12), "pass {pass}, retry {retried}");
                std::thread::sleep(Duration::from_millis(10));
            }
            {
                if pass == 0 { app.submit_prompt("personal", "fixture".into()); }
                loop {
                    app.poll_personal_chat();
                    if let Some(row) = app.sessions["personal"].messages.iter().find(|m| m.text == "wire echo") {
                        assert_eq!(row.author.as_deref(), Some("Paired device"));
                        assert_eq!(app.bubble_sender("personal",row).label, "Mac sender");
                        assert_eq!(app.bubble_sender("personal",row).seed, app.senders.seed);
                        break;
                    }
                    assert!(start.elapsed() < Duration::from_secs(12));
                    std::thread::sleep(Duration::from_millis(10));
                }
            }
            advance.send(()).unwrap();
            if pass == 0 {
                while app.personal_client().is_some() {
                    app.poll_personal_chat();
                    assert!(start.elapsed() < Duration::from_secs(12));
                    std::thread::sleep(Duration::from_millis(5));
                }
                app.submit_prompt("personal", "after drop".into());
                assert_eq!(app.composer.outbox.len(), 1);
            }
        }
        host.join().unwrap();
        assert!(retried && app.is_neo());
        assert!(requests().iter().all(|(_, m)| !m.to_string().contains("personal")));
        app.open_conversation("build");
        assert_eq!(app.active_tab().draft.text, "unfinished");
    }
}