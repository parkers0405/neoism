//! The hidden ink-layer sidecar for a markdown note.
//!
//! Draw-over-markdown stores its strokes in a dotfile next to the note so
//! it stays out of the file tree. Older visible drawings remain intact.

use super::scene::{Scene, ShapeKind};
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};

/// The hidden ink-layer sidecar for a note (`.<stem>.ink.neodraw`). A
/// dotfile so it stays out of the file tree / vault view, and one place so
/// the overlay, draw mode, and any device pull all agree.
pub fn ink_sidecar_path(note: &Path) -> PathBuf {
    let stem = note.file_stem().and_then(|s| s.to_str()).unwrap_or("note");
    note.with_file_name(format!(".{stem}.ink.neodraw"))
}

/// The old *visible* sidecar name (pre-dotfile, possibly with baked text).
/// Used to migrate existing drawings into the hidden, strokes-only file.
pub fn legacy_ink_sidecar_path(note: &Path) -> PathBuf {
    let stem = note.file_stem().and_then(|s| s.to_str()).unwrap_or("note");
    note.with_file_name(format!("{stem} (reMarkable).neodraw"))
}

/// The ink layer is strokes only — never baked text (which belongs to the
/// markdown renderer). Drop any text shapes.
pub fn strokes_only(scene: &mut Scene) {
    scene
        .shapes
        .retain(|s| !matches!(s.kind, ShapeKind::Text { .. }));
}

/// Copy ink into a new hidden file. Keep the original, including its text.
pub fn migrate_legacy_ink(note: &Path) {
    let _ = try_load_ink_layer(note);
}

fn read_ink(path: &Path) -> io::Result<Scene> {
    let json = std::fs::read_to_string(path)?;
    let mut scene = Scene::from_json(&json).map_err(|e| io::Error::new(ErrorKind::InvalidData, e))?;
    if scene.version > crate::SCENE_VERSION {
        return Err(io::Error::new(ErrorKind::InvalidData, "newer ink format"));
    }
    strokes_only(&mut scene);
    Ok(scene)
}

/// Use for editing: distinguish absent ink from a sidecar that failed to load.
pub fn try_load_ink_layer(note: &Path) -> io::Result<Scene> {
    let hidden = ink_sidecar_path(note);
    match read_ink(&hidden) {
        Err(e) if e.kind() == ErrorKind::NotFound => {}
        result => return result,
    }
    let scene = match read_ink(&legacy_ink_sidecar_path(note)) {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Scene::empty()),
        result => result?,
    };
    match scene.write_file(&hidden, false) {
        Err(e) if e.kind() == ErrorKind::AlreadyExists => read_ink(&hidden),
        // A read-only directory need not prevent displaying legacy ink.
        _ => Ok(scene),
    }
}

/// Best-effort display helper. Use `try_load_ink_layer` before saving edits.
pub fn load_ink_layer(note: &Path) -> Scene {
    try_load_ink_layer(note).unwrap_or_default()
}
