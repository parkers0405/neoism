//! `Alt+C`: the conversations sidebar (`reference/04-sidebar-conversations.png`).

use crate::app::App;
use crate::ui::ChildIf;
use crate::tabs::TabKind;
use crate::ui::theme::{NERD, glyph, rgb};
use neoism_protocol::agent::ThreadSummary;
use rune::tok::TextStyle;
use rune::{Color, El, ScrollSpec, col, el, row, text};

/// The room between the conversations list's rows; a sub-agent's connector runs across it.
const ROW_GAP: f32 = 2.0;

pub(crate) fn ago(updated_ms: u64) -> String {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0);
    if updated_ms == 0 || updated_ms > now { return String::new(); }
    let s = (now - updated_ms) / 1000;
    match s {
        0..=59 => "now".into(),
        60..=3599 => format!("{}m", s / 60),
        3600..=86399 => format!("{}h", s / 3600),
        86400..=604799 => format!("{}d", s / 86400),
        _ => format!("{}w", s / 604800),
    }
}

/// Rows kept between the keyboard row and the list's edge (`side_panel::SCROLL_OFF_ROWS`).
const SCROLL_OFF_ROWS: f32 = 3.0;

/// Sidebar stops outside the catalog. Search focus here is navigation, not text editing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConvHeader {
    Computer, Search, Skills, Automations, Neo, Settings,
    NewChat,
    Projects,
    /// The folder button: add a project.
    AddProject,
}

/// One keyboard stop in the panel: a project folder (dashboard only) or a conversation.
pub enum ConvRow<'a> {
    DeviceNeo(Option<crate::workspace::devices::Source<'a>>),
    Copy(&'a neoism_protocol::office_sync::Entry),
    Project { directory: String, label: String, open: bool },
    Thread { thread: &'a ThreadSummary, nested: bool, source: Option<crate::workspace::devices::Source<'a>> },
    /// A sub-agent of the conversation above it, while it works and for a moment after.
    /// `last`: no later sibling under the same parent. `through`: the levels above it whose
    /// own line still runs on past this row to a later sibling.
    Child { member: &'a super::family::Member, root: &'a str, nested: bool, last: bool, through: Vec<usize>, source: Option<(crate::workspace::devices::Source<'a>, &'a str)> },
    /// "Load more" under a project's chats: its next five.
    More { directory: String, source: Option<crate::workspace::devices::Source<'a>> },
}

/// The catalog directory for a workspace root (`workspace_catalog_scope`): the home directory
/// and the filesystem root are the all-projects dashboard (`None`).
pub fn catalog_scope(root: &str) -> Option<String> {
    let root = root.trim_end_matches('/');
    let home = crate::startup::home();
    let home = home.trim_end_matches('/');
    (!root.is_empty() && root != home).then(|| root.to_owned())
}

pub(crate) fn project_name(directory: &str) -> String {
    if directory.is_empty() { return "Other chats".into(); }
    let trimmed = directory.trim_end_matches(['/', '\\']);
    trimmed.rsplit(['/', '\\']).next().filter(|n| !n.is_empty()).unwrap_or(directory).to_owned()
}

fn header_rect_key(header: ConvHeader) -> &'static str {
    use ConvHeader::*;
    match header {
        Computer => "mobile-systems", Search => "conv-header:search", Skills => "conv-header:skills",
        Automations => "conv-header:automations", Neo => "conv-header:neo", Settings => "conv-header:settings",
        NewChat => "conv-header:new-chat", Projects => "conv-header:projects", AddProject => "conv-header:add-project",
    }
}

impl App {
    pub(crate) fn conversation_list_key(&self) -> String {
        if self.mobile_pairing.all { return "conversation-list:all-devices".into(); }
        let entry = &self.workspaces[self.workspace_active];
        match &entry.server {
            // Paired server IDs contain the transport address and TLS pin.
            Some(_) => format!("conversation-list:remote:{}", entry.id),
            None => format!("conversation-list:local:{}", entry.id),
        }
    }

    pub(super) fn conversation_directory(&self) -> Option<String> {
        // A removed filter falls back to All Projects. Leave the workspace's actual
        // root and conv_all alone: remote reconnect uses those to re-register the tab.
        if self.conv_all || self.project_hidden(&self.cwd) { return None; }
        // A specific remote folder can have the very same spelling as this Mac's home.
        if self.remote_project_workspace() { return Some(self.cwd.clone()); }
        catalog_scope(&self.cwd)
    }

    /// The dashboard (`~`, `/`, or the filter on "All projects"): every project's conversations,
    /// grouped by folder.
    pub fn conversations_dashboard(&self) -> bool { self.conversation_directory().is_none() }

    /// Within each project: Governors, pins, then recent chats. The dashboard groups
    /// all three under their folder (`~` first, then most recent activity).
    pub fn conversation_rows<'a>(&'a self) -> Vec<ConvRow<'a>> {
        // The search field keeps the chats whose title or project contains it.
        let needle = self.conv_query.text.trim().to_lowercase();
        let matches = |t: &&ThreadSummary| needle.is_empty() || t.title.to_lowercase().contains(&needle)
            || self.cabinet_profile(&t.session_id).is_some_and(|c| c.name.to_lowercase().contains(&needle))
            || self.families.roster(&t.session_id).iter().any(|m| self.cabinet_profile(&m.id).is_some_and(|c| c.name.to_lowercase().contains(&needle)))
            || t.directory.as_deref().is_some_and(|d| project_name(d).to_lowercase().contains(&needle));
        let available = self.cabinet_available();
        let governors: std::collections::HashSet<_> = self.catalog.cabinet.governors.iter()
            .filter(|g| available && !g.directory.is_empty())
            .map(|g| (g.session_id.as_str(), g.directory.as_str())).collect();
        let rank = |t: &ThreadSummary| {
            if governors.contains(&(t.session_id.as_str(), t.directory.as_deref().unwrap_or_default())) { 0 }
            else if t.pinned { 1 } else { 2 }
        };
        let threads = self.threads.iter().filter(matches);
        // A conversation's sub-agents follow it, in the family's order.
        let with_children = |rows: &mut Vec<ConvRow<'a>>, thread: &'a ThreadSummary, nested: bool| {
            rows.push(ConvRow::Thread { thread, nested, source: None });
            let children: Vec<_> = self.families.roster(&thread.session_id).iter()
                .filter(|m| self.families.sidebar_visible(m) || self.cabinet_profile(&m.id).is_some()).collect();
            // A level's line runs on while a later row sits at that level before the family
            // climbs back above it.
            let runs_on = |from: usize, level: usize| children[from + 1..].iter().take_while(|m| m.depth >= level).any(|m| m.depth == level);
            for (i, member) in children.iter().enumerate() {
                let through = (1..member.depth).filter(|level| runs_on(i, *level)).collect();
                rows.push(ConvRow::Child { member, root: &thread.session_id, nested, last: !runs_on(i, member.depth), through, source: None });
            }
        };
        if self.agent_instance() || !self.conversations_dashboard() {
            let mut rows = Vec::new();
            let mut entries: Vec<_> = threads.collect();
            entries.sort_by_key(|t| rank(t));
            for thread in entries { with_children(&mut rows, thread, false); }
            return rows;
        }
        let home = crate::startup::home();
        let home = home.trim_end_matches('/').to_owned();
        let mut groups: Vec<(String, Vec<&ThreadSummary>)> = Vec::new();
        for thread in threads {
            let directory = thread.directory.clone().unwrap_or_default();
            match groups.iter_mut().find(|(d, _)| *d == directory) {
                Some((_, entries)) => entries.push(thread),
                None => groups.push((directory, vec![thread])),
            }
        }
        let latest = |entries: &[&ThreadSummary]| entries.iter().map(|t| t.updated_at).max().unwrap_or(0);
        groups.sort_by(|(a, ea), (b, eb)| (*b == home).cmp(&(*a == home)).then(latest(eb).cmp(&latest(ea))).then(a.cmp(b)));
        let mut names: std::collections::HashMap<String, usize> = Default::default();
        for (directory, _) in &groups { *names.entry(project_name(directory)).or_default() += 1; }
        let mut rows: Vec<ConvRow> = Vec::new();
        for (directory, mut entries) in groups {
            let open = !self.collapsed_projects.contains(&directory);
            let label = if !home.is_empty() && directory == home { "~".to_owned() }
                else if names.get(&project_name(&directory)).copied().unwrap_or(0) > 1 { directory.clone() }
                else { project_name(&directory) };
            rows.push(ConvRow::Project { directory: directory.clone(), label, open });
            if open {
                // Stable sort keeps manual pin order; project pages are ordered by recency.
                entries.sort_by_cached_key(|t| {
                    let group = rank(t);
                    (group, std::cmp::Reverse(if group == 1 { 0 } else { t.updated_at }))
                });
                for thread in entries { with_children(&mut rows, thread, true); }
                let page = directory.trim_end_matches('/');
                if needle.is_empty() && self.catalog.more_in(page) { rows.push(ConvRow::More { directory: page.into(), source: None }); }
            }
        }
        rows
    }

    /// Conversations in panel order (the keyboard's threads).
    pub fn conversation_order(&self) -> Vec<&ThreadSummary> {
        self.conversation_rows().into_iter().filter_map(|r| match r { ConvRow::Thread { thread, .. } => Some(thread), _ => None }).collect()
    }

    /// A project folder on the dashboard opens or closes (`toggle_project_collapsed`).
    pub fn toggle_project(&mut self, directory: &str) {
        if !self.collapsed_projects.remove(directory) { self.collapsed_projects.insert(directory.to_owned()); }
    }

    fn visible_stop(&self, stop: ConvHeader) -> bool {
        use ConvHeader::*;
        match stop {
            Projects => self.mobile_pairing.all || !self.agent_instance(),
            AddProject => !self.agent_instance(),
            Skills => !cfg!(target_os = "ios") && self.chat_chrome.show_skills,
            Automations => !cfg!(target_os = "ios") && self.chat_chrome.show_automations,
            Neo => {
                if self.mobile_pairing.all { return false; }
                let query = self.conv_query.text.trim();
                query.is_empty() || self.neo_lights.name.to_lowercase().contains(&query.to_lowercase())
            }
            _ => true,
        }
    }

    // Flatten only for movement. The catalog and its scroll anchors keep their own indices.
    fn conversation_move(&mut self, delta: isize) {
        use ConvHeader::*;
        let count = self.panel_rows().len();
        let stops: Vec<_> = [Computer, Search, Projects, AddProject, NewChat, Skills, Automations, Neo]
            .into_iter().filter(|s| self.visible_stop(*s)).collect();
        let first = stops.len();
        let end = first + count;
        let current = match self.conv_header {
            Some(Settings) => end,
            Some(stop) => stops.iter().position(|s| *s == stop).unwrap_or(first),
            None => first + self.conv_selected.min(count.saturating_sub(1)),
        };
        let mut next = current.saturating_add_signed(delta).min(end);
        // Page and boundary jumps stay in the catalog when it has rows.
        if delta.unsigned_abs() > 1 && count > 0 { next = next.clamp(first, end - 1); }
        self.conv_header = if next == end { Some(Settings) } else { stops.get(next).copied() };
        if self.conv_header.is_none() { self.conv_selected = next - first; }
        if matches!(self.conv_header, None | Some(Neo)) { self.conv_follow.request(); }
    }

    pub fn conversation_key(&mut self, event: &rune::KeyEvent, clock: f64) -> bool {
        use rune::Key;
        use ConvHeader::*;
        if self.conv_query.focused { return self.conversation_search_key(event); }
        if event.mods.logo || event.mods.cmd || event.mods.alt { return false; }
        if let Some(header) = self.conv_header && !event.mods.ctrl {
            let text = match &event.key { Key::Text(t) => t.as_str(), _ => "" };
            match (&event.key, text, header) {
                (Key::Left, _, Projects | AddProject | NewChat) | (_, "h", Projects | AddProject | NewChat) => {
                    self.conversation_move(-1);
                    return true;
                }
                (Key::Right, _, Search | Projects | AddProject) | (_, "l", Search | Projects | AddProject) | (Key::Tab, _, _) => {
                    self.conversation_move(1);
                    return true;
                }
                _ => {}
            }
        }
        // Ctrl+D / Ctrl+U move half a page (rows are two lines, measured from the first one).
        if let Some(letter @ ('d' | 'u')) = crate::keys::ctrl_letter(event) {
            let row_h = self.rects.get("conv:0").map_or(50.0, |r| r[3].max(1.0));
            let half = ((self.conv_follow.scroll.get().2 / row_h / 2.0).floor() as isize).max(1);
            self.conversation_move(if letter == 'd' { half } else { -half });
            return true;
        }
        if event.mods.ctrl || event.mods.alt { return false; }
        let pending_g = std::mem::take(&mut self.pending_g);
        match &event.key {
            Key::Up => self.conversation_move(-1),
            Key::Down => self.conversation_move(1),
            Key::Home => self.conversation_move(isize::MIN / 2),
            Key::End => self.conversation_move(isize::MAX / 2),
            Key::Enter | Key::Right => self.open_selected_conversation(clock),
            Key::Escape => self.focus = crate::app::Focus::Content,
            Key::Text(t) => match t.as_str() {
                "k" => self.conversation_move(-1),
                "j" => self.conversation_move(1),
                "l" | "o" => self.open_selected_conversation(clock),
                "G" => self.conversation_move(isize::MAX / 2),
                "g" if pending_g => self.conversation_move(isize::MIN / 2),
                "g" => self.pending_g = true,
                "/" => { self.conv_header = None; self.conv_query.focused = true; }
                _ => return false,
            },
            _ => return false,
        }
        true
    }

    /// Keys while the search field has the keyboard: Down or Enter step into the results,
    /// Escape clears the query, then leaves the field. Everything else is typed.
    pub fn conversation_search_key(&mut self, event: &rune::KeyEvent) -> bool {
        use rune::Key;
        match &event.key {
            Key::Escape if !self.conv_query.text.is_empty() => { self.conv_query = rune::TextEdit::new(""); self.conv_query.focused = true; self.conv_selected = 0; }
            Key::Escape => self.conv_query.focused = false,
            Key::Down => { self.conv_query.focused = false; self.conv_header = None; self.conv_selected = 0; self.conv_follow.request(); }
            // Along the header: Tab, or Right once there is nothing to move through.
            Key::Up => { self.conv_query.focused = false; self.conv_header = Some(ConvHeader::Computer); }
            Key::Tab | Key::Right if event.key == Key::Tab || self.conv_query.text.is_empty() => {
                self.conv_query.focused = false;
                self.conv_header = Some(if !self.visible_stop(ConvHeader::Projects) { ConvHeader::NewChat } else { ConvHeader::Projects });
            }
            Key::Enter => {
                self.conv_query.focused = false;
                self.conv_header = None;
                let first = self.panel_rows().iter().position(|r| matches!(r, ConvRow::Thread { .. }));
                if let Some(first) = first { self.conv_selected = first; self.open_catalog_row(); }
            }
            _ => return false,
        }
        true
    }

    fn open_selected_conversation(&mut self, clock: f64) {
        use crate::shells::chat_first;
        if self.conv_header.is_some_and(|s| !self.visible_stop(s)) { return; }
        match self.conv_header {
            Some(ConvHeader::Computer) => chat_first::open_systems(self, true),
            Some(ConvHeader::Search) => { self.conv_header = None; self.conv_query.focused = true; }
            Some(ConvHeader::Skills) => self.toggle_skills(),
            Some(ConvHeader::Automations) => self.toggle_automations(),
            Some(ConvHeader::Neo) => self.press_neo(clock, false),
            Some(ConvHeader::Settings) => chat_first::open_settings(self),
            Some(ConvHeader::NewChat) => chat_first::new_chat(self),
            Some(ConvHeader::Projects) => return self.open_project_menu(),
            Some(ConvHeader::AddProject) => return self.open_project_add(),
            None => self.open_catalog_row(),
        }
    }

    fn open_catalog_row(&mut self) {
        enum Pick { Project(String), Thread(String), Child(String, String), More(String), Neo, Copy(String) }
        let (owner, pick) = match self.panel_rows().get(self.conv_selected) {
            Some(ConvRow::DeviceNeo(_)) => (None, Pick::Neo),
            Some(ConvRow::Copy(e)) => (None, Pick::Copy(e.office.id())),
            Some(ConvRow::Project { directory, .. }) => (None, Pick::Project(directory.clone())),
            Some(ConvRow::Thread { thread, source, .. }) => (source.map(|s| s.id.to_owned()), Pick::Thread(thread.session_id.clone())),
            Some(ConvRow::Child { member, root, source, .. }) => (source.map(|(s, _)| s.id.to_owned()), Pick::Child((*root).to_owned(), member.id.clone())),
            Some(ConvRow::More { directory, source }) => (source.map(|s| s.id.to_owned()), Pick::More(directory.clone())),
            None => return,
        };
        if let Some(owner) = owner {
            if let Pick::More(directory) = &pick { return self.load_device_chats(&owner, directory); }
            if !self.select_chat_owner(&owner) { return; }
        }
        match pick {
            Pick::Neo => self.open_neo(),
            Pick::Copy(id) => self.open_copy(id),
            Pick::Project(directory) => self.toggle_project(&directory),
            Pick::Thread(id) => self.open_conversation(&id),
            Pick::Child(root, child) => self.open_child(&root, &child),
            Pick::More(directory) => self.load_more_chats(&directory),
        }
    }

    /// Keep the keyboard row three rows inside the list (rows are two lines, so the margin is
    /// measured in the row's own height).
    pub fn conversation_follow(&mut self, tx: &mut rune::Tx) {
        self.follow_device(tx);
        if !self.conv_follow.pending { return; }
        let key = self.conversation_list_key();
        let row_key = match self.conv_header {
            Some(ConvHeader::Neo) => header_rect_key(ConvHeader::Neo).to_owned(),
            Some(_) => { self.conv_follow.pending = false; return; }
            None => format!("conv:{}", self.conv_selected),
        };
        let (Some(row), Some(list)) = (self.rects.get(&row_key).copied(), self.rects.get(&key).copied()) else {
            self.conv_follow.pending = false;
            return;
        };
        let top = row[1] - list[1];
        self.conv_follow.apply_span(&key, top, row[3], SCROLL_OFF_ROWS * row[3], tx);
    }

    /// The window cursor in the panel: a block in the keyboard card's left padding, one title
    /// line tall; a block just left of a header button. The search field shows its
    /// own caret.
    pub fn conversation_cursor(&self) -> Option<[f32; 4]> {
        if self.conv_query.focused { return None; }
        let s = self.ty.scale();
        if let Some(header) = self.conv_header {
            if !self.visible_stop(header) { return None; }
            let mut r = *self.rects.get(header_rect_key(header))?;
            if header == ConvHeader::Neo { r[1] -= self.conv_follow.scroll.get().0; }
            let (w, h) = ((14.0 * s * 0.6).max(2.0), 14.0 * s * 1.3);
            let x = match header {
                ConvHeader::Neo | ConvHeader::Settings | ConvHeader::Skills | ConvHeader::Automations => r[0] + s,
                _ => r[0] - w + s,
            };
            return Some([x, r[1] + (r[3] - h) / 2.0, w, h]);
        }
        let row = self.rects.get(&format!("conv:{}", self.conv_selected))?;
        let r = [row[0], row[1] - self.conv_follow.scroll.get().0, row[2], row[3]];
        let font = 14.0 * s;
        let (w, h) = ((font * 0.6).max(2.0), font * 1.3);
        Some([r[0] + ((12.0 * s - w) / 2.0).max(0.0), r[1] + (r[3] - h) / 2.0, w, h])
    }

    /// `Alt+C`, the rail button and the splash "Agent panel" entry.
    pub fn toggle_conversations(&mut self) {
        if self.sidebar == Some(crate::app::Sidebar::Conversations) { crate::shells::chat_first::close_history(self); }
        else { crate::shells::chat_first::open_history(self); }
    }
}

/// A square header button: one line icon, the hover surface behind it.
/// `size` is the glyph's own: the three marks fill their em differently, so each is set to
/// look the same size as its neighbours.
pub(crate) fn header_button(app: &App, header: ConvHeader, icon: &'static str, size: f32, active: bool) -> El {
    let (p, s) = (app.pal, app.ty.scale());
    let keyboard = app.sidebar == Some(crate::app::Sidebar::Conversations) && app.focus == crate::app::Focus::Sidebar && app.conv_header == Some(header) && !app.conv_query.focused;
    el().w(26.0 * s).h(26.0 * s).ml(7.0 * s).radius(7.0 * s).center()
        .fill(if active || keyboard { rgb(p.hover) } else { Color::TRANSPARENT }).hover(rgb(p.hover))
        .on_layout(move |a: &mut App, r: [f32; 4]| { a.rects.insert(header_rect_key(header).into(), r); })
        .child(text(icon).font(app.ty.icon_sized(size)).color(rgb(if active || keyboard { p.fg } else { p.dim })))
}

/// The framework a conversation runs in: an external agent's own mark (Claude Code, Codex),
/// Neoism's for everything Neoism runs itself, whichever model it uses.
fn framework_mark(app: &App, t: &ThreadSummary, size: f32) -> El {
    t.external_provider.as_deref().and_then(|p| super::slash::provider_mark_for(app, p, size))
        .unwrap_or_else(|| crate::ui::neoism_mark(app, size, &format!("thread-mark:{}", t.session_id)))
}

/// `Alt+C` / rail sidebar: a search field with the project filter and New chat beside it, over
/// the conversations as cards (project and age on top, the title and its provider below).
pub fn conversations(app: &App) -> El {
    let p = app.pal;
    let s = app.ty.scale();
    let meta = app.ty.chat_sized(12.0);
    let title_font = TextStyle::new(14.0 * s, 600.0);
    let face = crate::ui::neo::REPLY_AVATAR * s;
    let keyboard_row = |index: usize, item: El| {
        // Each row's place in the scrolled content (window y plus the scroll at layout time), so
        // the follow stays exact while the list glides between layouts.
        item.on_layout(move |a: &mut App, r: [f32; 4]| {
            let offset = a.conv_follow.scroll.get().0;
            a.rects.insert(format!("conv:{index}"), [r[0], r[1] + offset, r[2], r[3]]);
        })
    };
    // A dashboard project folder: chevron, folder and name on one quiet line.
    let project_row = |index: usize, directory: &str, label: &str, open: bool| {
        let directory_owned = directory.to_owned();
        let folder = row().key(format!("project:{directory}")).w_full().h(30.0 * s).px(12.0 * s).mt(6.0 * s).center_y().gap(8.0 * s).radius(8.0 * s)
            .hover(rgb(p.hover))
            .child(text(if open { crate::ui::icons::FOLDER_OPEN } else { crate::ui::icons::FOLDER_CLOSED }).font(app.ty.icon_sized(13.0)).color(rgb(p.folder)))
            .child(text(label.to_owned()).font(TextStyle::new(12.5 * s, 500.0)).color(rgb(p.dim)).truncate().shrink().grow(1.0))
            .child(text(if open { "\u{f078}" } else { "\u{f054}" }).font(TextStyle::new(8.0 * s, 400.0).family(NERD)).color(rgb(p.muted)))
            .on_press(move |a: &mut App| a.toggle_project(&directory_owned));
        if !app.mobile_pairing.all || !app.mobile_pairing.conflicts.has(directory) { return keyboard_row(index, folder); }
        let key = directory.to_owned();
        keyboard_row(index, row().w_full().center_y().child(folder.shrink().grow(1.0))
            .child(row().key(format!("project-conflict:{directory}")).label(format!("Review {label} sync conflict")).px(7.0).h(36.0).center().radius(8.0)
                .hover(rgb(p.hover)).cursor(rune::Cursor::Pointer)
                .child(text("Conflict").font(app.ty.sans(12.0, 550.0)).color(rgb(p.yellow)))
                .on_press(move |a: &mut App| a.show_device_conflict(&key))))
    };
    let row_for = |index: usize, t: &ThreadSummary, source: Option<crate::workspace::devices::Source<'_>>| {
        let id = t.session_id.clone();
        let owner = source.map(|s| s.id.to_owned());
        let scoped = source.map_or_else(|| id.clone(), |s| format!("{}:{id}", s.id));
        // A title cut short slides to show the rest while the pointer is on its row.
        let minister = match source {
            Some(s) => s.office(&id, t.directory.as_deref().unwrap_or_default()).map(|(_, m)| m),
            None => app.cabinet_profile(&id),
        };
        let title = minister.map_or(&t.title, |c| &c.name);
        let (title_key, title_w) = (format!("thread:{scoped}"), crate::ui::marquee::natural(title, title_font) * 0.86);
        let role = minister.map(|m| m.responsibility.trim())
            .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case(title.trim()));
        let mut role_hover = None;
        let name = app.title(&title_key, title.clone(), title_font, rgb(p.fg), None);
        let mark = framework_mark(app, t, 14.0 * s);
        let (label, trailing) = if let Some(description) = role {
            let key = format!("minister-role:{scoped}");
            let subtitle = app.role_marquee.line(app, &key, description.into(), meta, rgb(p.muted), None);
            role_hover = Some((key, rune::text::measure(description, &[], meta, None).0));
            let line = row().w_full().center_y().gap(8.0 * s)
                .child(subtitle.w(0.0).grow(1.0).min_w(0.0)).child(mark);
            (col().w(0.0).grow(1.0).min_w(0.0).gap(2.0 * s)
                .child(name.w_full()).child(line), None)
        } else { (name.grow(1.0), Some(mark)) };
        let open = source.is_none_or(|s| s.id == app.workspace_id) && app.workflows.is_none() && app.skills_page().is_none() && matches!(&app.active_tab().kind, TabKind::Agent { session: Some(s) }
            if *s == t.session_id || app.families.root_of(s) == t.session_id);
        let directory = t.directory.as_deref().unwrap_or_default().trim_end_matches('/');
        let home = crate::startup::home();
        let project = if directory.is_empty() { None } else if directory == home.trim_end_matches('/') { Some("~".to_owned()) } else { Some(project_name(directory)) };
        // Let a single-line portrait consume the spare vertical padding, not a second line.
        let padding = if role.is_some() { 7.0 * s } else if minister.is_some() {
            9.0 * s - (face - rune::text::measure(title, &[], title_font, None).1).max(0.0) * 0.5
        } else { 9.0 * s };
        let item = col().key(title_key.clone()).w_full()
            .px(12.0 * s).py(padding).gap(5.0 * s).radius(9.0 * s);
        let item = keyboard_row(index, item);
        // A conversation at work turns the loader beside its age: the theme's ink while it
        // runs, red for background work, yellow while it waits on a permission.
        let status = source.map_or_else(|| Status::for_conversation(app, &t.session_id, Some(app.activity_of(t))), |s| s.status(app, t));
        let item = item.fill(if open { rgb(p.surface).alpha(0.45) } else { Color::TRANSPARENT })
            .hover(if open { rgb(p.surface).alpha(0.45) } else { rgb(p.hover).alpha(0.7) })
            .child(row().w_full().center_y().gap(6.0 * s)
                .child(if let Some(s) = source {
                    text(s.name.to_owned()).font(meta).color(rgb(p.muted)).truncate().shrink().grow(1.0)
                } else if app.agent_instance() { el().grow(1.0) } else {
                    text(project.unwrap_or_else(|| "No project".into())).font(meta).color(rgb(p.muted)).truncate().shrink().grow(1.0)
                })
                .children(t.pinned.then(|| text(glyph::PIN).font(app.ty.icon_sized(12.0)).color(rgb(p.muted))))
                // At work (or waiting on you) the mark takes the age's place.
                .child(if status == Status::Idle { text(ago(t.updated_at)).font(meta).color(rgb(p.muted)) } else { status_mark(app, status) }))
            .child(row().w_full().center_y().gap(8.0 * s)
                .children(minister.map(|c| row().w(face).h(face).center()
                    .child(crate::ui::neo::chat_portrait(app, c.avatar, face, &scoped, "sidebar",
                        Some(if source.is_none_or(|s| s.id == app.workspace_id) && app.has_direct_prompt(&t.session_id) { Status::NeedsYou } else { status }))
                        .key(format!("minister-avatar:{scoped}")))))
                .child(label)
                .children(trailing))
            .on_hover_change(move |a: &mut App, inside: bool, _: &mut rune::Tx| {
                let animate = inside && (role_hover.is_none() || (!a.neo_lights.reduced && !crate::glass_cursor::reduce_motion()
                    && std::env::var("NEOISM_REDUCED_MOTION").as_deref() != Ok("1")));
                a.title_hover(&title_key, title_w, animate);
                if let Some((key, width)) = &role_hover { a.role_marquee.hover(key, *width, animate); }
            })
            .on_press({ let id = id.clone(); move |s: &mut App| {
                if owner.as_ref().is_none_or(|o| s.select_chat_owner(o)) { s.open_conversation(&id); }
            }});
        if source.is_some() { return item; }
        let item = item
            // Right-click or a mobile long press: pin, rename or delete the chat.
            .on_secondary_press(move |a: &mut App, at: rune::PointerPress, _: &mut rune::Tx| a.open_chat_context(&id, [at.x, at.y]));
        item.touch_context_menu()
    };
    // A sub-agent under its conversation (`render_subagent_row`): one 24 pt step in per level,
    // joined to the row above by a line that turns in to its title; the last one ends the line.
    let child_row = |index: usize, m: &super::family::Member, root: &str, last: bool, through: &[usize], source: Option<(crate::workspace::devices::Source<'_>, &str)>| {
        let (root, id) = (root.to_owned(), m.id.clone());
        let owner = source.map(|(s, _)| s.id.to_owned());
        let viewed = owner.as_ref().is_none_or(|o| *o == app.workspace_id) && matches!(&app.active_tab().kind, TabKind::Agent { session: Some(session) } if *session == m.id);
        let base = 12.0 * s;
        let indent = base + 24.0 * s * m.depth as f32;
        // The connector: down from the row above to this row's elbow, then across to the
        // title; on down to the next sibling unless this is the last. A level above whose
        // line has further to go passes straight through.
        let (stroke, elbow, radius) = ((2.0 * s).round().max(2.0), 27.0 * s, 6.0 * s);
        let line_x = |depth: usize| base + 24.0 * s * depth as f32 - 17.0 * s;
        // One solid line: an opaque ink (translucent pieces darken where they overlap), and
        // each piece runs on through the list's gap between rows to meet the next.
        let (fg, bg) = (rgb(p.fg), rgb(p.bg));
        let ink = Color { r: bg.r + (fg.r - bg.r) * 0.5, g: bg.g + (fg.g - bg.g) * 0.5, b: bg.b + (fg.b - bg.b) * 0.5, a: 1.0 };
        let mut lines = vec![el().key("family-line").w(11.0 * s).h(elbow + ROW_GAP * s).absolute(line_x(m.depth), -ROW_GAP * s)
            .border_sides([0.0, 0.0, stroke, stroke], ink).corners([0.0, 0.0, 0.0, radius])];
        if !last { lines.push(el().key("family-line-on").w(stroke).pin(Some(line_x(m.depth)), Some(elbow - radius), None, Some(-ROW_GAP * s)).fill(ink)); }
        for level in through {
            lines.push(el().key(format!("family-line-through:{level}")).w(stroke).pin(Some(line_x(*level)), Some(-ROW_GAP * s), None, Some(-ROW_GAP * s)).fill(ink));
        }
        let (label, dot) = match m.status.as_str() {
            "running" => ("working", None),
            "blocked" => ("needs approval", Some(p.yellow)),
            "failed" => ("stopped", Some(p.red)),
            _ => ("done", Some(p.green)),
        };
        let agent = m.agent.as_deref().unwrap_or("Sub-agent");
        let mark = super::slash::harness_mark(app, agent, 13.0 * s).unwrap_or_else(|| match app.tools.icons.agent(m.agent.as_deref()) {
            Some(image) => el().key(format!("child-mark:{}", m.id)).w(13.0 * s).h(13.0 * s).pixels(image.pixels()),
            None => crate::ui::neoism_mark(app, 13.0 * s, &format!("child-mark:{}", m.id)),
        });
        let title = match source { Some((s, dir)) => s.office(&id, dir).map(|(_, m)| m), None => app.cabinet_profile(&id) }.map_or(&m.title, |p| &p.name);
        let context_id = m.id.clone();
        let (title_key, title_w) = (owner.as_ref().map_or_else(|| format!("child:{id}"), |o| format!("child:{o}:{id}")), crate::ui::marquee::natural(title, title_font) * 0.86);
        let status = match dot {
            None => loader(app, p.fg),
            Some(color) => el().w(10.0 * s).h(10.0 * s).center().child(el().w(6.0 * s).h(6.0 * s).radius(3.0 * s).fill(rgb(color))),
        };
        let item = col().key(title_key.clone()).w_full().pl(indent).pr(12.0 * s).py(8.0 * s).gap(4.0 * s).radius(9.0 * s);
        let item = keyboard_row(index, item)
            .fill(if viewed { rgb(p.surface).alpha(0.45) } else { Color::TRANSPARENT })
            .hover(if viewed { rgb(p.surface).alpha(0.45) } else { rgb(p.hover).alpha(0.7) })
            .children(lines)
            .child(row().w_full().center_y().gap(6.0 * s)
                .child(text(source.map_or_else(|| super::slash::harness_name(agent).unwrap_or(agent).to_owned(), |(s, _)| format!("{} · {agent}", s.name))).font(meta).color(rgb(p.muted)).grow(1.0).truncate().shrink())
                .child(text(label).font(meta).color(rgb(p.muted)))
                .child(status))
            .child(row().w_full().center_y().gap(8.0 * s)
                .child(app.title(&title_key, title.clone(), title_font, rgb(if viewed { p.accent } else { p.fg }), None).grow(1.0))
                .child(mark))
            .on_hover_change(move |a: &mut App, inside: bool, _: &mut rune::Tx| a.title_hover(&title_key, title_w, inside))
            .on_press(move |a: &mut App| if owner.as_ref().is_none_or(|o| a.select_chat_owner(o)) { a.open_child(&root, &id); });
        if source.is_some() { item } else { item.on_secondary_press(move |a: &mut App, at: rune::PointerPress, _: &mut rune::Tx| a.open_chat_context(&context_id, [at.x, at.y])) }
    };
    // "Load more": a quiet line under a project's chats.
    let more_row = |index: usize, key: String, label: String, directory: String, owner: Option<String>| {
        keyboard_row(index, row().key(key).w_full().h(28.0 * s).px(12.0 * s).gap(6.0 * s).center_y().radius(8.0 * s)
            .hover(rgb(p.hover).alpha(0.7))
            .child(text(label).font(TextStyle::new(12.0 * s, 500.0)).color(rgb(p.dim)))
            .child(text("\u{f078}").font(TextStyle::new(7.0 * s, 400.0).family(NERD)).color(rgb(p.muted)))
            .on_press(move |a: &mut App| if let Some(o) = &owner { a.load_device_chats(o, &directory); } else { a.load_more_chats(&directory); }))
    };
    let mirror = app.conv_follow.scroll.clone();
    let saved_offset = mirror.get().0;
    let list_key = app.conversation_list_key();
    let layout_key = list_key.clone();
    let notch = 3.0 * crate::editor::view::line_height(app);
    let mut list = col().w_full().px(8.0 * s).pt(4.0 * s).pb(12.0 * s).gap(ROW_GAP * s);
    let rows = app.panel_rows();
    for (index, entry) in rows.iter().enumerate() {
        list = list.child(match entry {
            ConvRow::Project { directory, label, open } => project_row(index, directory, label, *open),
            ConvRow::Copy(e) => {
                let id = e.office.id();
                keyboard_row(index, col().key(format!("copy:{id}")).w_full().px(12.0 * s).py(9.0 * s).gap(5.0 * s)
                    .radius(9.0 * s).hover(rgb(p.hover)).cursor(rune::Cursor::Pointer)
                    .child(text(format!("{} · Offline", e.office.origin_id)).font(meta).color(rgb(p.muted)).truncate())
                    .child(row().center_y().gap(8.0 * s)
                        .child_if(e.office.kind != neoism_protocol::office_sync::Kind::Build, || crate::ui::neo::chat_portrait(app, e.office.profile.avatar, face, &id, "sidebar", None))
                        .child(text(e.office.profile.name.clone()).font(title_font).color(rgb(p.fg)).shrink().truncate()))
                    .on_press(move |a: &mut App| a.open_copy(id.clone())))
            }
            ConvRow::DeviceNeo(source) => {
                let owner = app.mobile_pairing.leader.as_ref();
                let name = source.map(|s| s.neo).or_else(|| owner.map(|o| o.name.as_str())).filter(|name| !name.is_empty()).unwrap_or("Neo");
                let look = source.map(|s| s.look).or_else(|| owner.map(|o| o.look)).unwrap_or_default();
                let connection = if app.mobile_pairing.resolution.is_some() { Some("Connecting…") }
                    else if !source.is_some_and(|s| s.personal_ready()) { Some("Reconnect") } else { None };
                keyboard_row(index, row().key("open-neo").label("Personal Neo").w_full().h(44.0 * s).px(12.0 * s).center_y().gap(8.0 * s).radius(8.0 * s).hover(rgb(p.hover)).cursor(rune::Cursor::Pointer)
                    .child(crate::ui::neo::portrait(app, face, crate::ui::neo::picker_look(look), false))
                    .child(col().min_w(0.0).grow(1.0).shrink().gap(2.0 * s)
                        .child(text(name.to_owned()).font(title_font).color(rgb(p.fg)).truncate())
                        .children((!name.trim().eq_ignore_ascii_case("Supreme Leader")).then(||
                            text("Supreme Leader").font(meta).color(rgb(p.muted)).truncate())))
                    .children(connection.map(|caption| text(caption).font(meta).color(rgb(p.blue)).truncate()))
                    .children(source.map(|s| status_mark(app, s.neo_status)))
                    .on_press_tx(|a: &mut App, tx| a.press_neo(tx.clock(), false)))
            }
            ConvRow::Thread { thread, source, .. } => row_for(index, thread, *source),
            ConvRow::Child { member, root, last, through, source, .. } => child_row(index, member, root, *last, through, *source),
            ConvRow::More { directory, source } => {
                let loading = source.map_or(&app.catalog, |s| s.catalog).loading(directory);
                let label = if loading { "Loading\u{2026}" } else { "Load more" };
                more_row(index, format!("more:{}:{directory}", source.map_or("", |s| s.id)), source.map_or_else(|| label.into(), |s| format!("{label} · {}", s.name)), directory.clone(), source.map(|s| s.id.to_owned()))
            }
        });
    }
    let show_neo = app.visible_stop(ConvHeader::Neo);
    if rows.is_empty() && !show_neo {
        list = list.child(text("No matching conversations").font(app.ty.chat_sized(13.0)).color(rgb(p.muted)).ml(12.0 * s).mt(14.0 * s));
    }
    let search = rune::text_input(&app.conv_query, app.ty.chat_sized(14.0)).key("conversation-search")
        .on_layout(|a: &mut App, r| { a.rects.insert(header_rect_key(ConvHeader::Search).into(), r); })
        .caret(rgb(p.fg), crate::ui::cursor::selection(app))
        .placeholder("Search", rgb(p.muted)).color(rgb(p.fg)).grow(1.0).shrink()
        .on_edit(|a: &mut App| &mut a.conv_query)
        .on_input_change(|a: &mut App, _: &mut rune::Tx| { a.conv_selected = 0; })
        .on_input_key(|a: &mut App, e: &rune::KeyEvent, tx: &mut rune::Tx| {
            if crate::shells::chat_first::device_key(a, e) || crate::keys::shortcut(a, e, tx) { return true; }
            if !cfg!(target_os = "ios") && matches!(e.key, rune::Key::Down | rune::Key::Tab) {
                a.focus = crate::app::Focus::Sidebar;
            }
            a.conversation_search_key(e)
        });
    let header = row().key("sidebar-heading").w_full().h(48.0).pl(16.0 * s).pr(10.0 * s).center_y().gap(2.0 * s)
        .child(text(glyph::SEARCH_LINE).font(app.ty.icon_sized(13.0)).color(rgb(p.muted)).mr(8.0 * s))
        .child(search);
    let header = if !app.visible_stop(ConvHeader::Projects) { header } else { header
        .child(header_button(app, ConvHeader::Projects, glyph::FILTER, 15.0, app.project_menu.is_some() || app.mobile_pairing.project.is_some()).key("project-directory")
            .on_press(|s: &mut App| {
                s.conv_query.focused = false;
                if s.project_menu.is_some() { s.close_project_menu(); } else { s.open_project_menu(); }
            }))
        .child_if(!app.agent_instance(), || header_button(app, ConvHeader::AddProject, glyph::FOLDER_PLUS_LINE, 14.5, app.project_add.is_some()).key("add-project").label("Add project")
            .on_press(|s: &mut App| { s.conv_query.focused = false; s.open_project_add(); })) };
    let header = header
        .child(header_button(app, ConvHeader::NewChat, glyph::COMPOSE, 12.5, false).key("new-chat")
            .on_press(|s: &mut App| {
                s.conv_query.focused = false;
                crate::shells::chat_first::new_chat(s);
            }));
    let sidebar = col().key("sidebar");
    let sidebar = sidebar.min_h(0.0);
    sidebar
        .child(crate::shells::chat_first::device_trigger(app))
        .child(header)
        .children(app.visible_stop(ConvHeader::Skills).then(|| crate::shells::chat_first::skills::sidebar(app)
            .on_layout(|a: &mut App, r| { a.rects.insert(header_rect_key(ConvHeader::Skills).into(), r); })))
        .children(app.visible_stop(ConvHeader::Automations).then(|| crate::workflows::sidebar(app)
            .on_layout(|a: &mut App, r| { a.rects.insert(header_rect_key(ConvHeader::Automations).into(), r); })))
        .child(col().key(list_key.clone()).w_full().grow(1.0).shrink().scroll(ScrollSpec { stick_bottom: false })
            .children(show_neo.then(|| col().w_full().px(8.0 * s).py(4.0 * s).child(
            crate::shells::chat_first::neo_sidebar_entry(
                app,
                crate::ui::neo::sidebar_avatar(app, face),
                col().min_w(0.0).shrink().gap(2.0 * s)
                    .child(text(app.neo_lights.name.clone()).font(app.ty.sans(15.0, 600.0)).color(rgb(p.fg)).truncate())
                    .children((!app.neo_lights.name.trim().eq_ignore_ascii_case("Supreme Leader")).then(||
                        text("Supreme Leader").font(meta).color(rgb(p.muted)).truncate())),
            ).key("open-neo").label(app.neo_lights.name.clone()).w_full()
                .on_layout(|a: &mut App, mut r: [f32; 4]| {
                    r[1] += a.conv_follow.scroll.get().0;
                    a.rects.insert(header_rect_key(ConvHeader::Neo).into(), r);
                })
                .cursor(rune::Cursor::Pointer)
                .on_press_tx(|a: &mut App, tx| a.press_neo(tx.clock(),false))
            )))
            .on_scroll_offset(move |pos| mirror.set((pos.offset[1], pos.max[1], pos.viewport[1])))
            .on_layout_tx(move |a: &mut App, r, tx| {
                // Rune drops the viewport when parked; restore the offset captured before its first report.
                if a.rects.insert(layout_key.clone(), r).is_none() && saved_offset > 0.0 {
                    tx.scroll_to_instant(&layout_key, 0.0, saved_offset);
                }
            })
            // The shared wheel/trackpad feel (`ui/scroll.rs`).
            .on_wheel(move |a: &mut App, e: rune::WheelEvent, tx: &mut rune::Tx| {
                let mirror = a.conv_follow.scroll.clone();
                crate::ui::scroll::handle(&mut a.scrollers, &list_key, &e, notch, std::rc::Rc::new(move || { let (o, m, _) = mirror.get(); (o, m) }), tx)
            })
            .child(list))
}

/// What a conversation is doing, as its card's mark says it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Status { Idle, Running, Background, Compacting, NeedsYou, Finished }

impl Status {
    pub(crate) fn for_neo(app: &App) -> Self {
        let Some(id) = app.neo_sidebar_id() else { return Self::Idle };
        let activity = app.thread_activity.get(id).map(String::as_str);
        if app.has_direct_prompt(id) || app.neo.attention.as_deref() == Some(id) || matches!(activity, Some("attention" | "error")) {
            return Self::for_session(app, id, "permission");
        }
        Self::for_conversation(app, id, activity)
    }

    fn for_session(app: &App, id: &str, activity: &str) -> Self {
        match activity {
            _ if app.sessions.get(id).is_some_and(|s| s.compacting) => Self::Compacting,
            "running" => Self::Running,
            "background" => Self::Background,
            "permission" => Self::NeedsYou,
            _ if app.finished.contains(id) => Self::Finished,
            _ => Self::Idle,
        }
    }

    pub(crate) fn for_tab(app: &App, kind: &TabKind) -> Self {
        let TabKind::Agent { session: Some(id) } = kind else { return Self::Idle };
        let activity = app.thread_activity.get(id).map(String::as_str)
            .or_else(|| app.threads.iter().find(|t| t.session_id == *id).map(|t| app.activity_of(t)));
        Self::for_conversation(app, id, activity)
    }

    pub(crate) fn for_conversation(app: &App, id: &str, activity: Option<&str>) -> Self {
        let activity = match activity {
            // A just-started turn or a sub-agent may only have a local session status.
            None | Some("idle") if app.session_live(id) => "running",
            None | Some("idle") if app.background_count(id) > 0 => "background",
            Some(activity) => activity,
            None => "idle",
        };
        Self::for_session(app, id, activity)
    }

    pub(crate) fn animated(self) -> bool {
        matches!(self, Self::Running | Self::Background | Self::Compacting)
    }
}

/// Four squares in a card's top right corner, in place of its age, while the conversation is
/// not idle. Waiting on you they sit still on a yellow diamond; finished and not yet opened,
/// on a white one. At work they move, each kind its own way: the
/// ink orbit while a reply runs, a red chase round the diamond for background work, a green
/// draw-in and out while it compacts. All ride the shared live squares (`tools::Spinner`).
pub(crate) fn status_mark(app: &App, status: Status) -> El {
    let (p, s) = (app.pal, app.ty.scale());
    let (size, dot) = (11.0 * s, 2.5 * s);
    let centre = (size - dot) / 2.0;
    let mut mark = el().w(size).h(size);
    let still = |mut mark: El, color: Color| {
        for [x, y] in super::tools::diamond(3.5 * s) { mark = mark.child(el().w(dot).h(dot).radius(0.5 * s).fill(color).absolute(centre + x, centre + y)); }
        mark
    };
    let live = |mut mark: El, color: u32, squares: &mut dyn Iterator<Item = (&rune::Live<[f32; 2]>, f32)>| {
        for (square, alpha) in squares { mark = mark.child(el().w(dot).h(dot).radius(0.5 * s).fill(rgb(color).alpha(alpha)).absolute(centre, centre).live_offset(square)); }
        mark
    };
    mark = match status {
        Status::Idle => mark,
        Status::NeedsYou => still(mark, rgb(p.yellow)),
        Status::Finished => still(mark, rgb(p.fg)),
        Status::Running => live(mark, p.fg, &mut app.tools.spinner.squares()),
        Status::Background => live(mark, p.red, &mut app.tools.spinner.chase()),
        Status::Compacting => live(mark, p.green, &mut app.tools.spinner.squeeze()),
    };
    mark
}

/// The four-square orbit a running conversation turns (`draw_status_spinner`): the same live
/// squares the tool cards ride (`tools::Spinner`), so every loader is in step and none commits.
pub(crate) fn loader(app: &App, color: u32) -> El {
    let s = app.ty.scale();
    let mut spinner = el().w(10.0 * s).h(10.0 * s);
    for (square, alpha) in app.tools.spinner.squares() {
        spinner = spinner.child(el().w(2.0 * s).h(2.0 * s).fill(rgb(color).alpha(alpha)).absolute(4.0 * s, 4.0 * s).live_offset(square));
    }
    spinner
}

impl App {
    /// Open a sub-agent in its conversation's own tab, in place of the conversation: the tab
    /// that shows the family, else a new one. The sub-agent already showing goes back to the
    /// conversation (`openThread` on the viewed child).
    pub fn open_child(&mut self, root: &str, child: &str) {
        crate::shells::chat_first::select_chat_from_history(self);
        let family = |kind: &TabKind| matches!(kind, TabKind::Agent { session: Some(id) } if self.families.root_of(id) == root || id == root);
        let tab = self.tabs.iter().find(|t| family(&t.kind)).map(|t| t.id);
        match tab {
            Some(id) => self.select_tab(id),
            None => self.open_conversation(root),
        }
        let viewing = matches!(&self.tabs[self.active].kind, TabKind::Agent { session: Some(id) } if id == child);
        self.view_session(if viewing { root } else { child });
        self.focus = crate::app::Focus::Content;
    }
}
