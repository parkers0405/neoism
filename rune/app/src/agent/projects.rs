//! The project filter. A rounded popover anchored 6 pt from the trigger,
//! 300 pt wide: a "Search projects…" field over an accent rule, then
//! up to six 46 pt rows, each a name over its path. Rows (`conversation_project_rows`): the `~` dashboard, the current
//! root, the window's other workspace roots, confirmed folder choices and projects with chats (most recent
//! first), then "Add workspace…" on the dashboard. The current one carries a check badge; the
//! highlight and the list glide on the navigator's 0.12 s springs. Only the sidebar re-roots the workspace.

mod hidden;
pub(crate) use hidden::HiddenProjects;
use crate::app::App;
use crate::workspace::normalize_root;
use crate::ui::theme::{glyph, rgb};
use rune::{Color, El, Key, KeyEvent, Spring, TextEdit, Tx, col, el, row, text};

const ROW_H: f32 = 46.0;
const INPUT_H: f32 = 44.0;
const INPUT_FONT: f32 = 14.0;
const ROW_FONT: f32 = 14.0;
const PADDING: f32 = 6.0;
const SEPARATOR: f32 = 1.5;
const MAX_ROWS: usize = 6;
const WIDTH: f32 = 300.0;
const RADIUS: f32 = 12.0;
/// `LIST_SCROLL_ANIMATION_SECONDS` (0.12 s): a critically damped spring, ω = 4 / 0.12.
const MOTION: Spring = Spring::new(0.188, 0.0);
const LIST_KEY: &str = "project-menu-rows";
const REMOVE: &str = "Remove from project list";
pub const ALL_PROJECTS: &str = "all-projects";
pub const ADD_WORKSPACE: &str = "native:add-conversation-workspace";

#[derive(Clone, Debug, PartialEq)]
pub struct ProjectRow {
    pub value: String,
    pub title: String,
    pub description: String,
    pub footer: String,
    pub current: bool,
    pub disabled: bool,
    // Snapshot the actual checkout, never recover identity from a label or a repository key.
    pub(super) removal: Option<(String, String)>,
}

enum Purpose {
    Devices,
    Workspace,
    Workflow,
    Draft { tab: u64, host: String },
}

pub struct ProjectMenu {
    rows: Vec<ProjectRow>,
    purpose: Purpose,
    pub query: TextEdit,
    pub selected: usize,
    pub top: usize,
    remove_focus: bool,
    keyboard: bool,
}

impl ProjectMenu {
    /// The rows the query leaves (title, path or footer contains it).
    pub fn visible(&self) -> Vec<&ProjectRow> {
        let needle = self.query.text.trim().to_lowercase();
        self.rows.iter().filter(|r| needle.is_empty()
            || [&r.title, &r.description, &r.footer].iter().any(|s| s.to_lowercase().contains(&needle))).collect()
    }

    /// The current row, else the first enabled one (`refilter`).
    fn reset_selection(&mut self) {
        self.remove_focus = false;
        let rows = self.visible();
        self.selected = rows.iter().position(|r| r.current && !r.disabled).or_else(|| rows.iter().position(|r| !r.disabled)).unwrap_or(0);
        self.top = 0;
        self.reveal();
    }

    /// Step to the next enabled row, wrapping (`step`).
    fn step(&mut self, forward: bool) {
        self.keyboard = true;
        self.remove_focus = false;
        let rows = self.visible();
        let n = rows.len();
        if n == 0 { return; }
        for delta in 1..=n {
            let i = if forward { (self.selected + delta) % n } else { (self.selected + n - delta) % n };
            if !rows[i].disabled { self.selected = i; break; }
        }
        self.reveal();
    }

    /// Keep the selection inside the six-row window (`reveal`).
    fn reveal(&mut self) {
        let visible = self.visible().len().min(MAX_ROWS).max(1);
        if self.selected < self.top { self.top = self.selected; }
        else if self.selected >= self.top + visible { self.top = self.selected + 1 - visible; }
    }

    fn chosen(&self) -> Option<String> {
        self.visible().get(self.selected).filter(|r| !r.disabled).map(|r| r.value.clone())
    }
}

// Compare Windows host paths independently of the client's OS. Keep the host's spelling for selection.
fn project_key(path: &str) -> String {
    if path.as_bytes().get(1) == Some(&b':') || path.starts_with(r"\\") {
        path.replace('\\', "/").trim_end_matches('/').to_ascii_lowercase()
    } else { path.trim_end_matches('/').to_owned() }
}

impl App {
    pub(crate) fn project_hidden(&self, path: &str) -> bool {
        !self.hidden_projects.is_empty() && self.hidden_projects.contains(&super::task_state::host(self), path)
    }

    fn set_project_hidden(&mut self, host: &str, path: &str, hidden: bool) -> bool {
        if let Err(error) = self.hidden_projects.set(host, path, hidden) {
            self.modal = Some(crate::ui::modal::Modal::notice("Could not save project list", &error.to_string()));
            return false;
        }
        true
    }

    fn remove_project(&mut self, value: &str) {
        let Some(menu) = &self.project_menu else { return };
        let Some((host, path)) = menu.visible().into_iter().find(|r| r.value == value).and_then(|r| r.removal.clone()) else { return };
        let devices = matches!(menu.purpose, Purpose::Devices);
        if !devices && host != super::task_state::host(self) { return; }
        let filtered = self.conversation_directory().is_some();
        if !self.set_project_hidden(&host, &path, true) { self.close_project_menu(); return; }
        let device_filter = self.mobile_pairing.project.as_deref() == Some(value);
        if device_filter { self.mobile_pairing.project = None; }
        let workspace_filter = filtered && self.conversations_dashboard();
        if device_filter || workspace_filter {
            self.conv_selected = 0;
            self.conv_follow.request();
        }
        if workspace_filter { self.refresh_threads(); }
        self.refresh_project_menu();
    }

    pub(crate) fn restore_project(&mut self, host: &str, path: &str) {
        if self.hidden_projects.contains(host, path) && self.set_project_hidden(host, path, false)
            && host == super::task_state::host(self) {
            self.remember_project(path);
            if !self.conv_all && project_key(&self.cwd) == project_key(path) { self.refresh_threads(); }
        }
    }

    pub(crate) fn remember_project(&mut self, root: &str) {
        let host = self.server.link.current.as_ref().map(|s| s.id.clone());
        let paths = self.added_projects.entry(host).or_default();
        let key = project_key(root);
        paths.retain(|p| project_key(p) != key);
        paths.insert(0, root.to_owned());
        paths.truncate(100);
        self.refresh_project_menu();
    }

    fn refresh_project_menu(&mut self) {
        // The filter may already be open when the host confirms the directory change.
        if let Some(menu) = &self.project_menu {
            let rows = self.rows_for(&menu.purpose);
            if let Some(menu) = &mut self.project_menu {
                menu.rows = rows;
                menu.reset_selection();
            }
        }
    }

    fn draft_project(&self, index: usize) -> Option<&crate::tabs::DraftProject> {
        self.tabs.get(index)?.project.as_ref().filter(|p| p.host == super::task_state::host(self))
    }

    fn chat_directory(&self, index: usize) -> Option<String> {
        if let Some(project) = self.draft_project(index) {
            return project.path.clone().or_else(|| (!self.server.remote()).then(crate::startup::home));
        }
        if self.paired_chat_device() && (self.conv_all || self.cwd == "/" || !crate::startup::absolute(&self.cwd)) { None }
        else { Some(self.cwd.clone()) }
    }

    pub(crate) fn new_chat_directory(&self) -> Option<String> {
        self.chat_directory(self.render_tab.get().unwrap_or(self.active))
    }

    pub(super) fn begin_chat_directory(&mut self, index: usize) -> Option<String> {
        let path = self.chat_directory(index);
        // Freeze the workspace default too: the user can navigate before the reply arrives.
        self.tabs[index].project = Some(crate::tabs::DraftProject { host: super::task_state::host(self), path: path.clone() });
        path
    }

    pub(super) fn pending_chat(&self, directory: Option<&str>) -> Option<usize> {
        // ThreadCreated has no request id. Prefer an exact directory over a host-resolved default.
        let host = super::task_state::host(self);
        let pending = self.tabs.iter().enumerate().filter_map(|(index, tab)| {
            let project = tab.project.as_ref()?;
            (project.host == host && tab.pending_prompt.is_some() && matches!(tab.kind, crate::tabs::TabKind::Agent { session: None }))
                .then_some((index, project.path.as_deref()))
        });
        let mut matches = pending.clone().filter(|(_, path)| directory.is_none_or(|actual|
            path.is_some_and(|p| project_key(actual) == project_key(p))));
        if let Some((index, _)) = matches.next() {
            return matches.next().is_none().then_some(index);
        }
        let mut defaults = pending.filter(|(_, path)| path.is_none());
        let (index, _) = defaults.next()?;
        defaults.next().is_none().then_some(index)
    }

    pub(crate) fn new_chat_folder_label(&self) -> String {
        if let Some(project) = self.draft_project(self.render_tab.get().unwrap_or(self.active)) {
            return project.path.as_deref().map(super::sidebar::project_name).unwrap_or_else(|| "All Projects".into());
        }
        // A remote workspace title can be the machine name, not the selected folder.
        match self.new_chat_directory() {
            None => "All Projects".into(),
            Some(path) if self.server.link.current.is_some() => super::sidebar::project_name(&path),
            Some(_) => self.workspace_name.clone(),
        }
    }

    /// The project rows (`openProjectPicker`): `~`, then the current root, the window's other
    /// roots and the projects chats live in (newest first), then "Add workspace…" on `~`.
    pub fn project_rows(&self) -> Vec<ProjectRow> {
        self.rows_for(&Purpose::Workflow)
    }

    fn rows_for(&self, purpose: &Purpose) -> Vec<ProjectRow> {
        if matches!(purpose, Purpose::Devices) { return self.device_project_rows(); }
        let remote = self.server.remote();
        let home = if remote { "~".into() } else { normalize_root(&crate::startup::home()) };
        let current = normalize_root(&self.cwd);
        let mut rows = vec![ProjectRow {
            value: ALL_PROJECTS.into(), title: "All projects".into(),
            description: String::new(), removal: None,
            footer: if home.is_empty() { "Unavailable".into() } else { String::new() },
            current: if remote { self.conv_all && self.workspace_ready } else { self.conv_all || (!home.is_empty() && project_key(&current) == project_key(&home)) }, disabled: false,
        }];
        let mut discovered: Vec<(u64, String)> = Vec::new();
        for thread in &self.threads {
            let Some(directory) = thread.directory.as_deref().map(normalize_root) else { continue };
            match discovered.iter_mut().find(|(_, d)| *d == directory) {
                Some((at, _)) => *at = (*at).max(thread.updated_at),
                None => discovered.push((thread.updated_at, directory)),
            }
        }
        discovered.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        let mut seen = std::collections::HashSet::from([project_key(&home)]);
        let host = self.server.link.current.as_ref().map(|s| s.id.clone());
        let added = self.added_projects.get(&host).filter(|_| !self.paired_chat_device());
        let sidebar_host = matches!(purpose, Purpose::Workspace).then(|| super::task_state::host(self));
        let paths = std::iter::once(current.clone()).chain(self.window_roots())
            .chain(added.into_iter().flatten().cloned()).chain(discovered.into_iter().map(|(_, d)| d))
            // Projects the catalog knows of whose chats are not loaded yet.
            .chain(self.catalog.directories().iter().cloned());
        for path in paths {
            if path.is_empty() || path == "/" || (self.paired_chat_device() && !crate::startup::absolute(&path)) || !seen.insert(project_key(&path)) { continue; }
            if sidebar_host.as_ref().is_some_and(|h| self.hidden_projects.contains(h, &path)) {
                if path == current { rows[0].current = true; }
                continue;
            }
            let title = super::sidebar::project_name(&path);
            let removal = sidebar_host.as_ref().filter(|_| crate::startup::absolute(&path)).map(|h| (h.clone(), path.clone()));
            rows.push(ProjectRow { value: format!("project:{path}"), title, description: path.clone(), footer: String::new(), current: !self.conv_all && path == current, disabled: false, removal });
        }
        if let Purpose::Draft { tab, .. } = purpose {
            let project = self.tabs.iter().position(|t| t.id == *tab).and_then(|i| self.draft_project(i));
            rows[0].title = "All Projects".into();
            rows[0].disabled = home.is_empty();
            let selected = match project {
                Some(p) => p.path.as_deref(),
                None if self.conv_all || rows[0].current => None,
                None => Some(current.as_str()),
            };
            for row in &mut rows[1..] {
                row.current = selected.is_some_and(|path| project_key(path) == project_key(&row.description));
            }
            rows[0].current = !rows[1..].iter().any(|r| r.current);
        }
        rows
    }

    pub fn open_project_menu(&mut self) {
        self.open_project_menu_at(if self.mobile_pairing.all { Purpose::Devices } else { Purpose::Workspace });
    }

    pub(crate) fn open_composer_project_menu(&mut self) {
        self.open_project_menu_at(Purpose::Draft { tab: self.active_tab().id, host: super::task_state::host(self) });
    }

    fn open_project_menu_at(&mut self, purpose: Purpose) {
        let mut query = TextEdit::new("");
        query.focused = !cfg!(target_os = "ios");
        let mut menu = ProjectMenu { rows: self.rows_for(&purpose), purpose, query, selected: 0, top: 0, remove_focus: false, keyboard: false };
        menu.reset_selection();
        self.project_menu = Some(menu);
    }

    pub fn close_project_menu(&mut self) { self.project_menu = None; }

    /// Choose a project root, or browse for a folder without switching workspace tabs.
    pub fn activate_project(&mut self, value: &str) {
        if self.project_menu.as_ref().is_some_and(|m| matches!(m.purpose, Purpose::Devices)) {
            let menu = self.project_menu.take().unwrap();
            if self.mobile_pairing.all && menu.rows.iter().any(|r| r.value == value) {
                self.collapsed_projects.remove(value);
                self.mobile_pairing.project = (value != ALL_PROJECTS).then(|| value.to_owned());
                self.conv_selected = 0;
                self.conv_header = None;
                self.conv_follow.request();
            }
            return;
        }
        if let Some(ProjectMenu { purpose: Purpose::Draft { tab, host }, rows, .. }) = self.project_menu.take() {
            if host != super::task_state::host(self) || !rows.iter().any(|r| r.value == value && !r.disabled) { return; }
            if let Some(t) = self.tabs.get_mut(self.active) && t.id == tab && t.pending_prompt.is_none()
                && matches!(t.kind, crate::tabs::TabKind::Agent { session: None }) {
                let path = value.strip_prefix("project:").map(str::to_owned);
                t.project = Some(crate::tabs::DraftProject { host, path });
            }
            return;
        }
        self.conv_selected = 0;
        self.conv_header = None;
        if value == ALL_PROJECTS {
            if !cfg!(target_os = "ios") && !self.paired_chat_device() {
                self.reset_project_directory();
                return;
            }
            self.conv_all = true;
        } else if value == ADD_WORKSPACE {
            self.open_project_browser();
        } else if let Some(path) = value.strip_prefix("project:") {
            if self.paired_chat_device() {
                self.conv_all = false;
                let root_changed = self.cwd != path;
                self.resolve_root(path);
                self.workspace_name = if path == "~" { "Home".into() } else { super::sidebar::project_name(path) };
                if root_changed && !cfg!(target_os = "ios") {
                    self.tree = Default::default();
                    self.rects.remove("tree-row");
                    self.scrollers.stop(crate::tree::view::SCROLL_KEY);
                }
                self.slash_connected();
                self.refresh_threads();
            } else { self.change_project_directory(path); }
            return;
        }
        self.refresh_threads();
    }

    /// Keys while the dropdown is open; every key stops here.
    pub fn project_menu_key(&mut self, event: &KeyEvent, tx: &mut Tx) -> bool {
        let Some(menu) = self.project_menu.as_mut() else { return false };
        match &event.key {
            Key::Escape => self.close_project_menu(),
            Key::Up => menu.step(false),
            Key::Tab if event.mods.shift && menu.remove_focus => menu.remove_focus = false,
            Key::Tab if event.mods.shift => menu.step(false),
            Key::Tab if !menu.remove_focus && menu.visible().get(menu.selected).is_some_and(|r| r.removal.is_some()) => menu.remove_focus = true,
            Key::Down | Key::Tab => menu.step(true),
            Key::Text(t) if event.mods.ctrl && t == "p" => menu.step(false),
            Key::Text(t) if event.mods.ctrl && t == "n" => menu.step(true),
            Key::Enter => {
                if let Some(value) = menu.chosen() {
                    if menu.remove_focus { self.remove_project(&value); } else { self.activate_project(&value); }
                }
            }
            _ => return false,
        }
        if let Some(menu) = &self.project_menu && let Some(value) = menu.chosen() {
            tx.scroll_into_view(format!("project-row:{value}"));
        }
        true
    }

    pub fn project_menu_clip(&self) -> Option<[f32; 4]> { self.rects.get(LIST_KEY).copied() }
}

/// The dropdown over the window, under the filter button: a rounded popover with a search
/// field over an accent rule, then the projects, the current one badged with a check.
pub fn view(app: &App) -> El {
    let Some(menu) = &app.project_menu else { return el() };
    let key = match menu.purpose { Purpose::Draft { .. } => "mobile-composer-folder", _ => "conv-header:projects" };
    let Some(anchor) = app.rects.get(key).copied() else { return el() };
    let p = app.pal;
    let s = app.ty.scale();
    let pad = PADDING * s;
    let rows = menu.visible();
    let margin = 8.0 * s;
    let w = (WIDTH * s).min((app.window[0] - 2.0 * margin).max(0.0));
    let row_h = ROW_H * s;
    let add_new = matches!(menu.purpose, Purpose::Workspace) && !app.paired_chat_device();
    let fixed = 2.0 + INPUT_H * s + SEPARATOR * s + 2.0 * pad + if add_new { row_h } else { 0.0 };
    let gap = 6.0 * s;
    let below = anchor[1] + anchor[3] + gap;
    let above = anchor[1] - gap;
    let room_below = app.window[1] - margin - below;
    let room_above = above - margin;
    // Choose before filtering so typing doesn't move the search field across the button.
    let full_h = fixed + menu.rows.len().clamp(1, MAX_ROWS) as f32 * row_h;
    let flip = room_below < full_h && room_above > room_below;
    let room = if flip { room_above } else { room_below };
    // Fit the native scroll viewport into the available room.
    let capacity = ((room - fixed) / row_h).floor().max(1.0) as usize;
    let visible = rows.len().clamp(1, MAX_ROWS.min(capacity));
    let h = fixed + visible as f32 * row_h;
    let x = anchor[0].clamp(margin, (app.window[0] - margin - w).max(margin));
    let max_y = (app.window[1] - margin - h).max(margin);
    let y = if flip { above - h } else { below };
    let y = y.clamp(margin, max_y);
    let body_w = w - 2.0 - 2.0 * pad;
    // The window's own background, set off by its border and shadow.
    let panel = rgb(p.bg);

    let input = rune::text_input(&menu.query, app.ty.chat_sized(INPUT_FONT))
        .key("project-menu-query")
        .caret(rgb(p.fg), crate::ui::cursor::selection(app))
        .placeholder("Search projects…", rgb(p.muted))
        .color(rgb(p.fg)).grow(1.0).shrink()
        .on_edit(|a: &mut App| &mut a.project_menu.as_mut().expect("project menu open").query)
        .on_input_change(|a: &mut App, _: &mut Tx| { if let Some(menu) = a.project_menu.as_mut() { menu.reset_selection(); } })
        .on_input_key(|a: &mut App, e: &KeyEvent, tx: &mut Tx| a.project_menu_key(e, tx));

    // The list: content slides to whole-row tops and the highlight glides, both on the
    // navigator's 0.12 s spring; a new query mounts both at rest.
    let reset = menu.query.text.clone();
    let content_h = rows.len().max(1) as f32 * row_h;
    let mut content = col().key(format!("project-menu-content:{reset}")).w(body_w).h(content_h).min_h(content_h);
    if rows.is_empty() {
        content = content.child(text("No matching projects").key("empty").font(app.ty.chat_sized(ROW_FONT)).color(rgb(p.muted)).absolute(10.0 * s, 9.0 * s));
    } else {
        if rows.get(menu.selected).is_some_and(|r| !r.disabled) {
            content = content.child(el().key("highlight").w(body_w).h(row_h).radius(7.0 * s).fill(rgb(p.fg).alpha(0.07))
                .absolute(0.0, 0.0).offset(0.0, menu.selected as f32 * row_h).offset_motion(MOTION));
        }
        for (index, item) in rows.iter().enumerate() {
            let ink = if item.disabled { rgb(p.muted) } else { rgb(p.fg) };
            let icon = match item.value.as_str() {
                ADD_WORKSPACE => glyph::FOLDER_PLUS_LINE,
                _ => glyph::FOLDER_LINE,
            };
            // The current project's badge: a check on the accent, ringed in the panel's colour.
            let mut mark = el().key("icon").w(18.0 * s).h(18.0 * s).center()
                .child(match item.value.as_str() {
                    ADD_WORKSPACE => text(icon).font(app.ty.icon_sized(16.0)).color(rgb(p.dim)),
                    _ => text(crate::ui::icons::FOLDER_CLOSED).font(app.ty.icon_sized(14.0)).color(rgb(p.folder)),
                });
            if item.current {
                mark = mark.child(el().key("check").w(13.0 * s).h(13.0 * s).radius(6.5 * s).fill(rgb(p.blue)).border(2.0 * s, panel)
                    .absolute(9.0 * s, 8.0 * s).center()
                    .child(text(glyph::CHECK).font(app.ty.icon_sized(7.0)).color(rgb(p.bg))));
            }
            // The name, with its path on a second line under it.
            let secondary = if item.description.is_empty() { &item.footer } else { &item.description };
            let mut words = col().grow(1.0).shrink().min_w(0.0).gap(1.0 * s)
                .child(text(item.title.clone()).key("title").font(app.ty.sans(ROW_FONT, 500.0)).color(ink).truncate());
            if !secondary.is_empty() {
                words = words.child(text(secondary.clone()).key("description").font(app.ty.chat_sized(11.5)).color(rgb(p.muted)).truncate());
            }
            let value = item.value.clone();
            let disabled = item.disabled;
            let compact = !crate::shells::chat_first::desktop_chat(app);
            let slot = if item.removal.is_none() { 0.0 } else if compact { 44.0 } else { 34.0 * s };
            // Sibling targets: a press in the reserved slot cannot also select the folder.
            let select = row().key(format!("project-row:{}", item.value)).w(body_w - slot).h(row_h)
                .px(10.0 * s).gap(10.0 * s).center_y().instant_changes().child(mark).child(words)
                .on_press(move |a: &mut App| if !disabled { a.activate_project(&value) });
            let mut line = row().key(format!("project-line:{}", item.value)).w(body_w).h(row_h).absolute(0.0, index as f32 * row_h)
                .center_y().hover_group_focus().on_pointer_move(move |a: &mut App, _| {
                    if let Some(menu) = a.project_menu.as_mut().filter(|_| !disabled) {
                        menu.selected = index;
                        menu.keyboard = false;
                        menu.remove_focus = false;
                    }
                }).child(select);
            if item.removal.is_some() {
                let value = item.value.clone();
                let focused = index == menu.selected && menu.remove_focus;
                let visible = compact || focused || (menu.keyboard && index == menu.selected);
                let mut button = el().key(format!("project-remove:{value}")).label(REMOVE).help(REMOVE)
                    .w(slot).h(if compact { row_h } else { slot }).center().radius(7.0 * s)
                    .cursor(rune::Cursor::Pointer).hover(rgb(p.hover))
                    .child(crate::ui::feather::view(app, crate::ui::feather::Icon::Trash, 15.0 * s, p.dim))
                    .on_press(move |a: &mut App| a.remove_project(&value));
                if !visible { button = button.group_opacity(0.0, 1.0); }
                if focused { button = button.border(1.5 * s, rgb(p.blue)); }
                line = line.child(button);
            }
            content = content.child(line);
        }
    }
    let list = col().key(LIST_KEY).w(body_w).h(visible as f32 * row_h).clip_rounded(7.0 * s)
        .on_layout(|a: &mut App, r: [f32; 4]| { a.rects.insert(LIST_KEY.into(), r); });
    let list = list.child(col().key(format!("project-scroll:{reset}")).w_full().h(visible as f32 * row_h)
        .scroll(rune::ScrollSpec { stick_bottom: false }).blur_after_touch_scroll().child(content));

    let card = col().key("project-menu").w(w).h(h).absolute(x, y)
        .fill(panel).radius(RADIUS * s).border(1.0, rgb(p.fg).alpha(0.1))
        .shadow(8.0 * s, 28.0 * s, Color::BLACK.alpha(0.45))
        .on_press(|_: &mut App| {})
        .child(row().w_full().h(INPUT_H * s).px(14.0 * s).gap(9.0 * s).center_y()
            .child(text(glyph::SEARCH_LINE).font(app.ty.icon_sized(14.0)).color(rgb(p.muted)))
            .child(input))
        .child(el().h(SEPARATOR * s).mx(pad + 4.0 * s).fill(rgb(p.blue).alpha(0.75)))
        .child(el().w_full().padding(pad).child(list))
        .children(add_new.then(|| row().key("project-add-new").label("Add New").w_full().h(row_h).px(16.0 * s)
            .gap(10.0 * s).center_y().hover(rgb(p.hover)).cursor(rune::Cursor::Pointer)
            .border_sides([1.0, 0.0, 0.0, 0.0], rgb(p.border))
            .child(text(glyph::PLUS).font(app.ty.icon_sized(14.0)).color(rgb(p.blue)))
            .child(text("Add New").font(app.ty.sans(ROW_FONT, 550.0)).color(rgb(p.fg)))
            .on_press(|a: &mut App| a.activate_project(ADD_WORKSPACE))));
    el().key("project-menu-scrim").pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .on_press(|a: &mut App| a.close_project_menu())
        .child(card)
}
