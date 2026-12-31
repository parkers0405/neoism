//! Inbound edit landing, shared by code and Markdown. Only live render properties change
//! after mounting; the clock never invalidates a row memo or requests an app commit.
use std::time::Instant;

pub const DURATION: f32 = 0.55;

pub struct Flash {
    pub first: usize,
    pub last: usize,
    pub revision: u64,
    pub started: Instant,
    pub opacity: rune::Live<f32>,
    pub offset: rune::Live<[f32; 2]>,
    /// Headless scene samples are held at an exact phase, independent of wall-clock GPU setup.
    fixture_age: Option<f32>,
}

pub fn frame(age: f32) -> (f32, [f32; 2]) {
    let remaining = 1.0 - (age / DURATION).clamp(0.0, 1.0);
    (remaining, [0.0, -6.0 * remaining.powi(3)])
}

impl Flash {
    pub fn new(first: usize, last: usize, revision: u64) -> Self {
        Self { first, last, revision, started: Instant::now(), opacity: rune::Live::new(1.0), offset: rune::Live::new([0.0, -6.0]), fixture_age: None }
    }

    pub fn tick(&self, visible: bool, revision: u64) -> bool {
        let age = self.fixture_age.unwrap_or_else(|| self.started.elapsed().as_secs_f32());
        let active = visible && revision == self.revision && age < DURATION;
        let (alpha, offset) = frame(if active { age } else { DURATION });
        self.opacity.set(alpha);
        self.offset.set(offset);
        active
    }
}

impl crate::app::App {
    pub fn external_edit_tick(&mut self) -> bool {
        let path = self.active_buffer().map(|b| b.path.clone());
        let mut moving = false;
        for buffer in self.buffers.values_mut() {
            if let Some(flash) = &buffer.external_edit {
                if flash.tick(path.as_ref() == Some(&buffer.path), buffer.doc.revision) {
                    moving = true;
                } else {
                    buffer.external_edit = None;
                }
            }
        }
        moving
    }
}

/// Deterministic headless frames of the same live properties, at start/mid/end. No daemon.
pub fn fixture(app: &mut crate::app::App, markdown: bool) {
    let path = if markdown { "README.md" } else { "src/example.rs" };
    let source = if markdown {
        "# Shared document\n\nAgent changes land here.\n\n- A new item\n- Another item\n\nThe reader stays where they were.\n"
    } else {
        "// Shared document\nfn main() {\n    let updated = 42;\n\n    println!(\"remote: {updated}\");\n}\n\n// The reader stays where they were.\n"
    };
    app.open_file(path, None);
    app.apply_opened_file(path, source.as_bytes());
    let age = std::env::var("NEOISM_RUNE_EDIT_AGE").ok().and_then(|s| s.parse::<f32>().ok()).unwrap_or(0.0);
    if let Some(buffer) = app.buffers.get_mut(path) {
        let mut flash = Flash::new(2, 5, buffer.doc.revision);
        flash.fixture_age = Some(age);
        let (opacity, offset) = frame(age);
        flash.opacity.set(opacity);
        flash.offset.set(offset);
        buffer.external_edit = Some(flash);
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn disk_edits_animate_without_following_and_leave_dirty_buffers_alone() {
        for path in ["code.rs", "note.md"] {
            let mut app = crate::app::App::new();
            app.open_file(path, None);
            app.apply_opened_file(path, b"one\ntwo\nthree\n");
            assert!(app.active_buffer().unwrap().external_edit.is_none());
            app.editor_follow = false;
            let active = app.active;
            let focus = app.focus;
            let b = app.active_buffer_mut().unwrap();
            b.doc.cursor_line = 2;
            b.doc.cursor_col = 1;
            b.doc.follow_cursor = false;
            b.scroll.set((120.0, 300.0, 100.0));
            app.apply_opened_file(path, b"one\nchanged\nthree\n");
            let b = app.active_buffer().unwrap();
            assert_eq!(b.doc.lines[1], "changed");
            let flash = b.external_edit.as_ref().unwrap();
            assert_eq!((flash.first, flash.last), (1, 1));
            assert_eq!((b.doc.cursor_line, b.doc.cursor_col), (2, 1));
            assert_eq!(b.scroll.get(), (120.0, 300.0, 100.0));
            assert!(!b.doc.follow_cursor);
            assert!(!b.dirty());
            assert_eq!(app.active, active);
            assert_eq!(app.focus, focus);
            assert!(!app.editor_follow);
            app.active_buffer_mut().unwrap().external_edit = None;
            app.apply_opened_file(path, b"one\nchanged\nthree\n");
            assert!(app.active_buffer().unwrap().external_edit.is_none(), "an echo is not an edit");
            app.active_buffer_mut().unwrap().doc.lines[1] = "unsaved".into();
            app.active_buffer_mut().unwrap().doc.mark_edited();
            app.apply_opened_file(path, b"one\nother\nthree\n");
            assert_eq!(app.active_buffer().unwrap().doc.lines[1], "unsaved");
            assert!(app.active_buffer().unwrap().external_edit.is_none());
            let b = app.active_buffer_mut().unwrap();
            b.doc.mark_saved_lines(b.doc.lines.clone());
            app.open_file("other.rs", None);
            app.apply_opened_file(path, b"one\nhidden\nthree\n");
            assert!(app.buffers[path].external_edit.is_none());
        }
    }
}