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

impl DesktopChrome {
    fn path() -> std::path::PathBuf { crate::config::dir().join("chat-chrome.json") }

    pub(super) fn load() -> Self {
        let mut chrome: Self = std::fs::read(Self::path()).ok().and_then(|data| serde_json::from_slice(&data).ok()).unwrap_or_default();
        if chrome.hide_composer_footer { chrome.input_bar_style = InputBarStyle::SingleLine; }
        chrome
    }

    pub(crate) fn save(self) {
        let path = Self::path();
        let result = (|| -> std::io::Result<()> {
            let parent = path.parent().expect("config directory");
            std::fs::create_dir_all(parent)?;
            let mut file = tempfile::NamedTempFile::new_in(parent)?;
            serde_json::to_writer(file.as_file_mut(), &self)?;
            file.persist(path)?;
            Ok(())
        })();
        if let Err(error) = result { eprintln!("could not save desktop layout preferences: {error}"); }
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

pub(crate) fn theme_path() -> std::path::PathBuf { crate::config::dir().join("mobile-theme") }

pub(super) fn zoom_path() -> std::path::PathBuf { crate::config::dir().join("mobile-zoom") }

pub(crate) fn save_zoom(size: f32) {
    use std::io::Write;
    let path = zoom_path();
    let Some(dir) = path.parent() else { return };
    let result = (|| -> std::io::Result<()> {
        std::fs::create_dir_all(dir)?;
        let mut file = tempfile::NamedTempFile::new_in(dir)?;
        writeln!(file, "{size}")?;
        file.persist(&path)?;
        Ok(())
    })();
    if let Err(error) = result { eprintln!("could not save mobile zoom: {error}"); }
}