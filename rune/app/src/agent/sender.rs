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