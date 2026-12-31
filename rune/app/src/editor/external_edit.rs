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