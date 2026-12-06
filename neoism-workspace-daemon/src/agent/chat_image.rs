//! Raster-only reads rooted in the session recorded by the Agent, never a phone-supplied root.
use super::{AgentInner, AgentServerMessage, http::http_get_json};
use std::{io::Read, path::Path, sync::Arc};

const MAX_BYTES: u64 = 4 * 1024 * 1024;

pub(super) async fn handle(inner: Arc<AgentInner>, session_id: String, source: String) {
    let bytes = async {
        if session_id.is_empty() || session_id.len() > 128 || !session_id.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_')) || source.len() > 4096 { return None; }
        let session = http_get_json(&inner, &format!("/v2/sessions/{session_id}")).await.ok()?;
        let directory = session.get("directory")?.as_str()?.to_owned();
        let source = source.clone();
        tokio::task::spawn_blocking(move || read_image(Path::new(&directory), &source)).await.ok()?
    }.await.unwrap_or_default();
    let _ = inner.tx.send(AgentServerMessage::ChatImage { session_id, source, bytes });
}

fn read_image(root: &Path, source: &str) -> Option<Vec<u8>> {
    if !root.is_absolute() { return None; }
    let root = root.canonicalize().ok()?;
    let base = url::Url::from_directory_path(&root).ok()?;
    let url = base.join(source).ok()?;
    // No HTTP fetches, file authorities, or alternate schemes. Canonicalization
    // also rejects symlink escapes, including absolute links outside the workspace.
    if url.scheme() != "file" || url.host_str().is_some_and(|host| host != "localhost") { return None; }
    let path = url.to_file_path().ok()?.canonicalize().ok()?;
    if !path.starts_with(&root) { return None; }
    let meta = std::fs::metadata(&path).ok()?;
    if !meta.is_file() || meta.len() > MAX_BYTES { return None; }
    let file = std::fs::File::open(path).ok()?;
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

#[cfg(test)]
mod tests {
    use super::*;
    use image_rs::ImageEncoder;

    #[test]
    fn workspace_images_only() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("workspace");
        std::fs::create_dir_all(root.join("evidence/latest-walkthrough")).unwrap();
        let path = root.join("evidence/latest-walkthrough/town view.png");
        let mut png = Vec::new();
        image_rs::codecs::png::PngEncoder::new(&mut png).write_image(&[1, 2, 3, 255], 1, 1, image_rs::ExtendedColorType::Rgba8).unwrap();
        std::fs::write(&path, &png).unwrap();
        for source in ["evidence/latest-walkthrough/town%20view.png".to_owned(), path.to_string_lossy().into_owned(), url::Url::from_file_path(&path).unwrap().to_string()] {
            assert_eq!(read_image(&root, &source), Some(png.clone()), "{source}");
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
        }
    }
}