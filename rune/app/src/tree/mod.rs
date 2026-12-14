//! The tree sidebars: Files (`Alt+E`, `reference/17-file-tree.png`) over the workspace and Notes
//! (`Alt+N`, `reference/19-notes.png`) over the notes vault (`shared/src/panels/file_tree`,
//! `notes_sidebar.rs`). Listed lazily over the daemon's `Files` family, folders first, expanded in
//! place. Keys: j/k or arrows move, l/Right/Enter open or expand, h/Left collapse.

pub mod drag;
pub(crate) mod git;
pub mod view;

pub use view::view;

use crate::app::{App, Focus, Sidebar};
use crate::daemon::Family;
use std::collections::{HashMap, HashSet};

#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    pub name: String,
    pub is_dir: bool,
}

/// One visible row: workspace-relative path, depth, entry.
#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    pub path: String,
    pub depth: usize,
    pub entry: Entry,
}

#[derive(Default)]
pub struct Tree {
    /// Absolute root for trees outside the workspace (the notes vault); its listings are
    /// requested by absolute path, which is also how their replies are told apart.
    pub root: Option<String>,
    /// Listings by directory relative to the root ("" is the root).
    listings: HashMap<String, Vec<Entry>>,
    git_statuses: HashMap<String, neoism_protocol::git::GitChangeStatus>,
    /// Deleted children absent from disk, indexed once per Git snapshot.
    git_deleted: HashMap<String, Vec<Entry>>,
    pub open: HashSet<String>,
    requested: HashMap<String, u64>,
    listing_error: Option<String>,
    pub(crate) paired_root: Option<String>,
    paired_listing_started: Option<(std::time::Instant, bool)>,
    paired_file_request: Option<u64>,
    pub selected: usize,
    pub(crate) query: rune::TextEdit,
    /// The note or folder being created (its folder, name, and whether it is a folder), until
    /// the daemon says it exists.
    creating: Option<(String, String, bool)>,
    create_request: Option<u64>,
    renames: HashMap<u64, (String, String, String)>,
    /// The row to put the selection on once its folder's listing arrives.
    select_after: Option<String>,
}

pub(crate) fn join(dir: &str, name: &str) -> String {
    if dir.is_empty() { name.to_owned() } else { format!("{dir}/{name}") }
}

fn parent_name(path: &str) -> (&str, &str) { path.rsplit_once('/').unwrap_or(("", path)) }

impl Tree {
    /// Visible rows in display order: each open folder's children under it.
    pub fn rows(&self) -> Vec<Row> {
        let mut rows = Vec::new();
        let query = self.query.text.trim().to_lowercase();
        self.push_rows("", 0, &mut rows, &query);
        rows
    }

    fn push_rows(&self, dir: &str, depth: usize, rows: &mut Vec<Row>, query: &str) {
        let entries = self.listings.get(dir).map(Vec::as_slice).unwrap_or_default();
        let mut merged;
        let entries = if let Some(deleted) = self.git_deleted.get(dir) {
            merged = entries.to_vec();
            let seen: HashSet<&str> = entries.iter().map(|entry| entry.name.as_str()).collect();
            merged.extend(deleted.iter().filter(|entry| !seen.contains(entry.name.as_str())).cloned());
            merged.sort_by(|a, b| b.is_dir.cmp(&a.is_dir).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())));
            merged.as_slice()
        } else { entries };
        for entry in entries {
            let path = join(dir, &entry.name);
            let open = entry.is_dir && self.open.contains(&path);
            if query.is_empty() || path.to_lowercase().contains(query) {
                rows.push(Row { path: path.clone(), depth: if query.is_empty() { depth } else { 0 }, entry: entry.clone() });
            }
            if open || (!query.is_empty() && entry.is_dir) { self.push_rows(&path, depth + 1, rows, query); }
        }
    }

    pub fn loaded(&self) -> bool { self.listings.contains_key("") }

    fn set_listing(&mut self, dir: String, mut entries: Vec<Entry>) {
        // Folders first, then names case-insensitively (dot entries sort first naturally).
        entries.sort_by(|a, b| b.is_dir.cmp(&a.is_dir).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())));
        self.requested.remove(&dir);
        if dir.is_empty() { self.listing_error = None; self.paired_listing_started = None; }
        self.listings.insert(dir, entries);
    }
}

impl Tree {
    /// The path a listing request names for `dir` (absolute under an absolute root).
    fn request_path(&self, dir: &str) -> String {
        match &self.root { Some(root) if dir.is_empty() => root.clone(), Some(root) => format!("{root}/{dir}"), None => dir.to_owned() }
    }

    /// `dir` relative to this tree's root, when a listing reply for `path` belongs here.
    fn own(&self, path: &str) -> Option<String> {
        let path = path.trim_end_matches('/');
        match &self.root {
            Some(root) => {
                let windows = root.starts_with("\\\\") || root.as_bytes().get(1) == Some(&b':');
                let root = if windows { root.replace('\\', "/") } else { root.clone() };
                let path = if windows { path.replace('\\', "/") } else { path.to_owned() };
                let root = root.trim_end_matches('/');
                let rest = path.trim_end_matches('/').strip_prefix(root)?;
                if rest.is_empty() { Some(String::new()) } else { rest.strip_prefix('/').map(str::to_owned) }
            }
            None if crate::startup::absolute(path) => None,
            None => Some(match path.trim_start_matches("./") { "." => String::new(), rest => rest.to_owned() }),
        }
    }

    /// Absolute or workspace-relative path of a row, as editors open it.
    pub fn open_path(&self, path: &str) -> String {
        match &self.root { Some(root) => format!("{root}/{path}"), None => path.to_owned() }
    }
}

/// A vault file that is bookkeeping, not a note.
fn vault_bookkeeping(name: &str) -> bool { name.to_ascii_lowercase().ends_with(".json") }

/// `stem` + `ext`, numbered (`Untitled 2.md`) until no entry in `taken` (lower case) has it.
fn free_name(taken: &HashSet<String>, stem: &str, ext: &str) -> String {
    let mut name = format!("{stem}{ext}");
    let mut n = 2;
    while taken.contains(&name.to_lowercase()) {
        name = format!("{stem} {n}{ext}");
        n += 1;
    }
    name
}

/// The folder to ask the daemon about for the notes vault. Notes always open the default
/// vault: a vault linked to the project (`.neoism/workspace.json`) is not followed. The
/// daemon answers with the default vault for a folder that links none, and the filesystem
/// root of the workspace's drive never does, whatever daemon version is asked.
fn default_vault_probe(cwd: &str) -> String {
    let bytes = cwd.as_bytes();
    if cwd.starts_with("\\\\") || cwd.starts_with("//") {
        let normalized = cwd.replace('\\', "/");
        let mut parts = normalized.trim_start_matches('/').split('/');
        if let (Some(server), Some(share)) = (parts.next(), parts.next()) { return format!("//{server}/{share}/"); }
    }
    if cwd.starts_with('/') { return "/".to_owned(); }
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' { return format!("{}\\", &cwd[..2]); }
    cwd.to_owned()
}

/// Marks the notes vault as asked for, among the directories asked for.
const RESOLVE: &str = "\0resolve-notes-vault";

impl App {
    pub(crate) fn tree_of(&mut self, sidebar: Sidebar) -> &mut Tree {
        if sidebar == Sidebar::Notes { &mut self.notes } else { &mut self.tree }
    }

    /// The tree the visible sidebar shows, if it is one.
    pub fn active_tree(&self) -> Option<&Tree> {
        match self.sidebar { Some(Sidebar::Files) => Some(&self.tree), Some(Sidebar::Notes) => Some(&self.notes), _ => None }
    }

    pub(crate) fn list_dir(&mut self, sidebar: Sidebar, dir: &str) {
        let paired = self.paired_chat_device();
        // BrowserLocations is a display label. The paired host scopes relative requests itself.
        if paired && (sidebar != Sidebar::Files || !self.workspace_ready || self.connection != crate::app::Connection::Connected) { return; }
        let daemon = self.daemon.clone();
        let cwd = self.cwd.clone();
        let tree = self.tree_of(sidebar);
        if tree.requested.contains_key(dir) { return; }
        if paired && dir.is_empty() { tree.paired_listing_started = Some((std::time::Instant::now(), false)); }
        let path = tree.request_path(dir);
        let scope = tree.root.clone().unwrap_or(cwd);
        let request = daemon.map_or(0, |daemon| daemon.request(Family::Files, serde_json::json!({"ListDir": {"path": path}}), (!paired).then_some(scope)));
        tree.requested.insert(dir.to_owned(), request);
    }

    /// Per frame: a tree that is showing with nothing listed asks for its listing. A sidebar
    /// restored with the window was never opened by a click, and a request made before the
    /// daemon answered was never heard.
    pub(crate) fn tree_ensure_listed(&mut self) {
        if self.connection != crate::app::Connection::Connected || !self.workspace_ready { return; }
        let Some(sidebar) = self.sidebar.filter(|s| matches!(s, Sidebar::Files | Sidebar::Notes)) else { return };
        if self.paired_chat_device() && sidebar != Sidebar::Files { return; }
        let tree = self.tree_of(sidebar);
        if tree.loaded() || tree.listing_error.is_some() { return; }
        if let Some((start, retried)) = tree.paired_listing_started && start.elapsed().as_secs() >= 5 {
            tree.requested.remove("");
            if retried {
                tree.paired_listing_started = None;
                tree.listing_error = Some("Host files unavailable. Reopen File Tree to retry.".into());
            } else {
                self.list_dir(sidebar, "");
                self.tree.paired_listing_started = Some((std::time::Instant::now(), true));
            }
            return;
        }
        if sidebar == Sidebar::Notes && self.notes.root.is_none() {
            // The vault is resolved per workspace; its listing follows `NotesVaultResolved`.
            if !self.notes.requested.contains_key(RESOLVE) && let Some(daemon) = &self.daemon {
                let id = daemon.request(Family::Workspace, serde_json::json!({"ResolveNotesVault": {"root_dir": default_vault_probe(&self.cwd)}}), None);
                self.notes.requested.insert(RESOLVE.to_owned(), id);
            }
            return;
        }
        self.list_dir(sidebar, "");
    }

    /// The connection came back: whatever was asked on the old one is asked again on demand.
    pub(crate) fn tree_reconnected(&mut self) {
        for tree in [&mut self.tree, &mut self.notes] {
            tree.requested.clear();
            tree.listing_error = None;
            tree.creating = None;
            tree.create_request = None;
        }
    }

    pub(crate) fn reset_paired_tree(&mut self) {
        if self.paired_chat_device() {
            self.tree = Tree::default();
            if self.modal.as_ref().is_some_and(|m| m.buttons.iter().any(|b| b.action == crate::ui::modal::Action::ClosePairedFile)) {
                self.modal = None;
            }
        }
    }

    pub(crate) fn paired_file_reply(&mut self, request_id: u64, message: &serde_json::Value) -> bool {
        if !self.paired_chat_device() { return false; }
        if request_id == 0 && let Some(locations) = message["BrowserLocations"]["locations"].as_array() {
            if let Some(root) = locations.iter().find(|location| location["kind"] == "workspace")
                .and_then(|location| location["path"].as_str()).filter(|path| crate::startup::absolute(path)) {
                self.tree.paired_root = Some(root.to_owned());
                self.tree_ensure_listed();
            }
            return true;
        }
        if self.tree.paired_file_request != Some(request_id) { return false; }
        self.tree.paired_file_request = None;
        use crate::ui::modal::Action;
        if let Some(modal) = self.modal.as_mut().filter(|m| m.buttons.iter().any(|b| b.action == Action::ClosePairedFile)) {
            modal.body = if let Some(error) = message["Error"]["message"].as_str() { error.to_owned() }
            else {
                let bytes: Vec<u8> = serde_json::from_value(message["FileContent"]["bytes"].clone()).unwrap_or_default();
                if bytes.contains(&0) { "Binary file. Text preview is unavailable.".into() }
                else if bytes.is_empty() { "This file is empty.".into() }
                else {
                    const MAX_PREVIEW: usize = 64 * 1024;
                    let text = String::from_utf8_lossy(&bytes[..bytes.len().min(MAX_PREVIEW)]);
                    let mut preview = text.split('\n').take(500).collect::<Vec<_>>().join("\n");
                    if preview.len() < text.len() || bytes.len() > MAX_PREVIEW { preview.push_str("\n\nPreview truncated."); }
                    preview
                }
            };
        }
        true
    }

    /// `Alt+E` / `Alt+N` and the rail buttons: show a tree sidebar (focused) or hide it.
    pub fn toggle_tree(&mut self, sidebar: Sidebar) {
        if self.sidebar == Some(sidebar) {
            self.sidebar = None;
            if self.focus == Focus::Sidebar { self.focus = Focus::Content; }
            return;
        }
        self.sidebar = Some(sidebar);
        self.focus = Focus::Sidebar;
        self.tree_of(sidebar).listing_error = None;
        self.tree_ensure_listed();
    }

    pub fn toggle_file_tree(&mut self) { self.toggle_tree(Sidebar::Files); }

    /// The rail's tree button: open or close the panel, the keyboard staying where it was.
    pub fn click_tree(&mut self, sidebar: Sidebar) {
        let focus = self.focus;
        self.toggle_tree(sidebar);
        if self.sidebar.is_some() && focus != Focus::Sidebar { self.focus = focus; }
    }

    pub(crate) fn apply_notes_vault(&mut self, dir: &str) {
        let dir = if dir.starts_with("\\\\") || dir.as_bytes().get(1) == Some(&b':') { dir.replace('\\', "/") } else { dir.to_owned() };
        self.notes.root = Some(dir.trim_end_matches('/').to_owned());
        self.notes.requested.remove(RESOLVE);
        self.list_dir(Sidebar::Notes, "");
    }

    pub(crate) fn tree_listing_error(&mut self, request_id: u64, error: &str) -> bool {
        if request_id == 0 { return false; }
        for tree in [&mut self.tree, &mut self.notes] {
            if let Some(dir) = tree.requested.iter().find(|(_, id)| **id == request_id).map(|(dir, _)| dir.clone()) {
                tree.requested.remove(&dir);
                if dir.is_empty() || dir == RESOLVE {
                    tree.paired_listing_started = None;
                    tree.listing_error = Some(error.to_owned());
                }
                return true;
            }
        }
        false
    }

    pub(crate) fn apply_tree_listing_reply(&mut self, request: u64, path: &str, entries: &serde_json::Value) {
        // Editor/watch-only listings and superseded replies must not replace tree state.
        let tree = if self.notes.root.is_some() && self.notes.own(path).is_some() { &self.notes } else { &self.tree };
        if tree.own(path).is_some_and(|dir| tree.requested.get(&dir) == Some(&request)) {
            self.apply_dir_listing(path, entries);
        }
    }

    pub(crate) fn apply_dir_listing(&mut self, path: &str, entries: &serde_json::Value) {
        let mut entries: Vec<Entry> = entries.as_array().into_iter().flatten().filter_map(|e| {
            Some(Entry { name: e["name"].as_str()?.to_owned(), is_dir: e["is_dir"].as_bool().unwrap_or(false) })
        }).collect();
        // A notes tree claims only replies under its resolved vault; the rest are the workspace's.
        let notes = self.notes.root.is_some() && self.notes.own(path).is_some();
        // A vault's JSON files are its bookkeeping (`project.json`, notebook metadata), not notes.
        if notes { entries.retain(|e| e.is_dir || !vault_bookkeeping(&e.name)); }
        let tree = if notes { &mut self.notes } else { &mut self.tree };
        if let Some(dir) = tree.own(path) { tree.set_listing(dir, entries); }
        self.select_tree_pending(if notes { Sidebar::Notes } else { Sidebar::Files });
    }

    fn select_tree_pending(&mut self, sidebar: Sidebar) {
        let tree = self.tree_of(sidebar);
        if let Some(made) = tree.select_after.take() {
            match tree.rows().iter().position(|row| row.path == made) {
                Some(index) => { tree.selected = index; self.tree_follow.request(); }
                None => tree.select_after = Some(made),
            }
        }
    }

    /// The Notes header's `+` buttons: a new note (`Untitled.md`) or folder (`New Folder`)
    /// beside the selection: inside the selected folder when it is open, else next to the
    /// selected row, else at the vault's root. A name already taken gets a number. The note
    /// opens once the daemon has made it.
    pub fn notes_create(&mut self, folder: bool) {
        if self.notes.root.is_none() || self.notes.creating.is_some() { return; }
        let tree = &self.notes;
        let dir = match tree.rows().get(tree.selected) {
            Some(row) if row.entry.is_dir && tree.open.contains(&row.path) => row.path.clone(),
            Some(row) => row.path.rsplit_once('/').map(|(parent, _)| parent.to_owned()).unwrap_or_default(),
            None => String::new(),
        };
        let taken: HashSet<String> = tree.listings.get(&dir).into_iter().flatten().map(|e| e.name.to_lowercase()).collect();
        let name = free_name(&taken, if folder { "New Folder" } else { "Untitled" }, if folder { "" } else { ".md" });
        self.tree_create(true, &dir, &name, folder);
    }

    /// Make `name` in `dir` of a tree (the right-click menu's New File / New Folder).
    pub(crate) fn tree_create(&mut self, notes: bool, dir: &str, name: &str, folder: bool) {
        let sidebar = if notes { Sidebar::Notes } else { Sidebar::Files };
        let Some(root) = self.tree_root(notes) else { return };
        if self.tree_of(sidebar).creating.is_some() { return; }
        let (dir, name) = match name.rsplit_once('/') {
            Some((parent, name)) => (join(dir, parent), name),
            None => (dir.to_owned(), name),
        };
        let name = if notes && !folder && !name.to_ascii_lowercase().ends_with(".md") { format!("{name}.md") } else { name.to_owned() };
        let kind = if folder { "CreateDir" } else { "CreateFile" };
        let request = self.daemon.as_ref().map(|daemon| daemon.request(Family::Files, serde_json::json!({ kind: {"dir": dir, "name": name} }), Some(root)));
        let tree = self.tree_of(sidebar);
        tree.create_request = request;
        tree.creating = Some((dir, name, folder));
    }

    pub(crate) fn tree_creation_error(&mut self, request_id: u64, error: &str) -> bool {
        for sidebar in [Sidebar::Notes, Sidebar::Files] {
            let tree = self.tree_of(sidebar);
            if let Some((root, from, _)) = tree.renames.remove(&request_id) {
                self.cancel_editor_rename(&root, &from);
                self.modal = Some(crate::ui::modal::Modal::notice("Rename failed", error));
                return true;
            }
            if tree.create_request != Some(request_id) { continue; }
            tree.create_request = None;
            let Some((dir, name, folder)) = tree.creating.take() else { continue };
            let path = tree.open_path(&join(&dir, &name));
            self.modal = Some(crate::ui::modal::Modal::notice(if folder { "Could not create folder" } else { "Could not create file" }, &format!("{path}\n\n{error}")));
            return true;
        }
        false
    }

    /// The folder a tree's requests are scoped to: the vault, or the workspace.
    pub(crate) fn tree_root(&self, notes: bool) -> Option<String> {
        if notes { self.notes.root.clone() } else { Some(self.cwd.clone()) }
    }

    /// Rename or move `from` to `to` (both relative to the tree's root).
    pub(crate) fn tree_move_path(&mut self, notes: bool, from: &str, to: &str) {
        let Some(root) = self.tree_root(notes) else { return };
        if from == to || from.is_empty() || to.is_empty() { return; }
        if let Some(daemon) = self.daemon.clone() {
            if !self.prepare_editor_rename(&root, from, to) { return; }
            let request = daemon.request(Family::Files, serde_json::json!({"Rename": {"from": from, "to": to}}), Some(root.clone()));
            let sidebar = if notes { Sidebar::Notes } else { Sidebar::Files };
            self.tree_of(sidebar).renames.insert(request, (root, from.into(), to.into()));
            return;
        }
        let tree = if notes { &mut self.notes } else { &mut self.tree };
        let folder = parent_name(to).0;
        if !folder.is_empty() { tree.open.insert(folder.to_owned()); }
        tree.select_after = Some(to.to_owned());
    }

    pub(crate) fn apply_tree_renamed(&mut self, request: u64, from: &str, to: &str) {
        for sidebar in [Sidebar::Files, Sidebar::Notes] {
            if let Some((root, old, new)) = self.tree_of(sidebar).renames.remove(&request) {
                self.apply_editor_renamed(&root, &old, &new);
                if self.tree_root(sidebar == Sidebar::Notes).as_deref() == Some(root.as_str()) {
                    self.update_renamed_row(sidebar, &old, &new);
                }
                return;
            }
        }
        self.apply_tree_changed(&[from, to]);
    }

    fn update_renamed_row(&mut self, sidebar: Sidebar, from: &str, to: &str) {
        let (old_dir, old_name) = parent_name(from);
        let (new_dir, new_name) = parent_name(to);
        let tree = self.tree_of(sidebar);
        let entry = tree.listings.get_mut(old_dir).and_then(|entries| {
            let index = entries.iter().position(|entry| entry.name == old_name)?;
            Some(entries.remove(index))
        });
        if let Some(mut entry) = entry {
            entry.name = new_name.to_owned();
            if sidebar != Sidebar::Notes || entry.is_dir || !vault_bookkeeping(new_name) {
                let mut entries = tree.listings.remove(new_dir).unwrap_or_default();
                entries.retain(|entry| entry.name != new_name);
                entries.push(entry);
                tree.set_listing(new_dir.to_owned(), entries);
            }
        }
        let prefix = format!("{from}/");
        tree.listings.retain(|dir, _| dir != from && !dir.starts_with(&prefix));
        tree.open.retain(|dir| dir != from && !dir.starts_with(&prefix));
        tree.requested.retain(|dir, _| dir != from && !dir.starts_with(&prefix));
        if !new_dir.is_empty() { tree.open.insert(new_dir.to_owned()); }
        tree.selected = tree.selected.min(tree.rows().len().saturating_sub(1));
        tree.select_after = Some(to.to_owned());
        tree.requested.remove(old_dir);
        tree.requested.remove(new_dir);
        self.list_dir(sidebar, old_dir);
        self.list_dir(sidebar, new_dir);
        self.select_tree_pending(sidebar);
    }

    /// Watch pushes cover external writers too (agent tools, shells and other windows).
    /// Refresh cached directories without treating an ordinary edit as a deleted folder.
    pub(crate) fn apply_tree_watch_changed(&mut self, root: &str, paths: &[String]) {
        for sidebar in [Sidebar::Files, Sidebar::Notes] {
            let scope = if sidebar == Sidebar::Notes {
                let Some(root) = self.notes.root.clone() else { continue };
                root
            } else { self.cwd.clone() };
            let owner = Tree { root: Some(scope), ..Default::default() };
            if owner.own(root).as_deref() != Some("") { continue; }
            let changed: Vec<String> = paths.iter().filter_map(|path| {
                owner.own(path).or_else(|| {
                    (!crate::startup::absolute(path)).then(|| path.trim_start_matches("./").to_owned())
                })
            }).collect();
            let tree = self.tree_of(sidebar);
            let dirs: Vec<String> = tree.listings.keys().filter(|dir| {
                changed.iter().any(|path| {
                    let parent = path.rsplit_once('/').map_or("", |(parent, _)| parent);
                    path.is_empty() || *dir == path || dir.as_str() == parent || dir.starts_with(&format!("{path}/"))
                })
            }).cloned().collect();
            for dir in dirs { self.list_dir(sidebar, &dir); }
        }
    }

    /// `Renamed` / `Deleted`: the folders that held the entry are listed again, in whichever
    /// tree shows them (a path does not say which tree asked; listing both costs a request).
    pub(crate) fn apply_tree_changed(&mut self, paths: &[&str]) {
        for sidebar in [Sidebar::Files, Sidebar::Notes] {
            for path in paths {
                let path = path.trim_start_matches("./");
                let dir = path.rsplit_once('/').map_or("", |(dir, _)| dir).to_owned();
                let tree = self.tree_of(sidebar);
                // A folder that is gone takes its listings and open state with it.
                tree.listings.retain(|listed, _| listed != path && !listed.starts_with(&format!("{path}/")));
                tree.open.retain(|open| open != path && !open.starts_with(&format!("{path}/")));
                if !tree.listings.contains_key(&dir) { continue; }
                tree.requested.remove(&dir);
                self.list_dir(sidebar, &dir);
            }
            let tree = self.tree_of(sidebar);
            let count = tree.rows().len();
            tree.selected = tree.selected.min(count.saturating_sub(1));
        }
    }

    /// `FileCreated`: the note or folder asked for exists. Its folder is listed again with it
    /// selected, and a note opens for writing.
    pub(crate) fn apply_file_created(&mut self, path: &str, is_dir: bool) {
        let path = path.trim_start_matches("./");
        for sidebar in [Sidebar::Notes, Sidebar::Files] {
            let tree = self.tree_of(sidebar);
            let Some((dir, name, folder)) = tree.creating.clone() else { continue };
            if join(&dir, &name) != path || folder != is_dir { continue; }
            tree.creating = None;
            tree.create_request = None;
            // Reserve the acknowledged name before a second click, even if listing is in flight.
            let mut entries = tree.listings.get(&dir).cloned().unwrap_or_default();
            if !entries.iter().any(|e| e.name == name) { entries.push(Entry { name, is_dir }); }
            tree.set_listing(dir.clone(), entries);
            tree.select_after = Some(path.to_owned());
            let file = tree.open_path(path);
            // Nested creation may have made every parent: expose and refresh the whole chain.
            let mut parent = dir.as_str();
            loop {
                let tree = self.tree_of(sidebar);
                tree.requested.remove(parent);
                if !parent.is_empty() { tree.open.insert(parent.to_owned()); }
                self.list_dir(sidebar, parent);
                if parent.is_empty() { break; }
                parent = parent.rsplit_once('/').map_or("", |(dir, _)| dir);
            }
            if !is_dir { self.open_file(&file, None); }
            return;
        }
    }

    fn sidebar_tree(&mut self) -> Option<(Sidebar, &mut Tree)> {
        let sidebar = self.sidebar.filter(|s| matches!(s, Sidebar::Files | Sidebar::Notes))?;
        Some((sidebar, self.tree_of(sidebar)))
    }

    /// Whole rows visible in the tree's scroll view (a page for PageUp/PageDown).
    pub fn tree_page_rows(&self) -> isize {
        let row_h = view::row_height(self);
        ((self.tree_follow.scroll.get().2 / row_h).floor() as isize - 1).max(1)
    }

    /// Select the tree's 1-based row `row` (vim `<count>G`, Alt+P `:N`), clamped to the last.
    pub fn tree_go_to_row(&mut self, row: usize) {
        let Some((_, tree)) = self.sidebar_tree() else { return };
        let count = tree.rows().len();
        if count == 0 { return; }
        tree.selected = row.saturating_sub(1).min(count - 1);
        self.tree_follow.request();
    }

    /// Rows in the focused file or notes tree, for the palette's `:N`.
    pub fn focused_tree_rows(&mut self) -> Option<usize> {
        if self.focus != crate::app::Focus::Sidebar { return None; }
        self.sidebar_tree().map(|(_, tree)| tree.rows().len()).filter(|n| *n > 0)
    }

    pub fn tree_move(&mut self, delta: isize) {
        let Some((_, tree)) = self.sidebar_tree() else { return };
        let count = tree.rows().len();
        if count == 0 { return; }
        tree.selected = (tree.selected as isize).saturating_add(delta).clamp(0, count as isize - 1) as usize;
        self.tree_follow.request();
    }

    /// Open the selected file, or expand/collapse the selected folder.
    pub fn tree_activate(&mut self, index: Option<usize>) {
        let Some((sidebar, tree)) = self.sidebar_tree() else { return };
        if let Some(index) = index { tree.selected = index; }
        let Some(row) = tree.rows().get(tree.selected).cloned() else { return };
        if row.entry.is_dir {
            if !tree.open.remove(&row.path) {
                tree.open.insert(row.path.clone());
                self.list_dir(sidebar, &row.path);
            }
        } else {
            let path = tree.open_path(&row.path);
            if !self.paired_chat_device() { self.open_file(&path, None); }
            else if self.tree.loaded() && let Some(daemon) = &self.daemon {
                use crate::ui::modal::{Action, Modal};
                self.tree.paired_file_request = Some(daemon.request(Family::Files, serde_json::json!({"ReadFile": {"path":path}}), None));
                let mut modal = Modal::notice("Read-only file", "Loading file...");
                modal.buttons[0].action = Action::ClosePairedFile;
                self.modal = Some(modal);
            }
        }
    }

    /// Collapse the selected folder, or step out to its parent.
    pub fn tree_collapse(&mut self) {
        let Some((_, tree)) = self.sidebar_tree() else { return };
        let rows = tree.rows();
        let Some(row) = rows.get(tree.selected) else { return };
        if row.entry.is_dir && tree.open.remove(&row.path) { return; }
        let Some((parent, _)) = row.path.rsplit_once('/') else { return };
        if let Some(index) = rows.iter().position(|r| r.path == parent) {
            tree.selected = index;
            tree.open.remove(parent);
            self.tree_follow.request();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(name: &str, is_dir: bool) -> Entry { Entry { name: name.into(), is_dir } }

    #[test]
    fn fast_server_tree_waits_for_the_host_workspace_and_can_retry_a_failed_listing() {
        use crate::{app::Connection, daemon::Inbound, servers::Selection};
        use serde_json::json;

        let mut app = App::new_surface("~".into(), true);
        app.server.link.current = Some(Selection { endpoint: "wss://host.example/session".into(), ..Default::default() });
        app.connection = Connection::Connected;
        app.toggle_file_tree();
        assert!(app.tree.requested.is_empty(), "don't list the placeholder cwd");

        app.resolve_root("/host/project");
        app.workspace_ready = true;
        app.tree_ensure_listed();
        assert!(app.tree.requested.contains_key(""));

        app.tree.requested.insert(String::new(), 41);
        app.apply(Inbound::Reply { family: "Files".into(), request_id: 41,
            message: json!({"Error": {"message": "Could not open folder"}}) });
        assert_eq!(app.tree.listing_error.as_deref(), Some("Could not open folder"));
        app.tree_ensure_listed();
        assert!(app.tree.requested.is_empty(), "don't retry a failed request every frame");

        app.toggle_file_tree();
        app.toggle_file_tree();
        let request_id = app.tree.requested[""];
        app.apply(Inbound::Reply { family: "Files".into(), request_id,
            message: json!({"DirListing": {"path": "", "entries": [{"name": "host.txt"}]}}) });
        assert_eq!(app.tree.rows()[0].path, "host.txt");
    }

    #[test]
    fn paired_desktop_loads_files_without_host_locations() {
        let mut app = App::new_surface("~".into(), true);
        app.server.link.current = Some(crate::servers::Selection { endpoint: "wss://host.example/mobile-device/session".into(), ..Default::default() });
        app.apply(crate::daemon::Inbound::Connected { again: false });
        let request_id = app.tree.requested[""];
        app.apply(crate::daemon::Inbound::Reply { family: "Files".into(), request_id,
            message: serde_json::json!({"DirListing":{"path":"","entries":[{"name":"host.txt"}]}}) });
        app.toggle_file_tree();
        app.tree_ensure_listed();
        assert_eq!(app.tree.rows()[0].path, "host.txt");
        assert!(app.tree.requested.is_empty());
    }

    #[test]
    fn host_locations_resume_an_already_open_tree_in_both_shells() {
        for chat_first in [false, true] {
            let mut app = App::new_surface("/chat-project".into(), chat_first);
            app.server.link.current = Some(crate::servers::Selection { endpoint: "wss://host.example/mobile-device/session".into(), ..Default::default() });
            app.apply(crate::daemon::Inbound::Connected { again: false });
            app.toggle_file_tree();
            assert!(app.tree.requested.contains_key(""));
            app.apply(crate::daemon::Inbound::Reply { family: "Files".into(), request_id: 0,
                message: serde_json::json!({"BrowserLocations":{"locations":[{"kind":"workspace","label":"Workspace","path":"/host-project"}]}}) });
            assert_eq!(app.tree.paired_root.as_deref(), Some("/host-project"));
            assert!(app.tree.requested.contains_key(""));
            assert_eq!(app.cwd, "/chat-project");
        }
    }

    #[test]
    fn paired_explorer_uses_the_host_grant_without_changing_chat_directory() {
        use crate::daemon::Inbound;
        use serde_json::json;

        for root in ["/", "/srv/project", "C:\\"] {
            let mut app = App::new_surface("/chat-project".into(), true);
            app.server.link.current = Some(crate::servers::Selection { endpoint: "wss://host.example/mobile-device/session".into(), ..Default::default() });
            app.apply(Inbound::Connected { again: false });
            app.apply(Inbound::Reply { family: "Files".into(), request_id: 0, message: json!({"BrowserLocations":{"locations":[{"kind":"workspace","label":"Shared files","path":root}]}}) });
            app.toggle_file_tree();
            let request_id = app.tree.requested[""];
            app.apply(Inbound::Reply { family: "Files".into(), request_id, message: json!({"DirListing":{"path":"","entries":[{"name":"src","is_dir":true}]}}) });
            assert_eq!(app.tree.paired_root.as_deref(), Some(root));
            assert_eq!(app.tree.rows()[0].path, "src");
            assert_eq!(app.cwd, "/chat-project");
            app.apply(Inbound::Connected { again: true });
            assert!(app.tree.rows().is_empty());
            assert!(app.tree.paired_root.is_none());
        }
    }

    #[test]
    fn clicking_image_in_file_tree_opens_and_reuses_an_image_tab() {
        let mut app = App::new();
        app.cwd = concat!(env!("CARGO_MANIFEST_DIR"), "/assets/splash").into();
        app.sidebar = Some(Sidebar::Files);
        app.images = Some(rune::ImageCache::new(std::sync::Arc::new(|| {})));
        let path = "neoism-wordmark.png";
        app.tree.set_listing(String::new(), vec![entry(path, false)]);
        let mut rt = rune::Runtime::new(app, |a, _| super::view::view(a), (500.0, 300.0), rune::Env::new(true, 1.0));
        rt.frame(1.0 / 60.0);
        let key = format!("tree:{path}");
        let [x, y, w, h] = rt.elements().iter().find(|e| e.key.as_deref() == Some(&key)).unwrap().rect;
        let click = |rt: &mut rune::Runtime<App>| {
            rt.pointer_down(x + w / 2.0, y + h / 2.0);
            rt.pointer_up(x + w / 2.0, y + h / 2.0);
            rt.frame(1.0 / 60.0);
        };
        click(&mut rt);
        let tab = rt.state.active_tab().id;
        assert_eq!(rt.state.active_tab().kind, crate::tabs::TabKind::Image { path: path.into() });
        assert!(rt.state.active_buffer().is_none());
        assert!(rt.state.viewer_file_image(tab, path).unwrap().wait().is_ok());
        click(&mut rt);
        assert_eq!(rt.state.active_tab().id, tab);
        assert_eq!(rt.state.tabs.len(), 2);
    }

    #[test]
    fn folders_first_and_open_folders_nest() {
        let mut tree = Tree::default();
        tree.set_listing(String::new(), vec![entry("b.rs", false), entry("src", true), entry(".cargo", true), entry("A.md", false)]);
        let names: Vec<String> = tree.rows().iter().map(|r| r.path.clone()).collect();
        assert_eq!(names, [".cargo", "src", "A.md", "b.rs"]);
        tree.open.insert("src".into());
        tree.set_listing("src".into(), vec![entry("main.rs", false)]);
        let rows = tree.rows();
        assert_eq!(rows[2].path, "src/main.rs");
        assert_eq!(rows[2].depth, 1);
    }

    #[test]
    fn watch_push_refreshes_cached_tree_without_reopening_workspace() {
        for root in ["/project", "C:\\project"] {
            let mut app = App::new();
            app.cwd = root.into();
            app.notes.root = Some("/vault".into());
            app.apply_dir_listing("", &serde_json::json!([{"name":"src", "is_dir":true}]));
            app.apply_dir_listing("src", &serde_json::json!([{"name":"old.rs", "is_dir":false}]));
            app.apply_dir_listing("/vault", &serde_json::json!([]));
            app.tree.open.insert("src".into());
            app.apply(crate::daemon::Inbound::Reply {
                family: "Files".into(), request_id: 0,
                message: serde_json::json!({"Changed": {"root": root, "paths": [format!("{root}/src/old.rs"), format!("{root}/new-folder")]}}),
            });
            assert!(app.tree.requested.contains_key(""), "new root entries trigger a listing");
            assert!(app.tree.requested.contains_key("src"), "external child changes trigger a listing");
            assert!(app.tree.open.contains("src"), "watch bursts preserve expanded folders");
            assert!(app.notes.requested.is_empty(), "another root must not refresh notes");
            app.apply_dir_listing("", &serde_json::json!([{"name":"src", "is_dir":true}, {"name":"new-folder", "is_dir":true}]));
            app.apply_dir_listing("src", &serde_json::json!([{"name":"new.rs", "is_dir":false}]));
            let paths: Vec<String> = app.tree.rows().into_iter().map(|r| r.path).collect();
            assert_eq!(paths, ["new-folder", "src", "src/new.rs"]);
            assert!(app.tree.requested.is_empty());
            app.apply_tree_watch_changed("/other-project", &["/other-project/file.rs".into()]);
            assert!(app.tree.requested.is_empty());
            app.apply_tree_watch_changed("/vault", &["/vault/New Note.md".into()]);
            assert!(app.notes.requested.contains_key(""));
            assert!(app.tree.requested.is_empty());
        }
    }

    #[test]
    fn listings_route_to_their_tree() {
        let notes = Tree { root: Some("/vault".into()), ..Default::default() };
        let files = Tree::default();
        assert_eq!(notes.own("/vault"), Some(String::new()));
        assert_eq!(notes.own("/vault/a"), Some("a".into()));
        assert_eq!(notes.own("/vault-other/a"), None);
        let windows = Tree { root: Some("C:\\Users\\me\\Notes".into()), ..Default::default() };
        assert_eq!(windows.own("C:/Users/me/Notes/Ideas"), Some("Ideas".into()));
        assert_eq!(windows.own("C:\\Users\\me\\Notes\\Ideas"), Some("Ideas".into()));
        assert_eq!(windows.own("C:/Users/me/Notes-other/Ideas"), None);
        assert_eq!(notes.own("src"), None);
        assert_eq!(files.own("src"), Some("src".into()));
        assert_eq!(files.own("/vault/a"), None);
        assert_eq!(notes.request_path("a"), "/vault/a");
    }

    #[test]
    fn a_vault_hides_its_json_and_a_new_note_takes_a_free_name_and_the_selection() {
        let mut app = App::new();
        app.notes.root = Some("/vault".into());
        app.sidebar = Some(Sidebar::Notes);
        let entry = |name: &str, is_dir: bool| serde_json::json!({"name": name, "is_dir": is_dir});
        app.apply_dir_listing("/vault", &serde_json::json!([entry("project.json", false), entry("Untitled.md", false), entry("Ideas", true), entry("data.json", true)]));
        let names: Vec<String> = app.notes.rows().iter().map(|r| r.path.clone()).collect();
        assert_eq!(names, ["data.json", "Ideas", "Untitled.md"], "JSON files are hidden; a folder is a folder whatever its name");
        // The workspace's own tree still lists JSON.
        app.apply_dir_listing(".", &serde_json::json!([entry("package.json", false)]));
        assert_eq!(app.tree.rows().len(), 1);
        // A new note beside the selection: `Untitled.md` is taken.
        app.notes.selected = 2;
        app.notes_create(false);
        assert_eq!(app.notes.creating, Some((String::new(), "Untitled 2.md".into(), false)));
        // Someone else's file being created is not ours.
        app.apply_file_created("other.md", false);
        assert!(app.notes.creating.is_some());
        app.apply_file_created("Untitled 2.md", false);
        assert!(app.notes.creating.is_none());
        assert!(app.tabs.iter().any(|t| t.kind == crate::tabs::TabKind::Editor { path: "/vault/Untitled 2.md".into() }), "the note opens");
        app.apply_dir_listing("/vault", &serde_json::json!([entry("Untitled.md", false), entry("Untitled 2.md", false), entry("Ideas", true)]));
        assert_eq!(app.notes.rows()[app.notes.selected].path, "Untitled 2.md");
        // A folder made inside an open folder lands there.
        app.notes.selected = 0;
        app.notes.open.insert("Ideas".into());
        app.apply_dir_listing("/vault/Ideas", &serde_json::json!([entry("New Folder", true)]));
        app.notes_create(true);
        assert_eq!(app.notes.creating, Some(("Ideas".into(), "New Folder 2".into(), true)));
    }

    #[test]
    fn notes_creation_is_markdown_and_failures_allow_retry() {
        let mut app = App::new();
        app.apply_notes_vault("C:\\Users\\me\\Notes");
        assert_eq!(app.notes.root.as_deref(), Some("C:/Users/me/Notes"));
        app.tree_create(true, "Ideas", "Agenda", false);
        assert_eq!(app.notes.creating, Some(("Ideas".into(), "Agenda.md".into(), false)));
        app.notes.create_request = Some(42);
        assert!(!app.tree_creation_error(41, "unrelated"));
        assert!(app.notes.creating.is_some());
        assert!(app.tree_creation_error(42, "Permission denied"));
        assert!(app.notes.creating.is_none());
        assert!(app.modal.as_ref().unwrap().body.contains("C:/Users/me/Notes/Ideas/Agenda.md"));
        app.tree_create(true, "Ideas", "Existing.MD", false);
        assert_eq!(app.notes.creating.as_ref().unwrap().1, "Existing.MD");
        app.apply_file_created("Ideas/Existing.MD", false);
        app.tree_create(true, "", "New Folder", true);
        assert_eq!(app.notes.creating, Some((String::new(), "New Folder".into(), true)));
        app.apply_file_created("New Folder", true);
        app.tree_create(false, "", "plain-file", false);
        assert_eq!(app.tree.creating.as_ref().unwrap().1, "plain-file", "the workspace file tree stays general purpose");
    }

    #[test]
    fn nested_notes_and_folders_reveal_all_created_parents() {
        let mut app = App::new();
        app.notes.root = Some("/vault".into());
        app.sidebar = Some(Sidebar::Notes);
        app.apply_dir_listing("/vault", &serde_json::json!([]));
        app.tree_create(true, "", "Ideas/Projects/Meeting", false);
        assert_eq!(app.notes.creating, Some(("Ideas/Projects".into(), "Meeting.md".into(), false)));
        app.apply_file_created("Ideas/Projects/Meeting.md", false);
        assert!(app.notes.open.contains("Ideas"));
        assert!(app.notes.open.contains("Ideas/Projects"));
        assert_eq!(app.active_buffer().unwrap().path, "/vault/Ideas/Projects/Meeting.md");
        app.apply_dir_listing("/vault", &serde_json::json!([{"name":"Ideas", "is_dir":true}]));
        app.apply_dir_listing("/vault/Ideas", &serde_json::json!([{"name":"Projects", "is_dir":true}]));
        assert_eq!(app.notes.rows()[app.notes.selected].path, "Ideas/Projects/Meeting.md");
        let active = app.active;
        app.tree_create(true, "Ideas", "Archive/2026", true);
        assert_eq!(app.notes.creating, Some(("Ideas/Archive".into(), "2026".into(), true)));
        app.apply_file_created("Ideas/Archive/2026", true);
        assert!(app.notes.open.contains("Ideas/Archive"));
        assert_eq!(app.active, active, "creating a folder does not open an editor");
    }

    #[test]
    fn notes_rename_updates_the_row_and_reuses_the_open_tab_before_the_refresh() {
        use crate::daemon::Inbound;
        use serde_json::json;

        let mut app = App::new();
        app.cwd = "/project".into();
        app.sidebar = Some(Sidebar::Notes);
        app.apply_notes_vault("/vault");
        app.apply_dir_listing("/vault", &json!([{"name":"Agenda.md"}, {"name":"Ideas.md"}]));
        app.tree_activate(Some(0));
        app.apply_opened_file("/vault/Agenda.md", b"saved\n");
        let buffer = app.active_buffer_mut().unwrap();
        buffer.doc.lines[0] = "unsaved".into();
        buffer.doc.mark_edited();
        let tab = app.active_tab().id;
        let tab_count = app.tabs.len();
        app.notes.requested.insert(String::new(), 41);
        assert!(app.prepare_editor_rename("/vault", "Agenda.md", "Planning.md"));
        app.notes.renames.insert(42, ("/vault".into(), "Agenda.md".into(), "Planning.md".into()));
        app.apply(Inbound::Reply { family: "Files".into(), request_id: 42,
            message: json!({"Renamed": {"from":"Agenda.md", "to":"Planning.md"}}) });
        assert_eq!(app.tab_title(app.active_tab()), "Planning.md");
        assert_eq!(app.notes.rows()[app.notes.selected].path, "Planning.md");

        app.apply(Inbound::Reply { family: "Files".into(), request_id: 41,
            message: json!({"DirListing": {"path":"/vault", "entries":[{"name":"Agenda.md"}, {"name":"Ideas.md"}]}}) });
        let mut rt = rune::Runtime::new(app, |a, _| super::view::view(a), (300.0, 600.0), rune::Env::new(true, 1.0));
        rt.frame(1.0 / 60.0);
        let elements = rt.elements();
        assert!(!elements.iter().any(|e| e.key.as_deref() == Some("tree:Agenda.md")));
        let [x, y, w, h] = elements.iter().find(|e| e.key.as_deref() == Some("tree:Planning.md")).unwrap().rect;
        rt.pointer_down(x + w / 2.0, y + h / 2.0);
        rt.pointer_up(x + w / 2.0, y + h / 2.0);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.tabs.len(), tab_count);
        assert_eq!(rt.state.active_tab().id, tab);
        assert_eq!(rt.state.active_buffer().unwrap().doc.lines, ["unsaved"]);
        assert!(rt.state.active_buffer().unwrap().dirty());
        assert!(!rt.state.buffers.contains_key("/vault/Agenda.md"));
    }

    #[test]
    fn rename_ack_and_error_use_the_requests_vault_not_the_current_sidebar() {
        let mut app = App::new();
        app.open_file("/vault/Agenda.md", None);
        app.apply_opened_file("/vault/Agenda.md", b"keep this text\n");
        assert!(app.prepare_editor_rename("/vault", "Agenda.md", "Planning.md"));
        app.notes.renames.insert(42, ("/vault".into(), "Agenda.md".into(), "Planning.md".into()));
        app.notes.root = Some("/other-vault".into());
        app.sidebar = Some(Sidebar::Files);
        app.apply_tree_renamed(42, "Agenda.md", "Planning.md");
        assert_eq!(app.active_buffer().unwrap().path, "/vault/Planning.md");
        assert_eq!(app.active_buffer().unwrap().doc.lines, ["keep this text"]);
        assert!(app.prepare_editor_rename("/vault", "Planning.md", "Failed.md"));
        app.notes.renames.insert(43, ("/vault".into(), "Planning.md".into(), "Failed.md".into()));
        assert!(app.tree_creation_error(43, "Permission denied"));
        assert_eq!(app.active_buffer().unwrap().path, "/vault/Planning.md");
        assert!(!app.active_buffer().unwrap().renaming);
        assert!(!app.buffers.contains_key("/vault/Failed.md"));
    }

    #[test]
    fn notes_header_buttons_create_notes_and_folders_and_reserve_acknowledged_names() {
        let mut app = App::new();
        app.sidebar = Some(Sidebar::Notes);
        app.apply_notes_vault("/vault");
        app.apply_dir_listing("/vault", &serde_json::json!([]));
        let mut rt = rune::Runtime::new(app, |a, _| super::view::view(a), (300.0, 600.0), rune::Env::new(true, 1.0));
        rt.frame(1.0);
        let click = |rt: &mut rune::Runtime<App>, key: &str| {
            let [x, y, w, h] = rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).unwrap().rect;
            rt.pointer_down(x + w / 2.0, y + h / 2.0);
            rt.pointer_up(x + w / 2.0, y + h / 2.0);
            rt.frame(1.0 / 60.0);
        };
        click(&mut rt, "notes-new-note");
        assert_eq!(rt.state.notes.creating.as_ref().unwrap().1, "Untitled.md");
        click(&mut rt, "notes-new-note");
        assert_eq!(rt.state.notes.creating.as_ref().unwrap().1, "Untitled.md", "a pending click must not queue a duplicate");
        rt.update(|a, _| a.apply_file_created("Untitled.md", false));
        assert!(rt.state.tabs.iter().any(|t| t.kind == crate::tabs::TabKind::Editor { path: "/vault/Untitled.md".into() }));
        click(&mut rt, "notes-new-note");
        assert_eq!(rt.state.notes.creating.as_ref().unwrap().1, "Untitled 2.md", "acknowledged names are reserved before the next listing");
        rt.update(|a, _| a.apply_file_created("Untitled 2.md", false));
        click(&mut rt, "notes-new-folder");
        assert_eq!(rt.state.notes.creating, Some((String::new(), "New Folder".into(), true)));
    }

    #[test]
    fn notes_ask_for_the_default_vault_whatever_the_project_links() {
        assert_eq!(default_vault_probe("/home/me/projects/linked"), "/");
        assert_eq!(default_vault_probe("C:\\Users\\me\\linked"), "C:\\");
        assert_eq!(default_vault_probe("d:/work"), "d:\\");
        assert_eq!(default_vault_probe("\\\\server\\share\\project"), "//server/share/");
        // A remote home not resolved yet is asked as it stands.
        assert_eq!(default_vault_probe("~"), "~");
    }
}
