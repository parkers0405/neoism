//! New messages carry an immutable presentation snapshot. Local ownership
//! records are only a fallback for peers predating snapshots.
use crate::app::App;
use crate::device_pair::ChatProfile;
use neoism_protocol::agent::{HistoryMessage, HistoryMessageKind, Role, SenderProfile};
use sha2::{Digest, Sha256};
use std::{collections::HashSet, io::{Read, Write}, path::{Path, PathBuf}};

pub(crate) struct Senders {
    pub(crate) seed: String,
    path: Option<PathBuf>,
    sent: HashSet<[u8; 32]>,
    pub(super) photo: Option<(rune::Pixels, [u8; 32])>,
}

#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq)]
pub(super) struct BubbleSender<'a> {
    pub own: bool,
    pub label: &'a str,
    pub seed: &'a str,
    pub gold: bool,
}

impl super::Session {
    // A partial part update or older history response can omit the snapshot.
    // Only carry forward a snapshot already seen for this exact user row.
    pub(super) fn preserve_sender(&mut self, message: &mut HistoryMessage) {
        if message.kind != HistoryMessageKind::User || message.role != Role::User
            || message.id.is_empty() || message.sender.as_ref().is_some_and(SenderProfile::valid) { return; }
        message.sender = self.message_position(&message.id).map(|i| &self.messages[i])
            .or_else(|| self.pending_prompts.get(&message.id))
            .filter(|m| m.kind == HistoryMessageKind::User && m.role == Role::User)
            .and_then(|m| m.sender.clone());
    }
}

impl Default for Senders {
    fn default() -> Self {
        #[cfg(test)]
        { Self { seed: uuid::Uuid::new_v4().simple().to_string(), path: None, sent: Default::default(), photo: None } }
        #[cfg(not(test))]
        {
            let dir = crate::config::dir();
            if cfg!(target_os = "ios") { return Self::load(&dir, None); }
            let config = crate::config::read();
            Self::load(&dir, config["presence"]["avatar-path"].as_str())
        }
    }
}

impl Senders {
    fn directory(&self) -> Option<&Path> { self.path.as_deref()?.parent() }

    // Separate from both the QR host profile and shared desktop presence.
    pub(crate) fn phone_profile(&self) -> ChatProfile {
        self.directory().and_then(|dir| std::fs::read(dir.join("phone-sender.json")).ok())
            .and_then(|bytes| serde_json::from_slice::<ChatProfile>(&bytes).ok())
            .filter(ChatProfile::valid)
            .unwrap_or_else(|| ChatProfile { author: "You".into(), gold: false })
    }

    pub(crate) fn save_phone_profile(&self, profile: &ChatProfile) -> std::io::Result<()> {
        let dir = self.directory().ok_or(std::io::ErrorKind::NotFound)?;
        std::fs::create_dir_all(dir)?;
        let mut file = tempfile::NamedTempFile::new_in(dir)?;
        serde_json::to_writer(file.as_file_mut(), profile)?;
        file.persist(dir.join("phone-sender.json"))?;
        Ok(())
    }

    pub(crate) fn load(dir: &Path, photo: Option<&str>) -> Self {
        let devices = crate::config::devices_dir(dir);
        let path = devices.join("paired-sender-ids");
        let bytes = std::fs::read(&path).unwrap_or_default();
        let sent = bytes.chunks_exact(32).map(|id| id.try_into().unwrap()).collect();
        let photo = photo.and_then(|file| local_photo(&dir.join(file)));
        let seed = device_seed(&devices);
        Self { path: Some(path), sent, photo, seed }
    }
}

// A public pattern selector, never derived from a machine ID, account or token.
// Concurrent windows must agree even on the first launch.
fn device_seed(dir: &Path) -> String {
    let path = dir.join("sender-orb-seed");
    let read = || std::fs::read_to_string(&path).ok().filter(|s| {
        s.len() == 32 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    });
    if let Some(seed) = read() { return seed; }
    let seed = uuid::Uuid::new_v4().simple().to_string();
    if std::fs::create_dir_all(dir).is_ok() && let Ok(mut file) = tempfile::NamedTempFile::new_in(dir)
        && file.write_all(seed.as_bytes()).is_ok() && file.persist_noclobber(&path).is_err()
        && let Some(winner) = read() { return winner; }
    seed
}

// Only the local presence setting can select a file. Remote labels, paths and
// attachment URLs never enter this loader or receive the decoded pixels.
fn local_photo(path: &Path) -> Option<(rune::Pixels, [u8; 32])> {
    if !path.is_file() { return None; }
    let mut bytes = Vec::new();
    std::fs::File::open(path).ok()?.take(8 * 1024 * 1024 + 1).read_to_end(&mut bytes).ok()?;
    if bytes.len() > 8 * 1024 * 1024 { return None; }
    let mut reader = image::ImageReader::new(std::io::Cursor::new(bytes)).with_guessed_format().ok()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(4096);
    limits.max_image_height = Some(4096);
    limits.max_alloc = Some(80 << 20);
    reader.limits(limits);
    let image = reader.decode().ok()?.resize_to_fill(128, 128, image::imageops::FilterType::Triangle);
    let pixels = rune::Pixels::new();
    let rgba = image.into_rgba8().into_raw();
    let key = Sha256::digest(&rgba).into();
    pixels.set(128, 128, rgba);
    Some((pixels, key))
}

impl App {
    fn sender_key(&self, sid: &str, id: &str) -> Option<[u8; 32]> {
        if !id.starts_with("msg_rune_") { return None; }
        let host = self.server.link.current.as_ref()?;
        // MobileAgent replaces the submitted author with the shared device label.
        // Remember our own IDs independently of outbox lifetime, even after a receipt.
        // Use the same scope as the mobile outbox, including the exact pin and grant.
        if self.paired_chat_device() {
            let token = host.auth_token.as_deref().filter(|s| !s.is_empty())?;
            let mut hash = Sha256::new().chain_update(b"mobile-sender-v1");
            for part in [host.endpoint.as_str(), token, sid, id] {
                hash.update((part.len() as u64).to_le_bytes());
                hash.update(part);
            }
            return Some(hash.finalize().into());
        }
        // Preserve existing paired workspace records.
        if !self.workspace_profile_device() { return None; }
        Some(Sha256::new().chain_update(&host.endpoint).chain_update([0]).chain_update(sid)
            .chain_update([0]).chain_update(id).finalize().into())
    }

    pub(super) fn record_sender(&mut self, sid: &str, id: &str) {
        let Some(key) = self.sender_key(sid, id) else { return };
        if self.senders.sent.insert(key) && let Some(path) = &self.senders.path
            && let Some(dir) = path.parent() && std::fs::create_dir_all(dir).is_ok()
            && let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
            // Best effort: a read-only config directory still permits in-memory attribution.
            let _ = file.write_all(&key);
        }
    }

    fn recorded_sender(&self, sid: &str, message: &HistoryMessage) -> bool {
        message.role == Role::User && message.kind == HistoryMessageKind::User
            && self.sender_key(sid, &message.id).is_some_and(|key| self.senders.sent.contains(&key))
    }

    pub(crate) fn local_sender_profile(&self) -> Option<neoism_protocol::agent::SenderProfile> {
        Some(neoism_protocol::agent::SenderProfile {
            v: 1, name: self.local_name.trim().chars().take(32).collect(), seed: self.senders.seed.clone(),
            gold: self.orbs.uses_gold(&self.local_name),
        }).filter(|p| p.valid())
    }

    pub(super) fn restore_senders(&self, sid: &str, messages: &mut [HistoryMessage]) {
        // Mobile ownership is presentation-only. Keep the echoed author intact
        // for when the active credential no longer matches the recorded sender.
        if self.paired_chat_device() { return; }
        for message in messages {
            if message.sender.is_none() && self.recorded_sender(sid, message) { message.author = Some(self.local_name.clone()); }
        }
    }

    // Memoization and painting must resolve the same name and palette. Trim the
    // tooltip, not the raw author used for exact host profile matching.
    pub(super) fn bubble_sender<'a>(&'a self, sid: &str, message: &'a HistoryMessage) -> BubbleSender<'a> {
        if message.kind == HistoryMessageKind::User && message.role == Role::User
            && let Some(profile) = message.sender.as_ref().filter(|p| p.valid()) {
            // Do not apply a viewer's private photo, current settings, or QR palette.
            return BubbleSender { own: false, label: &profile.name, seed: &profile.seed, gold: profile.gold };
        }
        let own = self.recorded_sender(sid, message);
        let author = if own { Some(self.local_name.as_str()) } else {
            message.author.as_deref().filter(|a| !a.trim().is_empty() && a.trim() != "daemon:local-agent")
        };
        // A different phone can have the same display name. On the mobile
        // socket only our IDs get the local palette; an exact QR profile can
        // still style the host's own rows even if our names collide.
        let (seed, gold) = if !own && author == Some(self.local_name.as_str()) && self.paired_chat_device() {
            (self.local_name.as_str(), self.paired_chat_profile().is_some_and(|p| p.gold && p.author == self.local_name))
        } else {
            self.chat_orb_identity(author)
        };
        BubbleSender { own, label: author.map(str::trim).unwrap_or("Unknown user"), seed, gold }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::daemon::{Daemon, Target};
    use neoism_protocol::agent::AgentServerMessage as Reply;
    use serde_json::json;

    #[test]
    fn paired_mobile_sender_matches_first_frame_after_receipt_echo_and_reload() {
        for sid in ["personal", "regular"] {
            let dir = tempfile::tempdir().unwrap();
            let home = dir.path().join("sandbox");
            Senders::load(&home, None).save_phone_profile(&ChatProfile { author: "Phone".into(), gold: true }).unwrap();
            let fixture = || {
                let mut app = App::surface_with_senders(String::new(), Senders::load(&home, None), true);
                let (daemon, requests) = Daemon::capture_requests();
                let target = Target { url: "wss://fixture.invalid/mobile-device/session#pin".into(), auth_token: Some("grant".into()), ..Default::default() };
                app.server.link.current = Some(crate::servers::Selection { endpoint: target.url.clone(), auth_token: target.auth_token.clone(), ..Default::default() });
                daemon.retarget(target);
                app.daemon = Some(daemon);
                app.connection = crate::app::Connection::Connected;
                app.workspace_ready = true;
                app.open_conversation(sid);
                if sid == "personal" {
                    app.sessions.get_mut(sid).unwrap().selection.get_or_insert_with(Default::default).agent = "neo".into();
                }
                assert_eq!(app.is_neo(), sid == "personal");
                app.apply_agent(Reply::MobilePromptReady);
                (app, requests)
            };
            let (mut app, requests) = fixture();
            app.submit_prompt(sid, "fixture".into());
            let seed = app.senders.seed.clone();
            let expected = BubbleSender { own: false, label: "Phone", seed: &seed, gold: true };
            let first = &app.sessions[sid].messages[0];
            assert_eq!(app.bubble_sender(sid, first), expected);
            let id = first.id.clone();
            app.poll_mobile_outbox(&mut rune::Tx::default(), std::time::Instant::now());
            let wire = requests().into_iter().find_map(|(_, m)| m.get("SubmitPrompt").cloned()).unwrap();
            assert_eq!(wire["author"], "Phone");
            assert_eq!(wire["message_id"], id);
            app.apply_agent(Reply::MobilePromptReceipt { session_id: sid.into(), message_id: id.clone(), accepted: true, retryable: false, error: None });
            assert_eq!(app.bubble_sender(sid, &app.sessions[sid].messages[0]), expected);

            // Same ID, different author, exactly as MobileAgent sends it back.
            let echo: HistoryMessage = serde_json::from_value(json!({"id":id,"role":"User","kind":"User","text":"fixture","author":"Neoism Mobile","sender":wire["sender"]})).unwrap();
            app.apply_agent(Reply::MessageUpdated { session_id: sid.into(), parent_message_id: None, message: echo.clone() });
            assert_eq!(app.sessions[sid].messages.len(), 1);
            assert_eq!(app.sessions[sid].messages[0].author, echo.author);
            assert_eq!(app.bubble_sender(sid, &app.sessions[sid].messages[0]), expected);
            app.agent_resync(true);
            assert_eq!(app.bubble_sender(sid, &app.sessions[sid].messages[0]), expected);

            let (mut loaded, _) = fixture();
            loaded.apply_agent(Reply::HistoryChunk { session_id: sid.into(), next_cursor: None, messages: vec![echo.clone()] });
            assert_eq!(loaded.bubble_sender(sid, &loaded.sessions[sid].messages[0]), expected);
            assert!(!loaded.recorded_sender("other", &echo));
            let mut other = echo.clone();
            other.sender = None;
            other.id = "msg_rune_unrelated".into();
            for name in ["Neoism Mobile", "Phone"] {
                other.author = Some(name.into());
                let unverified = loaded.bubble_sender(sid, &other);
                assert!(!unverified.own && !unverified.gold);
            }
            let current = loaded.server.link.current.as_mut().unwrap();
            current.auth_token = Some("different".into());
            assert!(!loaded.bubble_sender(sid, &echo).own);
            let current = loaded.server.link.current.as_mut().unwrap();
            current.auth_token = Some("grant".into());
            current.endpoint = "wss://other.invalid/mobile-device/session#pin".into();
            assert_eq!(loaded.bubble_sender(sid, &echo), expected);
            let foreign = loaded.bubble_sender(sid, &other);
            assert!(!foreign.own && !foreign.gold);
            assert_eq!(foreign.seed, "Phone");
        }
    }

    #[test]
    fn paired_desktop_sender_echo_and_reload_are_host_and_session_scoped() {
        let dir = tempfile::tempdir().unwrap();
        image::RgbImage::new(16, 16).save(dir.path().join("local.png")).unwrap();
        assert!(Senders::load(dir.path(), Some("missing.png")).photo.is_none());
        let fixture = || {
            let mut app = App::new();
            app.local_name = "Mac sender".into();
            app.senders = Senders::load(dir.path(), Some("local.png"));
            assert!(app.senders.photo.is_some());
            let (daemon, requests) = Daemon::capture_requests();
            let target = Target { url: "wss://fixture.test/mobile-device/workspace#pin".into(), auth_token: Some("fixture-token".into()), ..Default::default() };
            app.server.link.current = Some(crate::servers::Selection { endpoint: target.url.clone(), auth_token: target.auth_token.clone(), ..Default::default() });
            daemon.retarget(target);
            app.daemon = Some(daemon);
            app.connection = crate::app::Connection::Connected;
            app.workspace_ready = true;
            app.open_conversation("build");
            (app, requests)
        };
        let (mut app, requests) = fixture();
        app.submit_prompt("build", "fixture".into());
        let wire = requests().into_iter().find_map(|(_, m)| m.get("SubmitPrompt").cloned()).unwrap();
        assert_eq!(wire["author"], "Mac sender");
        for private in ["local.png", "fixture-token", "avatar-path", "fixture.test"] { assert!(!wire.to_string().contains(private)); }
        let id = wire["message_id"].as_str().unwrap();
        let row = |id: &str, author: &str| serde_json::from_value(json!({"id":id,"role":"User","kind":"User","text":"fixture","author":author})).unwrap();
        let own: HistoryMessage = row(id, "daemon:local-agent");
        app.apply_agent(Reply::MessageUpdated { session_id: "build".into(), parent_message_id: None, message: own.clone() });
        assert_eq!(app.sessions["build"].messages[0].author.as_deref(), Some("Mac sender"));
        let (mut loaded, _) = fixture();
        loaded.apply_agent(Reply::HistoryChunk { session_id: "build".into(), next_cursor: None,
            messages: vec![own, row("msg_rune_other", "Another person"), row("msg_rune_same", "Mac sender"), row("msg_rune_old", "daemon:local-agent")] });
        let messages = &loaded.sessions["build"].messages;
        assert_eq!(messages[0].author.as_deref(), Some("Mac sender"));
        assert_eq!(messages[1].author.as_deref(), Some("Another person"));
        assert!(loaded.recorded_sender("build", &messages[0]));
        assert!(!loaded.recorded_sender("elsewhere", &messages[0]));
        assert!(messages[1..].iter().all(|m| !loaded.recorded_sender("build", m)));
        let first = messages[0].clone();
        loaded.server.link.current.as_mut().unwrap().endpoint = "wss://other.test/mobile-device/workspace#pin".into();
        assert!(!loaded.recorded_sender("build", &first));
    }
}