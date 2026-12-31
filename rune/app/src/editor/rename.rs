//! A successful host rename moves the live buffer, never reopens its disk contents.
use crate::{app::App, tabs::TabKind};

fn host(root: &str, path: &str) -> String {
    if crate::startup::absolute(path) { path.replace('\\', "/") }
    else { format!("{}/{}", root.trim_end_matches('/'), path) }
}

impl App {
    pub(crate) fn editor_rename_paths(&self, root: &str, from: &str, to: &str) -> Vec<(String, String)> {
        let from = host(root, from);
        let to = host(root, to);
        self.buffers.iter().filter_map(|(key, buffer)| {
            let path = buffer.host_path();
            let suffix = if path == from { "" } else { path.strip_prefix(&from)?.strip_prefix('/')? };
            let moved = if suffix.is_empty() { to.clone() } else { format!("{to}/{suffix}") };
            let moved = if crate::startup::absolute(key) { moved } else {
                moved.strip_prefix(&format!("{}/", buffer.scope.trim_end_matches('/'))).unwrap_or(&moved).to_owned()
            };
            Some((key.clone(), moved))
        }).collect()
    }

    pub(crate) fn prepare_editor_rename(&mut self, root: &str, from: &str, to: &str) -> bool {
        let paths = self.editor_rename_paths(root, from, to);
        if paths.iter().any(|(old, new)| self.buffers[old].saving.is_some() || self.buffers[old].renaming
            || (old != new && self.buffers.contains_key(new) && !paths.iter().any(|(key, _)| key == new))) {
            self.modal = Some(crate::ui::modal::Modal::notice("Cannot rename yet", "Wait for any save or rename to finish, and close an already-open destination file."));
            return false;
        }
        for (old, _) in paths { self.buffers.get_mut(&old).unwrap().renaming = true; }
        true
    }

    pub(crate) fn cancel_editor_rename(&mut self, root: &str, from: &str) {
        for (old, _) in self.editor_rename_paths(root, from, from) {
            self.buffers.get_mut(&old).unwrap().renaming = false;
        }
    }

    pub(crate) fn apply_editor_renamed(&mut self, root: &str, from: &str, to: &str) {
        let paths = self.editor_rename_paths(root, from, to);
        for (old, new) in paths {
            if old == new { self.buffers.get_mut(&old).unwrap().renaming = false; continue; }
            let Some(mut buffer) = self.buffers.remove(&old) else { continue };
            buffer.path = new.clone();
            buffer.renaming = false;
            buffer.kept_scroll = buffer.scroll.get().0;
            buffer.shown = false;
            buffer.code_cache = Default::default();
            buffer.markdown_cache = Default::default();
            buffer.git = Default::default();
            self.buffers.insert(new.clone(), buffer);
            for tab in &mut self.tabs {
                if matches!(&tab.kind, TabKind::Editor { path } if path == &old) { tab.kind = TabKind::Editor { path: new.clone() }; }
            }
            self.lsp_retarget(&old, &new);
            self.collab_retarget(&new);
        }
    }
}