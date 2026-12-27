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
    legacy_after: Option<Instant>,
    recovering: bool,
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
    #[serde(default)]
    deferred: bool,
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
    fn has_photos(&self) -> bool {
        matches!(&self.prompt, Request::SubmitPrompt { attachments, .. } if !attachments.is_empty())
    }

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
        let Request::SubmitPrompt { message_id, text, author, sender, attachments, .. } = &self.prompt else { unreachable!() };
        let mut row: HistoryMessage = serde_json::from_value(serde_json::json!({
            "id": message_id, "kind": "User", "role": "User", "text": text, "author": author,
        })).expect("valid user message");
        row.sender.clone_from(sender);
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
        self.legacy_after = None;
        self.recovering = self.items.iter().any(|m| m.state == State::Reliable);
    }

    // Silence isn't a legacy signal. Give Ready time to follow an early
    // subscription reply, without letting continuous events extend the wait.
    pub(crate) fn received_reply(&mut self) {
        if !self.ready && self.legacy_after.is_none() {
            self.legacy_after = Some(Instant::now() + Duration::from_secs(2));
        }
    }

    pub(super) fn resume(&mut self) {
        for item in &mut self.items {
            // Repeated short-lived connections must not restart a large upload
            // every time Hello succeeds, exhausting the retry budget.
            if item.state == State::Reliable && !item.has_photos() { item.due = None; }
        }
    }

    pub(super) fn enqueue(&mut self, prompt: Request, deferred: bool) {
        let mut item = Item { prompt, deferred, attempts: 0, state: State::Queued, due: None };
        if item.save(self.dir.as_deref()).is_err() { item.state = State::Failed("Storage unavailable".into()); }
        self.items.push(item);
    }

    pub(super) fn defer(&mut self, session_id: &str, queued: impl Fn(&str) -> bool) {
        for item in &mut self.items {
            let (sid, id) = item.ids();
            if sid == session_id && !item.deferred && queued(id) {
                item.deferred = true;
                let _ = item.save(self.dir.as_deref());
            }
        }
    }

    pub(super) fn overlay(&self, session_id: &str, session: &mut Session) {
        for item in &self.items {
            let (sid, id) = item.ids();
            if sid == session_id && !session.pending_prompts.contains_key(id) && session.message_position(id).is_none() {
                let echo = item.echo();
                if self.failure(sid, id).is_some() {
                    session.upsert_message(echo);
                } else {
                    if !item.deferred && session.queued_prompts == 0 { session.upsert_message(echo.clone()); }
                    session.pending_prompts.insert(id.to_owned(), echo);
                }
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
            session.pending_prompts.remove(id);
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
            if let Some(s) = self.sessions.get_mut(sid) {
                s.neo_stopped = false;
                s.pending_prompts.insert(id.to_owned(), item.echo());
                if s.streaming || s.queued_prompts > 0 {
                    item.deferred = true;
                    s.hide_pending_prompts(|target| target == id);
                }
            }
            item.state = State::Reliable;
            item.attempts = 0;
            item.due = None;
        }
    }

    pub(crate) fn poll_mobile_outbox(&mut self, tx: &mut rune::Tx, now: Instant) -> bool {
        if self.mobile_outbox.items.is_empty() || !self.paired_chat_device() || self.connection != Connection::Connected
            || !self.workspace_ready || self.agent_resync_due || self.server.link.verifying_reconnect { return false; }
        let Some(daemon) = &self.daemon else { return false };
        let Some(target) = daemon.http_target() else { return false };
        let Some(token) = &target.auth_token else { return false };
        if !self.server.link.current.as_ref().is_some_and(|s| s.endpoint == target.url && s.auth_token == target.auth_token) { return false; }
        let queue = &mut self.mobile_outbox;
        if let Some(dir) = &queue.dir && dir.file_name() != directory(&target.url, token, Path::new("")).file_name() { return false; }
        if !queue.ready {
            let Some(until) = queue.legacy_after else { return false };
            if now < until { tx.wake_after(until - now); return false; }
        }
        // The worker may still have the original envelope. Let a receipt or
        // resynced history settle it before replaying the same reliable ID.
        let mut check_history = std::collections::HashSet::new();
        if std::mem::take(&mut queue.recovering) {
            let grace = now + Duration::from_secs(2);
            for item in &mut queue.items {
                if item.state == State::Reliable {
                    if !queue.ready { check_history.insert(item.ids().0.to_owned()); }
                    if item.attempts != 0 { item.due = Some(item.due.unwrap_or(grace).max(grace)); }
                }
            }
        }
        let mut seen = std::collections::HashSet::new();
        let mut changed = false;
        for item in &mut queue.items {
            // Serialize submissions within each conversation, not across conversations.
            if matches!(item.state, State::Failed(_)) || seen.contains(item.ids().0) { continue; }
            if let Some(due) = item.due && due > now {
                seen.insert(item.ids().0.to_owned());
                tx.wake_after(due - now);
                continue;
            }
            // A legacy submit gets one chance to reconcile silently. Never send it twice.
            if item.state == State::Unconfirmed {
                if item.due.take().is_some() {
                    check_history.insert(item.ids().0.to_owned());
                    changed = true;
                }
                continue;
            }
            // A missing Ready cannot authorize a legacy replay. Keep the
            // original reliable item eligible for a late Ready or history.
            if !queue.ready && item.state == State::Reliable { continue; }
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
            seen.insert(item.ids().0.to_owned());
            daemon.paired_prompt(family, target.clone(), item.prompt.clone());
            if item.attempts == 0
                && let Request::SubmitPrompt { session_id, message_id, mode, .. } = &item.prompt
                && mode.as_deref() == Some("neo") && let Some(s) = self.sessions.get_mut(session_id) {
                s.neo_dispatched(message_id, now);
            }
            // A single binary photo can expand almost fourfold in the JSON
            // frame. Give the socket time to finish before queueing a replay.
            let mut delay = Duration::from_secs(2 << item.attempts.min(4));
            if queue.ready && let Request::SubmitPrompt { attachments, .. } = &item.prompt
                && !attachments.is_empty() {
                // Allow ~200 KiB/s on the wire, including older, larger queued photos.
                let bytes = attachments.iter().map(|a| a.bytes.len()).sum::<usize>();
                let seconds = bytes.div_ceil(50 * 1024) as u64;
                delay = delay.max(Duration::from_secs(seconds.clamp(15, 90)));
            }
            item.attempts += 1;
            item.due = Some(now + delay);
            tx.wake_after(delay);
        }
        if changed {
            for item in &queue.items {
                let (sid, id) = item.ids();
                if (matches!(item.state, State::Failed(_)) || (item.state == State::Unconfirmed && item.due.is_none()))
                    && let Some(session) = self.sessions.get_mut(sid)
                    && let Some(prompt) = session.pending_prompts.remove(id) {
                    session.upsert_message(prompt);
                }
            }
        }
        for sid in check_history {
            if self.sessions.get(&sid).is_some_and(|s| !s.resync) { self.refresh_transcript(&sid); }
        }
        changed
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::daemon::Inbound;
    use neoism_protocol::agent::AgentServerMessage as M;
    const URL: &str = "wss://desk.invalid/mobile-device/session#pin";

    fn phone(root: &Path) -> (App, impl Fn() -> Vec<(Family, serde_json::Value)>) {
        let mut app = App::new_surface(String::new());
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
    fn delayed_neo_work_and_failed_steer_keep_their_own_status() {
        let dir = tempfile::tempdir().unwrap();
        let (mut app, _) = phone(dir.path());
        connect(&mut app);
        app.submit_prompt("personal", "Check the guide".into());
        let first = app.sessions["personal"].messages[0].id.clone();
        poll(&mut app, Instant::now() - Duration::from_secs(45));
        assert!(app.tick_activity().0);
        app.apply_agent(receipt(&first, true, false));
        assert!(app.tick_activity().0);
        app.apply_agent(M::CatalogActivity { session_id: "personal".into(), activity: "running".into(), neo_completed: false });
        app.submit_prompt("personal", "Another check".into());
        let id = app.mobile_outbox.items[0].ids().1.to_owned();
        assert_ne!(id, first);
        poll(&mut app, Instant::now());
        assert_eq!(app.sessions["personal"].messages.len(), 1);
        app.apply_agent(receipt(&id, false, false));
        assert_eq!(app.sessions["personal"].messages.last().unwrap().id, id);
        assert!(matches!(app.mobile_outbox.failure("personal", &id), Some(Failure::Rejected)));
        assert!(app.tick_activity().0);
        app.apply_agent(M::SessionIdle {session_id:"personal".into()});
        assert!(!app.tick_activity().0);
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
    fn paired_photo_survives_slow_loopback_reader_with_one_receipt() {
        use crate::daemon::{Daemon, Inbound, Target};
        use tungstenite::Message;

        let dir = tempfile::tempdir().unwrap();
        let (mut app, _) = phone(dir.path());
        let pixels = image::RgbImage::from_fn(1600, 1200, |x, y| {
            let [r, g, b, _] = (x + 1600 * y).wrapping_mul(2654435761).to_le_bytes();
            image::Rgb([r, g, b])
        });
        let mut bytes = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut bytes, 97).encode_image(&pixels).unwrap();
        assert!(bytes.len() > 1024 * 1024);
        assert!(app.attach_bytes("phone.jpg", "image/jpeg", bytes));
        app.tabs[app.active].draft.paste("describe this");
        app.submit();
        connect(&mut app);
        poll(&mut app, Instant::now());
        assert!(app.mobile_outbox.items[0].state == State::Reliable);
        let expected_id = app.mobile_outbox.items[0].ids().1.to_owned();
        let prompt = app.mobile_outbox.items[0].prompt.clone();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let target = Target { url: format!("ws://{}/session", listener.local_addr().unwrap()), ..Default::default() };
        let server = std::thread::spawn(move || {
            let (tcp, _) = listener.accept().unwrap();
            tcp.set_read_timeout(Some(Duration::from_secs(8))).unwrap();
            let mut socket = tungstenite::accept(tcp).unwrap();
            socket.read().unwrap();
            socket.send(Message::text(r#"{"WorkspaceReply":{"request_id":0,"message":{"HelloAck":{}}}}"#)).unwrap();
            socket.send(Message::text(r#"{"AgentReply":{"request_id":0,"message":"MobilePromptReady"}}"#)).unwrap();
            std::thread::sleep(Duration::from_millis(2300));
            let frame = socket.read().unwrap();
            assert!(frame.len() <= 1024 * 1024 + 4096);
            let wire: serde_json::Value = serde_json::from_str(frame.to_text().unwrap()).unwrap();
            let body = &wire["MobilePrompt"]["message"]["SubmitPrompt"];
            assert!(body["text"].as_str().unwrap().contains("describe this"));
            let data: Vec<u8> = serde_json::from_value(body["attachments"][0]["bytes"].clone()).unwrap();
            image::load_from_memory_with_format(&data, image::ImageFormat::Jpeg).unwrap();
            let ack = receipt(body["message_id"].as_str().unwrap(), true, false);
            socket.send(Message::text(serde_json::json!({"AgentReply":{
                "request_id":wire["MobilePrompt"]["request_id"],"message":ack
            }}).to_string())).unwrap();
        });
        let (daemon, inbox) = Daemon::start_to(Some(target.clone()), || {});
        let deadline = Instant::now() + Duration::from_secs(12);
        loop {
            assert!(Instant::now() < deadline, "photo receipt timed out");
            let event = inbox.lock().unwrap().pop_front();
            match event {
                Some(Inbound::Agent(m)) if matches!(*m, M::MobilePromptReady) => {
                    daemon.paired_prompt(Family::MobilePrompt, target.clone(), prompt.clone());
                }
                Some(Inbound::Agent(m)) if matches!(m.as_ref(), M::MobilePromptReceipt {
                    session_id, message_id, accepted: true, ..
                } if session_id == "personal" && message_id == &expected_id) => {
                    assert!(app.apply_agent(*m));
                    assert!(app.mobile_outbox.items.is_empty());
                    break;
                }
                Some(Inbound::Disconnected(reason)) => panic!("disconnect before receipt: {reason}"),
                _ => std::thread::sleep(Duration::from_millis(5)),
            }
        }
        server.join().unwrap();
    }

    #[test]
    fn paired_photo_waits_out_reconnects_and_reuses_the_exact_submission() {
        let dir = tempfile::tempdir().unwrap();
        let (mut app, sent) = phone(dir.path());
        connect(&mut app);
        let mut jpg = Vec::new();
        image::codecs::jpeg::JpegEncoder::new(&mut jpg)
            .encode_image(&image::RgbImage::new(320, 200)).unwrap();
        assert!(app.attach_bytes("phone.jpg", "image/jpeg", jpg));
        app.submit();
        let now = Instant::now();
        poll(&mut app, now);
        let original = sent();
        assert_eq!(original.len(), 1);
        let prompt = &original[0].1["SubmitPrompt"];
        assert_eq!(prompt["mode"], "neo");
        assert_eq!(prompt["attachments"][0]["kind"], "image/jpeg");
        let id = prompt["message_id"].as_str().unwrap();
        for tick in 1..=10 {
            connect(&mut app);
            app.server.link.verifying_reconnect = true;
            poll(&mut app, now + Duration::from_secs(tick));
            assert!(sent().is_empty(), "resubmitted photo on unverified socket {tick}");
        }
        app.server.link.verifying_reconnect = false;
        poll(&mut app, now + Duration::from_secs(11));
        assert!(sent().is_empty(), "reconnect erased upload backoff");
        poll(&mut app, now + Duration::from_secs(32));
        assert_eq!(sent(), original);
        assert!(app.apply_agent(receipt(id, true, false)));
        connect(&mut app);
        poll(&mut app, now + Duration::from_secs(90));
        assert!(sent().is_empty());
        assert!(app.mobile_outbox.items.is_empty());
    }

    #[test]
    fn existing_large_photo_keeps_its_bytes_and_waits_for_a_slow_upload() {
        let dir = tempfile::tempdir().unwrap();
        let (mut app, sent) = phone(dir.path());
        app.submit_prompt("personal", "[image1]".into());
        let Request::SubmitPrompt { attachments, .. } = &mut app.mobile_outbox.items[0].prompt else { unreachable!() };
        attachments.push(neoism_protocol::agent::Attachment {
            path: Some("legacy.jpg".into()), kind: "image/jpeg".into(), bytes: vec![211; 1024 * 1024],
        });
        connect(&mut app);
        let now = Instant::now();
        poll(&mut app, now);
        let first = sent();
        assert_eq!(first.len(), 1);
        let id = first[0].1["SubmitPrompt"]["message_id"].as_str().unwrap();
        assert_eq!(first[0].1["SubmitPrompt"]["attachments"][0]["bytes"].as_array().unwrap().len(), 1024 * 1024);
        poll(&mut app, now + Duration::from_secs(20));
        assert!(sent().is_empty());
        assert!(app.apply_agent(receipt(id, true, false)));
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
        poll(&mut app, now + Duration::from_secs(15));
        assert_eq!(sent(), first);
        assert!(app.apply_agent(receipt(id, true, false)));
        assert!(!app.apply_agent(receipt(id, true, false)));
        poll(&mut app, now + Duration::from_secs(16));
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
        assert!(sent().is_empty());
        poll(&mut app, now + Duration::from_secs(2));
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
    fn reconnect_waits_for_verification_and_ready_without_spending_attempts() {
        let dir = tempfile::tempdir().unwrap();
        let (mut app, sent) = phone(dir.path());
        app.submit_prompt("personal", "First".into());
        let now = Instant::now();
        for _ in 0..10 {
            app.apply_inbound(Inbound::Connected { again: true });
            app.apply_inbound(Inbound::Agent(Box::new(M::MobilePromptReady)));
            app.apply_inbound(Inbound::Agent(Box::new(M::NeoAppearance(Default::default()))));
            poll(&mut app, now);
            assert!(sent().is_empty());
            assert_eq!(app.mobile_outbox.items[0].attempts, 0);
            app.apply_inbound(Inbound::Disconnected("lost".into()));
        }
        app.apply_inbound(Inbound::Connected { again: true });
        assert!(app.workspace_ready && !app.agent_resync_due);
        app.apply_inbound(Inbound::PairedRecovered);
        app.apply_inbound(Inbound::Agent(Box::new(M::NeoAppearance(Default::default()))));
        poll(&mut app, now);
        assert!(sent().is_empty());
        app.apply_inbound(Inbound::Agent(Box::new(M::MobilePromptReady)));
        app.agent_resync_due = true;
        poll(&mut app, now);
        assert!(sent().is_empty());
        app.workspace_chat_ready();
        poll(&mut app, now);
        let first = sent();
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].0, Family::MobilePrompt);
        let id = first[0].1["SubmitPrompt"]["message_id"].as_str().unwrap();
        app.apply_inbound(Inbound::Disconnected("lost".into()));
        app.apply_inbound(Inbound::Connected { again: true });
        app.apply_inbound(Inbound::PairedRecovered);
        app.apply_inbound(Inbound::Agent(Box::new(M::NeoAppearance(Default::default()))));
        poll(&mut app, now + Duration::from_secs(10));
        assert!(sent().is_empty());
        app.apply_inbound(Inbound::Agent(Box::new(M::MobilePromptReady)));
        poll(&mut app, now + Duration::from_secs(10));
        assert!(sent().is_empty());
        poll(&mut app, now + Duration::from_secs(12));
        assert_eq!(sent(), first);
        assert!(app.apply_inbound(Inbound::Agent(Box::new(receipt(id, true, false)))));
        poll(&mut app, now + Duration::from_secs(60));
        assert!(sent().is_empty() && app.mobile_outbox.items.is_empty());
    }

    #[test]
    fn paired_queue_admission_can_follow_receipt_or_beat_it() {
        for neo in [true, false] {
            for receipt_first in [true, false] {
                let dir = tempfile::tempdir().unwrap();
                let (mut app, sent) = phone(dir.path());
                connect(&mut app);
                if !neo {
                    app.sessions.get_mut("personal").unwrap().selection.as_mut().unwrap().agent = "build".into();
                }
                app.submit_prompt("personal", "wait for the boundary".into());
                let row = app.sessions["personal"].messages[0].clone();
                poll(&mut app, Instant::now());
                assert_eq!(sent().len(), 1);
                let queue = |action, count| M::SessionEvent {
                    session_id: "personal".into(), kind: "session.queue.updated".into(),
                    properties: serde_json::json!({"action":action,"request":{"messageId":row.id},"queue":{"count":count}}),
                };
                if receipt_first { app.apply_agent(receipt(&row.id, true, false)); }
                app.apply_agent(queue("enqueue", 1));
                assert!(app.sessions["personal"].messages.is_empty(), "admission must retract the optimistic row");
                poll(&mut app, Instant::now() + Duration::from_secs(90));
                assert!(sent().is_empty(), "an identified enqueue is already durable");
                app.apply_agent(M::HistoryChunk { session_id: "personal".into(), messages: vec![], next_cursor: None });
                assert!(app.sessions["personal"].messages.is_empty());
                assert_eq!(app.sessions["personal"].queued_prompts, 1);
                assert!(app.neo_lights.sent.is_none());
                if !receipt_first { app.apply_agent(receipt(&row.id, true, false)); }
                let update = || M::MessageUpdated { session_id: "personal".into(), message: row.clone(), parent_message_id: None };
                if receipt_first { app.apply_agent(queue("dequeue", 0)); } else { app.apply_agent(update()); }
                assert_eq!(app.sessions["personal"].messages.len(), 1);
                assert_eq!(app.neo_lights.sent.is_some(), neo && !crate::glass_cursor::reduce_motion());
                app.neo_lights.finish_send();
                app.apply_agent(queue("dequeue", 0));
                app.apply_agent(update());
                assert!(app.neo_lights.sent.is_none());
                let session = &app.sessions["personal"];
                assert_eq!(session.queued_prompts, 0);
                assert_eq!(session.messages.len(), 1);
                assert_eq!(session.messages[0].author, row.author);
                assert!(row.sender.is_some());
                assert_eq!(session.messages[0].sender, row.sender);
            }
        }
    }

    #[test]
    fn paired_queue_busy_before_ready_stays_hidden_across_restart() {
        let dir = tempfile::tempdir().unwrap();
        let (mut app, _) = phone(dir.path());
        app.sessions.get_mut("personal").unwrap().streaming = true;
        app.submit_prompt("personal", "offline steer".into());
        assert!(app.sessions["personal"].messages.is_empty());
        let (app, _) = phone(dir.path());
        assert!(app.sessions["personal"].messages.is_empty());
    }

    #[test]
    fn lost_steer_receipt_reconciles_on_verified_reconnect_without_replay() {
        for history in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            let (mut app, sent) = phone(dir.path());
            let event = |app: &mut App, m| app.apply_inbound(Inbound::Agent(Box::new(m)));
            app.apply_inbound(Inbound::Connected { again: false });
            event(&mut app, M::MobilePromptReady);
            event(&mut app, M::CatalogActivity { session_id: "personal".into(), activity: "running".into(), neo_completed: false });
            app.submit_prompt("personal", "Already received".into());
            let now = Instant::now();
            poll(&mut app, now);
            let first = sent();
            assert_eq!(first.len(), 1);
            let id = first[0].1["SubmitPrompt"]["message_id"].as_str().unwrap();
            let row = app.sessions["personal"].pending_prompts[id].clone();
            app.apply_inbound(Inbound::Disconnected("lost ack".into()));
            app.apply_inbound(Inbound::Connected { again: true });
            event(&mut app, M::MobilePromptReady);
            let later = now + Duration::from_secs(30);
            poll(&mut app, later);
            app.apply_inbound(Inbound::PairedRecovered);
            poll(&mut app, later);
            assert!(sent().is_empty());
            if history {
                event(&mut app, M::HistoryChunk { session_id: "personal".into(), messages: vec![row], next_cursor: None });
            } else {
                event(&mut app, M::MessageUpdated { session_id: "personal".into(), message: row, parent_message_id: None });
            }
            assert!(app.mobile_outbox.items.is_empty());
            assert!(app.sessions["personal"].pending_prompts.is_empty());
            assert_eq!(app.sessions["personal"].messages.iter().filter(|m| m.id == id).count(), 1);
            assert!(!event(&mut app, receipt(id, true, false)));
            poll(&mut app, later + Duration::from_secs(60));
            assert!(sent().is_empty());
            assert!(phone(dir.path()).0.mobile_outbox.items.is_empty());
        }
    }

    #[test]
    fn pending_send_cannot_cross_credentials_even_when_current_and_socket_match() {
        let dir = tempfile::tempdir().unwrap();
        let (mut app, sent) = phone(dir.path());
        app.submit_prompt("personal", "Only for one".into());
        let now = Instant::now();
        for token in ["other", "one"] {
            app.server.link.current.as_mut().unwrap().auth_token = Some(token.into());
            app.daemon.as_ref().unwrap().retarget(crate::daemon::Target {
                url: URL.into(), auth_token: Some(token.into()), ..Default::default()
            });
            app.apply_inbound(Inbound::Connected { again: true });
            app.apply_inbound(Inbound::Agent(Box::new(M::MobilePromptReady)));
            app.apply_inbound(Inbound::PairedRecovered);
            poll(&mut app, now);
            assert_eq!(sent().len(), usize::from(token == "one"));
        }
    }

    #[test]
    fn failed_and_unconfirmed_heads_stay_visible_but_do_not_block_next_send() {
        for legacy in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let (mut app, sent) = phone(dir.path());
            app.apply_inbound(Inbound::Connected { again: false });
            let event = if legacy { M::NeoAppearance(Default::default()) } else { M::MobilePromptReady };
            app.apply_inbound(Inbound::Agent(Box::new(event)));
            app.submit_prompt("personal", "First".into());
            app.submit_prompt("personal", "Next".into());
            let now = Instant::now() + Duration::from_secs(5);
            poll(&mut app, now);
            let first = sent();
            assert_eq!(first.len(), 1);
            let id = first[0].1["SubmitPrompt"]["message_id"].as_str().unwrap();
            if !legacy { app.apply_inbound(Inbound::Agent(Box::new(receipt(id, false, false)))); }
            poll(&mut app, now + Duration::from_secs(5));
            let next = sent();
            assert_eq!(next.len(), 1);
            assert_eq!(next[0].1["SubmitPrompt"]["text"], "Next");
            assert!(app.mobile_outbox.failure("personal", id).is_some());
            assert_eq!(app.mobile_outbox.items.len(), 2);
        }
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
        app.apply_inbound(Inbound::PairedRecovered);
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