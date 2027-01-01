//! Coming back to conversations that went on without this window: the lid closed and opened,
//! a network dropped and returned, a server or its agent restarted.
//!
//! Nothing is replayed. An event stream is followed from where the agent is now (a live tail:
//! it opens with whatever reply is being written, whole, and carries on from there), and each
//! transcript takes the newest page of its history, which lays over what is loaded and changes
//! only the rows that differ (`merge_head`). So a conversation still at work is back at its
//! live edge at once, one that finished shows how it ended, and everything in between is
//! there to scroll back through.
//!
//! Three things bring this about:
//! - the daemon socket was lost and dialed again (`Inbound::Connected { again }`): the new
//!   socket follows nothing, and whatever was asked on the old one is never answered;
//! - the machine woke with its socket intact (`Inbound::Woke`): nothing was lost on the way
//!   here, but it is cheap to be sure;
//! - the daemon lost and found its own stream from the agent (`stream.resumed`): the events
//!   in between never reached it.

use super::HEAD_PAGE;
use crate::app::App;
use crate::tabs::TabKind;
use neoism_protocol::agent::AgentClientMessage;

impl App {
    // A UIKit activation need not be a socket wake: the reader can have
    // continued running throughout the interruption. Reconcile before drain.
    #[cfg(any(target_os = "ios", test))]
    pub(crate) fn chat_activation(&mut self, generation: usize) {
        if std::mem::replace(&mut self.stream_pace.activation, generation) == generation { return; }
        self.mobile_outbox.resume();
        self.refresh_neo_tasks();
        if self.connection == crate::app::Connection::Connected && !self.agent_resync_due {
            self.stream_pace.last_activation_sync = Some(std::time::SystemTime::now());
            self.agent_resync(false);
        }
    }

    pub(crate) fn socket_woke(&mut self) {
        // A matching wake pong often arrives just after UIKit asked for the same
        // heads. Consume only one overlapping signal. Wall time includes iOS sleep.
        #[cfg(any(target_os = "ios", test))]
        if self.stream_pace.last_activation_sync.take().is_some_and(|at|
            at.elapsed().is_ok_and(|age| age < std::time::Duration::from_secs(4))) { return; }
        self.agent_resync(false);
    }

    /// The conversations open in this workspace's tabs.
    fn open_conversations(&self) -> Vec<String> {
        let mut open: Vec<String> = self.tabs.iter().filter_map(|t| match &t.kind { TabKind::Agent { session: Some(id) } => Some(id.clone()), _ => None }).collect();
        open.sort();
        open.dedup();
        open
    }

    /// Follow every conversation again and bring its transcript up to date. `reconnected`:
    /// the socket is a new one.
    pub(crate) fn agent_resync(&mut self, reconnected: bool) {
        if reconnected {
            #[cfg(any(target_os = "ios", test))]
            { self.stream_pace.last_activation_sync = None; }
            self.composer.prompts.reconnect();
            // The new socket hydrates families independently. Don't replay the old
            // socket's background row while waiting for the catalog and job list.
            if self.paired_chat_device() {
                self.background_jobs.clear();
                self.background_started.clear();
                self.background_job_versions.clear();
                self.thread_activity.retain(|_, state| state != "background");
                for thread in &mut self.threads {
                    if thread.catalog_activity.as_deref() == Some("background") { thread.catalog_activity = None; }
                }
            }
            // Whatever was asked on the old socket and not answered never will be: an older
            // page still marked as on its way would never be asked for again.
            for session in self.sessions.values_mut() {
                if self.server.link.verifying_reconnect {
                    session.crafting_wait = None;
                    session.awaiting_turn_status = session.streaming || session.neo_waiting.is_some();
                }
                if session.compacting { session.set_compacting(false); }
                session.loading_older = false;
                session.reset_history_edits();
            }
            let lost: Vec<String> = self.prefetching.iter().filter(|id| self.sessions.contains_key(*id)).cloned().collect();
            for id in lost { self.prefetching.remove(&id); }
        }
        // The streams this workspace followed, exactly as they were bound: the daemon keeps
        // them per socket. On a socket that still has them this only asks for the state
        // around the transcript again (running or not, the family, questions, permissions).
        let mut bound: Vec<String> = self.stream_owner.values().chain(self.stream_extra.iter())
            .filter(|id| self.sessions.contains_key(*id)).cloned().collect();
        bound.sort();
        bound.dedup();
        for id in bound { self.send_agent(AgentClientMessage::ResumeStream { session_id: id }); }
        let open = self.open_conversations();
        for id in &open {
            let root = self.families.root_of(id).to_owned();
            if !self.stream_owner.contains_key(&root) && !self.stream_extra.contains(id) { self.follow_family(id); }
        }
        // What is on screen, and the conversation a sub-agent on screen belongs to (one step
        // back in its header).
        let mut wanted = open.clone();
        for id in &open {
            let root = self.families.root_of(id);
            if !wanted.iter().any(|w| w == root) && self.sessions.get(root).is_some_and(|s| s.loaded) { wanted.push(root.to_owned()); }
        }
        for id in &wanted { self.refresh_transcript(id); }
        // The rest of what is loaded (sub-agents fetched ahead of a click) is fetched again a
        // few at a time, or at once when one is opened.
        for (id, session) in self.sessions.iter_mut() {
            if session.loaded && !wanted.contains(id) { session.resync = true; }
        }
        self.preload_family_history();
        // Which conversations are at work now. A new socket has just asked (`agent_connected`).
        if !reconnected { self.refresh_threads(); }
    }

    /// The daemon's stream from the agent for `session_id` broke and was opened again: what
    /// its family said in between is in its history only.
    pub(crate) fn agent_stream_resumed(&mut self, session_id: &str) {
        self.composer.prompts.reconnect();
        let root = self.families.root_of(session_id).to_owned();
        let open = self.open_conversations();
        let family: Vec<String> = self.sessions.keys().filter(|id| self.families.root_of(id) == root).cloned().collect();
        for id in family {
            if open.contains(&id) { self.refresh_transcript(&id); }
            else if let Some(session) = self.sessions.get_mut(&id).filter(|s| s.loaded) { session.resync = true; }
        }
        self.preload_family_history();
    }

    /// Fetch `session_id`'s newest page over what is loaded.
    pub(super) fn refresh_transcript(&mut self, session_id: &str) {
        self.stream_pace.forget_append(session_id);
        let session = self.sessions.entry(session_id.to_owned()).or_default();
        if session.older_limit == 0 { session.older_limit = 24; }
        session.resync = true;
        // An older page is on its way and its answer looks the same as this one's would: ask
        // once it has landed (`HistoryChunk`).
        if session.loading_older { return; }
        session.refresh_from.get_or_insert(session.messages.len());
        self.prefetching.insert(session_id.to_owned());
        self.send_agent(AgentClientMessage::GetHistory { session_id: session_id.to_owned(), cursor: None, limit: Some(HEAD_PAGE) });
    }
}
