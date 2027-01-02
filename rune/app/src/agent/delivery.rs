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
    // Only the explicit submit in this connection may release a personal turn.
    #[serde(skip)]
    personal_admitted: bool,
    #[serde(default)]
    personal_once: bool,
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
    fn blocked_personal_replay(&self) -> bool {
        self.personal_once && (!self.personal_admitted || self.attempts != 0)
    }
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
    pub(crate) fn awaiting_delivery(&self) -> bool {
        self.items.iter().any(|item| !matches!(item.state, State::Failed(_)))
    }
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
        for item in &mut self.items { item.personal_admitted = false; }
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
        self.queue_prompt(prompt, deferred, false);
    }

    pub(super) fn queue_prompt(&mut self, prompt: Request, deferred: bool, personal_once: bool) {
        let mut item = Item { prompt, deferred, attempts: 0, state: State::Queued, due: None, personal_admitted: true, personal_once };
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

    pub(crate) fn preview_interrupted_turn(&mut self, session: &str) {
        if std::env::var_os("NEOISM_RUNE_OFFLINE").is_none() || self.daemon.is_some() { return; }
        self.submit_prompt(session, "Review the last change".into());
        let Some(item) = self.mobile_outbox.items.last_mut() else { return };
        item.state = State::Reliable;
        item.attempts = 1;
        self.mobile_outbox.connected();
        let eligible = self.mobile_outbox.items.iter().filter(|item| !item.blocked_personal_replay()).count();
        eprintln!("[personal fixture] interrupted attempts=1 reconnect eligible={eligible}");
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
            item.personal_admitted = true;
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
        let personal = self.mobile_pairing.all;
        let permit = personal && self.can_send_to_leader();
        let active = self.active_session();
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
            if item.personal_once || (personal && matches!(&item.prompt, Request::SubmitPrompt { mode, .. } if mode.as_deref() == Some("neo"))) {
                item.personal_once = true;
                if item.personal_admitted && let Some(due) = item.due && due > now {
                    tx.wake_after(due - now);
                    continue;
                }
                if item.blocked_personal_replay() {
                    item.state = State::Failed("Check history before resending".into());
                    let _ = item.save(queue.dir.as_deref());
                    check_history.insert(item.ids().0.to_owned());
                    changed = true;
                    continue;
                }
                if !permit || active.as_deref() != Some(item.ids().0) { continue; }
            }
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
}