//! Image (and file) attachments on the agent composer (`attachment_policy.rs`,
//! `state/input_edit.rs::attach_file_bytes`, GPUiX `App.tsx`'s attachment strip and
//! `ui/AttachmentImage.tsx`):
//!
//! - The paperclip, a pasted image or files dropped on the card attach to the active tab's
//!   draft: each adds an `[imageN]` / `[pdfN]` / `[fileN: name]` token to the text and a chip
//!   in a strip of 64 pt thumbnails at the top of the composer card, removed with its ×.
//! - Submitting sends them with the prompt (`Attachment { kind: mime, path: name, bytes }`),
//!   up to 20 MiB combined (subject to the wire budget), and echoes them as `data:` URLs.
//! - Message photos sit outside the text bubble, stacked when there are several. Horizontal
//!   swipes cycle the stack; clicking opens the set in the full-window preview.

use crate::app::App;
use crate::tabs::TabKind;
use crate::ui::theme::rgb;
use base64::Engine as _;
use neoism_protocol::agent::{Attachment, HistoryAttachment, MOBILE_PHOTO_MAX_BYTES, MOBILE_PHOTO_MAX_COUNT, mobile_photo_filename, mobile_photo_mime};
use rune::{El, KeyEvent, Tx, col, el, row, text};
use std::cell::RefCell;
use std::collections::HashMap;
use std::io::Read as _;
use std::sync::Arc;

/// `MAX_INLINE_ATTACHMENT_BYTES`.
pub const MAX_BYTES: usize = 20 * 1024 * 1024;
// Leave room in the daemon's 64 MiB WebSocket message for text and envelope fields.
const MAX_WIRE_BYTES: usize = 60 * 1024 * 1024;
/// `COMPOSER_THUMB_SIZE` and `MESSAGE_THUMB_SIZE`.
pub const COMPOSER_THUMB: f32 = 64.0;
pub const MESSAGE_THUMB: f32 = 260.0;

/// One attachment waiting on a draft.
#[derive(Clone)]
pub struct Attached {
    pub token: String,
    pub name: String,
    pub mime: String,
    pub bytes: Arc<[u8]>,
}

impl Attached {
    pub fn is_image(&self) -> bool { self.mime.starts_with("image/") }
    /// The cache key its image decodes under.
    fn key(&self, tab: u64) -> String { format!("draft:{tab}:{}", self.token) }
}

/// The open full-window preview: the image's cache key and name.
#[derive(Clone)]
pub struct Preview {
    pub key: String,
    pub name: String,
}

#[derive(Default)]
pub struct Attachments {
    pub pdf: super::pdf::State,
    /// Each tab's attachments, until its draft is sent.
    pub pending: HashMap<u64, Vec<Attached>>,
    /// Decoded images by key (`None`: unreadable). Rune decodes on its own worker.
    images: RefCell<HashMap<String, Option<rune::Image>>>,
    inline_pending: RefCell<Vec<rune::Image>>,
    remote_upgrades: RefCell<HashMap<String, rune::Image>>,
    inline_version: std::cell::Cell<usize>,
    /// Missing replies and negative replies must not poison the cache forever.
    remote_retry: RefCell<HashMap<String, std::time::Instant>>,
    remote_misses: RefCell<HashMap<String, u8>>,
    pub preview: Option<Preview>,
    preview_gallery: Vec<Preview>,
    photo_zoom: PhotoZoom,
    stacks: HashMap<String, usize>,
    swipe: HashMap<String, Swipe>,
}

struct PhotoZoom {
    scale: rune::Live<f32>,
    offset: rune::Live<[f32; 2]>,
    pinch_at: Option<PinchAnchor>,
    drag_from: [f32; 2],
}

struct PinchAnchor {
    cursor: [f32; 2],
    image: [f32; 2],
}

impl Default for PhotoZoom {
    fn default() -> Self {
        Self { scale: rune::Live::new(1.0), offset: rune::Live::new([0.0; 2]), pinch_at: None, drag_from: [0.0; 2] }
    }
}

impl PhotoZoom {
    fn reset(&mut self) {
        self.scale.set(1.0);
        self.offset.set([0.0; 2]);
        self.drag_from = [0.0; 2];
        self.pinch_at = None;
    }

    fn place(&self, scale: f32, offset: [f32; 2], photo: [f32; 2], view: [f32; 2]) {
        self.scale.set(scale);
        self.offset.set(std::array::from_fn(|i| {
            let edge = ((photo[i] * scale - view[i]) * 0.5).max(0.0);
            offset[i].clamp(-edge, edge)
        }));
    }
}

#[derive(Default)]
struct Swipe {
    distance: f32,
    last: Option<std::time::Instant>,
    stepped: Option<std::time::Instant>,
}

impl Swipe {
    fn step(&mut self, delta: f32, now: std::time::Instant) -> isize {
        if self.last.is_none_or(|last| now.duration_since(last).as_millis() > 160) { self.distance = 0.0; }
        self.last = Some(now);
        if self.stepped.is_some_and(|last| now.duration_since(last).as_millis() < 240) { return 0; }
        self.distance += delta;
        if self.distance.abs() < 48.0 { return 0; }
        let step = if self.distance > 0.0 { 1 } else { -1 };
        self.distance = 0.0;
        self.stepped = Some(now);
        step
    }
}

/// The type of a file from its name (`mime_for_path`).
pub fn mime_for(name: &str) -> &'static str {
    match name.rsplit('.').next().map(|e| e.to_ascii_lowercase()).as_deref() {
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("gif") => "image/gif",
        Some("webp") => "image/webp",
        Some("bmp") => "image/bmp",
        Some("pdf") => "application/pdf",
        Some("txt" | "md" | "rs" | "ts" | "tsx" | "js" | "json" | "toml" | "py") => "text/plain",
        _ => "application/octet-stream",
    }
}

/// `file_attachment_token`.
pub fn token_for(name: &str, mime: &str, index: usize) -> String {
    if mime.starts_with("image/") { format!("[image{index}]") }
    else if mime == "application/pdf" { format!("[pdf{index}]") }
    else { format!("[file{index}: {name}]") }
}

/// A user message's text without its `[image…]` anchors (`user_message_display_text`).
#[cfg(test)]
fn display_text(text: &str) -> String {
    display_attachment_text(text, true, false)
}

pub fn display_attachment_text(text: &str, images: bool, pdfs: bool) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find('[') {
        out.push_str(&rest[..start]);
        let after = &rest[start..];
        let Some(end) = after.find(']') else { out.push_str(after); return tidy(&out) };
        let label = after[1..end].trim().to_ascii_lowercase();
        let anchor = (images && label.strip_prefix("image").is_some_and(|s| s.is_empty() || s.starts_with(':') || s.starts_with(|c: char| c.is_ascii_digit())))
            || (pdfs && label.strip_prefix("pdf").is_some_and(|s| !s.is_empty() && s.bytes().all(|c| c.is_ascii_digit())));
        if !anchor { out.push_str(&after[..=end]); }
        rest = &after[end + 1..];
    }
    out.push_str(rest);
    tidy(&out)
}

fn tidy(text: &str) -> String {
    text.split('\n').map(|line| line.split(' ').filter(|w| !w.is_empty()).collect::<Vec<_>>().join(" ")).collect::<Vec<_>>().join("\n").trim().to_owned()
}

/// The bytes a history attachment carries: a `data:` URL's payload, or a local file's.
fn history_bytes(url: &str) -> Option<Vec<u8>> {
    if let Some(rest) = url.strip_prefix("data:") {
        let (_, data) = rest.split_once(";base64,")?;
        return base64::engine::general_purpose::STANDARD.decode(data.trim()).ok();
    }
    let path = url.strip_prefix("file://").unwrap_or(url);
    if path.contains("://") { return None; }
    let bytes = std::fs::read(path.replace("%20", " ")).ok()?;
    (bytes.len() <= MAX_BYTES).then_some(bytes)
}

impl App {
    pub(crate) fn preview_rendered_diagram(&mut self, image: rune::Image) {
        let key = "mermaid-preview".to_owned();
        self.attach.images.borrow_mut().insert(key.clone(), Some(image));
        self.open_image_gallery(vec![Preview { key, name: "Mermaid diagram".into() }], 0);
    }

    /// A decode changes Markdown's placeholder into an image, including inside memoized rows.
    pub fn inline_images_changed(&self) -> bool {
        let expired = self.expire_chat_images(std::time::Instant::now());
        let mut pending = self.attach.inline_pending.borrow_mut();
        let before = pending.len();
        pending.retain(|image| !image.is_ready());
        let mut ready = before - pending.len();
        self.attach.remote_upgrades.borrow_mut().retain(|key, original| {
            if !original.is_ready() { return true; }
            if original.error().is_none() {
                self.attach.images.borrow_mut().insert(key.clone(), Some(original.clone()));
                ready += 1;
            }
            false
        });
        if ready == 0 { return expired; }
        self.attach.inline_version.set(self.attach.inline_version.get().wrapping_add(ready));
        true
    }

    pub fn inline_images_version(&self) -> usize {
        self.attach.inline_version.get()
    }

    pub(crate) fn chat_image_retry_delay(&self) -> Option<std::time::Duration> {
        self.attach.remote_retry.borrow().values().min().map(|deadline| deadline.saturating_duration_since(std::time::Instant::now()))
    }

    fn expire_chat_images(&self, now: std::time::Instant) -> bool {
        let mut images = self.attach.images.borrow_mut();
        let mut changed = false;
        self.attach.remote_retry.borrow_mut().retain(|key, deadline| {
            if *deadline > now { return true; }
            images.remove(key);
            changed = true;
            false
        });
        if changed { self.attach.inline_version.set(self.attach.inline_version.get().wrapping_add(1)); }
        changed
    }

    /// A daemon upgrade/reconnect can make formerly unavailable images readable.
    /// Evict only unfinished requests; decoded images remain useful offline.
    pub(crate) fn retry_chat_images(&self) {
        self.retry_image_link(false);
    }

    pub(super) fn retry_personal_images(&self) {
        self.retry_image_link(true);
    }

    fn retry_image_link(&self, personal: bool) {
        let other = |key: &str| key.starts_with("chat-image:true:") != personal;
        self.attach.remote_misses.borrow_mut().retain(|key, _| other(key));
        let mut images = self.attach.images.borrow_mut();
        self.attach.remote_retry.borrow_mut().retain(|key, _| {
            if other(key) { return true; }
            images.remove(key);
            false
        });
        self.attach.inline_version.set(self.attach.inline_version.get().wrapping_add(1));
    }

    pub fn markdown_images(&self, source: &str) -> HashMap<String, rune::Image> {
        self.message_images("", source)
    }

    pub(crate) fn message_images(&self, message: &str, source: &str) -> HashMap<String, rune::Image> {
        self.session_images(self.remote_image_session().unwrap_or_default(), message, source)
    }

    pub(super) fn session_images(&self, session: &str, message: &str, source: &str) -> HashMap<String, rune::Image> {
        let mut result = HashMap::new();
        for event in pulldown_cmark::Parser::new(source) {
            let pulldown_cmark::Event::Start(pulldown_cmark::Tag::Image { dest_url, .. }) = event else { continue };
            let src = dest_url.to_string();
            let image = self.message_image(session, message, &src);
            if let Some(image) = image { result.insert(src, image); }
        }
        result
    }

    fn image_directory(&self, session: &str) -> &str {
        self.threads.iter().find(|t| t.session_id == session)
            .and_then(|t| t.directory.as_deref()).filter(|dir| !dir.is_empty()).unwrap_or(&self.cwd)
    }

    fn host_image(&self, session: &str) -> bool {
        self.daemon.as_ref().and_then(|d| d.http_target()).is_some() || self.workspace_neo_target(session).is_some()
            || self.server.link.current.is_some()
    }

    fn message_image(&self, session: &str, message: &str, src: &str) -> Option<rune::Image> {
        if src.starts_with("data:image/") { return self.markdown_image_at(src, &self.cwd); }
        if self.host_image(session) {
            if session.is_empty() { return None; }
            return self.remote_chat_image(session, &message_source(message, src));
        }
        self.inline_image_at(src, self.image_directory(session), &image_revision(session, message))
    }

    fn remote_image_session(&self) -> Option<&str> {
        self.daemon.as_ref()?.http_target()?;
        match &self.tabs.get(self.active)?.kind {
            TabKind::Agent { session: Some(session) } => Some(session),
            _ => None,
        }
    }

    fn remote_image_key(&self, session: &str, source: &str) -> Option<String> {
        let (link, personal, _) = self.image_link(session)?;
        Some(format!("chat-image:{personal}:{}:{}:{}:{session}:{source}", link.link_number, link.target_epoch(), session.len()))
    }

    fn remote_chat_image(&self, session: &str, source: &str) -> Option<rune::Image> {
        let key = self.remote_image_key(session, source)?;
        if let Some(image) = self.attach.images.borrow().get(&key) { return image.clone(); }
        // Keep a long timeout for silent older daemons. Explicit misses retry sooner.
        let (_, _, connected) = self.image_link(session)?;
        if !connected { return None; }
        self.attach.remote_retry.borrow_mut().insert(key.clone(), std::time::Instant::now() + std::time::Duration::from_secs(60));
        self.attach.images.borrow_mut().insert(key, None);
        self.send_agent(neoism_protocol::agent::AgentClientMessage::GetChatImage {
            session_id: session.to_owned(), source: source.to_owned(), accept_base64: true, preview_first: true,
        });
        // Requests originate during view construction, after poll. Arrange one
        // poll to arm the deadline even if the host never sends any reply.
        if let Some(wake) = &self.waker { wake(); }
        None
    }

    pub(super) fn apply_chat_preview(&mut self, session: &str, source: &str, bytes: Vec<u8>) {
        let Some(key) = self.remote_image_key(session, source) else { return };
        if !self.attach.remote_retry.get_mut().contains_key(&key) { return; }
        let Some(cache) = &self.images else { return };
        let image = cache.load(bytes);
        self.attach.inline_pending.get_mut().push(image.clone());
        self.attach.images.get_mut().insert(key, Some(image));
    }

    pub(super) fn apply_chat_image(&mut self, session: &str, source: &str, bytes: Vec<u8>) {
        let Some(key) = self.remote_image_key(session, source) else { return };
        if !self.attach.remote_retry.borrow().contains_key(&key) { return; }
        let image = self.images.as_ref().filter(|_| !bytes.is_empty()).map(|cache| cache.load(bytes));
        if let Some(original) = &image {
            self.attach.remote_retry.borrow_mut().remove(&key);
            self.attach.remote_misses.borrow_mut().remove(&key);
            // Keep the preview on screen until the full decode can replace it in one frame.
            if matches!(self.attach.images.get_mut().get(&key), Some(Some(_))) {
                self.attach.remote_upgrades.get_mut().insert(key, original.clone());
                return;
            }
        } else {
            // Streaming Markdown can reach the client before the host persists the share.
            let misses = self.attach.remote_misses.get_mut().entry(key.clone()).or_default();
            let delay = [500, 1500, 5000, 15000, 60000][*misses as usize];
            *misses = (*misses + 1).min(4);
            self.attach.remote_retry.get_mut().insert(key, std::time::Instant::now() + std::time::Duration::from_millis(delay));
            return;
        }
        if let Some(image) = &image { self.attach.inline_pending.borrow_mut().push(image.clone()); }
        self.attach.images.borrow_mut().insert(key, image);
        self.attach.inline_version.set(self.attach.inline_version.get().wrapping_add(1));
    }

    /// Shared note-body/cover loader. `base_dir` is the note's directory, never the
    /// process cwd. Rune performs file reads and image decoding on its worker;
    /// completion uses the same poll/version lifecycle as agent inline images.
    /// Unsupported network schemes return None (no implicit network requests).
    pub fn markdown_image_at(&self, src: &str, base_dir: &str) -> Option<rune::Image> {
        self.inline_image_at(src, base_dir, "")
    }

    fn inline_image_at(&self, src: &str, base_dir: &str, message: &str) -> Option<rune::Image> {
        let cache = self.images.as_ref()?;
        let path = inline_path(src, base_dir).or_else(|| src.starts_with("data:image/").then(|| src.to_owned()))?;
        let key = inline_key(message, &path);
        if let Some(image) = self.attach.images.borrow().get(&key) { return image.clone(); }
        let image = if path.starts_with("data:") { history_bytes(&path).map(|bytes| cache.load(bytes)) }
            else { Some(cache.file_versioned(&path, 1024.0, 2.0, message)) };
        if let Some(image) = &image { self.attach.inline_pending.borrow_mut().push(image.clone()); }
        self.attach.images.borrow_mut().insert(key, image.clone());
        image
    }

    pub(crate) fn viewer_file_image(&self, tab: u64, path: &str) -> Option<rune::Image> {
        let cache = self.images.as_ref()?;
        let key = format!("viewer:{tab}");
        if let Some(image) = self.attach.images.borrow().get(&key) { return image.clone(); }
        let image = cache.file(std::path::Path::new(&self.cwd).join(path), 1024.0, 2.0);
        self.attach.inline_pending.borrow_mut().push(image.clone());
        self.attach.images.borrow_mut().insert(key, Some(image.clone()));
        Some(image)
    }

    pub(crate) fn forget_image_viewer(&mut self, tab: u64) {
        self.attach.images.get_mut().remove(&format!("viewer:{tab}"));
    }

    pub fn preview_inline_image(&mut self, message: &str, src: &str, name: &str) {
        let session = self.remote_image_session().unwrap_or_default().to_owned();
        self.preview_session_image(&session, message, src, name);
    }

    pub(super) fn preview_session_image(&mut self, session: &str, message: &str, src: &str, name: &str) {
        let Some(preview) = self.inline_preview(session, message, src, name) else { return };
        self.open_image_gallery(vec![preview], 0);
    }

    fn inline_preview(&self, session: &str, message: &str, src: &str, name: &str) -> Option<Preview> {
        let key = if !src.starts_with("data:image/") && self.host_image(session) {
            self.remote_image_key(session, &message_source(message, src))?
        } else {
            let path = inline_path(src, self.image_directory(session)).or_else(|| src.starts_with("data:image/").then(|| src.to_owned()))?;
            inline_key(&image_revision(session, message), &path)
        };
        Some(Preview { key, name: name.to_owned() })
    }

    /// The attachment button opens the file browser for chat media.
    pub fn request_attach(&mut self) {
        self.open_file_browser(crate::browser::Mode::AttachImage);
    }

    /// Attach files from the browser or a drop, reporting rejected files together.
    pub fn attach_images(&mut self, paths: &[std::path::PathBuf]) {
        let mut errors = Vec::new();
        for path in paths {
            let name = path.file_name().unwrap_or(path.as_os_str()).to_string_lossy();
            let mime = mime_for(&name);
            let result = (|| {
                if path.extension().and_then(|e| e.to_str()).is_some_and(|ext| {
                    matches!(ext.to_ascii_lowercase().as_str(), "heic" | "heif" | "avif" | "tif" | "tiff" | "svg")
                }) { return Err("Unsupported picture format. Export it as PNG or JPEG."); }
                let metadata = path.metadata().map_err(|_| "Could not find or read the file.")?;
                if !metadata.is_file() { return Err("Not a regular file."); }
                if metadata.len() > MAX_BYTES as u64 { return Err("File exceeds the 20 MiB attachment limit."); }
                let mut bytes = Vec::new();
                std::fs::File::open(path).and_then(|file| file.take(MAX_BYTES as u64 + 1).read_to_end(&mut bytes))
                    .map_err(|_| "Could not read the file.")?;
                self.add_attachment(&name, mime, bytes)
            })();
            if let Err(reason) = result { errors.push(format!("{name}: {reason}")); }
        }
        if !errors.is_empty() {
            self.modal = Some(crate::ui::modal::Modal::notice("Could not attach files", &errors.join("\n")));
        }
    }

    /// `attach_file_bytes`: add one attachment to the active tab's draft.
    pub fn attach_bytes(&mut self, name: &str, mime: &str, bytes: Vec<u8>) -> bool {
        if let Err(reason) = self.add_attachment(name, mime, bytes) {
            self.modal = Some(crate::ui::modal::Modal::notice("Could not attach file", &format!("{name}: {reason}")));
            return false;
        }
        true
    }

    fn add_attachment(&mut self, name: &str, mime: &str, bytes: Vec<u8>) -> Result<(), &'static str> {
        if bytes.is_empty() { return Err("The file is empty."); }
        if bytes.len() > MAX_BYTES { return Err("File exceeds the 20 MiB attachment limit."); }
        let index = self.active;
        if !matches!(self.tabs.get(index).map(|t| &t.kind), Some(TabKind::Agent { .. })) { return Err("Open an agent chat first."); }
        let paired = self.paired_chat_device();
        if paired {
            // The first prompt still owns this tab's attachment list until ThreadCreated.
            if self.tabs[index].pending_prompt.is_some() { return Err("Wait for the new chat to open before attaching another photo."); }
            Self::mobile_photo_type(name, mime)?;
        }
        // iOS prepares picks in the provider callback, not on the UI thread.
        #[cfg(not(target_os = "ios"))]
        let converted = if paired {
            self.attachment_budget(index, Some(&[]))?;
            crate::mobile_photo::paired_jpeg(name, &bytes)
        } else { None };
        #[cfg(not(target_os = "ios"))]
        let (name, mime, bytes) = match converted {
            Some((ref filename, jpeg)) => {
                Self::mobile_photo_type(filename, "image/jpeg")?;
                (filename.as_str(), "image/jpeg", jpeg)
            }
            None => (name, mime, bytes),
        };
        self.attachment_budget(index, Some(&bytes))?;
        let tab = self.tabs[index].id;
        let list = self.attach.pending.entry(tab).or_default();
        let mut n = list.len() + 1;
        let token = loop {
            let token = token_for(name, mime, n);
            if !list.iter().any(|a| a.token == token) && !self.tabs[index].draft.text.contains(&token) { break token; }
            n += 1;
        };
        list.push(Attached { token: token.clone(), name: name.to_owned(), mime: mime.to_owned(), bytes: bytes.into() });
        let draft = &mut self.tabs[index].draft;
        draft.insert_pill(format!("attachment:{token}"), &token);
        draft.paste(" ");
        Ok(())
    }

    fn mobile_photo_type(name: &str, mime: &str) -> Result<(), &'static str> {
        if mobile_photo_mime(mime) && mobile_photo_filename(name) { Ok(()) }
        else { Err("Paired mobile chat accepts only photos with a valid filename.") }
    }

    fn attachment_budget(&self, index: usize, additional: Option<&[u8]>) -> Result<(), &'static str> {
        let tab = &self.tabs[index];
        let live = self.attach.pending.get(&tab.id).into_iter().flatten().filter(|a| {
            tab.draft.pills().any(|(_, id)| id.strip_prefix("attachment:") == Some(a.token.as_str()))
        });
        let size = live.clone().map(|a| a.bytes.len()).sum::<usize>() + additional.map_or(0, |bytes| bytes.len());
        if self.paired_chat_device() {
            if live.clone().count() + usize::from(additional.is_some()) > MOBILE_PHOTO_MAX_COUNT {
                return Err("Paired mobile chat allows up to four photos. Remove one before adding another.");
            }
            if size > MOBILE_PHOTO_MAX_BYTES {
                return Err("Photos exceed the 4 MiB message limit. Choose a smaller photo or send photos separately.");
            }
            for a in live { Self::mobile_photo_type(&a.name, &a.mime)?; }
            return Ok(());
        }
        if size > MAX_BYTES { return Err("Attachments can total at most 20 MiB per message. Remove or resize a file."); }
        // The current wire protocol encodes each byte as up to three digits plus a comma.
        if size > MAX_WIRE_BYTES / 4 && live.flat_map(|a| a.bytes.iter()).chain(additional.into_iter().flatten())
            .map(|&b| 2 + usize::from(b >= 10) + usize::from(b >= 100)).sum::<usize>() > MAX_WIRE_BYTES
        { return Err("These attachments are too large to send together. Remove or resize a file."); }
        Ok(())
    }

    pub(crate) fn check_attachment_budget(&mut self, index: usize) -> bool {
        if let Err(reason) = self.attachment_budget(index, None) {
            self.modal = Some(crate::ui::modal::Modal::notice("Could not send attachments", reason));
            return false;
        }
        true
    }

    pub(crate) fn clear_draft_attachment_images(&mut self, tab: u64) {
        let prefix = format!("draft:{tab}:");
        self.attach.images.get_mut().retain(|key, _| !key.starts_with(&prefix));
        if self.attach.preview.as_ref().is_some_and(|p| p.key.starts_with(&prefix)) { self.attach.close_preview(); }
    }

    /// The × on a chip: drop the attachment and its token.
    pub fn remove_attachment(&mut self, tab: u64, token: &str) {
        if let Some(t) = self.tabs.iter_mut().find(|t| t.id == tab) {
            let range = t.draft.pills().find(|(_, id)| id.strip_prefix("attachment:") == Some(token)).map(|(r, _)| r);
            if let Some(range) = range {
                t.draft.anchor = range.start;
                t.draft.focus = range.end;
                t.draft.paste("");
            }
        }
    }

    /// A pasted image (Ctrl+V or Super+V with an image on the clipboard) attaches as
    /// `clipboard-image-N.png`. Consumes image pastes even when rejected.
    pub fn paste_image(&mut self, content: &rune::ClipboardContent) -> bool {
        let Some(image) = content.image() else { return false };
        let n = self.tabs.get(self.active).and_then(|t| self.attach.pending.get(&t.id)).map_or(0, Vec::len) + 1;
        self.attach_bytes(&format!("clipboard-image-{n}.png"), "image/png", image.png().to_vec());
        true
    }

    /// Take the attachments a tab's draft carries for its prompt: the wire form, and the
    /// transcript's echo.
    pub fn take_attachments(&mut self, session_id: &str) -> (Vec<Attachment>, Vec<HistoryAttachment>) {
        let tab = self.tabs.iter().find(|t| matches!(&t.kind, TabKind::Agent { session: Some(id) } if id == session_id)).map(|t| t.id);
        let list = tab.and_then(|tab| {
            self.clear_draft_attachment_images(tab);
            self.attach.pending.remove(&tab)
        }).unwrap_or_default();
        let wire = list.iter().map(|a| Attachment { kind: a.mime.clone(), path: Some(a.name.clone()), bytes: a.bytes.to_vec() }).collect();
        let echo = list.iter().map(|a| HistoryAttachment {
            filename: a.name.clone(),
            url: format!("data:{};base64,{}", a.mime, base64::engine::general_purpose::STANDARD.encode(&a.bytes)),
            mime: a.mime.clone(),
        }).collect();
        (wire, echo)
    }

    /// The decoded image under `key`, loading it from `bytes` the first time it's asked for.
    pub fn attachment_image(&self, key: &str, bytes: impl FnOnce() -> Option<Vec<u8>>) -> Option<rune::Image> {
        if let Some(image) = self.attach.images.borrow().get(key) { return image.clone(); }
        let images = self.images.as_ref()?;
        let image = bytes().map(|b| images.load(b));
        if let Some(image) = &image { self.attach.inline_pending.borrow_mut().push(image.clone()); }
        self.attach.images.borrow_mut().insert(key.to_owned(), image.clone());
        image
    }

    fn draft_image(&self, tab: u64, a: &Attached) -> Option<rune::Image> {
        let bytes = a.bytes.clone();
        self.attachment_image(&a.key(tab), move || Some(bytes.to_vec()))
    }

    /// A history attachment's image, keyed by its message and place.
    pub fn history_image(&self, session: &str, message_id: &str, index: usize, a: &HistoryAttachment) -> Option<rune::Image> {
        if !a.url.starts_with("data:") {
            return self.message_image(session, message_id, &a.url);
        }
        let url = a.url.clone();
        self.attachment_image(&format!("history:{message_id}:{index}"), move || history_bytes(&url))
    }

    /// Esc closes the preview. Returns whether the key was taken.
    pub fn image_preview_key(&mut self, event: &KeyEvent, tx: &mut rune::Tx) -> bool {
        if self.attach.pdf.key(event, tx) {
            return true;
        }
        if self.attach.preview.is_none() { return false; }
        if event.key == rune::Key::Escape { self.attach.close_preview(); }
        if event.key == rune::Key::Right { self.step_image_preview(1); }
        if event.key == rune::Key::Left { self.step_image_preview(-1); }
        // The preview is modal: nothing behind it takes keys.
        true
    }

    fn step_image_preview(&mut self, step: isize) {
        let Some(current) = &self.attach.preview else { return };
        let gallery = &self.attach.preview_gallery;
        let Some(index) = gallery.iter().position(|p| p.key == current.key) else { return };
        if gallery.len() < 2 { return; }
        self.attach.preview = Some(gallery[(index as isize + step).rem_euclid(gallery.len() as isize) as usize].clone());
        self.attach.photo_zoom.reset();
    }

    fn open_image_gallery(&mut self, gallery: Vec<Preview>, selected: usize) {
        self.attach.preview = gallery.get(selected).cloned();
        self.attach.preview_gallery = if gallery.len() > 1 { gallery } else { Vec::new() };
        self.attach.photo_zoom.reset();
    }

    pub(super) fn gallery_preview(&self, key: String, name: String, image: Option<rune::Image>) -> Preview {
        self.attach.images.borrow_mut().insert(key.clone(), image);
        Preview { key, name }
    }
}

/// A thumbnail: a bordered rounded square holding the whole image, fitted (`render_image_strip`).
fn thumb(app: &App, image: Option<rune::Image>, size: f32) -> El {
    let p = app.pal;
    let s = app.ty.scale();
    let inner = el().w(size).h(size).radius(11.0 * s).fill(rgb(p.bg)).clip_rounded(11.0 * s);
    let inner = match image {
        Some(image) if image.error().is_none() => inner.child(el().w(size).h(size).pixels_fit(image.pixels(), rune::SurfaceFit::Fit)),
        _ => inner.center().child(text("Image unavailable").font(app.ty.sized(10.0)).color(rgb(p.muted)).wrap()),
    };
    el().padding(2.0 * s).radius(13.0 * s).fill(rgb(p.border).alpha(0.9)).child(inner)
}

pub(super) fn inline_path(src: &str, cwd: &str) -> Option<String> {
    // Normalize the base before URL joining: otherwise a trailing `..` is
    // treated as a directory name when a relative image also climbs a level.
    use std::path::{Component, Path, PathBuf};
    let mut base = PathBuf::new();
    for part in Path::new(cwd).components() {
        match part {
            Component::CurDir => {},
            Component::ParentDir if base.file_name().is_some_and(|n| n != "..") => { base.pop(); },
            Component::ParentDir if !base.has_root() => base.push(".."),
            Component::ParentDir => {},
            _ => base.push(part.as_os_str()),
        }
    }
    let path = if src.starts_with("file:") {
        url::Url::parse(src).ok()?.to_file_path().ok()?
    } else if cfg!(windows) && Path::new(src).is_absolute() {
        // A Windows drive prefix is not a URL scheme.
        PathBuf::from(src)
    } else {
        // Web URLs and other schemes must never become local filesystem paths.
        if src.contains(':') && !Path::new(src).is_absolute() { return None; }
        // Markdown destinations may percent-encode spaces/non-ASCII filenames.
        // URL joining is lexical and performs no filesystem or network work.
        if let Ok(url) = url::Url::from_directory_path(&base) {
            url.join(src).ok()?.to_file_path().ok()?
        } else { std::path::PathBuf::from(src) }
    };
    Some(if path.is_absolute() { path } else { base.join(path) }.to_string_lossy().into_owned())
}

fn image_revision(session: &str, message: &str) -> String {
    if session.is_empty() { message.to_owned() } else { format!("{}:{session}:{message}", session.len()) }
}

fn inline_key(message: &str, path: &str) -> String {
    if message.is_empty() || path.starts_with("data:") { format!("inline:{path}") }
    else { format!("message-image:{}:{message}:{path}", message.len()) }
}

// The host resolves file URLs without fragments but echoes the entire source.
// This also separates out-of-order replies without requiring a protocol upgrade.
fn message_source(message: &str, src: &str) -> String {
    if message.is_empty() { src.to_owned() } else { format!("{src}#neoism-message={message}") }
}

/// The composer's attachment strip: a 64 pt thumbnail (or the file's name) and a × per
/// attachment, scrolling sideways when they overflow.
pub fn composer_strip(app: &App, tab: u64) -> Option<El> {
    let list = app.attach.pending.get(&tab).filter(|l| !l.is_empty())?;
    let draft = &app.tabs.iter().find(|t| t.id == tab)?.draft;
    let list: Vec<_> = list.iter().filter(|a| draft.pills().any(|(_, id)| id.strip_prefix("attachment:") == Some(a.token.as_str()))).collect();
    if list.is_empty() { return None; }
    let p = app.pal;
    let s = app.ty.scale();
    let mut strip = row().key("attachment-strip").gap(6.0 * s).center_y();
    for a in list {
        let token = a.token.clone();
        let body = if a.is_image() {
            let (key, name) = (a.key(tab), a.name.clone());
            thumb(app, app.draft_image(tab, a), COMPOSER_THUMB * s)
                .on_press(move |s: &mut App| {
                    s.open_image_gallery(vec![Preview { key: key.clone(), name: name.clone() }], 0);
                })
        } else {
            text(a.name.clone()).font(app.ty.sized(11.0)).color(rgb(p.fg)).truncate().max_w(160.0 * s)
        };
        strip = strip.child(row().key(format!("attachment:{}", a.token)).gap(6.0 * s).padding(5.0 * s).radius(5.0 * s).fill(rgb(p.blue).alpha(0.2)).border(s, rgb(p.blue).alpha(0.4)).center_y()
            .child(body)
            .child(el().key("remove").w(18.0 * s).h(18.0 * s).center()
                .child(text("\u{d7}").font(app.ty.sized(13.0)).color(rgb(p.muted)))
                .on_press(move |s: &mut App| s.remove_attachment(tab, &token))));
    }
    // Hugging its chips at the card's left, never stretched across it.
    Some(row().w_full().justify_start().items_start().child(strip))
}

/// A standalone photo or a fanned, swipeable stack. Every image remains reachable.
pub fn message_strip(app: &App, session: &str, message_id: &str, attachments: &[HistoryAttachment], max_w: f32) -> Option<El> {
    let photos = photo_strip(app, session, message_id, attachments, max_w);
    let mut cards = attachments.iter().enumerate().filter(|(_, a)| super::pdf::is_pdf(a)).map(|(i, a)| {
        super::pdf::attachment_card(app, message_id, i, a, max_w)
    });
    let Some(first) = cards.next() else { return photos };
    let mut strip = col().items_end().gap(8.0 * app.ty.scale());
    if let Some(photos) = photos { strip = strip.child(photos); }
    strip = strip.child(first);
    for card in cards { strip = strip.child(card); }
    Some(strip)
}

fn photo_strip(app: &App, session: &str, message_id: &str, attachments: &[HistoryAttachment], max_w: f32) -> Option<El> {
    let images: Vec<(usize, &HistoryAttachment)> = attachments.iter().enumerate().filter(|(_, a)| a.mime.starts_with("image/")).collect();
    if images.is_empty() { return None; }
    // Decode all members once so cycling and opening the gallery never produces missing keys.
    let decoded: Vec<_> = images.iter().map(|(index, a)| app.history_image(session, message_id, *index, a)).collect();
    let gallery: Vec<_> = images.iter().zip(&decoded).map(|((index, a), image)|
        app.gallery_preview(format!("history:{message_id}:{index}"), a.filename.clone(), image.clone())).collect();
    Some(photo_stack(app, message_id, gallery, decoded, max_w, false))
}

fn swipe_step(drag: &rune::Drag) -> Option<isize> {
    (matches!(drag.phase, rune::Phase::Up) && !drag.cancelled() && drag.dx.abs() > 48.0 && drag.dx.abs() > drag.dy.abs())
        .then_some(if drag.dx < 0.0 { 1 } else { -1 })
}

impl Attachments {
    pub(super) fn close_preview(&mut self) {
        self.preview = None;
        self.preview_gallery.clear();
        self.photo_zoom.reset();
    }

    fn step_stack(&mut self, id: &str, count: usize, step: isize) {
        let index = self.stacks.entry(id.to_owned()).or_default();
        *index = (*index as isize + step).rem_euclid(count as isize) as usize;
        // Assistant rows and Markdown blocks are memoized, unlike user bubbles.
        self.inline_version.set(self.inline_version.get().wrapping_add(1));
    }
}

/// The same stack, swipe policy and full-window gallery for both message roles and sources.
pub(super) fn photo_stack(app: &App, message_id: &str, gallery: Vec<Preview>, decoded: Vec<Option<rune::Image>>, max_w: f32, caption: bool) -> El {
    let s = app.ty.scale();
    let count = gallery.len();
    let selected = app.attach.stacks.get(message_id).copied().unwrap_or(0) % count;
    let name = gallery[selected].name.clone();
    let neo_photo = caption && app.is_neo();
    let unavailable = |i: usize| decoded[i].as_ref().is_none_or(|image| image.error().is_some());
    let show_caption = caption && !name.is_empty() && (!neo_photo || unavailable(selected));
    let size = (MESSAGE_THUMB * s).min((max_w - 28.0 * s).max(1.0));
    let height = if count == 1 {
        decoded[0].as_ref().and_then(|image| image.size()).map(|[w, h]| (size * h as f32 / w.max(1) as f32).clamp(size * 0.5, size * 1.3)).unwrap_or(size)
    } else { size };
    let mut stack = el().key(format!("photo-stack:{message_id}")).w(size + 28.0 * s).h(height + 28.0 * s);
    if neo_photo && count > 1 {
        let position = format!("Image {} of {count}", selected + 1);
        stack = stack.label(if name.is_empty() { position } else { format!("{name}, {position}") });
    } else if neo_photo && !name.is_empty() { stack = stack.label(name.clone()); }
    for depth in (0..count.min(3)).rev() {
        let index = (selected + depth) % count;
        let image = el().w(size).h(height).radius(14.0 * s).clip_rounded(14.0 * s).fill(rgb(app.pal.surface));
        let image = match &decoded[index] {
            Some(handle) if !neo_photo || !unavailable(index) => image.child(el().w(size).h(height).pixels_fit(handle.pixels(), rune::SurfaceFit::Fill)),
            _ => image.center().child(text("Image unavailable").font(app.ty.sized(11.0)).color(rgb(app.pal.muted))),
        };
        stack = stack.child(image.rotate(if depth == 0 { 0.0 } else if depth == 1 { -0.075 } else { 0.09 })
            .absolute((14.0 + depth as f32 * 2.0) * s, (14.0 - depth as f32 * 3.0) * s));
    }
    if count > 1 {
        let id = message_id.to_owned();
        stack = stack.touch_horizontal_drag().on_drag(move |a: &mut App, drag: &mut rune::Drag, tx: &mut Tx| {
            if let Some(step) = swipe_step(drag) { a.attach.step_stack(&id, count, step); }
            else { tx.live_only(); }
        });
    }
    let id = message_id.to_owned();
    let stack = stack.on_press(move |a: &mut App| {
        a.open_image_gallery(gallery.clone(), selected);
    }).on_wheel(move |a: &mut App, e: rune::WheelEvent, _: &mut Tx| {
        if count < 2 || !(e.dx.abs() > e.dy.abs() || e.mods.shift) { return false; }
        if e.momentum { return true; }
        let delta = -if e.dx.abs() > e.dy.abs() { e.dx } else { e.dy };
        let step = a.attach.swipe.entry(id.clone()).or_default().step(if e.precise { delta } else { delta * 48.0 }, std::time::Instant::now());
        if step != 0 { a.attach.step_stack(&id, count, step); }
        true
    });
    let mut photos = col().w(size + 28.0 * s).items_end().child(stack);
    if count > 1 && !neo_photo {
        photos = photos.child(text(format!("{} / {}", selected + 1, count)).font(app.ty.sized(10.0)).color(rgb(app.pal.muted)));
    }
    if show_caption {
        photos = photos.child(text(name).font(app.ty.sized(11.0)).color(rgb(app.pal.muted)).max_w(size).wrap());
    }
    photos
}

/// The full-window preview shows just the photo and controls over the backdrop.
pub fn preview(app: &App, [top, right, bottom, left]: [f32; 4]) -> El {
    let phone_fixture = rune::tooling::headless_run().is_some()
        && std::env::var_os("NEOISM_RUNE_PREVIEW").is_some();
    preview_for_platform(app, [top, right, bottom, left], cfg!(target_os = "ios") || phone_fixture)
}

fn preview_for_platform(app: &App, [top, right, bottom, left]: [f32; 4], phone: bool) -> El {
    let Some(preview) = &app.attach.preview else { return el() };
    let p = app.pal;
    let [w, h] = app.window;
    let safe_w = (w - left - right).max(0.0);
    let safe_h = (h - top - bottom).max(0.0);
    let image = app.attach.images.borrow().get(&preview.key).cloned().flatten();
    let (view, center) = if phone {
        ([(safe_w - 24.0).max(1.0), (safe_h - 112.0).max(1.0)], [left + safe_w * 0.5, top + safe_h * 0.5])
    } else {
        (crate::ui::modal::available(app, 32.0), [w * 0.5, h * 0.5])
    };
    let mut photo_size = None;
    let body = match image {
        Some(image) if image.size().is_some() => {
            let [iw, ih] = image.size().unwrap();
            let (iw, ih) = (iw.max(1) as f32, ih.max(1) as f32);
            let fit = (view[0] / iw).min(view[1] / ih);
            let photo = [iw * fit, ih * fit];
            photo_size = Some(photo);
            // Size the hit target to the actual pixels rather than the letterboxed fit area.
            el().key("image-preview-photo").w(photo[0]).h(photo[1]).absolute(center[0] - photo[0] * 0.5, center[1] - photo[1] * 0.5)
                .pixels_fit(image.pixels(), rune::SurfaceFit::Fit)
                .live_scale(&app.attach.photo_zoom.scale).live_offset(&app.attach.photo_zoom.offset)
                .on_press(|_: &mut App| {})
                .on_drag(move |a: &mut App, drag: &mut rune::Drag, tx: &mut Tx| {
                    let zoom = &mut a.attach.photo_zoom;
                    let scale = zoom.scale.get();
                    match drag.phase {
                        rune::Phase::Down => zoom.drag_from = zoom.offset.get(),
                        rune::Phase::Move if scale > 1.0 => {
                            let [x, y] = zoom.drag_from;
                            zoom.place(scale, [x + drag.dx, y + drag.dy], photo, view);
                        }
                        rune::Phase::Up if scale == 1.0 && let Some(step) = swipe_step(drag) => {
                            a.step_image_preview(step);
                            return;
                        }
                        _ => {}
                    }
                    tx.live_only();
                })
        }
        Some(image) if image.error().is_none() => el(),
        _ => text("Image unavailable").font(app.ty.sized(14.0)).color(rgb(p.fg)).absolute(left + 32.0, top + 64.0),
    };
    let gallery_index = app.attach.preview_gallery.iter().position(|p| p.key == preview.key);
    let count = app.attach.preview_gallery.len();
    let mut modal = col().key("image-preview").w(w).h(h).absolute(0.0, 0.0).fill(rgb(0x000000).alpha(0xdd as f32 / 255.0))
        .on_press(|s: &mut App| s.attach.close_preview())
        .on_wheel(move |a: &mut App, e: rune::WheelEvent, tx: &mut Tx| {
            let zoom = &a.attach.photo_zoom;
            let scale = zoom.scale.get();
            if !phone && e.precise && scale > 1.0 {
                // Finger and momentum deltas belong to the photo, even at its edges.
                if let Some(photo) = photo_size {
                    let [x, y] = zoom.offset.get();
                    zoom.place(scale, [x + e.dx, y + e.dy], photo, view);
                }
                tx.live_only();
                return true;
            }
            if e.dx.abs() > e.dy.abs() || e.mods.shift {
                if e.momentum { return true; }
                let delta = -if e.dx.abs() > e.dy.abs() { e.dx } else { e.dy };
                let step = a.attach.swipe.entry("image-preview".into()).or_default().step(if e.precise { delta } else { delta * 48.0 }, std::time::Instant::now());
                if step != 0 && scale == 1.0 { a.step_image_preview(step); }
            }
            true
        })
        .child(body);
    // Letterboxing and pending images still belong to the gallery, not the timeline.
    if phone && count > 1 {
        modal = modal.touch_horizontal_drag().on_drag(|a: &mut App, drag: &mut rune::Drag, tx: &mut Tx| {
            if a.attach.photo_zoom.scale.get() == 1.0 && let Some(step) = swipe_step(drag) {
                a.step_image_preview(step);
            } else { tx.live_only(); }
        });
    }
    if let Some(photo) = photo_size {
        modal = modal.on_magnify(move |a: &mut App, e: rune::MagnifyEvent, tx: &mut Tx| {
            let zoom = &mut a.attach.photo_zoom;
            let at = [e.x, e.y];
            let old = zoom.scale.get();
            let offset = zoom.offset.get();
            let anchor = || PinchAnchor {
                cursor: at,
                image: std::array::from_fn(|i| (at[i] - center[i] - offset[i]) / old),
            };
            match e.phase {
                rune::GesturePhase::Began => zoom.pinch_at = Some(anchor()),
                rune::GesturePhase::Ended => zoom.pinch_at = None,
                rune::GesturePhase::Moved => {
                    let scale = (old * (1.0 + e.delta)).clamp(1.0, 5.0);
                    let next = if phone {
                        // Direct touch follows the moving midpoint between the fingers.
                        let last = zoom.pinch_at.replace(anchor()).map_or(at, |p| p.cursor);
                        std::array::from_fn(|i| at[i] - center[i] + (offset[i] + center[i] - last[i]) * scale / old)
                    } else {
                        // Keep the original image point even when bounds temporarily clamp the pan.
                        let start = zoom.pinch_at.get_or_insert_with(anchor);
                        std::array::from_fn(|i| start.cursor[i] - center[i] - start.image[i] * scale)
                    };
                    zoom.place(scale, next, photo, view);
                }
            }
            tx.live_only();
            true
        });
    }
    modal = modal
        .child(el().key("image-preview-close").label("Close image preview").w(44.0).h(44.0).absolute(w - right - 56.0, top + 12.0).radius(6.0).fill(rgb(p.surface)).center()
            .child(text("\u{d7}").font(app.ty.sized(24.0)).color(rgb(p.fg)))
            .on_press(|s: &mut App| s.attach.close_preview()));
    if let Some(index) = gallery_index.filter(|_| count > 1) {
        modal = modal.child(text(format!("{} / {}", index + 1, count)).font(app.ty.sized(12.0)).color(rgb(p.fg)).absolute(left + safe_w / 2.0 - 20.0, h - bottom - 26.0));
        for (label, step, x) in [("<", -1, left + 12.0), (">", 1, w - right - 52.0)] {
            modal = modal.child(el().key(if step < 0 { "image-preview-previous" } else { "image-preview-next" })
                .label(if step < 0 { "Previous image" } else { "Next image" })
                .w(40.0).h(48.0).absolute(x, top + safe_h / 2.0 - 24.0).radius(8.0).fill(rgb(p.surface)).center()
                .child(text(label).font(app.ty.sized(24.0)).color(rgb(p.fg)))
                .on_press(move |a: &mut App| a.step_image_preview(step)));
        }
    }
    modal
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn desktop_photo_precise_wheel_pans_until_fit_then_browses() {
        use rune::GesturePhase::{Began, Moved, Ended};
        let mut app = App::new();
        // Center the 736x504 preview at (400, 316) with symmetric chrome.
        app.window = [800., 632.];
        app.dialog_insets = [0., 32.];
        let cache = rune::ImageCache::new(Arc::new(|| {}));
        let mut png = std::io::Cursor::new(Vec::new());
        image::DynamicImage::new_rgb8(200, 100).write_to(&mut png, image::ImageFormat::Png).unwrap();
        let image = cache.load(png.into_inner());
        image.wait().unwrap();
        let first = app.gallery_preview("first".into(), "First".into(), Some(image.clone()));
        let second = app.gallery_preview("second".into(), "Second".into(), Some(image));
        app.open_image_gallery(vec![first, second], 0);
        let mut rt = rune::Runtime::new(app, |a, _| {
            el().w_full().h_full().on_wheel(|_: &mut App, _: rune::WheelEvent, _: &mut Tx| panic!("wheel escaped preview"))
                .child(preview_for_platform(a, [0.; 4], false))
        }, (800., 632.), rune::Env::default());
        rt.frame(1. / 120.);
        let wheel = |rt: &mut rune::Runtime<App>, phase, dx, dy| {
            rt.wheel_event(rune::WheelEvent::new(dx, dy).at(400., 316.).phase(phase).precise(true));
            rt.frame(1. / 120.);
        };
        let pinch = |rt: &mut rune::Runtime<App>, delta| {
            for phase in [Began, Moved, Ended] {
                rt.magnify_event(rune::MagnifyEvent::new(delta).at(400., 316.).phase(phase));
            }
            rt.frame(1. / 120.);
        };
        pinch(&mut rt, 1.);
        // A 736x368 fit in a 736x504 viewport has 368x116 pan room per side at 2x.
        for (phase, dx, dy, expected) in [
            (Began, 0., 36., [0., 36.]),
            (Moved, 0., -50., [0., -14.]),
            (Moved, 80., 0., [80., -14.]),
            (Moved, -12., 25., [68., 11.]),
            (Ended, 0., 0., [68., 11.]),
            // Rune recognizes the immediate restart after lift as momentum.
            (Began, -8., 5., [60., 16.]),
            (Moved, 900., 500., [368., 116.]),
            (Moved, 50., 5., [368., 116.]),
            (Moved, -900., -500., [-368., -116.]),
            (Ended, 0., 0., [-368., -116.]),
        ] {
            wheel(&mut rt, phase, dx, dy);
            assert_eq!(rt.find("image-preview-photo"), Some((400. + expected[0], 316. + expected[1])));
            assert_eq!(rt.state.attach.photo_zoom.scale.get(), 2.);
            assert_eq!(rt.state.attach.preview.as_ref().unwrap().key, "first");
        }
        assert!(!rt.state.attach.swipe.contains_key("image-preview"));
        pinch(&mut rt, -0.5);
        assert_eq!(rt.state.attach.photo_zoom.offset.get(), [0.; 2]);
        wheel(&mut rt, Began, -60., 0.);
        assert_eq!(rt.state.attach.preview.as_ref().unwrap().key, "second");
        pinch(&mut rt, 0.25);
        wheel(&mut rt, Moved, 25., 70.);
        assert_eq!(rt.state.attach.photo_zoom.offset.get(), [25., 0.]);
        let (x, y) = rt.find("image-preview-close").unwrap();
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(1. / 120.);
        assert!(rt.state.attach.preview.is_none());
        assert_eq!(rt.state.attach.photo_zoom.offset.get(), [0.; 2]);
        assert_eq!(rt.state.attach.photo_zoom.scale.get(), 1.);
    }

    #[test]
    fn desktop_photo_locks_each_pinch_to_its_start_even_after_pan_and_cursor_drift() {
        use rune::GesturePhase::{Began, Moved, Ended};
        let mut app = App::new();
        app.window = [800., 632.];
        app.dialog_insets = [0., 32.];
        let cache = rune::ImageCache::new(Arc::new(|| {}));
        let mut png = std::io::Cursor::new(Vec::new());
        image::DynamicImage::new_rgb8(184, 126).write_to(&mut png, image::ImageFormat::Png).unwrap();
        let image = cache.load(png.into_inner());
        image.wait().unwrap();
        let photo = app.gallery_preview("photo".into(), "Photo".into(), Some(image));
        app.open_image_gallery(vec![photo], 0);
        let mut rt = rune::Runtime::new(app, |a, _| preview_for_platform(a, [0.; 4], false), (800., 632.), rune::Env::default());
        rt.frame(1. / 120.);
        let magnify = |rt: &mut rune::Runtime<App>, phase, delta, x, y| {
            rt.pointer_move(x, y);
            let (x, y) = rt.pointer().unwrap();
            rt.magnify_event(rune::MagnifyEvent::new(delta).at(x, y).phase(phase));
            rt.frame(1. / 120.);
        };
        let center = |rt: &rune::Runtime<App>| rt.find("image-preview-photo").unwrap();
        magnify(&mut rt, Began, 0., 480., 356.);
        magnify(&mut rt, Moved, 1., 300., 240.);
        magnify(&mut rt, Ended, 0., 480., 356.);
        assert_eq!(center(&rt), (320., 276.));
        rt.pointer_down(400., 316.);
        rt.pointer_move(460., 336.);
        rt.pointer_up(460., 336.);
        rt.frame(1. / 120.);
        assert_eq!(center(&rt), (380., 296.));

        // At 2x the new anchor is (-40, -30) in unscaled image coordinates.
        magnify(&mut rt, Began, 0., 300., 236.);
        magnify(&mut rt, Moved, 0.5, 520., 386.);
        assert_eq!(center(&rt), (420., 326.));
        magnify(&mut rt, Moved, 0., 420., 316.);
        assert_eq!(center(&rt), (420., 326.));
        magnify(&mut rt, Moved, -0.25, 620., 416.);
        assert_eq!(center(&rt), (390., 303.5));
        magnify(&mut rt, Moved, -0.9, 600., 450.);
        assert_eq!(center(&rt), (400., 316.));
        assert_eq!(rt.state.attach.photo_zoom.scale.get(), 1.);
        magnify(&mut rt, Moved, 1., 400., 316.);
        assert_eq!(center(&rt), (380., 296.));
    }

    #[test]
    fn desktop_photo_magnifies_at_pointer_and_resets_on_navigation_and_close() {
        use rune::GesturePhase::{Began, Moved, Ended};
        let mut app = App::new();
        app.window = [800., 600.];
        let cache = rune::ImageCache::new(Arc::new(|| {}));
        let image = cache.load(include_bytes!("../../assets/splash/neoism-wordmark.png").to_vec());
        image.wait().unwrap();
        let first = app.gallery_preview("first".into(), "Hidden.png".into(), Some(image.clone()));
        let second = app.gallery_preview("second".into(), "Other.png".into(), Some(image));
        app.open_image_gallery(vec![first, second], 0);
        let mut rt = rune::Runtime::new(app, |a, _| preview_for_platform(a, [0.; 4], false), (800., 600.), rune::Env::default());
        rt.frame(1. / 120.);
        assert!(!rt.elements().iter().any(|e| e.text.as_deref() == Some("Hidden.png")));
        for (phase, delta, scale) in [(Began, 0., 1.), (Moved, 0.25, 1.25), (Moved, 4., 5.), (Moved, -0.6, 2.), (Ended, 0., 2.)] {
            rt.magnify_event(rune::MagnifyEvent::new(delta).at(500., 316.).phase(phase));
            rt.frame(1. / 120.);
            let zoom = &rt.state.attach.photo_zoom;
            assert!((zoom.scale.get() - scale).abs() < 0.001);
            assert!((zoom.offset.get()[0] + 100. * (scale - 1.)).abs() < 0.01);
        }
        for key in ["image-preview-next", "image-preview-close"] {
            let (x, y) = rt.find(key).unwrap();
            rt.pointer_down(x, y);
            rt.pointer_up(x, y);
            rt.frame(1. / 120.);
            assert_eq!(rt.state.attach.photo_zoom.scale.get(), 1.);
            assert_eq!(rt.state.attach.photo_zoom.offset.get(), [0.; 2]);
            if key == "image-preview-next" {
                assert_eq!(rt.state.attach.preview.as_ref().unwrap().name, "Other.png");
                rt.magnify_event(rune::MagnifyEvent::new(0.5).at(500., 316.));
                rt.frame(1. / 120.);
                assert_eq!(rt.state.attach.photo_zoom.scale.get(), 1.5);
            }
        }
        assert!(rt.state.attach.preview.is_none());
    }

    #[test]
    fn phone_photo_has_no_title_and_handles_pinch_pan_and_backdrop_taps() {
        use rune::TouchPhase::{Ended, Moved, Started};
        let mut app = App::new();
        let cache = rune::ImageCache::new(Arc::new(|| {}));
        let mut png = std::io::Cursor::new(Vec::new());
        image::DynamicImage::new_rgb8(400, 100).write_to(&mut png, image::ImageFormat::Png).unwrap();
        let image = cache.load(png.into_inner());
        image.wait().unwrap();
        app.window = [390.0, 620.0];
        let other = app.gallery_preview("other".into(), "Other".into(), Some(image.clone()));
        let photo = app.gallery_preview("wide".into(), "Hidden filename.png".into(), Some(image));
        app.open_image_gallery(vec![photo.clone(), other], 0);
        let mut rt = rune::Runtime::new(app, |app, _| {
            el().w_full().h_full().child(preview_for_platform(app, [0.0; 4], true))
        }, (390.0, 620.0), rune::Env::default());
        rt.frame(1.0 / 120.0);
        assert!(!rt.elements().iter().any(|e| e.text.as_deref() == Some("Hidden filename.png")));
        let tap = |rt: &mut rune::Runtime<App>, x, y, time| {
            rt.touch(1, Started, x, y, time);
            rt.touch(1, Ended, x, y, time + 0.05);
            rt.frame(1.0 / 120.0);
        };
        tap(&mut rt, 195.0, 310.0, 1.0);
        assert!(rt.state.attach.preview.is_some());
        for (time, y, dx, expected) in [(1.2, 310., -80., "other"), (1.5, 140., 80., "wide")] {
            rt.touch(1, Started, 195., y, time);
            rt.touch(1, Moved, 195. + dx, y, time + 0.1);
            rt.touch(1, Ended, 195. + dx, y, time + 0.2);
            rt.frame(1.0 / 120.0);
            assert_eq!(rt.state.attach.preview.as_ref().unwrap().key, expected);
        }
        rt.touch(1, Started, 145.0, 310.0, 2.0);
        rt.touch(2, Started, 245.0, 310.0, 2.01);
        rt.touch(1, Moved, 95.0, 310.0, 2.1);
        rt.touch(2, Moved, 295.0, 310.0, 2.11);
        rt.touch(1, Ended, 95.0, 310.0, 2.2);
        rt.touch(2, Ended, 295.0, 310.0, 2.21);
        rt.frame(1.0 / 120.0);
        assert!((rt.state.attach.photo_zoom.scale.get() - 2.0).abs() < 0.01);
        assert!(rt.state.attach.preview.is_some());
        rt.touch(1, Started, 195.0, 310.0, 3.0);
        rt.touch(1, Moved, 245.0, 310.0, 3.1);
        rt.touch(1, Ended, 245.0, 310.0, 3.2);
        rt.frame(1.0 / 120.0);
        assert!(rt.state.attach.photo_zoom.offset.get()[0] > 40.0);
        assert_eq!(rt.state.attach.preview.as_ref().unwrap().key, "wide");
        tap(&mut rt, 195.0, 140.0, 4.0);
        assert!(rt.state.attach.preview.is_none());
        rt.state.open_image_gallery(vec![photo], 0);
        assert_eq!(rt.state.attach.photo_zoom.scale.get(), 1.0);
        assert_eq!(rt.state.attach.photo_zoom.offset.get(), [0.0; 2]);
    }

    #[test]
    #[cfg(not(target_os = "ios"))]
    fn paired_photo_fits_four_slots_and_distinguishes_rejections() {
        let mut app = App::new();
        app.server.link.current = Some(crate::servers::Selection {
            endpoint: "wss://desk.example.ts.net/mobile-device/session".into(),
            ..Default::default()
        });
        app.open_tab(TabKind::Agent { session: None });
        let tab = app.active_tab().id;
        let mut source = std::io::Cursor::new(Vec::new());
        image::DynamicImage::new_rgb8(2560, 1280).write_to(&mut source, image::ImageFormat::Bmp).unwrap();
        assert!(source.get_ref().len() > MOBILE_PHOTO_MAX_BYTES);
        app.add_attachment("IMG.42.bmp", "image/bmp", source.into_inner()).unwrap();
        let photo = &app.attach.pending[&tab][0];
        assert_eq!(photo.name, "IMG.42.jpg");
        assert_eq!(photo.mime, "image/jpeg");
        assert!(photo.bytes.len() <= MOBILE_PHOTO_MAX_BYTES / MOBILE_PHOTO_MAX_COUNT);
        let decoded = image::load_from_memory_with_format(&photo.bytes, image::ImageFormat::Jpeg).unwrap();
        assert_eq!((decoded.width(), decoded.height()), (2048, 1024));
        let jpeg = photo.bytes.to_vec();
        let size = app.add_attachment("bad.jpg", "image/jpeg", vec![0; MOBILE_PHOTO_MAX_BYTES]).unwrap_err();
        assert!(size.contains("4 MiB") && !size.contains("four"));
        for _ in 1..MOBILE_PHOTO_MAX_COUNT {
            app.add_attachment("small.jpg", "image/jpeg", jpeg.clone()).unwrap();
        }
        let draft = app.active_tab().draft.text.clone();
        let count = app.add_attachment("fifth.jpg", "image/jpeg", jpeg).unwrap_err();
        assert!(count.contains("four") && !count.contains("MiB"));
        assert_eq!(app.active_tab().draft.text, draft);
        assert_eq!(app.attach.pending[&tab].len(), MOBILE_PHOTO_MAX_COUNT);
    }

    #[test]
    fn paired_new_chat_keeps_photo_until_thread_created() {
        use neoism_protocol::agent::{AgentClientMessage, AgentServerMessage};

        let mut app = App::new();
        app.server.link.current = Some(crate::servers::Selection {
            endpoint: "wss://desk.example.ts.net/mobile-device/session".into(),
            ..Default::default()
        });
        app.connection = crate::app::Connection::Connected;
        app.workspace_ready = true;
        app.open_tab(TabKind::Agent { session: None });
        app.composer.selection.model = "mock/image-model".into();
        let tab = app.active_tab().id;
        app.cwd.clear();
        assert!(!app.attach_bytes("oversize.png", "image/png", vec![0; MOBILE_PHOTO_MAX_BYTES + 1]));
        assert!(!app.attach_bytes("notes.txt", "text/plain", vec![1]));
        assert!(app.attach_bytes("picked.png", "image/png", vec![1, 2, 3]));
        app.tabs[app.active].draft.paste("Describe this");
        let draft = app.active_tab().draft.text.clone();
        app.agent_sent.borrow_mut().clear();
        app.submit();
        assert_eq!(app.active_tab().pending_prompt.as_deref(), Some(draft.trim()));
        assert!(app.attach.pending.contains_key(&tab));
        assert!(app.agent_sent.borrow().iter().any(|wire| matches!(
            serde_json::from_str::<AgentClientMessage>(wire).unwrap(),
            AgentClientMessage::CreateThread { directory: None, .. }
        )));
        assert!(!app.agent_sent.borrow().iter().any(|wire| matches!(
            serde_json::from_str::<AgentClientMessage>(wire).unwrap(),
            AgentClientMessage::SubmitPrompt { .. }
        )));
        assert!(!app.attach_bytes("another.png", "image/png", vec![4, 5, 6]));
        app.apply_agent(serde_json::from_value::<AgentServerMessage>(serde_json::json!({
            "ThreadCreated": {"session_id": "test-session"}
        })).unwrap());
        let sent = app.agent_sent.borrow();
        let prompts: Vec<_> = sent.iter().filter_map(|wire| match serde_json::from_str(wire).unwrap() {
            AgentClientMessage::SubmitPrompt { session_id, text, attachments, .. } => Some((session_id, text, attachments)),
            _ => None,
        }).collect();
        assert_eq!(prompts, vec![("test-session".into(), draft.trim().into(), vec![Attachment {
            kind: "image/png".into(), path: Some("picked.png".into()), bytes: vec![1, 2, 3],
        }])]);
        assert!(!app.attach.pending.contains_key(&tab));
    }

    #[test]
    fn attachment_limits_report_errors_without_changing_the_draft() {
        let mut app = App::new();
        app.load_fixture("attachment-limits", "Attachments", "[]");
        assert!(app.attach_bytes("valid.png", "image/png", vec![0; MAX_BYTES]));
        let draft = app.active_tab().draft.text.clone();
        assert!(!app.attach_bytes("extra.png", "image/png", vec![0]));
        assert!(app.modal.as_ref().unwrap().body.contains("20 MiB per message"));
        assert_eq!(app.active_tab().draft.text, draft);
        let tab = app.active_tab().id;
        app.remove_attachment(tab, "[image1]");
        assert!(!app.attach_bytes("large.png", "image/png", vec![255; MAX_WIRE_BYTES / 4 + 1]));
        assert!(app.modal.as_ref().unwrap().body.contains("too large to send"));
        assert!(app.attach_bytes("small.png", "image/png", vec![0]));
        assert!(app.check_attachment_budget(app.active));
    }

    #[test]
    fn swipe_accumulates_and_does_not_race_through_the_stack() {
        let now = std::time::Instant::now();
        let mut swipe = Swipe::default();
        assert_eq!(swipe.step(20.0, now), 0);
        assert_eq!(swipe.step(30.0, now), 1);
        assert_eq!(swipe.step(100.0, now + std::time::Duration::from_millis(100)), 0);
        assert_eq!(swipe.step(-50.0, now + std::time::Duration::from_millis(400)), -1);
    }

    #[test]
    fn gallery_wraps_and_single_image_previews_do_not_reuse_the_gallery() {
        let mut app = App::new();
        app.attach.preview_gallery = (0..4).map(|i| Preview { key: i.to_string(), name: format!("{i}.png") }).collect();
        app.attach.preview = Some(app.attach.preview_gallery[0].clone());
        app.step_image_preview(-1);
        assert_eq!(app.attach.preview.as_ref().unwrap().key, "3");
        app.step_image_preview(1);
        assert_eq!(app.attach.preview.as_ref().unwrap().key, "0");
        app.preview_inline_image("", "photo.png", "Photo");
        app.step_image_preview(1);
        assert_eq!(app.attach.preview.as_ref().unwrap().name, "Photo");
        assert!(app.attach.preview_gallery.is_empty());
    }

    #[test]
    fn tokens_follow_the_policy() {
        assert_eq!(token_for("a.png", "image/png", 1), "[image1]");
        assert_eq!(token_for("a.pdf", "application/pdf", 2), "[pdf2]");
        assert_eq!(token_for("notes.txt", "text/plain", 3), "[file3: notes.txt]");
        assert_eq!(mime_for("Shot.JPG"), "image/jpeg");
    }

    #[test]
    fn display_text_drops_image_anchors_only() {
        assert_eq!(display_text("look [image1] at this"), "look at this");
        assert_eq!(display_text("[image1] [image2]"), "");
        assert_eq!(display_text("keep [pdf1] and [link]"), "keep [pdf1] and [link]");
        assert_eq!(display_attachment_text("look [pdf1] [image2]", false, true), "look [image2]");
        assert_eq!(display_text("a [image: shot.png] b"), "a b");
    }

    #[test]
    fn data_urls_decode() {
        assert_eq!(history_bytes("data:image/png;base64,AQID"), Some(vec![1, 2, 3]));
        assert_eq!(history_bytes("https://example.com/x.png"), None);
    }

    #[test]
    fn inline_sources_resolve_local_paths_without_treating_web_urls_as_files() {
        let root = std::env::temp_dir();
        let cwd = root.to_str().unwrap();
        let absolute = root.join("preview.png").to_string_lossy().into_owned();
        assert_eq!(inline_path(&absolute, cwd), Some(absolute.clone()));
        let relative = root.join("images").join("preview.png");
        assert_eq!(inline_path("images/preview.png", cwd).map(std::path::PathBuf::from), Some(relative.clone()));
        let dotted = root.join("notes").join("..");
        assert_eq!(inline_path("images/preview.png", dotted.to_str().unwrap()).map(std::path::PathBuf::from), Some(relative));
        assert_eq!(inline_path("../preview.png", dotted.to_str().unwrap()),
            Some(root.parent().unwrap().join("preview.png").to_string_lossy().into_owned()));
        let spaced = root.join("a b.png");
        let url = url::Url::from_file_path(&spaced).unwrap();
        assert_eq!(inline_path(url.as_str(), cwd), Some(spaced.to_string_lossy().into_owned()));
        for src in ["https://example.com/a.png", "javascript:alert(1)", "data:image/png;base64,AQID"] {
            assert!(inline_path(src, cwd).is_none());
        }
    }

    #[test]
    fn assistant_gallery_keeps_duplicate_sources_distinct_and_browses_both_directions() {
        let mut app = App::new();
        let gallery = vec![
            app.gallery_preview("assistant:0".into(), "Town".into(), None),
            app.gallery_preview("assistant:1".into(), "Woodland".into(), None),
            app.gallery_preview("assistant:2".into(), "Inventory".into(), None),
        ];
        app.open_image_gallery(gallery, 1);
        assert_eq!(app.attach.preview.as_ref().unwrap().name, "Woodland");
        app.step_image_preview(1);
        assert_eq!(app.attach.preview.as_ref().unwrap().name, "Inventory");
        app.step_image_preview(1);
        assert_eq!(app.attach.preview.as_ref().unwrap().name, "Town");
        app.step_image_preview(-1);
        assert_eq!(app.attach.preview.as_ref().unwrap().name, "Inventory");
        app.preview_inline_image("", "single.png", "Single");
        assert!(app.attach.preview_gallery.is_empty());
    }

    #[test]
    fn reused_path_loads_new_picture_without_changing_previous_message() {
        let mut app = App::new();
        app.images = Some(rune::ImageCache::new(Arc::new(|| {})));
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("preview.png");
        let url = url::Url::from_file_path(&path).unwrap();
        let markdown = format!("![Same title]({url})");
        for (message, width) in [("first", 20), ("second", 40)] {
            image::RgbImage::new(width, 10).save(&path).unwrap();
            let images = app.message_images(message, &markdown);
            let image = &images[url.as_str()];
            image.wait().unwrap();
            assert_eq!(image.size(), Some([width, 10]));
        }
        app.preview_inline_image("first", url.as_str(), "Same title");
        let preview = app.attach.preview.as_ref().unwrap();
        assert_eq!(app.attach.images.borrow()[&preview.key].as_ref().unwrap().size(), Some([20, 10]));
    }

    #[test]
    fn remote_markdown_requests_host_bytes_once_and_opens_decoded_preview() {
        let mut app = App::new();
        app.load_fixture("remote-images", "Screenshots", "[]");
        app.images = Some(rune::ImageCache::new(Arc::new(|| {})));
        let (daemon, requests) = crate::daemon::Daemon::capture_requests();
        daemon.retarget(crate::daemon::Target { url: "wss://desktop.invalid/mobile-device/session".into(), ..Default::default() });
        app.daemon = Some(daemon);
        app.connection = crate::app::Connection::Connected;
        let session = app.remote_image_session().unwrap().to_owned();
        let source = "evidence/latest-walkthrough/town%20view.png";
        let markdown = format!("## Town and woodland\n![Town]({source})");
        let id = "assistant-photo";
        assert!(app.message_images(id, &markdown).is_empty());
        assert!(app.message_images(id, &markdown).is_empty());
        let sent = requests();
        assert_eq!(sent.len(), 1);
        let first = sent[0].1["GetChatImage"]["source"].as_str().unwrap();
        assert_eq!(sent[0].1, serde_json::json!({"GetChatImage":{"session_id":session,"source":first,"accept_base64":true,"preview_first":true}}));
        let bytes = include_bytes!("../../assets/splash/neoism-wordmark.png").to_vec();
        app.apply_agent(neoism_protocol::agent::AgentServerMessage::ChatImage { session_id: session, source: first.into(), bytes, preview: false });
        let images = app.message_images(id, &markdown);
        assert!(images[source].wait().is_ok());
        let attachments = [HistoryAttachment { filename: "Town".into(), url: source.into(), mime: "image/png".into() }];
        assert!(message_strip(&app, "remote-images", "assistant-photo", &attachments, 300.0).is_some());
        assert!(app.attach.images.borrow()["history:assistant-photo:0"].as_ref().unwrap().wait().is_ok());
        assert!(app.inline_images_changed());
        assert!(requests().is_empty());
        app.preview_inline_image(id, source, "Town");
        let preview = app.attach.preview.as_ref().unwrap();
        assert!(app.attach.images.borrow()[&preview.key].as_ref().unwrap().error().is_none());
        assert!(app.message_images("next", &markdown).is_empty());
        let next = requests();
        let requested = next[0].1["GetChatImage"]["source"].as_str().unwrap();
        assert_ne!(requested, first);
        app.apply_chat_image("remote-images", first, Vec::new());
        let mut small = std::io::Cursor::new(Vec::new());
        image::RgbImage::new(32, 16).write_to(&mut small, image::ImageFormat::Png).unwrap();
        app.apply_chat_preview("remote-images", requested, small.into_inner());
        assert_eq!(app.message_images("next", &markdown)[source].wait().unwrap(), [32, 16]);
        assert!(app.inline_images_changed());
        app.apply_chat_image("remote-images", requested, include_bytes!("../../assets/splash/neoism-wordmark.png").to_vec());
        assert_eq!(app.message_images("next", &markdown)[source].size(), Some([32, 16]));
        assert!(app.inline_images_changed());
        assert_eq!(app.message_images("next", &markdown)[source].size(), images[source].size());
        assert!(app.message_images(id, &markdown)[source].wait().is_ok());
    }

    #[test]
    fn unavailable_external_images_retry_after_upgrade_or_timeout_without_request_flood() {
        let mut app = App::new();
        app.load_fixture("remote-images", "Screenshots", "[]");
        let (daemon, requests) = crate::daemon::Daemon::capture_requests();
        daemon.retarget(crate::daemon::Target { url: "wss://desktop.invalid/mobile-device/session".into(), ..Default::default() });
        app.daemon = Some(daemon);
        let source = "/tmp/neoism-aligned-outlined-send-below.png";
        let markdown = format!("## 6. Outlined: Send below\n\n![Outlined: Send below]({source})");
        app.connection = crate::app::Connection::Connecting;
        app.markdown_images(&markdown);
        assert!(requests().is_empty(), "do not queue image reads while disconnected");
        app.connection = crate::app::Connection::Connected;
        app.markdown_images(&markdown);
        assert_eq!(requests().len(), 1);
        app.apply_chat_image("remote-images", source, Vec::new());
        for _ in 0..10 { app.markdown_images(&markdown); }
        assert!(requests().is_empty(), "empty replies must not trigger a repaint loop");
        assert!(app.expire_chat_images(std::time::Instant::now() + std::time::Duration::from_secs(1)));
        app.markdown_images(&markdown);
        assert_eq!(requests().len(), 1, "retry a newly shared image promptly");
        app.apply_chat_image("remote-images", source, Vec::new());
        assert!(!app.expire_chat_images(std::time::Instant::now() + std::time::Duration::from_secs(1)), "back off repeated misses");
        let version = app.inline_images_version();
        app.retry_chat_images();
        assert_ne!(app.inline_images_version(), version, "invalidate memoized standalone Markdown too");
        app.markdown_images(&markdown);
        assert_eq!(requests().len(), 1, "retry after the serving daemon upgrades");
        assert!(app.expire_chat_images(std::time::Instant::now() + std::time::Duration::from_secs(61)));
        app.markdown_images(&markdown);
        assert_eq!(requests().len(), 1, "recover lost/unsupported replies with bounded scheduling");
        app.images = Some(rune::ImageCache::new(Arc::new(|| {})));
        app.apply_chat_image("remote-images", source, include_bytes!("../../assets/splash/neoism-wordmark.png").to_vec());
        app.retry_chat_images();
        assert!(app.markdown_images(&markdown)[source].wait().is_ok());
        assert!(requests().is_empty(), "keep successful images across reconnects");
    }

    #[test]
    fn parked_workspace_reconnect_retries_only_its_own_images() {
        let mut app = App::new();
        app.load_fixture("remote-images", "Screenshots", "[]");
        let (daemon, requests) = crate::daemon::Daemon::capture_requests();
        daemon.retarget(crate::daemon::Target { url: "wss://desktop.invalid/mobile-device/session".into(), ..Default::default() });
        app.daemon = Some(daemon);
        app.connection = crate::app::Connection::Connected;
        let source = "/tmp/neoism-aligned-outlined-send-below.png";
        let markdown = format!("![Outlined: Send below]({source})");
        app.markdown_images(&markdown);
        app.apply_chat_image("remote-images", source, Vec::new());
        assert_eq!(requests().len(), 1);
        let original = app.workspace_id.clone();
        app.new_workspace();
        assert!(app.attach.images.borrow().is_empty(), "host image caches must not leak into another workspace");
        app.with_workspace(&original, |parked| {
            parked.apply_inbound(crate::daemon::Inbound::Connected { again: true });
            assert!(parked.attach.remote_retry.borrow().is_empty());
            assert!(!parked.attach.images.borrow().contains_key(&parked.remote_image_key("remote-images", source).unwrap()));
        });
        requests(); // Reconnect also refreshes catalog/history.
        app.select_workspace(0);
        app.markdown_images(&markdown);
        assert_eq!(requests().iter().filter(|(_, value)| value.get("GetChatImage").is_some()).count(), 1);
        app.markdown_images(&markdown);
        assert!(requests().is_empty());
    }

    #[test]
    fn inline_local_image_decodes_refreshes_and_opens_in_the_existing_viewer() {
        let mut app = App::new();
        app.images = Some(rune::ImageCache::new(Arc::new(|| {})));
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/splash/neoism-wordmark.png");
        let url = url::Url::from_file_path(path).unwrap();
        let path = url.as_str();
        let source = format!("![Splash preview]({path})");
        let images = app.markdown_images(&source);
        let image = &images[path];
        assert!(image.wait().is_ok());
        assert!(app.inline_images_changed());
        assert!(!app.inline_images_changed());
        app.preview_inline_image("", path, "Splash preview");
        let preview = app.attach.preview.as_ref().unwrap();
        assert_eq!(preview.name, "Splash preview");
        assert!(app.attach.images.borrow()[&preview.key].as_ref().unwrap().error().is_none());
        // Code examples must not trigger file reads or image placeholders.
        assert!(app.markdown_images(&format!("`![not an image]({path})`")).is_empty());
    }
}
