//! Private, device-local annotations keyed by the original PDF's bytes.
use std::{io::{self, Read, Write}, path::{Path, PathBuf}};
use sha2::{Digest, Sha256};

use super::{MARK_LIMIT, Mark};

const FORMAT: u32 = 1;
const MAX_SIZE: u64 = 32 * 1024 * 1024;
const READ_ERROR: &str = "Could not load saved PDF annotations";
const WRITE_ERROR: &str = "Could not save PDF annotations";

#[derive(serde::Deserialize)]
struct Stored { version: u32, marks: Vec<Mark>, #[serde(default)] base_len: Option<usize> }

fn digest(bytes: &[u8]) -> String { format!("{:x}", Sha256::digest(bytes)) }

pub(super) fn fingerprint(bytes: &[u8]) -> String { digest(bytes) }

pub(super) fn base_pdf<'a>(dir: Option<&Path>, pdf: &'a [u8]) -> Result<Option<&'a [u8]>, &'static str> {
    let Some(dir) = dir else { return Ok(None) };
    let Some(stored) = read_saved(&dir.join(format!("{}.json", digest(pdf))))? else { return Ok(None) };
    let Some(len) = stored.base_len else { return Ok(None) };
    if stored.version != FORMAT || len == 0 || len >= pdf.len() { return Err(READ_ERROR); }
    Ok(Some(&pdf[..len]))
}

pub(super) fn directory() -> Option<PathBuf> {
    dirs::data_local_dir().map(|dir| dir.join("neoism").join("pdf-annotations"))
}

pub(super) fn load(dir: Option<&Path>, pdf: &[u8], pages: usize) -> Result<(PathBuf, Vec<Mark>), &'static str> {
    let dir = dir.ok_or("Local PDF annotation storage is unavailable")?;
    let path = dir.join(format!("{}.json", digest(pdf)));
    let Some(stored) = read_saved(&path)? else { return Ok((path, Vec::new())) };
    if stored.version != FORMAT || stored.marks.len() > MARK_LIMIT || stored.marks.iter().any(|mark| {
        mark.page >= pages || mark.rects.is_empty() || mark.comment.chars().count() > 2000
            || (mark.color.is_none() && mark.comment.trim().is_empty())
            || mark.rects.iter().any(|rect| {
                let [l, t, r, b] = *rect;
                rect.iter().any(|v| !(0.0..=1.0).contains(v)) || l >= r || t >= b
            })
    }) { return Err(READ_ERROR); }
    Ok((path, stored.marks))
}

fn read_saved(path: &Path) -> Result<Option<Stored>, &'static str> {
    let file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(READ_ERROR),
    };
    let mut bytes = Vec::new();
    file.take(MAX_SIZE + 1).read_to_end(&mut bytes).map_err(|_| READ_ERROR)?;
    if bytes.len() as u64 > MAX_SIZE { return Err(READ_ERROR); }
    serde_json::from_slice(&bytes).map(Some).map_err(|_| READ_ERROR)
}

pub(super) fn save(path: &Path, marks: &[Mark], base_len: Option<usize>) -> Result<(), &'static str> {
    #[derive(serde::Serialize)]
    struct StoredRef<'a> { version: u32, marks: &'a [Mark], base_len: Option<usize> }
    let bytes = serde_json::to_vec(&StoredRef { version: FORMAT, marks, base_len }).map_err(|_| WRITE_ERROR)?;
    if bytes.len() as u64 > MAX_SIZE { return Err("PDF annotations exceed the local storage limit"); }
    let dir = path.parent().ok_or(WRITE_ERROR)?;
    std::fs::create_dir_all(dir).map_err(|_| WRITE_ERROR)?;
    let mut file = tempfile::NamedTempFile::new_in(dir).map_err(|_| WRITE_ERROR)?;
    file.write_all(&bytes).and_then(|_| file.as_file().sync_all()).map_err(|_| WRITE_ERROR)?;
    file.persist(path).map_err(|_| WRITE_ERROR)?;
    Ok(())
}

pub(super) fn write_pdf(path: &Path, expected: Option<&str>, dir: &Path, base: &[u8], marks: &[Mark]) -> Result<String, &'static str> {
    const ERROR: &str = "Could not write the annotated PDF";
    let bytes = super::markup::annotated_copy(base.to_vec(), marks)?;
    if bytes.len() > super::MAX_BYTES { return Err("Annotated PDF exceeds the 20 MiB preview limit"); }
    let key = digest(&bytes);
    if !bytes.starts_with(base) { return Err(ERROR); }
    let parent = path.parent().ok_or(ERROR)?;
    let mut file = tempfile::NamedTempFile::new_in(parent).map_err(|_| ERROR)?;
    file.write_all(&bytes).and_then(|_| file.as_file().sync_all()).map_err(|_| ERROR)?;
    if let Some(expected) = expected {
        if std::fs::symlink_metadata(path).map_err(|_| ERROR)?.file_type().is_symlink() {
            return Err("Cannot replace a PDF through a symbolic link");
        }
        let original = std::fs::OpenOptions::new().read(true).write(true).open(path).map_err(|_| "The original PDF is not writable")?;
        let meta = original.metadata().map_err(|_| ERROR)?;
        if !meta.is_file() { return Err(ERROR); }
        let mut current = Vec::new();
        original.take(super::MAX_BYTES as u64 + 1).read_to_end(&mut current).map_err(|_| ERROR)?;
        if digest(&current) != expected { return Err("The PDF changed on disk. Reopen it before saving."); }
        file.as_file().set_permissions(meta.permissions()).map_err(|_| ERROR)?;
    }
    // Metadata is prepared before replacing the PDF, so there is no successful save that cannot be edited again.
    save(&dir.join(format!("{key}.json")), marks, (bytes.len() > base.len()).then_some(base.len()))?;
    if expected.is_some() {
        file.persist(path).map_err(|_| ERROR)?;
    } else {
        file.persist_noclobber(path).map_err(|e| if e.error.kind() == io::ErrorKind::AlreadyExists {
            "A file already exists there. Choose a new name for the annotated PDF."
        } else { ERROR })?;
    }
    Ok(key)
}