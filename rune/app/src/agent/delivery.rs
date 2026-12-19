//! Paired prompts have a lifetime independent of tabs, history pages and sockets.
use super::{App, Session};
use crate::{app::Connection, daemon::Family};
use base64::Engine;
use neoism_protocol::agent::{AgentClientMessage as Request, HistoryMessage, HistoryMessageKind};
use sha2::{Digest, Sha256};
use std::{fs, io, path::{Path, PathBuf}, time::{Duration, Instant}};

#[derive(Default)]
pub(crate) struct Outbox {
    dir: Option<PathBuf>,
    items: Vec<Item>,
    pub(super) ready: bool,
    negotiating: bool,
    sheet: Option<(String, String, Failure)>,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum Failure { Rejected, MissingReceipt, Legacy }

impl Failure {
    pub(super) fn label(self) -> &'static str {
        if self == Self::Rejected { "Not Delivered" } else { "Delivery Unconfirmed" }
    }
}

#[derive(serde::Serialize, serde::Deserialize)]
struct Item {
    prompt: Request,
    state: State,
    #[serde(skip)]
    attempts: u32,
    #[serde(skip)]
    due: Option<Instant>,
}

#[derive(serde::Serialize, serde::Deserialize, PartialEq)]
enum State {
    Queued,
    Reliable,
    // A legacy host may have run the action. Only history can resolve it.
    Unconfirmed,
    Failed(String),
}

fn directory(endpoint: &str, token: &str, root: &Path) -> PathBuf {
    let key = Sha256::new().chain_update(endpoint).chain_update([0]).chain_update(token).finalize();
    root.join("mobile-outbox").join(format!("{key:x}"))
}

pub(crate) fn forget(endpoint: &str, token: &str, root: &Path) {
    let _ = fs::remove_dir_all(directory(endpoint, token, root));
}

impl Item {
    fn ids(&self) -> (&str, &str) {
        let Request::SubmitPrompt { session_id, message_id, .. } = &self.prompt else { unreachable!() };
        (session_id, message_id)
    }

    fn save(&self, dir: Option<&Path>) -> io::Result<()> {
        let Some(dir) = dir else { return Ok(()) };
        fs::create_dir_all(dir)?;
        let mut file = tempfile::NamedTempFile::new_in(dir)?;
        let mut writer = io::BufWriter::new(file.as_file_mut());
        serde_json::to_writer(&mut writer, self)?;
        io::Write::flush(&mut writer)?;
        drop(writer);
        file.as_file().sync_all()?;
        file.persist(dir.join(self.ids().1))?;
        Ok(())
    }

    fn echo(&self) -> HistoryMessage {
        let Request::SubmitPrompt { message_id, text, author, attachments, .. } = &self.prompt else { unreachable!() };
        let mut row: HistoryMessage = serde_json::from_value(serde_json::json!({
            "id": message_id, "kind": "User", "role": "User", "text": text, "author": author,
        })).expect("valid user message");
        row.attachments = attachments.iter().map(|a| neoism_protocol::agent::HistoryAttachment {
            filename: a.path.clone().unwrap_or_default(), mime: a.kind.clone(),
            url: format!("data:{};base64,{}", a.kind, base64::engine::general_purpose::STANDARD.encode(&a.bytes)),
        }).collect();
        row
    }
}

impl Outbox {
    pub(crate) fn bind(&mut self, endpoint: &str, token: &str, root: &Path) {
        let dir = directory(endpoint, token, root);
        if self.dir.as_ref() == Some(&dir) { return; }
        *self = Self { dir: Some(dir.clone()), ..Self::default() };
        let Ok(files) = fs::read_dir(dir) else { return };
        for file in files.flatten() {
            let name = file.file_name();
            let Some(id) = name.to_str().filter(|id| id.starts_with("msg_rune_")) else { continue; };
            if !file.file_type().is_ok_and(|t| t.is_file()) { continue; }
            if let Ok(bytes) = fs::read(file.path()) && let Ok(item) = serde_json::from_slice::<Item>(&bytes)
                && matches!(&item.prompt, Request::SubmitPrompt { message_id, .. } if message_id == id) {
                self.items.push(item);
            }
        }
        self.items.sort_by(|a,b| a.ids().1.cmp(b.ids().1));
    }

    pub(crate) fn connected(&mut self) {
        self.ready = false;
        self.negotiating = true;
        self.resume();
    }

    // A capable host sends Ready immediately after HelloAck, before any
    // subscription or request reply. Silence is not evidence of a legacy host.
    pub(crate) fn received_reply(&mut self) { self.negotiating = false; }

    pub(super) fn resume(&mut self) {
        for item in &mut self.items {
            if item.state == State::Reliable { item.due = None; }
        }
    }

    pub(super) fn enqueue(&mut self, prompt: Request) {
        let mut item = Item { prompt, attempts: 0, state: State::Queued, due: None };
        if item.save(self.dir.as_deref()).is_err() { item.state = State::Failed("Storage unavailable".into()); }
        self.items.push(item);
    }

    pub(super) fn overlay(&self, session_id: &str, session: &mut Session) {
        for item in &self.items {
            let (sid, id) = item.ids();
            if sid == session_id && session.message_position(id).is_none() {
                session.upsert_message(item.echo());
                session.structure += 1;
            }
        }
    }

    fn remove(&mut self, index: usize) {
        let item = self.items.remove(index);
        if let Some(dir) = &self.dir { let _ = fs::remove_file(dir.join(item.ids().1)); }
    }

    pub(super) fn reconcile(&mut self, sid: &str, messages: &[HistoryMessage]) {
        for i in (0..self.items.len()).rev() {
            let (session, id) = self.items[i].ids();
            if session == sid && messages.iter().any(|m| m.kind == HistoryMessageKind::User && m.id == id) {
                self.remove(i);
            }
        }
    }

    pub(super) fn receipt(&mut self, sid: &str, id: &str, accepted: bool, retryable: bool, error: Option<&str>) -> bool {
        let Some(i) = self.items.iter().position(|m| m.ids() == (sid, id) && (m.state == State::Reliable
            || (accepted && matches!(m.state, State::Failed(_))))) else { return false };
        if accepted { self.remove(i); }
        else if !retryable {
            self.items[i].state = State::Failed(error.unwrap_or("Not sent").to_owned());
            let _ = self.items[i].save(self.dir.as_deref());
        }
        true
    }

    pub(super) fn failure(&self, sid: &str, id: &str) -> Option<Failure> {
        let item = self.items.iter().find(|m| m.ids() == (sid,id))?;
        match &item.state {
            State::Queued | State::Reliable => None,
            State::Unconfirmed if item.due.is_some() => None,
            State::Unconfirmed => Some(Failure::Legacy),
            State::Failed(reason) if reason == "No confirmation" => Some(Failure::MissingReceipt),
            State::Failed(_) => Some(Failure::Rejected),
        }
    }
}

impl App {
    pub(crate) fn preview_delivery(&mut self, state: &str) {
        let Some(item) = self.mobile_outbox.items.last_mut() else { return };
        item.state = match state {
            "retrying" => { item.attempts = 3; State::Reliable }
            "failed" | "sheet" => State::Failed("Not sent".into()),
            "legacy" => State::Unconfirmed,
            "timeout" => State::Failed("No confirmation".into()),
            _ => return,
        };
        let id = item.ids().1.to_string();
        if matches!(state, "sheet" | "legacy" | "timeout") { self.delivery_options("preview-neo", &id); }
    }

    pub(super) fn delivery_options(&mut self, sid: &str, id: &str) {
        use crate::ui::modal::{Action, Button, Modal};
        let Some(failure) = self.mobile_outbox.failure(sid, id) else { return };
        let (primary, body) = match failure {
            Failure::Rejected => ("Try Again", "This message wasn’t sent. Dismiss removes it from this device."),
            Failure::MissingReceipt => ("Try Again", "The host didn’t confirm delivery. Trying again uses the same message ID."),
            Failure::Legacy => ("Check History", "This message may have arrived. Check the conversation without sending it again."),
        };
        self.mobile_outbox.sheet = Some((sid.into(), id.into(), failure));
        self.modal = Some(Modal {
            title: failure.label().into(), body: body.into(), selected: 2,
            buttons: [(primary, Action::DeliveryPrimary), ("Dismiss", Action::DeliveryDismiss), ("Cancel", Action::Close)]
                .into_iter().map(|(label, action)| Button { label: label.into(), action, key: String::new() }).collect(),
        });
    }

    pub(crate) fn finish_delivery_sheet(&mut self, action: crate::ui::modal::Action) {
        use crate::ui::modal::Action;
        let Some((sid, id, failure)) = self.mobile_outbox.sheet.take() else { return };
        if self.mobile_outbox.failure(&sid, &id) != Some(failure) { return; }
        match action {
            Action::DeliveryPrimary => self.check_mobile_send(&sid, &id),
            Action::DeliveryDismiss => self.dismiss_mobile_send(&sid, &id),
            _ => {}
        }
    }

    pub(super) fn dismiss_mobile_send(&mut self, sid: &str, id: &str) {
        let Some(index) = self.mobile_outbox.items.iter().position(|m| m.ids() == (sid, id)
            && matches!(m.state, State::Failed(_) | State::Unconfirmed)) else { return };
        self.mobile_outbox.remove(index);
        if let Some(session) = self.sessions.get_mut(sid) {
            session.neo_waiting.take_if(|(message, _)| message == id);
            session.messages.retain(|row| row.id != id);
            session.invalidate_message_positions();
            session.structure += 1;
            session.rebase_live();
        }
    }

    pub(super) fn check_mobile_send(&mut self, sid: &str, id: &str) {
        let Some(item) = self.mobile_outbox.items.iter_mut().find(|m| m.ids() == (sid, id)) else { return };
        if item.state == State::Unconfirmed {
            if self.connection == Connection::Connected { self.refresh_transcript(sid); }
        } else if matches!(item.state, State::Failed(_)) {
            if let Some(s) = self.sessions.get_mut(sid) { s.neo_stopped = false; }
            item.state = State::Reliable;
            item.attempts = 0;
            item.due = None;
        }
    }

    pub(crate) fn poll_mobile_outbox(&mut self, tx: &mut rune::Tx, now: Instant) -> bool {
        if self.mobile_outbox.items.is_empty() || !self.paired_chat_device() || self.connection != Connection::Connected
            || !self.workspace_ready || self.agent_resync_due { return false; }
        let Some(daemon) = &self.daemon else { return false };
        let Some(target) = daemon.http_target() else { return false };
        let Some(token) = &target.auth_token else { return false };
        if !self.server.link.current.as_ref().is_some_and(|s| s.endpoint == target.url && s.auth_token == target.auth_token) { return false; }
        let queue = &mut self.mobile_outbox;
        if let Some(dir) = &queue.dir && dir.file_name() != directory(&target.url, token, Path::new("")).file_name() { return false; }
        if !queue.ready && queue.negotiating { return false; }
        let mut seen = std::collections::HashSet::new();
        let mut changed = false;
        for item in &mut queue.items {
            // Serialize submissions within each conversation, not across conversations.
            if !seen.insert(item.ids().0.to_owned()) || matches!(item.state, State::Failed(_)) { continue; }
            if let Some(due) = item.due && due > now { tx.wake_after(due - now); continue; }
            // A legacy submit gets one chance to reconcile silently. Never send it twice.
            if item.state == State::Unconfirmed {
                changed |= item.due.take().is_some();
                continue;
            }
            if !queue.ready && item.state == State::Reliable {
                item.state = State::Failed("Update the paired host".into());
                changed = true;
                continue;
            }
            changed = true;
            if item.attempts >= 8 {
                item.state = State::Failed("No confirmation".into());
                let _ = item.save(queue.dir.as_deref());
                continue;
            }
            let state = if queue.ready { State::Reliable } else { State::Unconfirmed };
            if item.state != state || item.attempts == 0 {
                item.state = state;
                if item.save(queue.dir.as_deref()).is_err() {
                    item.state = State::Failed("Storage unavailable".into());
                    continue;
                }
            }
            let family = if queue.ready { Family::MobilePrompt } else { Family::Agent };
            daemon.paired_prompt(family, target.clone(), item.prompt.clone());
            if item.attempts == 0 && queue.ready
                && let Request::SubmitPrompt { session_id, message_id, mode, .. } = &item.prompt
                && mode.as_deref() == Some("neo") && let Some(s) = self.sessions.get_mut(session_id) {
                s.neo_dispatched(message_id, now);
            }
            let delay = Duration::from_secs(2 << item.attempts.min(4));
            item.attempts += 1;
            item.due = Some(now + delay);
            tx.wake_after(delay);
        }
        changed
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use neoism_protocol::agent::AgentServerMessage as M;
    const URL: &str = "wss://desk.invalid/mobile-device/session#pin";

    fn phone(root: &Path) -> (App, impl Fn() -> Vec<(Family, serde_json::Value)>) {
        let mut app = App::new_surface(String::new(), true);
        app.server.link.current = Some(crate::servers::Selection { endpoint: URL.into(), auth_token: Some("one".into()), ..Default::default() });
        let (daemon, sent) = crate::daemon::Daemon::capture_requests();
        daemon.retarget(crate::daemon::Target { url: URL.into(), auth_token: Some("one".into()), ..Default::default() });
        app.daemon = Some(daemon);
        app.mobile_outbox.bind(URL, "one", root);
        app.connection = Connection::Disconnected("offline".into());
        app.open_conversation("personal");
        app.composer.selection.model = "mock/model".into();
        app.sessions.get_mut("personal").unwrap().selection.get_or_insert_with(Default::default).agent = "neo".into();
        (app, move || sent().into_iter().filter(|(_, value)| value.get("SubmitPrompt").is_some()).collect())
    }

    fn connect(app: &mut App) {
        app.connection = Connection::Connected;
        app.workspace_ready = true;
        app.mobile_outbox.connected();
        app.apply_agent(M::MobilePromptReady);
    }

    fn poll(app: &mut App, now: Instant) { app.poll_mobile_outbox(&mut rune::Tx::default(), now); }

    fn receipt(id: &str, accepted: bool, retryable: bool) -> M {
        M::MobilePromptReceipt { session_id: "personal".into(), message_id: id.into(), accepted, retryable, error: None }
    }

    #[test]
    fn delivery_choices_do_not_resend_on_open_cancel_or_late_success() {
        use crate::ui::modal::Action;
        let dir = tempfile::tempdir().unwrap();
        let (mut app, sent) = phone(dir.path());
        app.submit_prompt("personal", "Send the summary".into());
        let id = app.sessions["personal"].messages[0].id.clone();
        assert!(app.mobile_outbox.failure("personal", &id).is_none());
        connect(&mut app);
        let now = Instant::now();
        poll(&mut app, now);
        let original = sent();
        poll(&mut app, now + Duration::from_secs(3));
        assert_eq!(sent(), original);
        assert!(app.mobile_outbox.failure("personal", &id).is_none());
        app.apply_agent(receipt(&id, false, false));
        app.delivery_options("personal", &id);
        assert_eq!(app.modal.as_ref().unwrap().title, "Not Delivered");
        app.dismiss_modal();
        poll(&mut app, now + Duration::from_secs(30));
        assert!(sent().is_empty());
        app.delivery_options("personal", &id);
        app.run_modal_action(Action::DeliveryPrimary);
        poll(&mut app, now + Duration::from_secs(31));
        assert_eq!(sent(), original);
        app.apply_agent(receipt(&id, false, false));
        app.delivery_options("personal", &id);
        app.apply_agent(receipt(&id, true, false));
        app.run_modal_action(Action::DeliveryPrimary);
        poll(&mut app, now + Duration::from_secs(60));
        assert!(sent().is_empty());
        assert_eq!(app.sessions["personal"].messages.len(), 1);
    }

    #[test]
    fn neo_typing_starts_on_dispatch_not_queue_and_survives_ack_until_reply() {
        let dir = tempfile::tempdir().unwrap();
        let (mut app, _sent) = phone(dir.path());
        app.submit_prompt("personal", "Hello".into());
        let id = app.sessions["personal"].messages[0].id.clone();
        assert!(!app.tick_activity().0, "offline echo");
        connect(&mut app);
        poll(&mut app, Instant::now());
        assert!(app.tick_activity().0, "before host acknowledgment");
        assert!(!app.sessions["personal"].streaming);
        app.apply_agent(receipt(&id, false, false));
        assert!(!app.tick_activity().0, "rejected");
        app.check_mobile_send("personal", &id);
        poll(&mut app, Instant::now());
        assert!(app.tick_activity().0, "retry");
        app.apply_agent(receipt(&id, true, false));
        assert!(app.tick_activity().0);
        app.apply_agent(M::CatalogActivity { session_id: "personal".into(), activity: "running".into(), neo_completed: false });
        assert!(app.tick_activity().0);
        app.stop("personal");
        assert!(!app.tick_activity().0);
        app.apply_agent(M::SessionIdle { session_id: "personal".into() });
        assert!(!app.tick_activity().0);
        app.submit_prompt("personal", "Another question".into());
        poll(&mut app, Instant::now());
        assert!(app.tick_activity().0);
        app.apply_agent(M::SessionEvent { session_id: "personal".into(), kind: "session.error".into(), properties: serde_json::json!({}) });
        assert!(!app.tick_activity().0, "error before first running event");
    }

    #[test]
    fn offline_tap_restart_and_dropped_ack_keep_original_payload_and_order() {
        let dir = tempfile::tempdir().unwrap();
        let (mut app, sent) = phone(dir.path());
        assert!(app.attach_bytes("test.png", "image/png", vec![4, 5, 6]));
        app.tabs[app.active].draft.paste("First");
        app.submit();
        app.tabs[app.active].draft.paste("Second");
        app.submit();
        let now = Instant::now();
        poll(&mut app, now);
        assert!(app.modal.is_none() && sent().is_empty());
        assert_eq!(app.sessions["personal"].messages.len(), 2);
        connect(&mut app);
        poll(&mut app, now);
        let first = sent();
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].0, Family::MobilePrompt);
        assert_eq!(first[0].1["SubmitPrompt"]["attachments"][0]["bytes"], serde_json::json!([4,5,6]));
        drop(app);
        let (mut app, sent) = phone(dir.path());
        assert_eq!(app.sessions["personal"].messages[0].attachments.len(), 1);
        app.tabs[app.active].draft.paste("not sent");
        connect(&mut app);
        poll(&mut app, now);
        assert_eq!(sent(), first);
        let id = first[0].1["SubmitPrompt"]["message_id"].as_str().unwrap();
        app.apply_agent(receipt(id, false, true));
        poll(&mut app, now + Duration::from_secs(1));
        assert!(sent().is_empty());
        poll(&mut app, now + Duration::from_secs(2));
        assert_eq!(sent(), first);
        assert!(app.apply_agent(receipt(id, true, false)));
        assert!(!app.apply_agent(receipt(id, true, false)));
        poll(&mut app, now + Duration::from_secs(3));
        assert_eq!(sent()[0].1["SubmitPrompt"]["text"], "Second");
        assert_eq!(app.active_tab().draft.text, "not sent");
        assert!(app.modal.is_none());
    }

    #[test]
    fn disconnect_before_acceptance_and_history_replacement() {
        let dir = tempfile::tempdir().unwrap();
        let (mut app, sent) = phone(dir.path());
        connect(&mut app);
        app.submit_prompt("personal", "Keep this".into());
        let now = Instant::now();
        poll(&mut app, now);
        let original = sent();
        app.apply_inbound(crate::daemon::Inbound::Disconnected("lost".into()));
        connect(&mut app);
        poll(&mut app, now);
        assert_eq!(sent(), original);
        let page = |messages| M::HistoryChunk { session_id: "personal".into(), messages, next_cursor: None };
        let row = app.sessions["personal"].messages[0].clone();
        let mut different = row.clone();
        different.id = "someone-else".into();
        let session = app.sessions.get_mut("personal").unwrap();
        session.loaded = true;
        session.resync = true;
        app.apply_agent(page(vec![different]));
        assert_eq!(app.sessions["personal"].messages.iter().filter(|m| m.id == row.id).count(), 1);
        app.apply_agent(page(vec![row.clone()]));
        assert_eq!(app.sessions["personal"].messages.iter().filter(|m| m.id == row.id).count(), 1);
        poll(&mut app, now + Duration::from_secs(60));
        assert!(sent().is_empty());
    }

    #[test]
    fn slow_handshake_does_not_downgrade_or_confirm_another_session() {
        let dir = tempfile::tempdir().unwrap();
        let (mut app, sent) = phone(dir.path());
        app.submit_prompt("personal", "Once".into());
        app.apply_inbound(crate::daemon::Inbound::Connected { again: true });
        let now = Instant::now() + Duration::from_secs(10);
        poll(&mut app, now);
        assert!(sent().is_empty());
        app.apply_inbound(crate::daemon::Inbound::Agent(Box::new(M::MobilePromptReady)));
        poll(&mut app, now);
        let first = sent();
        assert_eq!(first[0].0, Family::MobilePrompt);
        let id = app.sessions["personal"].messages[0].id.clone();
        app.apply_inbound(crate::daemon::Inbound::Agent(Box::new(M::MobilePromptReceipt {
            session_id: "other".into(), message_id: id, accepted: true, retryable: false, error: None,
        })));
        poll(&mut app, now + Duration::from_secs(2));
        assert_eq!(sent(), first);
    }

    #[test]
    fn old_socket_never_replays_after_restart_or_upgrade() {
        let dir = tempfile::tempdir().unwrap();
        let (mut app, sent) = phone(dir.path());
        app.submit_prompt("personal", "Once".into());
        app.connection = Connection::Connected;
        app.workspace_ready = true;
        app.mobile_outbox.connected();
        app.apply_inbound(crate::daemon::Inbound::Agent(Box::new(M::NeoAppearance(Default::default()))));
        let now = Instant::now() + Duration::from_secs(4);
        poll(&mut app, now);
        assert_eq!(sent()[0].0, Family::Agent);
        let (mut app, sent) = phone(dir.path());
        connect(&mut app);
        let row = app.sessions["personal"].messages[0].clone();
        app.check_mobile_send("personal", &row.id);
        poll(&mut app, now);
        assert!(sent().is_empty());
        app.apply_agent(M::MessageUpdated { session_id: "personal".into(), message: row, parent_message_id: None });
        assert!(app.mobile_outbox.items.is_empty());
    }

    #[test]
    fn resume_and_bounded_retries_honor_late_acceptance() {
        let dir = tempfile::tempdir().unwrap();
        let (mut app, sent) = phone(dir.path());
        connect(&mut app);
        app.submit_prompt("personal", "Once".into());
        let now = Instant::now();
        poll(&mut app, now);
        let first = sent();
        app.chat_activation(1);
        poll(&mut app, now);
        assert_eq!(sent(), first);
        for step in 1..=6 {
            poll(&mut app, now + Duration::from_secs(step * 32));
            assert_eq!(sent(), first);
        }
        poll(&mut app, now + Duration::from_secs(400));
        assert!(sent().is_empty() && app.modal.is_none());
        let id = app.sessions["personal"].messages[0].id.clone();
        assert!(matches!(app.mobile_outbox.failure("personal", &id), Some(Failure::MissingReceipt)));
        assert!(app.apply_agent(receipt(&id, true, false)));
        assert!(app.mobile_outbox.failure("personal", &id).is_none());
    }

    #[test]
    fn failed_send_can_be_dismissed_without_blocking_later_turns() {
        let dir = tempfile::tempdir().unwrap();
        let (mut app, sent) = phone(dir.path());
        connect(&mut app);
        app.submit_prompt("personal", "Bad".into());
        app.submit_prompt("personal", "Next".into());
        let now = Instant::now();
        poll(&mut app, now);
        assert_eq!(sent().len(), 1);
        let id = app.sessions["personal"].messages[0].id.clone();
        app.apply_agent(receipt(&id, false, false));
        app.dismiss_mobile_send("personal", &id);
        poll(&mut app, now);
        assert_eq!(sent()[0].1["SubmitPrompt"]["text"], "Next");
        assert_eq!(app.sessions["personal"].messages.len(), 1);
    }

    #[test]
    fn terminal_rejection_stops_until_retry_and_unpair_removes_private_copy() {
        let dir = tempfile::tempdir().unwrap();
        let (mut app, sent) = phone(dir.path());
        connect(&mut app);
        app.submit_prompt("personal", "One".into());
        let now = Instant::now();
        poll(&mut app, now);
        let first = sent();
        let id = app.sessions["personal"].messages[0].id.clone();
        app.apply_agent(receipt(&id, false, false));
        poll(&mut app, now + Duration::from_secs(90));
        assert!(sent().is_empty() && app.modal.is_none());
        app.check_mobile_send("personal", &id);
        app.server.link.current.as_mut().unwrap().auth_token = Some("other".into());
        poll(&mut app, now);
        assert!(sent().is_empty());
        app.server.link.current.as_mut().unwrap().auth_token = Some("one".into());
        poll(&mut app, now);
        assert_eq!(sent(), first);
        forget(URL, "one", dir.path());
        assert!(phone(dir.path()).0.mobile_outbox.items.is_empty());
    }
}