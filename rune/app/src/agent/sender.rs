//! Sender presentation is local. A pairing label or daemon principal is not
//! evidence that a particular person wrote a message.
use crate::app::App;
use neoism_protocol::agent::{HistoryMessage, HistoryMessageKind, Role};
use sha2::{Digest, Sha256};
use std::{collections::HashSet, io::{Read, Write}, path::{Path, PathBuf}};

pub(crate) struct Senders {
    path: Option<PathBuf>,
    sent: HashSet<[u8; 32]>,
    pub(super) photo: Option<rune::Pixels>,
}

impl Default for Senders {
    fn default() -> Self {
        #[cfg(test)]
        { Self { path: None, sent: Default::default(), photo: None } }
        #[cfg(not(test))]
        {
            let dir = crate::config::dir();
            let config = crate::config::read();
            Self::load(&dir, config["presence"]["avatar-path"].as_str())
        }
    }
}

impl Senders {
    pub(super) fn load(dir: &Path, photo: Option<&str>) -> Self {
        let path = dir.join("paired-sender-ids");
        let bytes = std::fs::read(&path).unwrap_or_default();
        let sent = bytes.chunks_exact(32).map(|id| id.try_into().unwrap()).collect();
        let photo = photo.and_then(|file| local_photo(&dir.join(file)));
        Self { path: Some(path), sent, photo }
    }
}

// Only the local presence setting can select a file. Remote labels, paths and
// attachment URLs never enter this loader or receive the decoded pixels.
fn local_photo(path: &Path) -> Option<rune::Pixels> {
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
    pixels.set(128, 128, image.into_rgba8().into_raw());
    Some(pixels)
}

impl App {
    fn sender_key(&self, sid: &str, id: &str) -> Option<[u8; 32]> {
        if !id.starts_with("msg_rune_") || !self.workspace_profile_device() { return None; }
        let host = self.server.link.current.as_ref()?;
        Some(Sha256::new().chain_update(&host.endpoint).chain_update([0]).chain_update(sid)
            .chain_update([0]).chain_update(id).finalize().into())
    }

    pub(super) fn record_desktop_sender(&mut self, sid: &str, id: &str) {
        let Some(key) = self.sender_key(sid, id) else { return };
        if self.senders.sent.insert(key) && let Some(path) = &self.senders.path
            && let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
            // Best effort: a read-only config directory still permits in-memory attribution.
            let _ = file.write_all(&key);
        }
    }

    pub(super) fn desktop_sender(&self, sid: &str, message: &HistoryMessage) -> bool {
        message.role == Role::User && message.kind == HistoryMessageKind::User
            && self.sender_key(sid, &message.id).is_some_and(|key| self.senders.sent.contains(&key))
    }

    pub(super) fn restore_desktop_senders(&self, sid: &str, messages: &mut [HistoryMessage]) {
        for message in messages {
            if self.desktop_sender(sid, message) { message.author = Some(self.local_name.clone()); }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::daemon::{Daemon, Target};
    use neoism_protocol::agent::AgentServerMessage as Reply;
    use serde_json::json;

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
        assert!(loaded.desktop_sender("build", &messages[0]));
        assert!(!loaded.desktop_sender("elsewhere", &messages[0]));
        assert!(messages[1..].iter().all(|m| !loaded.desktop_sender("build", m)));
        let first = messages[0].clone();
        loaded.server.link.current.as_mut().unwrap().endpoint = "wss://other.test/mobile-device/workspace#pin".into();
        assert!(!loaded.desktop_sender("build", &first));
    }
}