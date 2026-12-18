//! Native Git changes panel and unified review. All repository IO belongs to the daemon;
//! request identities are retained with their cwd, and patches are parsed only on replies.

use crate::app::{App, Focus};
use crate::tabs::TabKind;
use crate::daemon::Family;
use crate::ui::theme::{panel_bg, rgb};
use crate::ui::ChildIf;
use neoism_protocol::git::{GitChangeStatus, GitClientMessage, GitFileChange, GitFileDiff, GitServerMessage};
use rune::{El, Key, KeyEvent, ScrollSpec, TextEdit, Tx, WheelEvent, col, el, row, text};
use std::{cell::Cell, rc::Rc};

mod actions;
mod issues;
mod pulls;
mod review;
mod tree;
pub use actions::{Step, Sync, Tab};
pub use review::{Review, review};
use review::Scope;
use review::{review_key, ROW};

pub const WIDTH: f32 = 340.0;
pub(crate) const WATCH_TOKEN: &str = "neoism-rune-git-status";

#[derive(Default)]
pub struct State {
    pub(crate) repo_root: Option<String>,
    pub open: bool,
    pub message: TextEdit,
    files: Vec<GitFileChange>,
    branch: Option<String>,
    error: Option<String>,
    loaded: bool,
    totals: (u64, u64, usize),
    epoch: u64,
    pending: Option<Pending>,
    selected: Option<String>,
    diff_pending: Option<Pending>,
    diff_error: Option<String>,
    diff_dirty: bool,
    cursor: usize,
    pub review: Review,
    pub pulls: pulls::Pulls,
    pub issues: issues::Issues,
    file_scroll: Rc<Cell<(f32, f32)>>,
    pub tab: Tab,
    upstream: Option<String>,
    /// `None` until the daemon has answered (an older daemon never does).
    sync: Option<Sync>,
    pr: Option<neoism_protocol::pull_request::PullRequestSummary>,
    /// The host has been asked whether this branch has a pull request.
    discovered: bool,
    branches: Vec<String>,
    branch_menu: bool,
    branch_query: TextEdit,
    field_focused: bool,
    action_menu: bool,
    /// The steps still to run of the action in progress, and what the running one says.
    plan: std::collections::VecDeque<Step>,
    running: Option<&'static str>,
    notice: Option<String>,
    /// The last commit's first line, for a pull request's title.
    subject: String,
    /// Folders folded shut in the file lists, and the panel's rows as a tree.
    closed: std::collections::HashSet<String>,
    tree: Vec<tree::Node>,
    /// Background questions about the remote; their answers never block the panel.
    aux: Vec<Pending>,
    diff_scroll: Rc<Cell<(f32, f32)>>,
}

#[derive(Clone, Debug)]
struct Pending {
    id: u64,
    cwd: String,
    kind: Operation,
}

#[derive(Clone, Debug)]
enum Operation { Refresh, Write, Commit(String), Diff(String), Remote }

impl Pending {
    fn matches(&self, id: u64, cwd: &str) -> bool { self.id == id && self.cwd == cwd }
}

impl State {
    pub fn review_open(&self) -> bool { self.selected.is_some() }

    /// Lay the changed files out as the folder tree again.
    pub(super) fn retree(&mut self) {
        self.tree = tree::rows(self.files.iter().map(|f| f.path.as_str()), &self.closed);
        self.cursor = self.cursor.min(self.tree.len().saturating_sub(1));
        self.epoch = self.epoch.wrapping_add(1);
    }

    /// The files a tree row stands for: the file itself, or everything under a folder.
    fn under(&self, node: &tree::Node) -> Vec<&GitFileChange> {
        match node {
            tree::Node::File { index, .. } => self.files.get(*index).into_iter().collect(),
            tree::Node::Dir { path, .. } => self.files.iter().filter(|f| f.path.starts_with(&format!("{path}/"))).collect(),
        }
    }

    /// Returns whether the files changed, so a diff is only fetched again when it would differ.
    fn set_files(&mut self, files: Vec<GitFileChange>, branch: Option<String>) -> bool {
        let changed = self.files != files;
        if changed {
            self.totals = files.iter().fold((0, 0, 0), |(a, d, n), f|
                (a + f.additions as u64, d + f.deletions as u64, n + usize::from(f.staged)));
            self.files = files;
            self.retree();
            self.epoch = self.epoch.wrapping_add(1);
        }
        self.branch = branch;
        self.loaded = true;
        changed
    }
}

impl App {
    pub fn reset_git_panel(&mut self) {
        let open = self.git_panel.open;
        self.git = None;
        self.git_panel = State { open, ..State::default() };
        if open { self.refresh_git_panel(); }
    }

    /// Show one of the panel's tabs, loading its list the first time.
    pub fn git_show_tab(&mut self, tab: Tab) {
        self.git_panel.tab = tab;
        self.git_panel.branch_menu = false;
        self.git_panel.action_menu = false;
        match tab {
            Tab::Pulls if !self.git_panel.pulls.loaded => self.git_pulls_load(),
            Tab::Issues if !self.git_panel.issues.loaded => self.git_issues_load(),
            _ => {}
        }
    }

    pub fn toggle_git_panel(&mut self) {
        self.git_panel.open = !self.git_panel.open;
        if self.git_panel.open {
            self.refresh_git_panel();
        } else {
            self.git_panel.branch_menu = false;
            self.git_panel.action_menu = false;
            if self.focus == Focus::Details { self.focus = Focus::Content; }
        }
    }

    pub(crate) fn sync_git_field_focus(&mut self) -> bool {
        // Rune reads all mounted editors when moving focus. Only an editor that actually
        // gained focus should move the window's focus zone to Details.
        let state = &mut self.git_panel;
        let active = state.open && match state.tab {
            Tab::Changes => state.message.focused || (state.branch_menu && state.branch_query.focused),
            Tab::Pulls => state.pulls.query.focused,
            Tab::Issues => state.issues.query.focused,
        };
        let enter = active && !state.field_focused && self.focus != Focus::Details;
        if enter { self.focus = Focus::Details; }
        let details = state.open && self.focus == Focus::Details;
        let mut changed = enter;
        for (field, keep) in [
            (&mut state.message, details && state.tab == Tab::Changes),
            (&mut state.branch_query, details && state.tab == Tab::Changes && state.branch_menu),
            (&mut state.pulls.query, details && state.tab == Tab::Pulls),
            (&mut state.issues.query, details && state.tab == Tab::Issues),
        ] {
            if !keep && field.focused { field.focused = false; changed = true; }
        }
        state.field_focused = active && details;
        changed
    }

    pub fn git_disconnected(&mut self) {
        for buffer in self.buffers.values_mut() { buffer.git = Default::default(); }
        if let Some(pending) = self.git_panel.pending.take() {
            self.git_panel.error = Some(if matches!(pending.kind, Operation::Commit(_)) {
                "Connection lost during commit. Check repository status before retrying."
            } else { "Connection lost. Reconnect to refresh repository status." }.into());
        }
        self.git_panel.diff_pending = None;
        self.git_panel.diff_dirty = false;
        self.git_panel.pulls.disconnected();
        self.git_panel.issues.disconnected();
    }

    pub fn git_connected(&mut self) {
        self.refresh_editor_git_bases();
        if self.git_panel.open { self.refresh_git_panel(); }
        if self.git_panel.review_open() { self.load_git_review(); }
    }

    fn git_request(&mut self, message: GitClientMessage, kind: Operation) -> Option<Pending> {
        let Some(daemon) = &self.daemon else {
            self.git_panel.error = Some("Not connected to the workspace daemon.".into());
            return None;
        };
        let id = daemon.request(Family::Git, serde_json::to_value(message).expect("Git wire message"), Some(self.cwd.clone()));
        Some(Pending { id, cwd: self.cwd.clone(), kind })
    }

    pub fn refresh_git_panel(&mut self) {
        if self.git_panel.pending.is_some() { return; }
        self.git_panel.pending = self.git_request(GitClientMessage::ChangedFiles, Operation::Refresh);
        if self.git_panel.pending.is_some() { self.git_look(); }
    }

    fn refresh_git_tab(&mut self) {
        match self.git_panel.tab {
            Tab::Changes => self.refresh_git_panel(),
            Tab::Pulls => self.git_pulls_load(),
            Tab::Issues => self.git_issues_load(),
        }
    }

    pub(crate) fn git_refresh_shortcut(&mut self, event: &KeyEvent) -> bool {
        let m = event.mods;
        let primary = m.cmd && if cfg!(target_os = "macos") { !m.ctrl } else { !m.logo };
        if !self.git_panel.open || self.settings.is_some() || self.browser.is_some()
            || !primary || m.alt || m.shift || !event.is_command('r') { return false; }
        self.refresh_git_tab();
        true
    }

    /// Stage a file or a whole folder, or unstage it when all of it is staged already.
    fn git_stage(&mut self, path: &str) {
        self.focus = Focus::Details;
        self.git_panel.message.focused = false;
        if self.git_panel.pending.is_some() { return; }
        let prefix = format!("{path}/");
        let mut under = self.git_panel.files.iter().filter(|f| f.path == path || f.path.starts_with(&prefix)).peekable();
        if under.peek().is_none() { return; }
        let message = if under.all(|f| f.staged) { GitClientMessage::Unstage { path: path.into() } } else { GitClientMessage::Stage { path: path.into() } };
        self.git_panel.error = None;
        self.git_panel.pending = self.git_request(message, Operation::Write);
    }

    fn git_fold(&mut self, path: &str) {
        if !self.git_panel.closed.remove(path) { self.git_panel.closed.insert(path.into()); }
        self.git_panel.retree();
    }

    fn git_commit(&mut self) {
        let steps = self.git_panel.menu().into_iter().find(|i| i.0 == "Commit").map(|i| i.1).unwrap_or_default();
        self.git_run(steps);
    }

    pub fn close_git_review(&mut self) {
        if let Some(index) = self.tabs.iter().position(|t| t.kind == TabKind::GitDiff) {
            self.close_tab_now(index);
        } else { self.clear_git_review(); }
        self.focus = Focus::Content;
    }

    pub fn clear_git_review(&mut self) {
        self.git_panel.selected = None;
        self.git_panel.diff_pending = None;
        self.git_panel.diff_dirty = false;
        self.git_panel.review = Review { split: self.git_panel.review.split, show_files: self.git_panel.review.show_files, no_wrap: self.git_panel.review.no_wrap, ..Review::default() };
        self.git_panel.pulls.open = None;
        self.git_panel.pulls.viewing = None;
        self.git_panel.issues.open = None;
    }

    pub fn apply_git_panel(&mut self, message: GitServerMessage, request_id: u64) {
        if self.apply_project_reply(&message, request_id) { return; }
        if self.apply_editor_git(&message, request_id) { return; }
        if self.git_pulls_reply(&message, request_id) || self.git_issues_reply(&message, request_id) { return; }
        // Watch events are scoped independently from request/reply traffic. Never accept a
        // previous workspace's broadcast, even if it arrives after its panel was reset.
        if let GitServerMessage::RepoStatus { token, snapshot } = &message {
            if token != WATCH_TOKEN || snapshot.workspace_root != self.cwd { return; }
            if snapshot.error.is_none() {
                self.tree.apply_git(snapshot);
                self.git_panel.repo_root = snapshot.repo_root.clone();
                self.refresh_editor_git_bases();
            }
            if self.git_panel.pending.is_none() {
                self.update_git_summary(snapshot.branch.as_deref(), &snapshot.files);
            }
            if (self.git_panel.open || self.git_panel.review_open()) && self.git_panel.pending.is_none() {
                self.git_panel.upstream = snapshot.upstream.clone();
                let changed = self.git_panel.set_files(snapshot.files.clone(), snapshot.branch.clone());
                if snapshot.error.is_some() { self.git_panel.error = snapshot.error.clone(); }
                if changed && self.git_panel.review_open() { self.load_git_review(); }
            }
            return;
        }
        if self.git_panel.diff_pending.as_ref().is_some_and(|p| p.matches(request_id, &self.cwd)) {
            let pending = self.git_panel.diff_pending.take().unwrap();
            let Operation::Diff(key) = pending.kind else { return; };
            self.git_review_reply(message, &key);
            if self.git_panel.diff_dirty { self.load_git_review(); }
            return;
        }
        if let Some(index) = self.git_panel.aux.iter().position(|p| p.matches(request_id, &self.cwd)) {
            self.git_panel.aux.remove(index);
            return self.git_remote_reply(message, false);
        }
        if !self.git_panel.pending.as_ref().is_some_and(|p| p.matches(request_id, &self.cwd)) { return; }
        let pending = self.git_panel.pending.take().unwrap();
        if matches!(pending.kind, Operation::Remote) { return self.git_remote_reply(message, true); }
        match message {
            GitServerMessage::ChangedFiles { files, branch, upstream, error } => {
                self.update_git_summary(branch.as_deref(), &files);
                self.git_panel.upstream = upstream;
                // Don't erase text edited while the commit was in flight, or after a failure.
                if error.is_none() {
                    if let Operation::Commit(sent) = &pending.kind {
                        if self.git_panel.message.text == *sent { self.git_panel.message = TextEdit::default(); }
                    }
                }
                let failed = error.is_some();
                self.git_panel.error = error;
                let changed = self.git_panel.set_files(files, branch);
                if (changed || self.git_panel.review.files.is_empty()) && self.git_panel.review_open() { self.load_git_review(); }
                if failed { self.git_panel.plan.clear(); self.git_panel.running = None; }
                else if matches!(pending.kind, Operation::Refresh) { self.git_panel.running = None; }
                else {
                    // A branch switch has no chain behind it, so look at the new branch here.
                    if self.git_panel.plan.is_empty() && self.git_panel.running.is_some() { self.git_panel.running = None; self.git_look(); }
                    self.git_advance();
                }
            }
            GitServerMessage::Error { message } => self.git_fail(message),
            _ => self.git_fail("Unexpected Git status response."),
        }
    }

    pub fn git_panel_key(&mut self, event: &KeyEvent, tx: &mut Tx) -> bool {
        if self.focus == Focus::Details && self.git_panel.open {
            match event.key {
                Key::Escape if self.git_panel.branch_menu || self.git_panel.action_menu => { self.git_panel.branch_menu = false; self.git_panel.action_menu = false; }
                // Escape hands the keyboard back; it never closes the panel.
                Key::Escape => { self.focus = Focus::Content; self.git_panel.message.focused = false; }
                Key::Up => self.git_panel.cursor = self.git_panel.cursor.saturating_sub(1),
                Key::Down => self.git_panel.cursor = (self.git_panel.cursor + 1).min(self.git_panel.tree.len().saturating_sub(1)),
                Key::Home => self.git_panel.cursor = 0,
                Key::End => self.git_panel.cursor = self.git_panel.tree.len().saturating_sub(1),
                Key::Enter | Key::Left | Key::Right => match self.git_panel.tree.get(self.git_panel.cursor).cloned() {
                    Some(tree::Node::Dir { path, .. }) => self.git_fold(&path),
                    Some(tree::Node::File { index, .. }) if event.key == Key::Enter => { if let Some(path) = self.git_panel.files.get(index).map(|f| f.path.clone()) { self.open_git_review(&path); } }
                    _ => {}
                },
                Key::Text(ref t) if t == " " => {
                    let path = match self.git_panel.tree.get(self.git_panel.cursor) {
                        Some(tree::Node::Dir { path, .. }) => Some(path.clone()),
                        Some(tree::Node::File { index, .. }) => self.git_panel.files.get(*index).map(|f| f.path.clone()),
                        None => None,
                    };
                    if let Some(path) = path { self.git_stage(&path); }
                }
                Key::Tab => self.git_panel.message.focused = true,
                _ => {},
            }
            self.git_panel.epoch = self.git_panel.epoch.wrapping_add(1);
            let row = self.git_panel.cursor as f32 * FILE_H * self.ty.scale();
            tx.scroll_to(format!("git-files:{}", self.cwd), 0.0, row);
            return true;
        }
        if self.focus != Focus::Content || self.active_tab().kind != TabKind::GitDiff { return false; }
        // Escape puts away what is open over the diff; the tab itself stays.
        if event.key == Key::Escape {
            let review = &mut self.git_panel.review;
            (review.target, review.scope_menu, review.note) = (None, false, None);
            self.git_panel.pulls.merge_menu = false;
            self.git_panel.epoch = self.git_panel.epoch.wrapping_add(1);
            return true;
        }
        // Let window shortcuts run first; no review keystroke may reach the terminal below.
        let s = self.ty.scale();
        let delta = match event.key {
            Key::Up => Some(-ROW * s), Key::Down => Some(ROW * s),
            Key::PageUp => Some(-self.window[1] * 0.7), Key::PageDown => Some(self.window[1] * 0.7),
            Key::Home => Some(-f32::MAX), Key::End => Some(f32::MAX), _ => None,
        };
        if let Some(delta) = delta {
            let (offset, max) = self.git_panel.diff_scroll.get();
            tx.scroll_to(review_key(self), 0.0, (offset + delta).clamp(0.0, max));
        }
        true
    }

    pub fn git_review_wheel(&mut self, e: &WheelEvent, tx: &mut Tx) -> bool {
        let source = self.git_panel.diff_scroll.clone();
        let key = review_key(self);
        crate::ui::scroll::handle(&mut self.scrollers, &key, e, 66.0 * self.ty.scale(), Rc::new(move || source.get()), tx)
    }
}

fn button(app: &App, label: &str) -> El {
    el().h(26.0 * app.ty.scale()).px(8.0 * app.ty.scale()).center().radius(4.0)
        .hover(rgb(app.pal.hover)).child(text(label.to_owned()).font(app.ty.sized(12.0)).color(rgb(app.pal.dim)))
}

const HEAD_H: f32 = 40.0;
const BRANCH_H: f32 = 36.0;
const ACTION_H: f32 = 34.0;
const FILE_H: f32 = 26.0;
pub(crate) const COMMIT_SCROLL_KEY: &str = "git-commit-scroll";

pub fn view(app: &App) -> El {
    if !app.git_panel.open { return el(); }
    let p = app.pal;
    let s = app.ty.scale();
    let state = &app.git_panel;
    let tab = |name: &'static str, which: Tab| {
        let on = state.tab == which;
        col().key(format!("git-tab:{name}")).h_full().px(8.0 * s).center().shrink()
            .child(text(name).font(app.ty.sans(12.5, if on { 600.0 } else { 450.0 })).color(rgb(if on { p.fg } else { p.muted })).truncate())
            .child(el().absolute(8.0 * s, (HEAD_H - 2.0) * s).w_full().h(2.0 * s).radius(s).fill(if on { rgb(p.fg) } else { rune::Color::TRANSPARENT }))
            .on_press(move |a: &mut App| a.git_show_tab(which))
    };
    let header = row().h(HEAD_H * s).w_full().pl(8.0 * s).pr(8.0 * s).center_y().border_sides([0.0, 0.0, 1.0, 0.0], rgb(p.border))
        .child(tab("Changes", Tab::Changes)).child(tab("Pull requests", Tab::Pulls)).child(tab("Issues", Tab::Issues))
        .child(el().grow(1.0))
        .child(review::icon_tool(app, "git-panel-refresh", crate::ui::feather::Icon::Refresh, "Refresh", false)
            .label("Refresh Git panel").on_press(|a: &mut App| a.refresh_git_tab()))
        .child(button(app, "×").on_press(|a: &mut App| a.toggle_git_panel()));
    let card = col().w_full().h_full().fill(rgb(panel_bg(p))).border(s, rgb(p.border)).radius(14.0 * s).clip_rounded(14.0 * s).child(header);
    let card = match state.tab {
        Tab::Changes => changes(app, card),
        Tab::Pulls => pulls::list(app, card),
        Tab::Issues => issues::list(app, card),
    };
    col().key("git-panel").w(WIDTH * s).h_full().padding(6.0 * s).child(card)
}

/// The Changes tab, top to bottom as the work goes: the branch, the message, the one button
/// that acts on it, then what changed as a folder tree.
fn changes(app: &App, card: El) -> El {
    use crate::ui::feather::{self, Icon};
    let p = app.pal;
    let s = app.ty.scale();
    let state = &app.git_panel;
    let busy = state.pending.is_some();
    // Branch, and how far it is from its upstream.
    let name = state.branch.clone().unwrap_or_else(|| if state.loaded { "No branch".into() } else { "\u{2026}".into() });
    let mut branch = row().h(BRANCH_H * s).w_full().px(8.0 * s).gap(6.0 * s).center_y()
        .child(row().key("git-branch").h(28.0 * s).px(6.0 * s).gap(6.0 * s).center_y().radius(7.0 * s).shrink()
            .fill(if state.branch_menu { rgb(p.hover) } else { rune::Color::TRANSPARENT }).hover(rgb(p.hover))
            .child(feather::view(app, Icon::Branch, 14.0 * s, p.dim))
            .child(text(name).font(app.ty.sans(13.0, 600.0)).color(rgb(p.fg)).truncate().shrink())
            .child(feather::view(app, if state.branch_menu { Icon::Up } else { Icon::Down }, 13.0 * s, p.muted))
            .on_press(|a: &mut App| a.git_toggle_branches()))
        .child(el().grow(1.0));
    if let (Some(sync), true) = (&state.sync, state.upstream.is_some()) {
        let count = |arrow: &str, n: u32, color: u32| text(format!("{arrow}{n}")).font(app.ty.sized(11.0)).color(rgb(if n > 0 { color } else { p.muted }));
        branch = branch.child(row().gap(8.0 * s).pr(6.0 * s).child(count("\u{2191}", sync.ahead, p.green)).child(count("\u{2193}", sync.behind, p.yellow)));
    } else if state.sync.as_ref().is_some_and(|sync| sync.has_remote) && state.upstream.is_none() && state.branch.is_some() {
        branch = branch.child(text("not published").font(app.ty.sans(11.0, 450.0)).color(rgb(p.muted)).pr(6.0 * s));
    }
    // The message, then the button that uses it.
    let input = rune::text_input(&state.message, app.ty.sans(13.0, 400.0).lh(18.0 * s)).key("git-commit-message")
        .w_full().px(10.0 * s).py(8.0 * s)
        .color(rgb(p.fg)).placeholder("Message", rgb(p.muted)).caret(rune::Color::TRANSPARENT, crate::ui::cursor::selection(app))
        .on_edit(|a: &mut App| &mut a.git_panel.message)
        .on_input_key(|a: &mut App, e: &KeyEvent, tx: &mut Tx| {
            if crate::keys::shortcut(a, e, tx) { return true; }
            if e.key == Key::Escape { a.git_panel.message.focused = false; return true; }
            if e.key == Key::Enter && e.mods.cmd { a.git_commit(); return true; }
            false
        });
    let input = rune::auto_grow(input, 1, 6).key(COMMIT_SCROLL_KEY).max_h(124.0 * s)
        .on_layout(|a: &mut App, rect| { a.rects.insert(COMMIT_SCROLL_KEY.into(), rect); })
        .fill(rgb(p.surface)).border(s, rgb(p.border)).radius(9.0 * s).clip_rounded(9.0 * s);
    let quick = state.quick();
    let enabled = !quick.steps.is_empty() && !busy;
    let label = if busy { state.running.unwrap_or("Working\u{2026}") } else { quick.label };
    let steps = quick.steps.clone();
    let mut main = el().key("git-quick").h_full().grow(1.0).center()
        .child(text(label).font(app.ty.sans(13.0, 600.0)).color(rgb(if enabled { p.bg } else { p.muted })));
    if enabled { main = main.hover(rgb(p.fg).alpha(0.86)).on_press(move |a: &mut App| a.git_run(steps.clone())); }
    let split = row().w_full().h(ACTION_H * s).radius(9.0 * s).clip_rounded(9.0 * s)
        .fill(rgb(if enabled { p.fg } else { p.surface })).border(s, rgb(if enabled { p.fg } else { p.border }))
        .child(main)
        .child(el().key("git-actions").w(ACTION_H * s).h_full().center().border_sides([0.0, 0.0, 0.0, 1.0], rgb(if enabled { p.bg } else { p.border }).alpha(0.35))
            .hover(rgb(if enabled { p.bg } else { p.fg }).alpha(0.12))
            .child(feather::view(app, if state.action_menu { Icon::Up } else { Icon::Down }, 14.0 * s, if enabled { p.bg } else { p.dim }))
            .on_press(|a: &mut App| { a.git_panel.action_menu = !a.git_panel.action_menu; a.git_panel.branch_menu = false; }));
    let (note, ink) = match (&state.error, &state.notice, quick.hint) {
        (Some(error), _, _) => (Some(error.clone()), p.red),
        (None, Some(notice), _) if !busy => (Some(notice.clone()), p.green),
        _ => (None, p.muted),
    };
    let mut compose = col().w_full().padding(12.0 * s).gap(8.0 * s).border_sides([1.0, 0.0, 0.0, 0.0], rgb(p.border));
    if let Some(note) = note { compose = compose.child(text(note).key("git-note").font(app.ty.sans(11.5, 400.0)).color(rgb(ink)).wrap().max_h(64.0 * s)); }
    let compose = compose.child(input).child(split);
    let mut top = col().w_full().child(branch);
    if let Some(pr) = &state.pr {
        let number = pr.number;
        let (word, color) = pulls::state_of(pr, p);
        top = top.child(row().key("git-pr").w_full().h(30.0 * s).px(14.0 * s).gap(8.0 * s).center_y().hover(rgb(p.hover))
            .child(pill(app, word, color))
            .child(text(pr.title.clone()).font(app.ty.sans(12.5, 500.0)).color(rgb(p.fg)).truncate().grow(1.0).shrink())
            .child(text(format!("#{number}")).font(app.ty.sized(11.0)).color(rgb(p.muted)))
            .on_press(move |a: &mut App| a.open_git_pull(number)));
    }
    // What changed: a heading that opens the whole diff, then the tree.
    let all_staged = !state.files.is_empty() && state.files.iter().all(|f| f.staged);
    let heading = row().key("git-changes").w_full().h(32.0 * s).pl(14.0 * s).pr(10.0 * s).gap(8.0 * s).center_y().border_sides([1.0, 0.0, 0.0, 0.0], rgb(p.border))
        .child(text("Changes").font(app.ty.sans(12.0, 600.0)).color(rgb(p.fg)))
        .child(text(state.files.len().to_string()).font(app.ty.sans(11.5, 500.0)).color(rgb(p.muted)))
        .child(text(format!("+{}", state.totals.0)).font(app.ty.sized(11.0)).color(rgb(p.green)))
        .child(text(format!("\u{2212}{}", state.totals.1)).font(app.ty.sized(11.0)).color(rgb(p.red)))
        .child(el().grow(1.0))
        .child_if(!state.files.is_empty(), || el().key("git-stage-all").h(22.0 * s).px(8.0 * s).center().radius(6.0 * s).hover(rgb(p.hover))
            .child(text(if all_staged { "Unstage all" } else { "Stage all" }).font(app.ty.sans(11.5, 500.0)).color(rgb(p.dim)))
            .on_press(move |a: &mut App| {
                if a.git_panel.pending.is_some() { return; }
                a.git_panel.pending = a.git_request(if all_staged { GitClientMessage::Unstage { path: ".".into() } } else { GitClientMessage::StageAll }, Operation::Write);
            }))
        .child_if(!state.files.is_empty(), || el().key("git-open-diff").h(22.0 * s).px(8.0 * s).center().radius(6.0 * s).hover(rgb(p.hover))
            .child(text("Open diff").font(app.ty.sans(11.5, 500.0)).color(rgb(p.dim))).on_press(|a: &mut App| a.open_git_changes()));
    let rows = col().w_full().growth(rune::GrowthSpec::default()).virtual_rows(state.tree.len(), FILE_H * s,
        |_: &App, i| format!("git-row:{i}").into(),
        |a: &App, i| file_row(a, i)).virtual_rows_version(state.epoch);
    let key = format!("git-files:{}", app.cwd);
    let mirror = state.file_scroll.clone();
    let source = mirror.clone();
    let wheel_key = key.clone();
    let mut list = col().key(key).w_full().grow(1.0).shrink().scroll(ScrollSpec { stick_bottom: false }).px(4.0 * s).pb(6.0 * s)
        .on_scroll_offset(move |pos| mirror.set((pos.offset[1], pos.max[1])))
        .on_wheel(move |a: &mut App, e: WheelEvent, tx: &mut Tx| {
            let source = source.clone();
            crate::ui::scroll::handle(&mut a.scrollers, &wheel_key, &e, 72.0 * s, Rc::new(move || source.get()), tx)
        }).child(rows);
    if state.files.is_empty() {
        list = if !state.loaded && state.pending.is_some() { list.child(skeleton(app, 4)) } else {
            list.child(text(if !state.loaded { "Refresh to load changes" } else { "No uncommitted changes." }).font(app.ty.sans(12.0, 400.0)).color(rgb(p.muted)).padding(10.0 * s))
        };
    }
    let mut card = card.child(top).child(heading).child(list).child(compose);
    // Menus float over what is below the control that opened them.
    let menu = |key: &str, y: f32| col().key(key.to_owned()).absolute(10.0 * s, y * s).w((WIDTH - 32.0) * s).padding(4.0 * s).gap(s)
        .radius(10.0 * s).fill(rgb(p.bg)).border(s, rgb(p.border)).on_press(|_: &mut App| {});
    if state.branch_menu {
        let query = state.branch_query.text.trim().to_lowercase();
        let mut list = menu("git-branch-menu", HEAD_H + BRANCH_H - 2.0)
            .child(rune::text_input(&state.branch_query, app.ty.sans(12.5, 400.0)).key("git-branch-query").w_full().h(30.0 * s).px(8.0 * s).py(7.0 * s).single_line()
                .radius(7.0 * s).fill(rgb(p.surface)).color(rgb(p.fg)).placeholder("Branch", rgb(p.muted)).caret(rune::Color::TRANSPARENT, crate::ui::cursor::selection(app))
                .on_edit(|a: &mut App| &mut a.git_panel.branch_query)
                .on_input_key(|a: &mut App, e: &KeyEvent, _: &mut Tx| match e.key {
                    Key::Escape => { a.git_panel.branch_menu = false; true }
                    Key::Enter => {
                        let query = a.git_panel.branch_query.text.trim().to_owned();
                        let found = a.git_panel.branches.iter().find(|b| b.to_lowercase().contains(&query.to_lowercase())).cloned();
                        match found { Some(branch) if !query.is_empty() => a.git_checkout(&branch, false), None if !query.is_empty() => a.git_checkout(&query, true), _ => {} }
                        true
                    }
                    _ => false,
                }));
        let shown: Vec<&String> = state.branches.iter().filter(|b| query.is_empty() || b.to_lowercase().contains(&query)).take(9).collect();
        for name in &shown {
            let current = state.branch.as_deref() == Some(name.as_str());
            let target = (*name).clone();
            list = list.child(row().key(format!("git-branch:{name}")).w_full().h(28.0 * s).px(8.0 * s).gap(8.0 * s).center_y().radius(7.0 * s)
                .fill(if current { rgb(p.hover) } else { rune::Color::TRANSPARENT }).hover(rgb(p.hover))
                .child(text((*name).clone()).font(app.ty.sans(12.5, if current { 600.0 } else { 400.0 })).color(rgb(if current { p.fg } else { p.dim })).truncate().grow(1.0).shrink())
                .child_if(current, || text("\u{f00c}").font(app.ty.icon_sized(10.0)).color(rgb(p.fg)))
                .on_press(move |a: &mut App| if !current { a.git_checkout(&target, false) } else { a.git_panel.branch_menu = false }));
        }
        let typed = state.branch_query.text.trim().to_owned();
        if !typed.is_empty() && !state.branches.iter().any(|b| *b == typed) {
            let target = typed.clone();
            list = list.child(row().key("git-branch-create").w_full().h(28.0 * s).px(8.0 * s).center_y().radius(7.0 * s).hover(rgb(p.hover))
                .child(text(format!("Create branch \u{201c}{typed}\u{201d}")).font(app.ty.sans(12.5, 500.0)).color(rgb(p.fg)).truncate())
                .on_press(move |a: &mut App| a.git_checkout(&target, true)));
        } else if shown.is_empty() {
            list = list.child(text("No branches match.").font(app.ty.sans(12.0, 400.0)).color(rgb(p.muted)).px(8.0 * s).py(6.0 * s));
        }
        card = card.child(list);
    }
    if state.action_menu {
        // The button is at the foot of the panel, so its menu opens upward from it.
        let mut list = col().key("git-action-menu").pin(Some(10.0 * s), None, Some(10.0 * s), Some((12.0 + ACTION_H + 6.0) * s)).padding(4.0 * s).gap(s)
            .radius(10.0 * s).fill(rgb(p.bg)).border(s, rgb(p.border)).on_press(|_: &mut App| {});
        for (name, steps, why) in state.menu() {
            let on = !steps.is_empty() && !busy;
            let mut item = col().key(format!("git-action:{name}")).w_full().px(8.0 * s).py(6.0 * s).gap(s).radius(7.0 * s)
                .child(text(name).font(app.ty.sans(12.5, 500.0)).color(rgb(if on { p.fg } else { p.muted })));
            if let Some(why) = why { item = item.child(text(why).font(app.ty.sans(11.0, 400.0)).color(rgb(p.muted)).wrap()); }
            if on { item = item.hover(rgb(p.hover)).on_press(move |a: &mut App| a.git_run(steps.clone())); }
            list = list.child(item);
        }
        card = card.child(list);
    }
    card
}

/// Placeholder bars where a list is still loading: a title and a line under it, per row.
pub(super) fn skeleton(app: &App, rows: usize) -> El {
    let p = app.pal;
    let s = app.ty.scale();
    let bar = |w: f32, h: f32, alpha: f32| el().w(w * s).h(h * s).radius(h * s / 2.0).fill(rgb(p.fg).alpha(alpha));
    let mut list = col().key("git-skeleton").w_full().px(14.0 * s).py(10.0 * s).gap(16.0 * s);
    for i in 0..rows {
        let wide = [210.0, 170.0, 240.0, 150.0, 200.0][i % 5];
        list = list.child(col().gap(7.0 * s).child(bar(wide, 11.0, 0.10)).child(bar(wide * 0.55, 9.0, 0.06)).child(bar(64.0, 14.0, 0.06)));
    }
    list
}

/// Placeholder for a page of text: a few paragraphs of bars.
pub(super) fn skeleton_page(app: &App) -> El {
    let p = app.pal;
    let s = app.ty.scale();
    let bar = |w: f32, h: f32, alpha: f32| el().w_full().max_w(w * s).h(h * s).radius(h * s / 2.0).fill(rgb(p.fg).alpha(alpha));
    let mut page = col().key("git-skeleton-page").w_full().gap(22.0 * s);
    for widths in [[620.0, 560.0, 380.0], [520.0, 600.0, 300.0], [580.0, 440.0, 240.0]] {
        page = page.child(col().w_full().gap(9.0 * s).children(widths.map(|w| bar(w, 11.0, 0.08))));
    }
    page
}

/// Markdown from the host (a description, a comment) drawn as the chat draws it.
pub(super) fn prose(app: &App, key: String, source: &str) -> El {
    use rune_kit::markdown::Markdown;
    let look = (app.pal as *const _ as usize, app.ty.size.to_bits(), app.ty.weight.to_bits());
    rune::memo(key, (source, look), || {
        Markdown::new(source.trim().to_owned())
            .reveal(0.0).code_frame(crate::agent::timeline::code_frame(app, "git".into())).selectable(true)
            .on_link_tx(|a: &mut App, url: &str, _: &mut Tx| a.open_link(url))
            .render(&crate::agent::timeline::markdown_style(app))
    })
}

/// A small coloured state label.
pub(super) fn pill(app: &App, label: &str, color: u32) -> El {
    let s = app.ty.scale();
    row().h(18.0 * s).px(7.0 * s).gap(5.0 * s).center_y().radius(9.0 * s).fill(rgb(color).alpha(0.14))
        .child(el().w(5.0 * s).h(5.0 * s).radius(2.5 * s).fill(rgb(color)))
        .child(text(label.to_owned()).font(app.ty.sans(10.5, 550.0)).color(rgb(color)))
}

/// A row of the changed-files tree: a folder that folds, or a file that opens in the diff.
/// The checkbox stages what the row stands for and never opens anything.
fn file_row(app: &App, index: usize) -> El {
    let p = app.pal;
    let s = app.ty.scale();
    let state = &app.git_panel;
    let Some(node) = state.tree.get(index) else { return el().h(FILE_H * s); };
    let under = state.under(node);
    let staged = !under.is_empty() && under.iter().all(|f| f.staged);
    let partly = !staged && under.iter().any(|f| f.staged);
    let (added, deleted) = under.iter().fold((0u32, 0u32), |(a, d), f| (a + f.additions, d + f.deletions));
    let (path, name, ink) = match node {
        tree::Node::Dir { path, name, .. } => (path.clone(), name.clone(), p.fg),
        tree::Node::File { index, .. } => {
            let f = &state.files[*index];
            (f.path.clone(), f.path.rsplit('/').next().unwrap_or(&f.path).to_owned(), match f.status {
                GitChangeStatus::Added | GitChangeStatus::Untracked => p.green,
                GitChangeStatus::Deleted | GitChangeStatus::Conflict => p.red,
                _ => p.dim,
            })
        }
    };
    let is_dir = matches!(node, tree::Node::Dir { .. });
    let tag = match node {
        tree::Node::File { index, .. } => Some(match state.files[*index].status {
            GitChangeStatus::Added | GitChangeStatus::Untracked => ("A", p.green),
            GitChangeStatus::Deleted => ("D", p.red), GitChangeStatus::Renamed => ("R", p.blue),
            GitChangeStatus::Conflict => ("!", p.red), _ => ("M", p.yellow),
        }),
        _ => None,
    };
    let (stage_path, press_path) = (path.clone(), path.clone());
    let mut check = el().key(format!("git-stage:{path}")).w(24.0 * s).h_full().center()
        .child(el().w(13.0 * s).h(13.0 * s).radius(3.0 * s).border(s, rgb(if staged || partly { p.green } else { p.muted })).center()
            .fill(if staged { rgb(p.green).alpha(0.18) } else { rune::Color::TRANSPARENT })
            .child_if(staged, || text("\u{f00c}").font(app.ty.icon_sized(9.0)).color(rgb(p.green)))
            .child_if(partly, || el().w(7.0 * s).h(2.0 * s).radius(s).fill(rgb(p.green))));
    if state.pending.is_none() { check = check.on_press(move |a: &mut App| a.git_stage(&stage_path)); }
    let mut line = row().key(format!("git-file:{path}")).h_full().grow(1.0).shrink().gap(6.0 * s).center_y()
        .child(tree::label(app, node, &name, ink))
        .on_press(move |a: &mut App| { a.git_panel.cursor = index; if is_dir { a.git_fold(&press_path) } else { a.open_git_review(&press_path) } });
    if let Some((tag, color)) = tag { line = line.child(text(tag).font(app.ty.sized(10.5)).color(rgb(color))); }
    if added + deleted > 0 && !is_dir {
        line = line.child(text(format!("+{added}")).font(app.ty.sized(10.0)).color(rgb(p.green)))
            .child(text(format!("\u{2212}{deleted}")).font(app.ty.sized(10.0)).color(rgb(p.red)));
    }
    row().w_full().h(FILE_H * s).pl(4.0 * s).pr(8.0 * s).center_y().radius(6.0 * s)
        .fill(if app.focus == Focus::Details && state.cursor == index { rgb(p.hover) } else { rune::Color::TRANSPARENT }).hover(rgb(p.hover).alpha(0.6))
        .child(check).child(line)
}

/// Deterministic, daemon-free scenes for `git-panel` / `git-review` headless captures.
pub fn fixture(app: &mut App, review: bool) {
    app.git_panel = State { open: true, ..State::default() };
    app.git_panel.set_files(vec![
        GitFileChange { path: "src/main.rs".into(), status: GitChangeStatus::Mixed, additions: 3, deletions: 1, staged: true },
        GitFileChange { path: "README.md".into(), status: GitChangeStatus::Modified, additions: 12, deletions: 4, staged: false },
        GitFileChange { path: "src/git.rs".into(), status: GitChangeStatus::Untracked, additions: 128, deletions: 0, staged: false },
    ], Some("rune-frontend".into()));
    app.git_panel.message = TextEdit::new("Add native Git review");
    app.git_panel.upstream = Some("origin/rune-frontend".into());
    app.git_panel.sync = Some(Sync { ahead: 2, behind: 0, default_branch: Some("main".into()), has_remote: true, head: Some("b".repeat(40)) });
    app.git_panel.branches = ["rune-frontend", "main", "fix/cursor-blink", "release/0.7"].map(String::from).to_vec();
    app.git_panel.discovered = true;
    if review {
        app.open_tab(TabKind::GitDiff);
        app.focus = Focus::Content;
        app.git_panel.selected = Some("src/main.rs".into());
        let files = app.git_panel.files.clone();
        app.git_panel.review.set(files, vec![
            GitFileDiff { path: "src/main.rs".into(), patch: "diff --git a/src/main.rs b/src/main.rs\n--- a/src/main.rs\n+++ b/src/main.rs\n@@ -1,4 +1,6 @@\n mod app;\n-mod legacy;\n+mod git;\n+mod workspace;\n \n+// Native views, daemon-owned data.\n fn main() {\n".into() },
            GitFileDiff { path: "README.md".into(), patch: "@@ -10,5 +10,6 @@\n ## Git\n-The panel lists changed files.\n-Click one to review it.\n+The panel names the next step for the branch.\n+Every changed file is in one diff, stacked or side by side.\n+Click a line to leave a comment for the agent.\n \n ## Build\n".into() },
            GitFileDiff { path: "src/git.rs".into(), patch: "@@ -0,0 +1,4 @@\n+//! Native Git changes panel.\n+\n+pub const WIDTH: f32 = 340.0;\n+pub fn view() {}\n".into() },
        ], false);
    }
}

pub fn pulls_fixture(app: &mut App, open: bool) { fixture(app, false); pulls::fixture(app, open); }
pub fn issues_fixture(app: &mut App, open: bool) { fixture(app, false); issues::fixture(app, open); }

pub fn long_fixture(app: &mut App) {
    fixture(app, true);
    let patch = format!("@@ -1,10000 +1,10000 @@\n{}", "-let old = false;\n+let current = true;\n".repeat(10_000));
    let files = vec![GitFileChange { path: "src/long.rs".into(), status: GitChangeStatus::Modified, additions: 10_000, deletions: 10_000, staged: false }];
    app.git_panel.review.set(files, vec![GitFileDiff { path: "src/long.rs".into(), patch }], false);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refresh_shortcut_reloads_the_pull_list_while_search_is_focused() {
        let mut app = App::new();
        pulls_fixture(&mut app, false);
        app.daemon = None;
        let mut rt = rune::Runtime::new(app, |a: &App, _: &mut rune::Cx<App>| view(a), (400.0, 674.0), rune::Env::new(true, 1.0));
        rt.on_key = Some(crate::keys::on_key);
        rt.poll = Some(|a, _, _| a.sync_git_field_focus());
        rt.frame(1.0 / 120.0);
        let [x, y, _, _] = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("git-pulls-query")).unwrap().rect;
        rt.pointer_down(x + 12.0, y + 14.0);
        rt.pointer_up(x + 12.0, y + 14.0);
        rt.key(Key::Text("a".into()).into());
        rt.frame(1.0 / 120.0);
        assert!(rt.state.git_panel.pulls.query.focused);
        assert!(rt.state.git_panel.pulls.error.is_none());
        let mac = cfg!(target_os = "macos");
        let mods = rune::Mods { cmd: true, ctrl: !mac, logo: mac, ..Default::default() };
        rt.key(KeyEvent { key: Key::Command('r'), mods });
        rt.frame(1.0 / 120.0);
        assert_eq!(rt.state.git_panel.pulls.error.as_deref(), Some("Not connected to the workspace daemon."));
        assert_eq!(rt.state.git_panel.pulls.query.text, "a");
        assert!(rt.state.git_panel.pulls.query.focused);
    }

    #[test]
    fn shift_return_grows_the_commit_box_and_keeps_it_bounded() {
        let mut app = App::new();
        fixture(&mut app, false);
        let mut rt = rune::Runtime::new(app, |a: &App, _: &mut rune::Cx<App>| view(a), (400.0, 674.0), rune::Env::new(true, 1.0));
        rt.poll = Some(|a, _, _| a.sync_git_field_focus());
        let bounds = |rt: &rune::Runtime<App>, key| rt.elements().into_iter()
            .find(|e| e.key.as_deref() == Some(key)).unwrap().rect;
        for _ in 0..3 { rt.frame(1.0 / 120.0); }
        let [x, y, _, _] = bounds(&rt, "git-commit-message");
        rt.pointer_down(x + 12.0, y + 14.0);
        rt.pointer_up(x + 12.0, y + 14.0);
        let before = bounds(&rt, COMMIT_SCROLL_KEY)[3];
        let newline = |rt: &mut rune::Runtime<App>| rt.key(KeyEvent { key: Key::Enter, mods: rune::Mods { shift: true, ..Default::default() } });
        newline(&mut rt);
        for _ in 0..60 { rt.frame(1.0 / 120.0); }
        assert!(rt.state.git_panel.message.text.contains('\n'));
        assert!(bounds(&rt, COMMIT_SCROLL_KEY)[3] > before + 10.0);
        for _ in 0..10 { newline(&mut rt); }
        for _ in 0..60 { rt.frame(1.0 / 120.0); }
        let viewport = bounds(&rt, COMMIT_SCROLL_KEY);
        assert!(viewport[3] <= 125.0 * rt.state.ty.scale());
        let clip = rt.state.cursor_clip().expect("the commit caret is clipped to its viewport");
        assert!(clip.into_iter().zip(viewport).all(|(a, b)| (a - b).abs() < 0.5));
    }

    #[test]
    fn large_review_renders_only_a_viewport_of_rows() {
        let mut app = App::new();
        long_fixture(&mut app);
        let mut rt = rune::Runtime::new(app, |a: &App, _: &mut rune::Cx<App>| {
            row().w_full().h_full().child(review(a).grow(1.0).shrink()).child(view(a))
        }, (1252.0, 674.0), rune::Env::new(true, 1.0));
        for _ in 0..3 { rt.frame(1.0 / 120.0); }
        assert!(rt.elements().len() < 1000, "20,000 diff lines must not mount at once");
        rt.update(|a, tx| tx.scroll_to(review_key(a), 0.0, f32::MAX));
        for _ in 0..3 { rt.frame(1.0 / 120.0); }
        assert!(rt.elements().len() < 1000, "scrolling must keep a bounded row window");
    }

    #[test]
    fn a_files_header_stays_at_the_top_while_its_lines_scroll() {
        let mut app = App::new();
        long_fixture(&mut app);
        let mut rt = rune::Runtime::new(app, |a: &App, _: &mut rune::Cx<App>| {
            row().w_full().h_full().child(review(a).grow(1.0).shrink()).child(view(a))
        }, (1252.0, 674.0), rune::Env::new(true, 1.0));
        for _ in 0..3 { rt.frame(1.0 / 120.0); }
        let list = rt.state.git_panel.diff_scroll.clone();
        let top = |rt: &rune::Runtime<App>| {
            let key = review_key(&rt.state);
            let list = rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key.as_str())).unwrap().rect[1];
            // The nearest header to the top edge, among the mounted blocks' own.
            rt.elements().into_iter().filter(|e| e.key.as_deref() == Some("git-diff-file:src/long.rs") && !e.exiting)
                .filter(|e| e.opacity > 0.5).map(|e| e.rect[1] - list).fold(f32::MAX, |a, b| if b.abs() < a.abs() { b } else { a })
        };
        assert!(top(&rt).abs() < 1.0, "the header starts at the top of the diff");
        // Deep into the file, in a later block of rows, a header is still at the top.
        rt.update(|a, tx| tx.scroll_to(review_key(a), 0.0, 9_000.0));
        for _ in 0..6 { rt.frame(1.0 / 120.0); }
        assert!(list.get().0 > 8_000.0, "the diff scrolled: {:?}", list.get());
        assert!(top(&rt).abs() < 1.5, "the header is held at the top, {} points from it", top(&rt));
    }

    #[test]
    fn pending_identity_requires_both_request_and_workspace() {
        let pending = Pending { id: 42, cwd: "/first".into(), kind: Operation::Diff("file".into()) };
        assert!(pending.matches(42, "/first"));
        assert!(!pending.matches(41, "/first"));
        assert!(!pending.matches(42, "/second"));
    }

    #[test]
    fn a_diff_for_another_scope_is_dropped_and_an_empty_one_clears_the_view() {
        let mut app = App::new();
        fixture(&mut app, true);
        let diff = |path: &str, patch: &str| GitFileDiff { path: path.into(), patch: patch.into() };
        // Asked for the branch; an uncommitted answer that arrives late changes nothing.
        app.git_panel.review.scope = Scope::Branch;
        app.git_panel.diff_pending = Some(Pending { id: 8, cwd: app.cwd.clone(), kind: Operation::Diff("uncommitted".into()) });
        app.apply_git_panel(GitServerMessage::FileDiffs { diffs: vec![diff("src/main.rs", "@@ -1 +1 @@\n-a\n+b\n")] }, 8);
        assert!(app.git_panel.diff_pending.is_none());
        assert_eq!(app.git_panel.review.files.len(), 3, "the stale answer was not applied");
        app.git_panel.diff_pending = Some(Pending { id: 9, cwd: app.cwd.clone(), kind: Operation::Diff("branch:main".into()) });
        app.apply_git_panel(GitServerMessage::RangeDiff { base: "main".into(), files: vec![], diffs: vec![], truncated: false }, 9);
        assert!(app.git_panel.review.files.is_empty() && app.git_panel.review.rows.is_empty());
    }

    #[test]
    fn failed_commit_preserves_draft_and_success_never_erases_new_typing() {
        let mut app = App::new();
        fixture(&mut app, false);
        let sent = app.git_panel.message.text.clone();
        let reply = |error| GitServerMessage::ChangedFiles { files: vec![], branch: Some("main".into()), upstream: None, error };
        app.git_panel.pending = Some(Pending { id: 5, cwd: app.cwd.clone(), kind: Operation::Commit(sent.clone()) });
        app.apply_git_panel(reply(Some("hook rejected commit".into())), 5);
        assert_eq!(app.git_panel.message.text, sent);
        assert!(app.git_panel.error.is_some());
        app.git_panel.pending = Some(Pending { id: 6, cwd: app.cwd.clone(), kind: Operation::Commit(sent.clone()) });
        app.git_panel.message = TextEdit::new("Next commit draft");
        app.apply_git_panel(reply(None), 6);
        assert_eq!(app.git_panel.message.text, "Next commit draft");
        app.git_panel.pending = Some(Pending { id: 7, cwd: app.cwd.clone(), kind: Operation::Commit("Next commit draft".into()) });
        app.apply_git_panel(reply(None), 7);
        assert!(app.git_panel.message.text.is_empty());
    }

    #[test]
    fn status_bar_follows_the_current_git_panel_checkout() {
        let mut app = App::new();
        fixture(&mut app, false);
        app.update_git_summary(Some("old"), &[]);
        app.reset_git_panel();
        assert!(app.git.is_none());

        app.cwd = "/current".into();
        app.git_panel.pending = Some(Pending { id: 21, cwd: app.cwd.clone(), kind: Operation::Refresh });
        let reply = |branch: &str| GitServerMessage::ChangedFiles {
            files: vec![GitFileChange { path: "file".into(), status: GitChangeStatus::Modified, additions: 4, deletions: 2, staged: false }],
            branch: Some(branch.into()), upstream: None, error: None,
        };
        app.apply_git_panel(reply("stale"), 20);
        assert!(app.git.is_none());
        app.apply_git_panel(reply("main"), 21);
        let status = app.git.as_ref().unwrap();
        assert_eq!(Some(status.branch.as_str()), app.git_panel.branch.as_deref());
        assert_eq!((status.branch.as_str(), status.added, status.deleted), ("main", 4, 2));

        let snapshot = |root: &str, branch: Option<&str>| GitServerMessage::RepoStatus {
            token: WATCH_TOKEN.into(),
            snapshot: neoism_protocol::git::GitRepoStatus {
                workspace_root: root.into(), repo_root: branch.map(|_| root.into()),
                branch: branch.map(str::to_owned), upstream: None, files: vec![], error: None,
            },
        };
        app.apply_git_panel(snapshot("/previous", Some("old")), 0);
        assert_eq!(app.git.as_ref().unwrap().branch, "main");
        app.apply_git_panel(snapshot("/current", None), 0);
        assert!(app.git.is_none());
        assert!(app.git_panel.branch.is_none());
    }

    #[test]
    fn workspace_change_and_reset_reject_in_flight_mutation() {
        let mut app = App::new();
        fixture(&mut app, false);
        app.git_panel.pending = Some(Pending { id: 17, cwd: "/previous".into(), kind: Operation::Write });
        app.apply_git_panel(GitServerMessage::Error { message: "old error".into() }, 17);
        assert!(app.git_panel.error.is_none());
        app.git_panel = State::default();
        app.apply_git_panel(GitServerMessage::ChangedFiles { files: vec![], branch: Some("stale".into()), upstream: None, error: None }, 17);
        assert!(!app.git_panel.loaded);
        assert!(app.git_panel.branch.is_none());
    }

    #[test]
    fn disconnect_releases_requests_without_replaying_an_uncertain_commit() {
        let mut app = App::new();
        fixture(&mut app, true);
        let draft = app.git_panel.message.text.clone();
        app.git_panel.pending = Some(Pending { id: 19, cwd: app.cwd.clone(), kind: Operation::Commit(draft.clone()) });
        app.git_panel.diff_pending = Some(Pending { id: 20, cwd: app.cwd.clone(), kind: Operation::Diff("src/main.rs".into()) });
        app.git_disconnected();
        assert!(app.git_panel.pending.is_none());
        assert!(app.git_panel.diff_pending.is_none());
        assert_eq!(app.git_panel.message.text, draft);
        assert!(app.git_panel.error.as_deref().unwrap().contains("before retrying"));
        app.apply_git_panel(GitServerMessage::ChangedFiles { files: vec![], branch: Some("stale".into()), upstream: None, error: None }, 19);
        assert_eq!(app.git_panel.files.len(), 3);
        assert_eq!(app.git_panel.message.text, draft);
    }
}
