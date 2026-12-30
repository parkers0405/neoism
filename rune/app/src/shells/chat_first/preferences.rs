//! Saved chrome, theme, and zoom preferences for the chat-first shell.

use crate::app::App;

pub(crate) const DEFAULT_FONT_SIZE: f32 = if cfg!(target_os = "ios") { 17.0 } else { 16.0 };

#[derive(Clone, Copy, serde::Deserialize, serde::Serialize)]
#[serde(default)]
pub(crate) struct DesktopChrome {
    pub show_home: bool,
    pub show_fps: bool,
    pub content_tabs: bool,
    pub workspace_tabs: bool,
    pub status_bar: bool,
    pub show_automations: bool,
    pub show_skills: bool,
    pub hide_chat_title: bool,
    pub input_bar_style: InputBarStyle,
    pub neo_placement: NeoPlacement,
    #[serde(skip_serializing)]
    hide_composer_footer: bool,
    pub chat_width_percent: Option<u8>,
    pub header: HeaderStyle,
}

impl Default for DesktopChrome {
    fn default() -> Self {
        Self {
            show_home: false,
            show_fps: false,
            content_tabs: false,
            workspace_tabs: false,
            status_bar: false,
            show_automations: true,
            show_skills: true,
            hide_chat_title: false,
            input_bar_style: InputBarStyle::default(),
            neo_placement: NeoPlacement::default(),
            hide_composer_footer: false,
            chat_width_percent: Some(60),
            header: HeaderStyle::default(),
        }
    }
}

#[derive(Clone, Copy, Default, PartialEq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum HeaderStyle { #[default] Theme, Black, Wallpaper }

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, Default, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum NeoPlacement { Above, Below, #[default] Footer }

#[derive(Clone, Copy, Default, PartialEq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum InputBarStyle { #[default] SingleLine, Unified, Outlined, BelowInput, UnifiedSendBelow, OutlinedSendBelow }

pub(crate) fn header_palette(app: &App) -> &'static crate::ui::theme::Palette {
    if app.chat_chrome.header == HeaderStyle::Black { crate::ui::theme::palette("pastel_dark") } else { app.pal }
}

const FIELDS: &[(&str, &str)] = &[
    ("show_home", "ui.home"), ("show_fps", "developer.enable-fps-counter"),
    ("content_tabs", "ui.content-tabs"), ("workspace_tabs", "ui.workspace-tabs"),
    ("status_bar", "ui.status-bar"), ("show_automations", "ui.automations"),
    ("show_skills", "ui.skills"), ("hide_chat_title", "chat.show-title"),
    ("input_bar_style", "chat.input-bar"), ("neo_placement", "chat.neo-placement"),
    ("chat_width_percent", "chat.width"), ("header", "chat.header"),
];

use serde_json::{Value, json};

impl DesktopChrome {
    fn updates(self) -> Vec<(&'static str, Value)> {
        let values = json!(self);
        FIELDS.iter().map(|&(field, key)| {
            let value = if field == "hide_chat_title" { json!(!self.hide_chat_title) } else { values[field].clone() };
            (key, value)
        }).collect()
    }

    pub(super) fn load() -> Self {
        let root = crate::config::dir();
        if let Err(e) = migrate(&root) {
            eprintln!("Could not migrate preferences: {e}");
        }
        Self::from_config(&crate::config::read())
    }

    pub(crate) fn from_config(config: &Value) -> Self {
        let mut values = json!({});
        for &(field, key) in FIELDS {
            let (section, name) = key.split_once('.').unwrap();
            if let Some(v) = config[section].get(name) {
                values[field] = if field == "hide_chat_title" { json!(!v.as_bool().unwrap_or(true)) } else { v.clone() };
                if serde_json::from_value::<Self>(values.clone()).is_err() {
                    values.as_object_mut().unwrap().remove(field);
                }
            }
        }
        serde_json::from_value(values).unwrap_or_default()
    }

    pub(crate) fn save(self) {
        if let Err(error) = crate::config::update_at(&crate::config::dir(), &self.updates()) {
            eprintln!("could not save desktop layout: {error}");
        }
    }
}

#[test]
fn neo_placement_defaults_and_round_trips() {
    assert_eq!(DesktopChrome::default().neo_placement, NeoPlacement::Footer);
    let mut chrome: DesktopChrome = serde_json::from_str(r#"{"chat_width_percent":75}"#).unwrap();
    assert_eq!(chrome.neo_placement, NeoPlacement::Footer);
    for placement in [NeoPlacement::Above, NeoPlacement::Below, NeoPlacement::Footer] {
        chrome.neo_placement = placement;
        let saved = serde_json::to_vec(&chrome).unwrap();
        let restored: DesktopChrome = serde_json::from_slice(&saved).unwrap();
        assert_eq!(restored.neo_placement, placement);
        assert_eq!(restored.chat_width_percent, Some(75));
    }
}

fn migrate(root: &std::path::Path) -> std::io::Result<()> {
    use std::fs;
    let mut updates = Vec::new();
    let mut sources = Vec::new();
    let state = crate::config::state_for(root);
    let archive = state.join("migrations/preferences");
    let previous = state.join("legacy-preferences");
    if previous.is_dir() && !archive.exists() {
        fs::create_dir_all(state.join("migrations"))?;
        fs::rename(previous, &archive)?;
    }
    for name in ["chat-chrome.json", "desktop-zoom", "mobile-zoom", "mobile-theme"] {
        if archive.join(name).exists() { continue; }
        let nested = root.join("preferences").join(name);
        let path = if nested.is_file() { nested } else { root.join(name) };
        if !path.is_file() { continue; }
        let text = fs::read_to_string(&path)?;
        match name {
            "chat-chrome.json" => {
                let mut chrome: DesktopChrome = serde_json::from_str(&text)?;
                if chrome.hide_composer_footer { chrome.input_bar_style = InputBarStyle::SingleLine; }
                updates.extend(chrome.updates());
            }
            "mobile-theme" => updates.push(("mobile.theme", json!(text.trim()))),
            "mobile-zoom" | "desktop-zoom" => {
                let Some(size) = text.trim().parse::<f32>().ok().filter(|n| (8.0..=40.0).contains(n)) else { continue };
                let key = if name == "mobile-zoom" { "mobile.font-size" } else { "appearance.fonts.size" };
                updates.push((key, json!(size)));
            }
            _ => {}
        }
        sources.push((path, name));
    }
    let background = root.join("mobile-backgrounds/settings.json");
    if background.is_file() && !archive.join("mobile-background.json").exists() {
        let old: Value = serde_json::from_slice(&fs::read(&background)?)?;
        let window = &old["ui"]["window"];
        for (key, target) in [("background-image", "mobile.background-image"), ("background-image-disabled", "mobile.background-image-disabled")] {
            if let Some(value) = window.get(key) { updates.push((target, value.clone())); }
        }
        sources.push((background, "mobile-background.json"));
    }
    if sources.is_empty() { return Ok(()); }
    fs::create_dir_all(&archive)?;
    if !updates.is_empty() { crate::config::update_at(root, &updates)?; }
    for (path, name) in sources {
        let mut backup = tempfile::NamedTempFile::new_in(&archive)?;
        std::io::copy(&mut fs::File::open(&path)?, &mut backup)?;
        backup.as_file().sync_all()?;
        backup.persist_noclobber(archive.join(name))?;
        fs::remove_file(path)?;
    }
    let _ = fs::remove_dir(root.join("preferences"));
    let _ = fs::remove_dir(root.join("mobile-backgrounds"));
    Ok(())
}

#[test]
fn unified_settings_preserve_jsonc_and_only_import_once() {
    use std::fs;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let path = root.join("config.json");
    fs::write(&path, "{invalid").unwrap();
    fs::write(root.join("desktop-zoom"), "20").unwrap();
    fs::write(root.join("mobile-zoom"), "21").unwrap();
    fs::write(root.join("chat-chrome.json"), r#"{"show_fps":true,"hide_chat_title":true}"#).unwrap();
    assert!(migrate(root).is_err());
    assert_eq!(fs::read_to_string(&path).unwrap(), "{invalid");
    fs::write(&path, "{ // keep\n \"custom\":42,\n}").unwrap();
    fs::write(root.join("mobile-theme"), "neoism_light").unwrap();
    fs::create_dir(root.join("mobile-backgrounds")).unwrap();
    fs::write(root.join("mobile-backgrounds/settings.json"), r#"{"ui":{"window":{"background-image-disabled":true}}}"#).unwrap();
    migrate(root).unwrap();
    let read = || {
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.contains("// keep"));
        serde_json::from_str::<Value>(&crate::config::strip_trailing_commas(&crate::config::strip_comments(&text))).unwrap()
    };
    assert_eq!(read()["appearance"]["fonts"]["size"], 20.0);
    assert_eq!(read()["mobile"]["font-size"], 21.0);
    assert_eq!(read()["mobile"]["theme"], "neoism_light");
    assert_eq!(read()["mobile"]["background-image-disabled"], true);
    let chrome = DesktopChrome::from_config(&read());
    assert!(chrome.show_fps && chrome.hide_chat_title);
    crate::config::update_at(root, &[("appearance.fonts.size", json!(17))]).unwrap();
    migrate(root).unwrap();
    assert_eq!(read()["appearance"]["fonts"]["size"], 17);
    assert_eq!(read()["custom"], 42);
}