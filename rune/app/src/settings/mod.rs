//! The Settings page (`reference/27-settings.png`; `shared/src/panels/settings_page`): rows built
//! from the daemon's config schema and values, grouped into the original categories, searchable,
//! edited in place and written back with `SetSetting`.

pub mod keybinds;
pub mod rebind;
pub mod view;
pub(crate) mod system_theme;
mod fonts;

pub(crate) use view::{mobile_back, mobile_view};
pub(crate) mod mobile_backgrounds;
pub(crate) mod phone_sender;

use crate::app::App;
use crate::daemon::Family;
use neoism_protocol::config::{ConfigCategory, ConfigConstraints, ConfigControl, ConfigDescriptor, ConfigOption, ConfigValueKind};
use rune::TextEdit;
use serde_json::{Value, json};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Category {
    General,
    Appearance,
    /// The theme gallery: not schema rows, a page of its own.
    Themes,
    /// The window wallpaper: gallery, opacity and fit.
    Backgrounds,
    Layout,
    /// The chat-first desktop's dedicated Vi page.
    Vi,
    Keybinds,
    Editor,
    /// Markdown and notes settings, kept apart from the code editor's.
    Markdown,
    Terminal,
    Agent,
    Presence,
    Ui,
    Platform,
    Developer,
}

impl Category {
    /// Sidebar order: the everyday pages, then the grouped ones (`group`).
    pub const ALL: [Category; 13] = [
        Category::General, Category::Appearance, Category::Themes, Category::Backgrounds, Category::Keybinds,
        Category::Editor, Category::Markdown, Category::Terminal,
        Category::Agent, Category::Presence,
        Category::Ui, Category::Platform, Category::Developer,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Category::General => "General",
            Category::Appearance => "Appearance",
            Category::Themes => "Themes",
            Category::Backgrounds => "Backgrounds",
            Category::Layout => "Layout",
            Category::Vi => "Vim & Cursor",
            Category::Keybinds => "Keybindings",
            Category::Editor => "Editor",
            Category::Markdown => "Markdown",
            Category::Terminal => "Terminal",
            Category::Agent => "Agent",
            Category::Presence => "Presence",
            Category::Ui => "Interface",
            Category::Platform => "Platform",
            Category::Developer => "Developer",
        }
    }

    /// The sidebar heading a page sits under; the first four have none.
    pub fn group(self) -> Option<&'static str> {
        match self {
            Category::General | Category::Appearance | Category::Themes | Category::Backgrounds | Category::Layout | Category::Keybinds => None,
            Category::Vi | Category::Editor | Category::Markdown | Category::Terminal => Some("Code"),
            Category::Agent | Category::Presence => Some("Agents"),
            Category::Ui | Category::Platform | Category::Developer => Some("System"),
        }
    }

    pub fn icon(self) -> &'static str {
        match self {
            Category::General => "\u{f08bb}",
            Category::Appearance => "\u{f0e0c}",
            Category::Themes => "\u{f00e3}",
            Category::Backgrounds => "\u{f0976}",
            Category::Layout => "\u{f05af}",
            Category::Vi => "\u{f0169}",
            Category::Keybinds => "\u{f097b}",
            Category::Editor => "\u{f0169}",
            Category::Markdown => "\u{f0354}",
            Category::Terminal => "\u{f018d}",
            Category::Agent => "\u{f167a}",
            Category::Presence => "\u{f000f}",
            Category::Ui => "\u{f0379}",
            Category::Platform => "\u{f0322}",
            Category::Developer => "\u{f0a30}",
        }
    }

    fn from_protocol(category: ConfigCategory) -> Category {
        match category {
            ConfigCategory::General => Category::General,
            ConfigCategory::Appearance => Category::Appearance,
            ConfigCategory::Editor => Category::Editor,
            ConfigCategory::Terminal => Category::Terminal,
            ConfigCategory::Ui => Category::Ui,
            ConfigCategory::Presence => Category::Presence,
            ConfigCategory::Keybinds => Category::Keybinds,
            ConfigCategory::Agent => Category::Agent,
            ConfigCategory::Platform => Category::Platform,
            ConfigCategory::Renderer | ConfigCategory::Developer => Category::Developer,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Control {
    Toggle,
    Select,
    Text,
    Keybinding,
    /// A button that opens another surface instead of editing inline.
    Action { action: &'static str, button: &'static str },
}

#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    pub category: Category,
    pub path: String,
    pub label: String,
    pub description: String,
    pub kind: ConfigValueKind,
    pub default: Value,
    pub options: Vec<ConfigOption>,
    pub constraints: ConfigConstraints,
    pub extensible: bool,
    pub control: Control,
}

impl Row {
    fn from_descriptor(d: ConfigDescriptor) -> Row {
        let mut suggestions = d.static_suggestions;
        suggestions.extend(d.runtime_suggestions);
        suggestions.sort_by_key(|s| s.to_lowercase());
        suggestions.dedup();
        let mut options = d.options;
        for suggestion in &suggestions {
            let value = option_value(suggestion, d.value_kind);
            if !options.iter().any(|o| o.value == value) {
                options.push(ConfigOption { value, label: None, description: None });
            }
        }
        let control = match d.path.as_str() {
            "ui.window.background-image" => Control::Action { action: "backgrounds:pick", button: "Choose\u{2026}" },
            "agent.model" => Control::Action { action: "open-model", button: "Choose\u{2026}" },
            _ => match d.control {
                ConfigControl::Toggle => Control::Toggle,
                ConfigControl::Select | ConfigControl::FontFamily => Control::Select,
                ConfigControl::Keybinding => Control::Keybinding,
                ConfigControl::Number if !options.is_empty() => Control::Select,
                ConfigControl::Text | ConfigControl::Number | ConfigControl::Color | ConfigControl::StringList | ConfigControl::Object => Control::Text,
            },
        };
        Row {
            category: if d.path.starts_with("editor.markdown") { Category::Markdown }
                // Vim mode shapes the whole app's keys, so it sits with the everyday switches.
                else if d.path == "editor.vim-mode" { Category::General }
                else { Category::from_protocol(d.category) }, path: d.path, label: d.label, description: d.description,
            kind: d.value_kind, default: d.default, options, constraints: d.constraints, extensible: d.extensible, control,
        }
    }

    /// The description plus the allowed range and unit (`min-max unit`).
    pub fn detail(&self) -> String {
        let mut detail = self.description.clone();
        let range = match (self.constraints.min, self.constraints.max) {
            (Some(min), Some(max)) => format!("{min}-{max}"),
            (Some(min), None) => format!(">= {min}"),
            (None, Some(max)) => format!("<= {max}"),
            (None, None) => return detail,
        };
        if !detail.is_empty() { detail.push_str("  |  "); }
        detail.push_str(&range);
        if let Some(unit) = &self.constraints.unit { detail.push(' '); detail.push_str(unit); }
        detail
    }
}

/// Text typed into a field, as the setting's JSON kind (`parse_edited_value`).
pub fn parse_value(text: &str, kind: ConfigValueKind) -> Option<Value> {
    match kind {
        ConfigValueKind::String => Some(Value::String(text.to_owned())),
        ConfigValueKind::Integer => text.trim().parse::<i64>().ok().map(Value::from),
        ConfigValueKind::Number => text.trim().parse::<f64>().ok().and_then(serde_json::Number::from_f64).map(Value::Number),
        ConfigValueKind::Boolean => text.trim().parse::<bool>().ok().map(Value::Bool),
        ConfigValueKind::Array | ConfigValueKind::Object => serde_json::from_str(text).ok(),
    }
}

fn option_value(text: &str, kind: ConfigValueKind) -> Value {
    parse_value(text, kind).unwrap_or_else(|| Value::String(text.to_owned()))
}

/// The focused agent view is the app's own setting: no daemon schema lists it.
fn with_focused_view(mut descriptors: Vec<ConfigDescriptor>) -> Vec<ConfigDescriptor> {
    if !descriptors.iter().any(|d| d.path == "appearance.agent-turn-at-top") {
        descriptors.push(ConfigDescriptor {
            path: "appearance.agent-turn-at-top".into(),
            label: "Send to top".into(),
            description: "Slide a sent message to the top of the view and let the reply fill in under it, instead of following the reply from the bottom.".into(),
            value_kind: ConfigValueKind::Boolean, default: json!(false),
            static_suggestions: Vec::new(), runtime_suggestions: Vec::new(), options: Vec::new(),
            provider: None, constraints: ConfigConstraints::default(), accepted_kinds: Vec::new(),
            extensible: false, category: ConfigCategory::Agent, control: ConfigControl::Toggle,
            settings_visible: true,
        });
    }
    if !descriptors.iter().any(|d| d.path == "appearance.agent-focused-view") {
        descriptors.push(ConfigDescriptor {
            path: "appearance.agent-focused-view".into(),
            label: "Focused agent view".into(),
            description: "Show each turn as your message, one work row and the reply. Tool calls, thinking and the agent's notes fold under the work row; press it to open them. Off shows every call as it happens.".into(),
            value_kind: ConfigValueKind::Boolean, default: json!(true),
            static_suggestions: Vec::new(), runtime_suggestions: Vec::new(), options: Vec::new(),
            provider: None, constraints: ConfigConstraints::default(), accepted_kinds: Vec::new(),
            extensible: false, category: ConfigCategory::Agent, control: ConfigControl::Toggle,
            settings_visible: true,
        });
    }
    descriptors
}

impl App {
    /// Fold or unfold every conversation's turns: their row lists are computed again.
    pub(crate) fn set_focused_view(&mut self, focused: bool) {
        self.focused_view = focused;
        for session in self.sessions.values_mut() { session.structure += 1; session.forget_rows(); }
    }
}

/// Installed daemons may predate the liquid-glass cursor.
fn with_liquid_glass_cursor_fallback(mut descriptors: Vec<ConfigDescriptor>) -> Vec<ConfigDescriptor> {
    let default = json!(crate::config::DEFAULT_LIQUID_GLASS_CURSOR);
    let description = "Use Liquid Glass for the keyboard cursor and round chat header buttons on supported Macs running macOS 26 or later. Other platforms keep their standard appearance.";
    if let Some(d) = descriptors.iter_mut().find(|d| d.path == "appearance.effects.liquid-glass-cursor") {
        d.default = default;
        d.description = description.into();
    } else {
        descriptors.push(ConfigDescriptor {
            path: "appearance.effects.liquid-glass-cursor".into(),
            label: "Liquid glass cursor".into(),
            description: description.into(),
            value_kind: ConfigValueKind::Boolean,
            default,
            static_suggestions: Vec::new(), runtime_suggestions: Vec::new(), options: Vec::new(),
            provider: None, constraints: ConfigConstraints::default(), accepted_kinds: Vec::new(),
            extensible: false, category: ConfigCategory::Appearance, control: ConfigControl::Toggle,
            settings_visible: true,
        });
    }
    descriptors
}

fn with_liquid_glass_selection_fallback(mut descriptors: Vec<ConfigDescriptor>) -> Vec<ConfigDescriptor> {
    if !descriptors.iter().any(|d| d.path == "appearance.effects.liquid-glass-selection") {
        descriptors.push(ConfigDescriptor {
            path: "appearance.effects.liquid-glass-selection".into(),
            label: "Liquid glass selection".into(),
            description: "A sliding glass pill behind the active rail panel. Independent of the keyboard cursor; accessibility and unsupported renderers use a solid indicator.".into(),
            value_kind: ConfigValueKind::Boolean, default: json!(false),
            static_suggestions: Vec::new(), runtime_suggestions: Vec::new(), options: Vec::new(),
            provider: None, constraints: ConfigConstraints::default(), accepted_kinds: Vec::new(),
            extensible: false, category: ConfigCategory::Appearance, control: ConfigControl::Toggle,
            settings_visible: true,
        });
    }
    descriptors
}

fn with_markdown_spellcheck(mut descriptors: Vec<ConfigDescriptor>) -> Vec<ConfigDescriptor> {
    if let Some(d) = descriptors.iter_mut().find(|d| d.path == "editor.markdown.spellcheck") {
        d.default = json!(false);
    } else {
        descriptors.push(ConfigDescriptor {
            path: "editor.markdown.spellcheck".into(), label: "Markdown spell check".into(),
            description: "Opt in to spelling underlines and correction menus in Markdown. Uses the native spelling checker on macOS.".into(),
            value_kind: ConfigValueKind::Boolean, default: json!(false),
            static_suggestions: Vec::new(), runtime_suggestions: Vec::new(), options: Vec::new(),
            provider: None, constraints: ConfigConstraints::default(), accepted_kinds: Vec::new(),
            extensible: false, category: ConfigCategory::Editor, control: ConfigControl::Toggle, settings_visible: true,
        });
    }
    descriptors
}

/// Installed daemons may predate this decoration or its current default.
fn with_wordmark_fire_fallback(mut descriptors: Vec<ConfigDescriptor>) -> Vec<ConfigDescriptor> {
    if let Some(d) = descriptors.iter_mut().find(|d| d.path == "appearance.wordmark-fire") {
        d.default = json!(true);
    } else {
        descriptors.push(ConfigDescriptor {
            path: "appearance.wordmark-fire".into(),
            label: "Wordmark flames".into(),
            description: "Show persistent pixel fire on NEOISM logos in Home and Agent tabs without changing click effects.".into(),
            value_kind: ConfigValueKind::Boolean,
            default: json!(true),
            static_suggestions: Vec::new(), runtime_suggestions: Vec::new(), options: Vec::new(),
            provider: None, constraints: ConfigConstraints::default(), accepted_kinds: Vec::new(),
            extensible: false, category: ConfigCategory::Appearance, control: ConfigControl::Toggle,
            settings_visible: true,
        });
    }
    descriptors
}

/// How a value shows in a field or dropdown.
pub fn display(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        other => other.to_string(),
    }
}

pub fn option_label(option: &ConfigOption) -> String {
    option.label.clone().unwrap_or_else(|| display(&option.value))
}

/// Settings this app has no use for yet: Mash Up Packs are not shipped, and terminals take
/// their colours from the app theme rather than a palette of their own.
const HIDDEN: &[&str] = &["appearance.mashup-pack", "appearance.palette"];

/// The open page's state.
pub struct Settings {
    pub(crate) phone_sender: Option<phone_sender::Draft>,
    pub rows: Vec<Row>,
    pub values: Value,
    pub category: Category,
    pub search: TextEdit,
    pub category_search: TextEdit,
    /// The keyboard row among the visible ones.
    pub focused: usize,
    /// The row whose dropdown is open, and its highlighted option.
    pub dropdown: Option<(usize, usize)>,
    pub(crate) chrome_dropdown: Option<LayoutDropdown>,
    /// The row being edited as text.
    pub editing: Option<(usize, TextEdit)>,
    pub loading: bool,
    pub rebinding: Option<usize>,
    pub binding_error: Option<String>,
    /// The page's scroll (offset, max, viewport), and a keyboard move to reveal.
    pub scroll: std::rc::Rc<std::cell::Cell<(f32, f32, f32)>>,
    pub reveal: bool,
    /// The theme card under the pointer: the gallery's large preview shows it.
    pub theme_hover: Option<&'static str>,
    pub theme_search: TextEdit,
    /// The Backgrounds gallery: the catalog (read when the page opens), the card under the
    /// pointer and the choice just made (shown before the daemon's config comes back).
    pub backgrounds: Vec<crate::palette::backgrounds::Background>,
    pub background_hover: Option<usize>,
    pub background_choice: Option<crate::palette::backgrounds::Choice>,
    /// Keep daemon snapshots from replacing the image object during a slider drag.
    background_dragging: bool,
}

impl Default for Settings {
    fn default() -> Settings {
        let mut search = TextEdit::new("");
        search.focused = true;
        Settings { phone_sender: None, rows: Vec::new(), values: Value::Null, category: Category::General, search, category_search: TextEdit::new(""), focused: 0, dropdown: None, chrome_dropdown: None, editing: None, loading: true, rebinding: None, binding_error: None, scroll: Default::default(), reveal: false, theme_hover: None, theme_search: TextEdit::new(""), backgrounds: Vec::new(), background_hover: None, background_choice: None, background_dragging: false }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum LayoutDropdown { Header, ChatWidth, InputBar, NeoPlacement }

impl Settings {
    /// Visible schema rows: settings-visible, no wildcard paths, ordered by category then label.
    pub fn set_descriptors(&mut self, descriptors: Vec<ConfigDescriptor>) {
        self.rows = fonts::descriptors(descriptors).into_iter()
            .filter(|d| d.settings_visible && !d.path.split('.').any(|seg| seg == "*") && !HIDDEN.contains(&d.path.as_str()))
            .map(Row::from_descriptor)
            .collect();
        let rank = |c: Category| Category::ALL.iter().position(|x| *x == c);
        self.rows.sort_by(|a, b| rank(a.category).cmp(&rank(b.category))
            .then_with(|| a.label.to_lowercase().cmp(&b.label.to_lowercase()))
            .then_with(|| a.path.cmp(&b.path)));
        self.loading = false;
        if !self.categories().contains(&self.category) { self.category = Category::General; }
    }

    /// The sidebar: every category, Platform only when some row lives there.
    pub fn categories(&self) -> Vec<Category> {
        Category::ALL.into_iter().filter(|c| *c != Category::Platform || self.rows.iter().any(|r| r.category == *c)).collect()
    }

    pub fn searching(&self) -> bool { !self.search.text.trim().is_empty() }

    /// Row indices shown now: the category's rows, or every match while searching.
    pub fn visible(&self) -> Vec<usize> {
        let query = self.search.text.trim().to_lowercase();
        self.rows.iter().enumerate().filter(|(_, r)| {
            let matches = query.is_empty() || r.label.to_lowercase().contains(&query) || r.path.to_lowercase().contains(&query) || r.description.to_lowercase().contains(&query);
            // The theme and the wallpaper have gallery pages of their own; search still finds them.
            let paged = r.path == "appearance.theme" || r.path.starts_with("ui.window.background-image");
            matches && (!query.is_empty() || (r.category == self.category && !paged))
        }).map(|(i, _)| i).collect()
    }

    /// The heading a row sits under inside its page: fonts together, then the setting's own
    /// family (`appearance.effects.*` is Effects, `ui.window.*` Window); none for the rest.
    pub fn section(row: &Row) -> String {
        if row.path == "editor.vim-mode" { return "Vi".into(); }
        let segments: Vec<&str> = row.path.split('.').collect();
        let title = |segment: &str| {
            let words = segment.replace('-', " ");
            let mut chars = words.chars();
            chars.next().map(|c| c.to_uppercase().collect::<String>() + chars.as_str()).unwrap_or_default()
        };
        if row.path.contains("font") { return "Fonts".into(); }
        if row.path.starts_with("agent.model") || row.path.starts_with("agent.smallModel") || row.path.starts_with("agent.default") || row.path.starts_with("agent.reasoning") || row.path.starts_with("agent.textVerbosity") { return "Models".into(); }
        if row.path.starts_with("editor.git") { return "Git".into(); }
        if row.path.contains("panel") || row.path.contains("sidebar") || row.path.contains("tray") { return "Panels".into(); }
        if segments.len() >= 3 { return title(segments[1]); }
        // A row filed under another family's page (terminal switches on General) says whose it is.
        let home = match row.category {
            Category::General => "ui", Category::Appearance => "appearance", Category::Editor | Category::Markdown => "editor",
            Category::Terminal => "terminal", Category::Agent => "agent", Category::Presence => "presence", Category::Ui => "ui",
            Category::Developer => "developer", _ => segments[0],
        };
        if segments[0] != home { title(segments[0]) } else { String::new() }
    }

    /// The configured wallpaper as the gallery's choice.
    pub fn background(&self) -> crate::palette::backgrounds::Choice {
        use crate::palette::backgrounds::Choice;
        if let Some(choice) = &self.background_choice { return choice.clone(); }
        let window = &self.values["ui"]["window"];
        if window["background-image-disabled"].as_bool() == Some(true) { return Choice::None; }
        match window["background-image"]["path"].as_str().filter(|p| !p.trim().is_empty()) {
            Some(path) => {
                let wanted = std::path::Path::new(path).file_name().map(|n| n.to_owned());
                self.backgrounds.iter().find_map(|b| match &b.choice {
                    Choice::Image(image) if image == std::path::Path::new(path) || (image.file_name().map(|n| n.to_owned()) == wanted && wanted.is_some()) => Some(b.choice.clone()),
                    _ => None,
                }).unwrap_or(Choice::Image(path.into()))
            }
            None => Choice::Inherit,
        }
    }

    pub fn value(&self, path: &str) -> Option<&Value> {
        path.split('.').try_fold(&self.values, |v, seg| v.get(seg))
    }

    pub fn bool_at(&self, row: &Row) -> bool {
        self.value(&row.path).and_then(Value::as_bool).unwrap_or_else(|| row.default.as_bool().unwrap_or(false))
    }

    pub fn string_at(&self, row: &Row) -> String {
        if row.path == "appearance.theme" {
            return crate::palette::theme_display_name(crate::config::theme_id(&self.values));
        }
        self.value(&row.path).map(display).unwrap_or_else(|| if row.default.is_null() { String::new() } else { display(&row.default) })
    }

    /// Dropdown choices: the row's options (and every theme for `appearance.theme`), sorted.
    pub fn options(&self, row: &Row) -> Vec<(String, Value)> {
        let mut options: Vec<(String, Value)> = row.options.iter().map(|o| (option_label(o), o.value.clone())).collect();
        if row.path == "appearance.theme" {
            for (label, value) in &mut options {
                if value.as_str() == Some("pastel_dark") { *value = json!("neoism_dark"); }
                if let Some(name) = value.as_str() { *label = crate::palette::theme_display_name(name); }
            }
            for palette in crate::ui::theme::PALETTES {
                if !options.iter().any(|(_, v)| v.as_str() == Some(palette.name)) {
                    options.push((crate::palette::theme_display_name(palette.name), json!(palette.name)));
                }
            }
        }
        options.sort_by_key(|(label, _)| label.to_lowercase());
        options.dedup_by(|a, b| a.0 == b.0);
        if row.path == "appearance.theme" {
            options.retain(|(_, v)| v != system_theme::SYSTEM);
            options.insert(0, ("System".into(), json!(system_theme::SYSTEM)));
        }
        options
    }

    /// Mirror a write locally so the page shows it before the daemon confirms.
    pub fn set_local(&mut self, path: &str, value: Value) {
        set_value(&mut self.values, path, value);
    }

    /// The live combo for a keybind row: config override, else this platform's default.
    pub fn keybind(&self, def: &keybinds::KeybindDef) -> String {
        if !def.literal.is_empty() { return def.literal.to_owned(); }
        if !def.action.is_empty() {
            let overridden = self.value("keybinds.keys").and_then(Value::as_array).and_then(|keys| keys.iter()
                .find(|k| k["action"].as_str() == Some(def.action))
                .map(|k| (k["with"].as_str().unwrap_or_default().to_owned(), k["key"].as_str().unwrap_or_default().to_owned())));
            if let Some((with, key)) = overridden { return keybinds::format_combo(&with, &key); }
        }
        let (mods, key) = if cfg!(target_os = "macos") { (def.mac_mods, def.mac_key) } else { (def.other_mods, def.other_key) };
        if mods.is_empty() && key.is_empty() { "Not bound".into() } else { keybinds::format_combo(mods, key) }
    }
}

fn set_value(root: &mut Value, path: &str, value: Value) {
    if !root.is_object() { *root = json!({}); }
    let mut segments = path.split('.').peekable();
    let mut node = root;
    while let Some(seg) = segments.next() {
        if segments.peek().is_none() { node[seg] = value; return; }
        if !node[seg].is_object() { node[seg] = json!({}); }
        node = &mut node[seg];
    }
}

impl App {
    /// The mobile-shaped desktop preview is a second view of desktop preferences, not an iOS client.
    pub(crate) fn uses_shared_desktop_settings(&self) -> bool { !cfg!(target_os = "ios") }

    /// Change the rendered theme without writing it (config replies must never write it back).
    pub(crate) fn show_theme(&mut self, name: &str) -> bool {
        let pal = crate::ui::theme::palette(name);
        if self.pal.name == pal.name { return false; }
        self.pal = pal;
        let colors = self.terminal_colors();
        for term in self.terminals.values_mut() { term.set_colors(&colors); }
        if let Some(images) = &self.images { self.wordmark.load(images, crate::wordmark::tint_for(pal)); }
        true
    }

    /// The active chat socket may belong to a different machine (or be chat-only).
    fn desktop_config_available(&mut self) -> bool {
        if !self.server.remote() && self.daemon.is_some() { return true; }
        self.modal = Some(crate::ui::modal::Modal::notice("Local settings unavailable", "Connect to the local daemon to save shared desktop preferences."));
        false
    }

    /// Config has no push subscription. Fetch on the daemon thread at most once a second,
    /// including while Settings is closed; never read or parse the file on a frame.
    pub(crate) fn poll_config_reload(&mut self, tx: &mut rune::Tx) {
        // The paired chat socket has no Config service. Don't keep waking an idle
        // phone to request desktop preferences the host will reject.
        if self.daemon.is_none() || (self.server.remote()
            && (self.uses_shared_desktop_settings() || self.paired_chat_device())) { return; }
        let interval = std::time::Duration::from_secs(1);
        let now = std::time::Instant::now();
        let elapsed = self.config_poll_at.map(|at| now.duration_since(at));
        if elapsed.is_none_or(|elapsed| elapsed >= interval) {
            if let Some(daemon) = &self.daemon {
                daemon.send(Family::Config, json!("GetConfig"));
            }
            self.config_poll_at = Some(now);
            tx.wake_after(interval);
        } else if let Some(elapsed) = elapsed {
            tx.wake_after(interval.saturating_sub(elapsed));
        }
    }

    /// Open the page and ask the daemon for values and schema.
    pub fn open_settings(&mut self) {
        self.menu = None;
        self.picker = None;
        let mut settings = Settings::default();
        if !self.uses_shared_desktop_settings() {
            settings.phone_sender = Some(phone_sender::Draft::new(self));
            settings.category = Category::General;
            settings.loading = false;
            settings.values = self.mobile_backgrounds.config.clone();
            settings.backgrounds = mobile_backgrounds::catalog();
            self.settings = Some(settings);
            return;
        }
        {
            settings.values = crate::config::read();
            let path = settings.values["ui"]["window"]["background-image"]["path"].as_str();
            settings.backgrounds = crate::palette::backgrounds::catalog(&crate::config::dir(), path);
            // The compact preview only uses the local galleries, which need no schema to render.
            settings.loading = false;
        }
        let chat_only = self.paired_chat_device();
        if chat_only { settings.loading = false; }
        self.settings = Some(settings);
        if let Some(daemon) = &self.daemon {
            if !chat_only && !(self.uses_shared_desktop_settings() && self.server.remote()) {
                daemon.send(Family::Config, json!("GetConfig"));
            }
        }
    }

    /// The header's document button: close the page and edit `config.json` in an editor tab,
    /// as the original does through the daemon's config document (saved with its revision).
    pub fn open_config_document(&mut self) {
        self.settings = None;
        self.open_config_editor();
    }

    pub(crate) fn apply_config_reply(&mut self, request_id: u64, message: &Value) -> bool {
        self.apply_config_document_reply(request_id, message);
        if let Some(config) = message.get("Config") {
            let mut value = config["value"].clone();
            if !value.is_object() { return false; }
            let shared = self.uses_shared_desktop_settings();
            let remote = self.server.remote();
            if shared && remote { return false; }
            if let Some(size) = self.desktop_zoom { set_value(&mut value, "appearance.fonts.size", json!(size)); }
            let dragging = self.settings.as_ref().filter(|settings| settings.background_dragging);
            if let Some(source) = dragging.map(|s| &s.values)
                .or_else(|| (!shared && self.settings.is_some()).then_some(&self.mobile_backgrounds.config)) {
                set_value(&mut value, "ui.window.background-image", source["ui"]["window"]["background-image"].clone());
                set_value(&mut value, "ui.window.background-image-disabled", source["ui"]["window"]["background-image-disabled"].clone());
            }
            // The cursor renders on this machine, not the server hosting the workspace.
            if remote {
                set_value(&mut value, "appearance.effects.liquid-glass-cursor", json!(self.cursor.liquid_glass));
                if shared { set_value(&mut value, "appearance.theme", json!(self.theme_selection())); }
            }
            let mut changed = false;
            if shared { changed |= self.set_editor_vi(crate::config::vim_mode(&value)); }
            if shared && !remote {
                changed |= self.update_default_model(value["agent"]["model"].as_str());
                changed |= self.select_theme(crate::config::theme_id(&value));
                let (size, weight) = crate::config::font_metrics(&value);
                changed |= (self.ty.size, self.ty.weight) != (size, weight);
                (self.ty.size, self.ty.weight) = (size, weight);
                let wallpaper = crate::ui::wallpaper::Wallpaper::from_config(&value);
                changed |= self.wallpaper != wallpaper;
                self.wallpaper = wallpaper;
            }
            changed |= self.turn_at_top != crate::config::turn_at_top(&value);
            self.turn_at_top = crate::config::turn_at_top(&value);
            let focused = crate::config::focused_view(&value);
            if self.focused_view != focused { self.set_focused_view(focused); changed = true; }
            changed |= self.wordmark.fire_enabled != crate::config::wordmark_fire(&value)
                || self.cursor.liquid_glass != crate::config::liquid_glass_cursor(&value)
                || self.liquid_glass_selection != crate::config::liquid_glass_selection(&value)
                || self.markdown_spellcheck != crate::config::markdown_spellcheck(&value)
                || self.keybindings != value["keybinds"]["keys"]
                || self.settings.as_ref().is_some_and(|settings| settings.values != value);
            self.keybindings = value["keybinds"]["keys"].clone();
            self.wordmark.fire_enabled = crate::config::wordmark_fire(&value);
            self.cursor.liquid_glass = crate::config::liquid_glass_cursor(&value);
            self.liquid_glass_selection = crate::config::liquid_glass_selection(&value);
            self.set_markdown_spellcheck(crate::config::markdown_spellcheck(&value));
            let fonts = crate::ui::fonts::configured(&value);
            changed |= self.font_families != fonts;
            self.set_font_families(fonts);
            if let Some(settings) = &mut self.settings { settings.values = value; }
            return changed;
        }
        let Some(settings) = &mut self.settings else { return true };
        if let Some(schema) = message.get("ConfigSchema") {
            if let Ok(descriptors) = serde_json::from_value(schema["descriptors"].clone()) { settings.set_descriptors(with_focused_view(with_markdown_spellcheck(with_liquid_glass_selection_fallback(with_liquid_glass_cursor_fallback(with_wordmark_fire_fallback(descriptors)))))); }
        }
        true
    }

    /// Write one setting, mirror it locally, and apply what the app shows live.
    pub fn write_setting(&mut self, path: &str, value: Value) {
        if path == "appearance.fonts.size" {
            if let Some(size) = value.as_f64() { self.set_font_size(size as f32); }
            return;
        }
        let shared = self.uses_shared_desktop_settings();
        if shared && !self.desktop_config_available() { return; }
        if shared && path == "appearance.theme" {
            let Some(name) = value.as_str() else { return };
            if self.server.remote() && !self.desktop_config_available() { return; }
            self.select_theme(name);
            let value = json!(self.theme_selection());
            if let Some(settings) = &mut self.settings { settings.set_local(path, value.clone()); }
            self.set_setting(path, value);
            return;
        }
        if path == "keybinds.keys" { self.keybindings = value.clone(); }
        if let Some(settings) = &mut self.settings { settings.set_local(path, value.clone()); }
        match path {
            "agent.model" => { self.update_default_model(value.as_str()); }
            "appearance.theme" => if let Some(name) = value.as_str() { self.apply_theme(name); return },
            "appearance.fonts.weight" => if let Some(weight) = value.as_f64() { self.ty.weight = (weight as f32).clamp(100.0, 900.0); },
            "appearance.chat-font-family" | "appearance.fonts.family" => {
                if let Some(name) = value.as_str().map(str::trim).filter(|name| !name.is_empty()) {
                    let mut families = self.font_families.clone();
                    if path == "appearance.chat-font-family" { families.0 = name.to_owned(); } else { families.1 = name.to_owned(); }
                    self.set_font_families(families);
                }
            }
            "appearance.wordmark-fire" => self.wordmark.fire_enabled = value.as_bool().unwrap_or(true),
            "appearance.agent-turn-at-top" => self.turn_at_top = value.as_bool().unwrap_or(false),
            "appearance.agent-focused-view" => self.set_focused_view(value.as_bool().unwrap_or(true)),
            "appearance.effects.liquid-glass-cursor" => self.cursor.liquid_glass = value.as_bool().unwrap_or(crate::config::DEFAULT_LIQUID_GLASS_CURSOR),
            "appearance.effects.liquid-glass-selection" => self.liquid_glass_selection = value.as_bool().unwrap_or(false),
            "editor.markdown.spellcheck" => self.set_markdown_spellcheck(value.as_bool().unwrap_or(false)),
            "editor.vim-mode" if shared => { self.set_editor_vi(value.as_bool().unwrap_or(true)); }
            "ui.window.background-image" | "ui.window.background-image-disabled" => {}
            _ => {}
        }
        if let Some(daemon) = &self.daemon {
            daemon.send(Family::Config, json!({"SetSetting": {"key": path, "value": value}}));
        }
        if path.starts_with("ui.window.background-image") { self.reload_wallpaper_from(self.settings.as_ref().map(|s| s.values.clone())); }
    }

    pub fn toggle_setting(&mut self, index: usize) {
        let Some(settings) = &self.settings else { return };
        let Some(row) = settings.rows.get(index).cloned() else { return };
        match &row.control {
            Control::Toggle => { let next = !settings.bool_at(&row); self.write_setting(&row.path, json!(next)); }
            Control::Select => {
                let current = settings.string_at(&row);
                let highlight = settings.options(&row).iter().position(|(label, _)| *label == current).unwrap_or(0);
                if let Some(s) = &mut self.settings { s.dropdown = if s.dropdown.is_some_and(|(r, _)| r == index) { None } else { Some((index, highlight)) }; }
            }
            Control::Text => {
                let mut edit = TextEdit::new(&settings.string_at(&row));
                edit.focused = true;
                if let Some(s) = &mut self.settings { s.editing = Some((index, edit)); }
            }
            Control::Action { action, .. } => match *action {
                "backgrounds:pick" => if let Some(s) = &mut self.settings { s.category = Category::Backgrounds; s.search.replace_text(""); s.focused = 0; },
                _ => {}
            },
            Control::Keybinding => {}
        }
    }

    /// The Backgrounds gallery: pick a picture, the pack's, or none.
    pub fn choose_background(&mut self, choice: crate::palette::backgrounds::Choice) {
        if !self.uses_shared_desktop_settings() { self.choose_mobile_background(choice); return; }
        if !self.desktop_config_available() { return; }
        let image = self.apply_background(&choice);
        if let Some(settings) = &mut self.settings {
            settings.set_local("ui.window.background-image", image);
            settings.set_local("ui.window.background-image-disabled", json!(choice == crate::palette::backgrounds::Choice::None));
        }
    }

    /// Change one field of the configured picture. The window shows it at
    /// once; `commit` writes it (a slider commits when it is let go).
    pub fn set_background_field(&mut self, field: &str, value: Value, commit: bool) {
        if !self.uses_shared_desktop_settings() { self.set_mobile_background_field(field, value, commit); return; }
        if !self.desktop_config_available() { return; }
        let Some(settings) = &mut self.settings else { return };
        let mut image = settings.values["ui"]["window"]["background-image"].clone();
        settings.background_dragging = !commit;
        if !image.is_object() || !image["path"].is_string() { return; }
        image[field] = value;
        settings.set_local("ui.window.background-image", image.clone());
        let disabled = settings.values["ui"]["window"]["background-image-disabled"].clone();
        self.wallpaper = crate::ui::wallpaper::Wallpaper::from_config(&json!({"ui": {"window": {"background-image-disabled": disabled, "background-image": image}}}));
        if commit { self.set_setting("ui.window.background-image", image); }
    }

    pub fn choose_option(&mut self, index: usize, option: usize) {
        let Some(settings) = &mut self.settings else { return };
        settings.dropdown = None;
        let Some(row) = settings.rows.get(index).cloned() else { return };
        let Some((_, value)) = settings.options(&row).into_iter().nth(option) else { return };
        self.write_setting(&row.path, value);
    }

    pub fn commit_setting_edit(&mut self) {
        let Some(settings) = &mut self.settings else { return };
        let Some((index, edit)) = settings.editing.take() else { return };
        let Some(row) = settings.rows.get(index).cloned() else { return };
        let text = edit.text.trim().to_owned();
        let value = if text.is_empty() && row.constraints.nullable { Some(Value::Null) } else { parse_value(&text, row.kind) };
        if let Some(value) = value { self.write_setting(&row.path, value); }
    }

    /// Keys while the page is open. Returns whether the page took the key.
    /// After a keyboard move, glide the page so the focused row's control is in view (a row's
    /// height of room above and below), on the shared scroll engine.
    pub fn settings_reveal(&mut self, tx: &mut rune::Tx) {
        let Some(settings) = self.settings.as_mut().filter(|s| s.reveal) else { return };
        settings.reveal = false;
        let target_key = if settings.category == Category::Themes && !settings.searching() {
            let Some(name) = settings.theme_hover else { return };
            format!("theme-card:{name}")
        } else {
            let Some(&index) = settings.visible().get(settings.focused) else { return };
            format!("settings-control:{index}")
        };
        let key = view::scroll_key(settings);
        let (Some(control), Some(page)) = (self.rects.get(&target_key).copied(), self.rects.get(&key).copied()) else { return };
        let (offset, max, _) = settings.scroll.get();
        let room = 60.0 * self.ty.scale();
        let top = control[1] - page[1];
        let bottom = top + control[3];
        let target = if top < room { offset + top - room } else if bottom > page[3] - room { offset + bottom - (page[3] - room) } else { return };
        let target = target.clamp(0.0, max.max(0.0));
        let mirror = settings.scroll.clone();
        let source: crate::ui::scroll::Source = std::rc::Rc::new(move || { let (o, m, _) = mirror.get(); (o, m) });
        self.scrollers.glide_to(&key, offset, target, page[3] * 1.25, source, tx);
    }

    pub fn settings_key(&mut self, event: &rune::KeyEvent) -> bool {
        use rune::Key;
        if self.theme_key(event) { return true; }
        let Some(settings) = &mut self.settings else { return false };
        if let Some((index, option)) = settings.dropdown {
            let count = settings.rows.get(index).map(|r| settings.options(r).len()).unwrap_or(0).max(1);
            match event.key {
                Key::Up => settings.dropdown = Some((index, (option + count - 1) % count)),
                Key::Down => settings.dropdown = Some((index, (option + 1) % count)),
                Key::Enter => self.choose_option(index, option),
                Key::Escape => settings.dropdown = None,
                _ => return false,
            }
            return true;
        }
        if settings.editing.is_some() {
            match event.key {
                Key::Enter => self.commit_setting_edit(),
                Key::Escape => settings.editing = None,
                _ => return false,
            }
            return true;
        }
        let visible = settings.visible();
        let categories = settings.categories();
        let at = categories.iter().position(|c| *c == settings.category).unwrap_or(0);
        match event.key {
            Key::Up => { settings.focused = settings.focused.saturating_sub(1); settings.reveal = true; }
            Key::Down => { settings.focused = (settings.focused + 1).min(visible.len().saturating_sub(1)); settings.reveal = true; }
            Key::Left if !settings.searching() => { settings.category = categories[(at + categories.len() - 1) % categories.len()]; settings.focused = 0; }
            Key::Right if !settings.searching() => { settings.category = categories[(at + 1) % categories.len()]; settings.focused = 0; }
            Key::Enter => if let Some(&index) = visible.get(settings.focused) { self.toggle_setting(index) },
            Key::Escape if settings.chrome_dropdown.is_some() => settings.chrome_dropdown = None,
            Key::Escape => if settings.searching() { settings.search.replace_text(""); settings.focused = 0; } else { self.settings = None },
            _ => return false,
        }
        true
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn desktop_zoom_survives_workspace_switch_and_config_refresh() {
        if cfg!(target_os = "ios") { return; }
        let mut app = crate::app::App::new_surface("/test".into());
        app.desktop_zoom = Some(32.0);
        app.ty.size = 32.0;
        app.new_workspace();
        app.open_tab(crate::tabs::TabKind::Agent { session: None });
        app.select_workspace(0);
        app.apply_config_reply(0, &serde_json::json!({"Config":{"value":{"appearance":{"fonts":{"size":12}}}}}));
        assert_eq!(app.ty.size, 32.0);
    }
    use super::*;

    // Desktop writes require a local Config connection, even for live previews.
    pub(super) fn connected_app() -> (App, impl Fn() -> Vec<(Family, Value)>) {
        let mut app = App::new();
        let (daemon, requests) = crate::daemon::Daemon::capture_requests();
        app.daemon = Some(daemon);
        (app, requests)
    }

    #[test]
    #[cfg(not(target_os = "ios"))]
    fn disconnected_desktop_rejects_live_setting_writes() {
        let mut app = App::new();
        app.daemon = None;
        app.set_markdown_spellcheck(false);
        app.write_setting("editor.markdown.spellcheck", json!(true));
        assert!(!app.markdown_spellcheck);
        assert!(app.modal.is_some());
    }

    #[test]
    fn liquid_glass_selection_schema_and_live_apply_are_independent() {
        let descriptors = with_liquid_glass_selection_fallback(Vec::new());
        assert_eq!(descriptors.len(), 1);
        assert_eq!(descriptors[0].default, json!(false));
        assert_eq!(with_liquid_glass_selection_fallback(descriptors.clone()), descriptors);
        let (mut app, _requests) = connected_app();
        app.cursor.liquid_glass = true;
        app.write_setting("appearance.effects.liquid-glass-selection", json!(true));
        assert!(app.liquid_glass_selection);
        assert!(app.cursor.liquid_glass);
        for enabled in [false, true] {
            app.apply_config_reply(0, &json!({"Config":{"value":{"appearance":{"effects":{"liquid-glass-selection":enabled}}}}}));
            assert_eq!(app.liquid_glass_selection, enabled);
        }
        app.apply_config_reply(0, &json!({"Config":{"value":{}}}));
        assert!(!app.liquid_glass_selection);
    }

    fn descriptor(path: &str, category: ConfigCategory, control: ConfigControl, kind: ConfigValueKind) -> ConfigDescriptor {
        serde_json::from_value(json!({
            "path": path, "label": path.rsplit('.').next().unwrap(), "description": "", "value_kind": kind,
            "default": null, "extensible": false, "category": category, "control": control,
        })).unwrap()
    }

    #[test]
    fn liquid_glass_cursor_fallback_uses_renderer_platform_and_does_not_duplicate_schema() {
        let fallback = with_liquid_glass_cursor_fallback(Vec::new());
        assert_eq!(fallback.len(), 1);
        let d = &fallback[0];
        assert_eq!(d.path, "appearance.effects.liquid-glass-cursor");
        assert_eq!(d.default, json!(cfg!(target_os = "macos")));
        assert_eq!(d.value_kind, ConfigValueKind::Boolean);
        assert_eq!(d.control, ConfigControl::Toggle);
        assert!(d.settings_visible);
        assert_eq!(with_liquid_glass_cursor_fallback(fallback.clone()), fallback);
        let mut old_schema = fallback.clone();
        old_schema[0].default = json!(!cfg!(target_os = "macos"));
        assert_eq!(with_liquid_glass_cursor_fallback(old_schema), fallback);
    }

    #[test]
    fn liquid_glass_cursor_toggle_and_reload_apply_without_settings_open() {
        let (mut app, _requests) = connected_app();
        app.settings = Some(Settings::default());
        app.apply_config_reply(0, &json!({"ConfigSchema": {"descriptors": []}}));
        let index = app.settings.as_ref().unwrap().rows.iter().position(|row| row.path == "appearance.effects.liquid-glass-cursor").unwrap();
        app.cursor.liquid_glass = false;
        app.settings.as_mut().unwrap().set_local("appearance.effects.liquid-glass-cursor", json!(false));
        app.toggle_setting(index);
        assert!(app.cursor.liquid_glass);
        assert_eq!(app.settings.as_ref().unwrap().value("appearance.effects.liquid-glass-cursor"), Some(&json!(true)));
        app.toggle_setting(index);
        assert!(!app.cursor.liquid_glass);
        app.settings = None;
        for enabled in [true, false, true] {
            app.apply_config_reply(0, &json!({"Config": {"value": {"appearance": {"effects": {"liquid-glass-cursor": enabled}}}}}));
            assert_eq!(app.cursor.liquid_glass, enabled);
        }
        app.apply_config_reply(0, &json!({"Config": {"value": {}}}));
        assert_eq!(app.cursor.liquid_glass, cfg!(target_os = "macos"), "removing the override restores the platform default");
    }

    #[test]
    #[cfg(not(target_os = "ios"))]
    fn desktop_presentation_reloads_without_an_open_settings_page() {
        let mut app = App::new();
        // Exercise the config fallback independently of this machine's saved zoom.
        app.desktop_zoom = None;
        app.pal = crate::ui::theme::palette("neoism_dark");
        let configured = json!({"Config": {"value": {
            "appearance": {"theme": "neoism_light", "fonts": {"size": 18, "weight": 550}},
            "ui": {"window": {"background-image": {"path": "/tmp/example.png", "opacity": 0.5}}}
        }}});
        assert!(app.apply_config_reply(0, &configured));
        assert_eq!(app.pal.name, "neoism_light");
        assert_eq!((app.ty.size, app.ty.weight), (18.0, 550.0));
        assert!(app.wallpaper.active());
        assert!(!app.apply_config_reply(0, &configured));
        assert!(app.apply_config_reply(0, &json!({"Config": {"value": {}}})));
        assert_eq!(app.pal.name, "neoism_dark");
        assert_eq!(app.ty.size, crate::config::DEFAULT_FONT_SIZE);
        assert!(!app.wallpaper.active());
    }

    #[test]
    fn vim_mode_row_is_grouped_under_general_vi() {
        let mut settings = Settings::default();
        settings.set_descriptors(vec![descriptor("editor.vim-mode", ConfigCategory::Editor, ConfigControl::Toggle, ConfigValueKind::Boolean)]);
        assert_eq!(settings.rows[0].category, Category::General);
        assert_eq!(Settings::section(&settings.rows[0]), "Vi");
    }

    #[test]
    fn vi_setting_applies_immediately_and_follows_config_reload() {
        let (mut app, _requests) = connected_app();
        app.set_editor_vi(true);
        app.write_setting("editor.vim-mode", json!(false));
        assert!(!app.set_editor_vi(false), "the write has already turned Vi off");
        assert!(app.apply_config_reply(0, &json!({"Config": {"value": {}}})));
        assert!(!app.set_editor_vi(true), "removing the override has already restored Vi");
        app.apply_config_reply(0, &json!({"Config": {"value": {"editor": {"vim-mode": false}}}}));
        assert!(!app.set_editor_vi(false), "reload preserved explicit false");
    }

    #[test]
    fn markdown_spelling_toggle_and_reload_use_the_opt_in_default() {
        let (mut app, _requests) = connected_app();
        app.set_markdown_spellcheck(false);
        app.settings = Some(Settings::default());
        app.apply_config_reply(0, &json!({"ConfigSchema":{"descriptors":[]}}));
        let index = app.settings.as_ref().unwrap().rows.iter().position(|row| row.path == "editor.markdown.spellcheck").unwrap();
        assert_eq!(app.settings.as_ref().unwrap().rows[index].default, json!(false));
        app.toggle_setting(index);
        assert!(app.markdown_spellcheck);
        app.toggle_setting(index);
        assert!(!app.markdown_spellcheck);
        app.settings = None;
        for enabled in [true, false, true] {
            assert!(app.apply_config_reply(0, &json!({"Config":{"value":{"editor":{"markdown":{"spellcheck":enabled}}}}})));
            assert_eq!(app.markdown_spellcheck, enabled);
        }
        app.apply_config_reply(0, &json!({"Config":{"value":{}}}));
        assert!(!app.markdown_spellcheck);
    }

    #[test]
    fn liquid_glass_cursor_survives_remote_server_and_system_config_reloads() {
        for system in [None, Some("ssh-system".to_owned())] {
            let mut app = App::new();
            // Remote replies must leave the local desktop snapshot untouched.
            app.settings = Some(Settings::default());
            app.apply_config_reply(0, &json!({"Config":{"value":{"appearance":{"effects":{"liquid-glass-cursor":true}}}}}));
            let local_settings = app.settings.take();
            let local = app.workspace_active;
            let mut link = crate::servers::flow::Link::default();
            link.current = Some(crate::servers::Selection { id: "remote".into(), system, ..Default::default() });
            app.open_workspace(crate::workspace::Opening { id: "remote-workspace".into(), title: "Remote".into(), cwd: "~".into(), target: None, link });
            app.settings = local_settings;
            for value in [json!({}), json!({"appearance":{"effects":{"liquid-glass-cursor":false}}})] {
                let reply = json!({"Config":{"value":value}});
                assert!(!app.apply_config_reply(0, &reply));
                assert!(app.cursor.liquid_glass);
                assert_eq!(app.settings.as_ref().unwrap().value("appearance.effects.liquid-glass-cursor"), Some(&json!(true)));
                assert!(!app.apply_inbound(crate::daemon::Inbound::Reply { family: "Config".into(), request_id: 0, message: reply }), "unchanged remote polling must not redraw");
            }
            app.cursor.liquid_glass = false;
            app.apply_config_reply(0, &json!({"Config":{"value":{"appearance":{"effects":{"liquid-glass-cursor":true}}}}}));
            assert!(!app.cursor.liquid_glass, "a remote server cannot opt the local renderer in either");
            app.select_workspace(local);
            app.apply_config_reply(0, &json!({"Config":{"value":{"appearance":{"effects":{"liquid-glass-cursor":true}}}}}));
            assert!(app.cursor.liquid_glass, "local configuration still controls the material");
        }
    }

    #[test]
    fn wordmark_fire_fallback_supports_old_schema_without_duplicating_new_schema() {
        let fallback = with_wordmark_fire_fallback(Vec::new());
        assert_eq!(fallback.len(), 1);
        let d = &fallback[0];
        assert_eq!(d.path, "appearance.wordmark-fire");
        assert_eq!(d.label, "Wordmark flames");
        assert_eq!(d.default, json!(true));
        assert_eq!(d.category, ConfigCategory::Appearance);
        assert_eq!(d.control, ConfigControl::Toggle);
        assert!(d.settings_visible);
        let mut canonical = fallback.clone();
        canonical[0].description = "daemon description".into();
        assert_eq!(with_wordmark_fire_fallback(canonical.clone()), canonical);
        let mut old_default = canonical.clone();
        old_default[0].default = json!(false);
        assert_eq!(with_wordmark_fire_fallback(old_default), canonical);
        let mut settings = Settings::default();
        settings.set_descriptors(fallback);
        assert_eq!(settings.rows[0].control, Control::Toggle);
        assert!(settings.bool_at(&settings.rows[0]));
    }

    #[test]
    fn wordmark_fire_toggle_and_reload_apply_without_settings_open() {
        let (mut app, _requests) = connected_app();
        app.settings = Some(Settings::default());
        app.apply_config_reply(0, &json!({"ConfigSchema": {"descriptors": []}}));
        app.wordmark.fire_enabled = true;
        let index = app.settings.as_ref().unwrap().rows.iter().position(|row| row.path == "appearance.wordmark-fire").unwrap();
        app.toggle_setting(index);
        assert!(!app.wordmark.fire_enabled);
        assert_eq!(app.settings.as_ref().unwrap().value("appearance.wordmark-fire"), Some(&json!(false)));
        app.toggle_setting(index);
        assert!(app.wordmark.fire_enabled);
        app.settings = None;
        for enabled in [true, false] {
            app.apply_config_reply(0, &json!({"Config": {"value": {"appearance": {"wordmark-fire": enabled}}}}));
            assert_eq!(app.wordmark.fire_enabled, enabled);
        }
        app.wordmark.fire_enabled = false;
        app.apply_config_reply(0, &json!({"Config": {"value": {}}}));
        assert!(app.wordmark.fire_enabled, "removing the override restores default on");
    }

    #[test]
    fn theme_settings_use_canonical_names_without_duplicate_legacy_default() {
        let mut s = Settings::default();
        let mut d = descriptor("appearance.theme", ConfigCategory::Appearance, ConfigControl::Select, ConfigValueKind::String);
        d.static_suggestions = vec!["pastel_dark".into(), "neoism_dark".into(), "one_light".into()];
        s.set_descriptors(vec![d]);
        s.set_local("appearance.theme", json!("pastel_dark"));
        let row = &s.rows[0];
        assert_eq!(s.string_at(row), "Neoism Dark");
        let options = s.options(row);
        assert_eq!(options[0], ("System".into(), json!("system")));
        assert_eq!(options.iter().filter(|(label, _)| label == "Neoism Dark").count(), 1);
        assert!(options.contains(&("Neoism Light".into(), json!("neoism_light"))));
        assert!(options.contains(&("One Light".into(), json!("one_light"))));
        assert!(options.contains(&("Pastel Dark".into(), json!("pastelDark"))));
        assert!(!options.iter().any(|(_, value)| value.as_str() == Some("pastel_dark")));
    }

    #[test]
    fn rows_sort_by_category_then_label_and_drop_wildcards() {
        let mut s = Settings::default();
        s.set_descriptors(vec![
            descriptor("editor.zeta", ConfigCategory::Editor, ConfigControl::Toggle, ConfigValueKind::Boolean),
            descriptor("general.alpha", ConfigCategory::General, ConfigControl::Toggle, ConfigValueKind::Boolean),
            descriptor("render.x", ConfigCategory::Renderer, ConfigControl::Text, ConfigValueKind::String),
            descriptor("mcp.*.url", ConfigCategory::Agent, ConfigControl::Text, ConfigValueKind::String),
        ]);
        let paths: Vec<&str> = s.rows.iter().map(|r| r.path.as_str()).collect();
        assert_eq!(paths, ["general.alpha", "editor.zeta", "render.x"]);
        assert_eq!(s.rows[2].category, Category::Developer, "renderer rows live under Developer");
        assert!(!s.categories().contains(&Category::Platform), "Platform hides without rows");
    }

    #[test]
    fn search_spans_categories() {
        let mut s = Settings::default();
        s.set_descriptors(vec![
            descriptor("general.copy", ConfigCategory::General, ConfigControl::Toggle, ConfigValueKind::Boolean),
            descriptor("editor.copy_on_select", ConfigCategory::Editor, ConfigControl::Toggle, ConfigValueKind::Boolean),
        ]);
        assert_eq!(s.visible(), vec![0]);
        s.search.replace_text("copy");
        assert_eq!(s.visible(), vec![0, 1]);
    }

    #[test]
    fn values_coerce_to_their_kind() {
        assert_eq!(parse_value(" 14 ", ConfigValueKind::Integer), Some(json!(14)));
        assert_eq!(parse_value("1.5", ConfigValueKind::Number), Some(json!(1.5)));
        assert_eq!(parse_value("nope", ConfigValueKind::Integer), None);
        assert_eq!(parse_value("[1,2]", ConfigValueKind::Array), Some(json!([1, 2])));
        let mut s = Settings::default();
        s.set_local("appearance.fonts.size", json!(16));
        assert_eq!(s.value("appearance.fonts.size"), Some(&json!(16)));
    }

    #[test]
    fn number_with_options_is_a_select() {
        let mut d = descriptor("ui.fps", ConfigCategory::Ui, ConfigControl::Number, ConfigValueKind::Integer);
        d.static_suggestions = vec!["60".into(), "120".into()];
        assert_eq!(Row::from_descriptor(d).control, Control::Select);
    }
}
