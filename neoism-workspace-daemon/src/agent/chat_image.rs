//! Raster images explicitly shared by the assistant in server history, on this host.
use super::{AgentInner, AgentServerMessage, http::http_get_json};
use std::{io::Read, path::{Path, PathBuf}, sync::Arc};

const MAX_BYTES: u64 = 4 * 1024 * 1024;

pub(super) async fn handle(inner: Arc<AgentInner>, session_id: String, source: String, accept_base64: bool, preview_first: bool) {
    let reply = async {
        if session_id.is_empty() || session_id.len() > 128 || !session_id.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_')) || source.len() > 4096 { return None; }
        let session = http_get_json(&inner, &format!("/v2/sessions/{session_id}")).await.ok()?;
        let directory = session.get("directory")?.as_str()?.to_owned();
        let root = PathBuf::from(directory);
        let requested = source.clone();
        let (root, path) = tokio::task::spawn_blocking(move || {
            if !root.is_absolute() { return None; }
            let root = root.canonicalize().ok()?;
            // A request may name an alias of an explicitly shared file. Only
            // the persisted reference below can grant access to its target.
            let path = resolve_image(&root, &requested, false)?;
            Some((root, path))
        }).await.ok()??;
        {
            // Paired mobile clients already have session-history access through this
            // Agent endpoint. Only its persisted assistant media authorizes a file;
            // user text, tool output and client-supplied session/path pairs cannot.
            let mut cursor: Option<String> = None;
            let mut authorized = false;
            // Live shares are usually in the last turn. Avoid fetching and parsing
            // 200 messages for every new image; keep deep paging for older shares.
            for page_index in 0..=100 {
                let limit = if page_index == 0 { 12 } else { 200 };
                let query = {
                    let mut query = url::form_urlencoded::Serializer::new(String::new());
                    query.append_pair("order", "desc").append_pair("limit", &limit.to_string()).append_pair("slim", "true");
                    if let Some(cursor) = &cursor { query.append_pair("cursor", cursor); }
                    query.finish()
                };
                let page = http_get_json(&inner, &format!("/v2/sessions/{session_id}/messages?{query}")).await.ok()?;
                let items = page.as_array().or_else(|| page.get("items")?.as_array())?;
                let next = if items.len() == limit { items.last()?.pointer("/info/id").and_then(serde_json::Value::as_str).filter(|id| !id.is_empty()).map(str::to_owned) } else { None };
                let references = assistant_images(items);
                let base = root.clone();
                let target = path.clone();
                authorized = tokio::task::spawn_blocking(move || authorizes(&base, &target, &references)).await.ok()?;
                if authorized || next.is_none() || next == cursor { break; }
                cursor = next;
            }
            if !authorized { return None; }
        }
        let id = session_id.clone();
        let src = source.clone();
        let tx = inner.tx.clone();
        tokio::task::spawn_blocking(move || {
            use base64::{Engine, engine::general_purpose::STANDARD};
            let bytes = read_raster(&path)?;
            Some(if accept_base64 {
                if let Some(small) = preview_first.then(|| preview(&bytes)).flatten() {
                    let _ = tx.send(AgentServerMessage::ChatImageBase64 {
                        session_id: id.clone(), source: src.clone(), data: STANDARD.encode(small), preview: true,
                    });
                }
                AgentServerMessage::ChatImageBase64 { session_id: id, source: src, data: STANDARD.encode(bytes), preview: false }
            } else {
                AgentServerMessage::ChatImage { session_id: id, source: src, bytes, preview: false }
            })
        }).await.ok()?
    }.await;
    let _ = inner.tx.send(reply.unwrap_or_else(|| AgentServerMessage::ChatImage { session_id, source, bytes: Vec::new(), preview: false }));
}

fn preview(bytes: &[u8]) -> Option<Vec<u8>> {
    // Skip small transfers and bound concurrent full raster decodes across connections.
    static SLOTS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);
    if bytes.len() < 256 * 1024 { return None; }
    let _slot = SLOTS.try_acquire().ok()?;
    let mut reader = image_rs::ImageReader::new(std::io::Cursor::new(bytes)).with_guessed_format().ok()?;
    let mut limits = image_rs::Limits::default();
    limits.max_alloc = Some(96 * 1024 * 1024);
    reader.limits(limits);
    let thumb = reader.decode().ok()?.thumbnail(480, 480);
    let mut out = Vec::new();
    image_rs::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 72).encode_image(&thumb.to_rgb8()).ok()?;
    (out.len() < bytes.len() / 2).then_some(out)
}

fn assistant_images(messages: &[serde_json::Value]) -> Vec<String> {
    let mut sources = Vec::new();
    for message in messages {
        // Check the authoritative parent role before any UI normalization: an
        // unknown/malformed parent must never turn user parts into assistant media.
        if message.pointer("/info/role").and_then(serde_json::Value::as_str) != Some("assistant") { continue; }
        let Some(parts) = message.get("parts").and_then(serde_json::Value::as_array) else { continue; };
        for part in parts {
            match part.get("type").and_then(serde_json::Value::as_str) {
                Some("text") => {
                    let Some(text) = part.get("text").and_then(serde_json::Value::as_str) else { continue; };
                    // Same Markdown image parser as Rune, excluding code and ordinary links.
                    for event in pulldown_cmark::Parser::new(text) {
                        if let pulldown_cmark::Event::Start(pulldown_cmark::Tag::Image { dest_url, .. }) = event {
                            sources.push(dest_url.into_string());
                        }
                    }
                }
                Some("file") if part.get("mime").and_then(serde_json::Value::as_str).is_some_and(|mime| mime.starts_with("image/")) => {
                    if let Some(source) = part.get("url").and_then(serde_json::Value::as_str) { sources.push(source.to_owned()); }
                }
                _ => (),
            }
        }
    }
    sources.retain(|source| source.len() <= 4096);
    sources
}

fn authorizes(root: &Path, target: &Path, references: &[String]) -> bool {
    references.iter().any(|source| image_path(root, source).as_deref() == Some(target))
}

fn image_path(root: &Path, source: &str) -> Option<PathBuf> {
    resolve_image(root, source, true)
}

fn resolve_image(root: &Path, source: &str, history: bool) -> Option<PathBuf> {
    // A Windows drive letter looks like a URL scheme to join(). Only accept
    // absolute disk paths here, never UNC, device or drive-relative names.
    #[cfg(windows)]
    {
        use std::path::{Component, Prefix};
        let path = Path::new(source);
        if let Some(Component::Prefix(prefix)) = path.components().next() {
            if !path.is_absolute() || !matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_)) {
                return None;
            }
            let path = source.split('#').next()?;
            if path[prefix.as_os_str().len()..].contains(':') { return None; }
            return canonical_image_path(root, Path::new(path), history && Path::new(path).starts_with(root));
        }
    }
    let base = url::Url::from_directory_path(root).ok()?;
    let url = base.join(source).ok()?;
    // This runs on the serving host, including remote Linux hosts. No network
    // fetches or foreign file authorities. Compare canonical targets, not prefixes.
    if url.scheme() != "file" || url.host_str().is_some_and(|host| host != "localhost") { return None; }
    let explicit = Path::new(source).is_absolute() || source.get(..6).is_some_and(|s| s.eq_ignore_ascii_case("file:/"));
    let path = url.to_file_path().ok()?;
    canonical_image_path(root, &path, history && (!explicit || path.starts_with(root)))
}

fn canonical_image_path(root: &Path, path: &Path, confined: bool) -> Option<PathBuf> {
    // An explicit external share is supported, but neither relative traversal
    // nor a symlink beneath the session root may stand in for one.
    let target = path.canonicalize().ok()?;
    if confined && !target.starts_with(root) { return None; }
    Some(target)
}

#[cfg(test)]
fn read_image(root: &Path, source: &str) -> Option<Vec<u8>> {
    let root = root.canonicalize().ok()?;
    let path = image_path(&root, source)?;
    if !path.starts_with(root) { return None; }
    read_raster(&path)
}

fn read_raster(path: &Path) -> Option<Vec<u8>> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > MAX_BYTES { return None; }
    let file = open_canonical(path)?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.len() > MAX_BYTES { return None; }
    let mut bytes = Vec::new();
    file.take(MAX_BYTES + 1).read_to_end(&mut bytes).ok()?;
    if bytes.len() as u64 > MAX_BYTES { return None; }
    let format = image_rs::guess_format(&bytes).ok()?;
    if !matches!(format, image_rs::ImageFormat::Png | image_rs::ImageFormat::Jpeg | image_rs::ImageFormat::Gif | image_rs::ImageFormat::WebP) { return None; }
    let (w, h) = image_rs::ImageReader::with_format(std::io::Cursor::new(&bytes), format).into_dimensions().ok()?;
    if w == 0 || h == 0 || u64::from(w) * u64::from(h) > 16_000_000 { return None; }
    Some(bytes)
}

// Resolve symlinks once during authorization, then refuse new symlinks in ANY
// component while opening. This prevents a parent-directory swap from turning an
// authorized canonical path into a read of an unrelated host file.
#[cfg(unix)]
fn open_canonical(path: &Path) -> Option<std::fs::File> {
    use std::os::{fd::{AsRawFd, FromRawFd}, unix::ffi::OsStrExt};
    if !path.is_absolute() { return None; }
    let mut file = std::fs::File::open("/").ok()?;
    let mut components = path.components().peekable();
    while let Some(component) = components.next() {
        if component == std::path::Component::RootDir { continue; }
        let std::path::Component::Normal(name) = component else { return None; };
        let name = std::ffi::CString::new(name.as_bytes()).ok()?;
        let flags = libc::O_RDONLY | libc::O_CLOEXEC | libc::O_NOFOLLOW | libc::O_NONBLOCK
            | if components.peek().is_some() { libc::O_DIRECTORY } else { 0 };
        let fd = unsafe { libc::openat(file.as_raw_fd(), name.as_ptr(), flags) };
        if fd < 0 { return None; }
        file = unsafe { std::fs::File::from_raw_fd(fd) };
    }
    Some(file)
}

#[cfg(not(unix))]
fn open_canonical(path: &Path) -> Option<std::fs::File> {
    std::fs::File::open(path).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use image_rs::ImageEncoder;

    #[cfg(unix)]
    #[test]
    fn host_history_uses_session_directory_not_viewer_cwd() {
        let temp = tempfile::tempdir().unwrap();
        let host = temp.path().join("home/build/project");
        let viewer = temp.path().join("viewer/project");
        let relative = "out/town.png";
        for dir in [&host, &viewer] {
            std::fs::create_dir_all(dir.join("out")).unwrap();
        }
        let root = host.canonicalize().unwrap();
        let absolute = root.join(relative);
        let mut png = Vec::new();
        image_rs::codecs::png::PngEncoder::new(&mut png).write_image(&[1, 2, 3, 255], 1, 1, image_rs::ExtendedColorType::Rgba8).unwrap();
        std::fs::write(&absolute, &png).unwrap();
        std::fs::write(viewer.join(relative), b"viewer decoy").unwrap();
        for shared in [relative, absolute.to_str().unwrap()] {
            let items = [serde_json::json!({"info":{"id":"m","sessionId":"s","role":"assistant"},"parts":[
                {"sessionId":"s","messageId":"m","type":"text","text":format!("![town](<{shared}>)")}
            ]})];
            let refs = assistant_images(&items);
            for request in [relative, absolute.to_str().unwrap(), viewer.join(relative).to_str().unwrap()] {
                let target = image_path(&root, request).unwrap();
                let allowed = authorizes(&root, &target, &refs);
                assert_eq!(allowed, target == absolute);
                if allowed { assert_eq!(read_raster(&target).as_ref(), Some(&png)); }
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn relative_shares_cannot_escape_session_root() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap().join("project");
        std::fs::create_dir(&root).unwrap();
        let other = temp.path().join("other.png");
        std::fs::write(&other, b"decoy").unwrap();
        std::os::unix::fs::symlink(&other, root.join("link.png")).unwrap();
        for source in ["../other.png", "%2e%2e/other.png", "link.png", root.join("link.png").to_str().unwrap()] {
            assert!(image_path(&root, source).is_none(), "{source}");
        }
        assert_eq!(image_path(&root, other.to_str().unwrap()), other.canonicalize().ok());
    }

    #[test]
    fn raster_byte_limit_is_inclusive() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().canonicalize().unwrap().join("limit.png");
        let file = std::fs::File::create(&path).unwrap();
        image_rs::codecs::png::PngEncoder::new(&file).write_image(&[1, 2, 3, 255], 1, 1, image_rs::ExtendedColorType::Rgba8).unwrap();
        file.set_len(MAX_BYTES).unwrap();
        assert_eq!(read_raster(&path).unwrap().len() as u64, MAX_BYTES);
        file.set_len(MAX_BYTES + 1).unwrap();
        assert!(read_raster(&path).is_none());
    }

    #[test]
    fn only_assistant_media_references_authorize_external_files() {
        use serde_json::json;
        let items = vec![
            json!({"info":{"id":"a","role":"assistant"},"parts":[
                {"id":"a_text","type":"text","text":"![yes](/tmp/shared.png)\n`![code](/tmp/code.png)`\n[link](/tmp/link.png)"},
                {"id":"a_file","type":"file","mime":"image/png","filename":"attached.png","url":"file:///tmp/attached.png"}
            ]}),
            json!({"info":{"id":"u","role":"user"},"parts":[
                {"id":"u_text","type":"text","text":"![no](/tmp/user.png)"},
                {"id":"u_file","type":"file","mime":"image/png","filename":"user.png","url":"file:///tmp/user.png"}
            ]}),
        ];
        let references = assistant_images(&items);
        assert_eq!(references, vec!["/tmp/shared.png", "file:///tmp/attached.png"]);
    }

    #[test]
    fn workspace_paths_and_raster_limits() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("workspace");
        std::fs::create_dir_all(root.join("evidence/latest-walkthrough")).unwrap();
        let path = root.join("evidence/latest-walkthrough/town view.png");
        let mut png = Vec::new();
        image_rs::codecs::png::PngEncoder::new(&mut png).write_image(&[1, 2, 3, 255], 1, 1, image_rs::ExtendedColorType::Rgba8).unwrap();
        std::fs::write(&path, &png).unwrap();
        #[cfg(windows)]
        {
            let canonical = path.canonicalize().unwrap();
            assert_eq!(read_image(&root, canonical.to_str().unwrap()), Some(png.clone()));
            for invalid in [r"C:relative.png", r"\\server\share\private.png", r"\\.\C:\private.png", r"\\?\UNC\server\share\private.png"] {
                assert!(image_path(&root, invalid).is_none());
            }
        }
        for source in ["evidence/latest-walkthrough/town%20view.png".to_owned(), path.to_string_lossy().into_owned(), url::Url::from_file_path(&path).unwrap().to_string()] {
            assert_eq!(read_image(&root, &source), Some(png.clone()), "{source}");
            assert_eq!(read_image(&root, &format!("{source}#neoism-message=next")), Some(png.clone()));
        }
        std::fs::write(temp.path().join("private.png"), &png).unwrap();
        std::fs::write(root.join("fake.png"), b"private text").unwrap();
        std::fs::File::create(root.join("large.png")).unwrap().set_len(MAX_BYTES + 1).unwrap();
        assert!(read_image(&root, temp.path().join("private.png").to_str().unwrap()).is_none());
        for source in ["../private.png", "%2e%2e/private.png", "fake.png", "large.png", "evidence", "https://example.com/a.png", "file://other/private.png", "missing.png", "data:image/png;base64,AA=="] {
            assert!(read_image(&root, source).is_none(), "{source}");
        }
        #[cfg(unix)] {
            std::os::unix::fs::symlink(temp.path().join("private.png"), root.join("escape.png")).unwrap();
            assert!(read_image(&root, "escape.png").is_none());
            assert!(open_canonical(&root.canonicalize().unwrap().join("escape.png")).is_none());
            std::os::unix::fs::symlink(temp.path(), root.join("parent-link")).unwrap();
            assert!(open_canonical(&root.canonicalize().unwrap().join("parent-link/private.png")).is_none());
        }
    }
}