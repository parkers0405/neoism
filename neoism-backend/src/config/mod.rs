pub mod background;
pub mod bindings;
pub mod colors;
pub mod defaults;
pub mod effects;
pub mod fonts;
pub mod intelligence;
use neoism_protocol::jsonc_edit;
pub mod mashup;
pub mod theme;
pub mod window;

use crate::config::bindings::Bindings;
use crate::config::defaults::*;
use crate::config::window::Window;
use colors::Colors;
use fonts::FontConfig;
use serde::{Deserialize, Serialize};
use std::default::Default;
use std::io::{Error, ErrorKind, Write};
use std::path::Path;
use std::path::PathBuf;
use theme::{AdaptiveColors, AdaptiveTheme, AppearanceTheme, Theme};
use tracing::warn;

#[derive(Clone, Debug)]
pub enum ConfigError {
    ErrLoadingConfig(String),
    ErrLoadingTheme(String),
    PathNotFound,
}

#[derive(Default, Debug, Serialize, Deserialize, PartialEq, Clone)]
pub struct Shell {
    pub program: String,
    #[serde(default)]
    pub args: Vec<String>,
}

#[derive(Debug, Default, Serialize, Deserialize, PartialEq, Clone)]
pub struct Developer {
    #[serde(default = "bool::default", rename = "enable-fps-counter")]
    pub enable_fps_counter: bool,
}

/// `[appearance]` — theming + typography, cross-cutting the terminal and
/// the editor. The IDE theme, the terminal color `palette`, fonts,
/// Mash Up Pack, and GPU effects all live here.
#[derive(Debug, Serialize, Deserialize, PartialEq, Clone)]
pub struct Appearance {
    #[serde(default = "default_neoism_theme")]
    pub theme: String,
    /// Terminal color palette file (`themes/<name>.json`). Distinct from
    /// the IDE `theme` above.
    #[serde(default = "String::default")]
    pub palette: String,
    #[serde(default = "FontConfig::default")]
    pub fonts: FontConfig,
    /// Agent chat prose font, independent of terminal/editor and code fonts.
    #[serde(rename = "chat-font-family", default = "default_chat_font_family")]
    pub chat_font_family: String,
    /// Persistent pixel fire on Home and Agent logos, independent of click effects.
    #[serde(default = "default_bool_true", rename = "wordmark-fire")]
    pub wordmark_fire: bool,
    /// Active Mash Up Pack id (a directory under `packs/`). Its resolved
    /// theme/font are persisted above; shader, filters, and look slots are
    /// re-applied on startup. Empty/unset = no pack.
    #[serde(default, rename = "mashup-pack")]
    pub mashup_pack: Option<String>,
    /// Appearance captured before the first active Mash Up Pack. Absent in
    /// legacy configurations and never synthesized merely by loading config.
    #[serde(default, rename = "mashup-baseline")]
    pub mashup_baseline: Option<mashup::MashupBaseline>,
    /// Individual look-slot overrides (`[appearance.look.scrollbar]`,
    /// `…markdown]`, `…icons]`) — win field-by-field over the active
    /// Mash Up Pack's slots.
    #[serde(default)]
    pub look: mashup::LookConfig,
    #[serde(default = "effects::Effects::default")]
    pub effects: effects::Effects,
    #[serde(default = "Option::default", rename = "force-theme")]
    pub force_theme: Option<AppearanceTheme>,
    /// Runtime-derived terminal colors loaded from `palette` — never
    /// written back to the file.
    #[serde(default = "Colors::default", skip_serializing)]
    pub colors: Colors,
    #[serde(
        default = "Option::default",
        skip_serializing,
        rename = "adaptive-theme"
    )]
    pub adaptive_theme: Option<AdaptiveTheme>,
    #[serde(default = "Option::default", skip_serializing)]
    pub adaptive_colors: Option<AdaptiveColors>,
}

impl Default for Appearance {
    fn default() -> Self {
        Self {
            theme: default_neoism_theme(),
            palette: String::default(),
            fonts: FontConfig::default(),
            chat_font_family: default_chat_font_family(),
            wordmark_fire: true,
            mashup_pack: None,
            mashup_baseline: None,
            look: mashup::LookConfig::default(),
            effects: effects::Effects::default(),
            force_theme: None,
            colors: Colors::default(),
            adaptive_theme: None,
            adaptive_colors: None,
        }
    }
}

fn default_chat_font_family() -> String {
    "Geist".into()
}

/// `[editor]` — the built-in code + markdown editor.
#[derive(Debug, Serialize, Deserialize, PartialEq, Clone)]
pub struct EditorConfig {
    /// Vim keybindings in the code AND markdown editors. On by default;
    /// set `vim-mode = false` for plain (always-insert) editing. New
    /// editors honor this on open; toggling it re-applies on the next
    /// editor you open.
    #[serde(default = "default_bool_true", rename = "vim-mode")]
    pub vim_mode: bool,
    #[serde(default)]
    pub markdown: MarkdownEditorConfig,
}

impl Default for EditorConfig {
    fn default() -> Self {
        Self {
            vim_mode: true,
            markdown: MarkdownEditorConfig::default(),
        }
    }
}

#[derive(Debug, Serialize, Deserialize, PartialEq, Clone)]
pub struct MarkdownEditorConfig {
    /// Show spelling underlines and spelling actions in Markdown surfaces.
    #[serde(default)]
    pub spellcheck: bool,
}

impl Default for MarkdownEditorConfig {
    fn default() -> Self {
        Self { spellcheck: false }
    }
}

#[derive(Debug, Serialize, Deserialize, PartialEq, Clone)]
pub struct TerminalConfig {
    /// Use command blocks and a pinned input area for new terminal sessions.
    #[serde(default = "default_bool_true", rename = "block-ui")]
    pub block_ui: bool,
    #[serde(default = "default_shell")]
    pub shell: Shell,
}

impl Default for TerminalConfig {
    fn default() -> Self {
        Self {
            block_ui: true,
            shell: default_shell(),
        }
    }
}

#[derive(Debug, Default, Serialize, Deserialize, PartialEq, Clone)]
pub struct UiConfig {
    #[serde(default = "Window::default")]
    pub window: Window,
}

/// `[presence]` — how you appear to collaborators in multiplayer.
#[derive(Debug, Serialize, Deserialize, PartialEq, Clone, Default)]
pub struct Presence {
    /// The display name other collaborators see (remote caret tags +
    /// the "who's here" roster). `NEOISM_DISPLAY_NAME` overrides; when
    /// both are unset the hostname is used.
    #[serde(default, rename = "display-name")]
    pub display_name: Option<String>,
}

/// Agent server settings share the document and are typed by the server.
#[derive(Debug, Default, Serialize, Deserialize, PartialEq, Clone)]
pub struct AgentPreferences {
    /// Keep server-owned keys intact when the application config is serialized.
    #[serde(flatten)]
    pub server_settings: serde_json::Map<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Config {
    #[serde(default)]
    pub appearance: Appearance,
    #[serde(default)]
    pub editor: EditorConfig,
    #[serde(default)]
    pub terminal: TerminalConfig,
    #[serde(default)]
    pub ui: UiConfig,
    #[serde(default)]
    pub presence: Presence,
    #[serde(default)]
    pub agent: AgentPreferences,
    #[serde(default = "Bindings::default")]
    pub keybinds: bindings::Bindings,
    #[serde(default = "Developer::default")]
    pub developer: Developer,
}

pub fn config_dir_path() -> PathBuf {
    neoism_agent_service_api::server_registry::config_directory()
}

/// Canonical (primary) config file: `config.json`. Supports `//` and
/// `/* */` comments plus trailing commas (JSONC) — see
/// [`parse_config_content`].
#[inline]
pub fn json_config_file_path() -> PathBuf {
    config_dir_path().join("config.json")
}

/// Active config file: always `config.json` (JSONC). Neoism is
/// JSON-only — there is no legacy `config.toml` fallback.
#[inline]
pub fn config_file_path() -> PathBuf {
    json_config_file_path()
}

/// Parse config file content as JSONC (comments + trailing commas
/// tolerated). Shared with the mashup-pack loader so pack.json /
/// theme.json speak the same dialect as config.json.
pub(crate) fn parse_config_content<T: serde::de::DeserializeOwned>(
    _path: &Path,
    content: &str,
) -> Result<T, String> {
    let cleaned = strip_trailing_commas(&strip_json_comments(content));
    let cleaned = if cleaned.trim().is_empty() {
        "{}".to_string()
    } else {
        cleaned
    };
    serde_json::from_str::<T>(&cleaned).map_err(|err| err.to_string())
}

/// Parse `config.json` content into the grouped [`Config`] struct
/// (`appearance`, `editor`, `terminal`, `ui`, `presence`, `keybinds`).
/// Comments + trailing commas tolerated (JSONC).
fn deserialize_config(content: &str) -> Result<Config, String> {
    parse_config_content::<Config>(Path::new("config.json"), content)
}

/// Strip `//` line and `/* */` block comments outside strings so a
/// hand-commented `config.json` stays loadable (JSONC). Mirrors the
/// agent server's parser so both readers accept the same file.
fn strip_json_comments(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    let mut in_string = false;
    let mut escaped = false;
    while let Some(ch) = chars.next() {
        if in_string {
            escaped = ch == '\\' && !escaped;
            if ch == '"' && !escaped {
                in_string = false;
            }
            if ch != '\\' {
                escaped = false;
            }
            out.push(ch);
            continue;
        }
        if ch == '"' {
            in_string = true;
            out.push(ch);
            continue;
        }
        if ch == '/' && chars.peek() == Some(&'/') {
            let _ = chars.next();
            for next in chars.by_ref() {
                if next == '\n' {
                    out.push('\n');
                    break;
                }
            }
            continue;
        }
        if ch == '/' && chars.peek() == Some(&'*') {
            let _ = chars.next();
            let mut previous = '\0';
            for next in chars.by_ref() {
                if previous == '*' && next == '/' {
                    break;
                }
                previous = next;
            }
            continue;
        }
        out.push(ch);
    }
    out
}

/// Drop trailing commas before `}` / `]` outside strings (the other
/// half of JSONC tolerance).
fn strip_trailing_commas(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    let mut in_string = false;
    let mut escaped = false;
    while let Some(ch) = chars.next() {
        if in_string {
            escaped = ch == '\\' && !escaped;
            if ch == '"' && !escaped {
                in_string = false;
            }
            if ch != '\\' {
                escaped = false;
            }
            out.push(ch);
            continue;
        }
        if ch == '"' {
            in_string = true;
            out.push(ch);
            continue;
        }
        if ch == ',' {
            let closes_next = chars
                .clone()
                .find(|next| !next.is_whitespace())
                .is_some_and(|next| matches!(next, '}' | ']'));
            if closes_next {
                continue;
            }
        }
        out.push(ch);
    }
    out
}

#[inline]
pub fn config_file_content() -> String {
    default_config_file_content()
}

#[inline]
pub fn create_config_file(path: Option<PathBuf>) -> std::io::Result<PathBuf> {
    let default_file_path = path.unwrap_or_else(config_file_path);
    if default_file_path.exists() {
        tracing::info!(
            "configuration file already exists at {}",
            default_file_path.display()
        );
        return Ok(default_file_path);
    }

    let parent = default_file_path.parent().ok_or_else(|| {
        Error::new(
            ErrorKind::InvalidInput,
            "config path has no parent directory",
        )
    })?;
    std::fs::create_dir_all(parent)?;
    let mut created_file = match std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&default_file_path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == ErrorKind::AlreadyExists => {
            return Ok(default_file_path)
        }
        Err(error) => return Err(error),
    };
    writeln!(created_file, "{}", config_file_content())?;
    created_file.sync_all()?;
    tracing::info!("configuration file created {}", default_file_path.display());
    Ok(default_file_path)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConfigDocumentSnapshot {
    pub content: String,
    pub display_path: String,
    pub revision: String,
    pub writable: bool,
}

/// Read the raw active JSONC document. This does not create a missing file.
pub fn read_config_document() -> std::io::Result<ConfigDocumentSnapshot> {
    read_config_document_at(&config_file_path())
}

/// Ensure the canonical JSONC file exists, then return its raw document.
pub fn ensure_config_document() -> std::io::Result<ConfigDocumentSnapshot> {
    let path = create_config_file(None)?;
    read_config_document_at(&path)
}

fn read_config_document_at(path: &Path) -> std::io::Result<ConfigDocumentSnapshot> {
    let content = std::fs::read_to_string(path)?;
    let writable = std::fs::metadata(path)
        .map(|metadata| !metadata.permissions().readonly())
        .unwrap_or(false);
    Ok(ConfigDocumentSnapshot {
        revision: config_revision(&content),
        content,
        display_path: path.display().to_string(),
        writable,
    })
}

/// Validate JSONC syntax and the grouped application fields. Unknown agent
/// fields remain valid because the application config intentionally ignores them.
pub fn validate_config_document(content: &str) -> Result<(), String> {
    let cleaned = strip_trailing_commas(&strip_json_comments(content));
    let value: serde_json::Value = serde_json::from_str(if cleaned.trim().is_empty() {
        "{}"
    } else {
        &cleaned
    })
    .map_err(|error| error.to_string())?;
    if !value.is_object() {
        return Err("config root must be a JSON object".into());
    }
    deserialize_config(content)?;
    if let Some(agent) = value.get("agent") {
        serde_json::from_value::<neoism_agent_core::api::AgentConfigDocument>(
            agent.clone(),
        )
        .map_err(|error| format!("agent config: {error}"))?;
    }
    Ok(())
}

/// Save a complete JSONC document if `expected_revision` still names the file
/// currently on disk. The replacement is validated and atomically renamed.
pub fn save_config_document(
    content: &str,
    expected_revision: &str,
) -> std::io::Result<ConfigDocumentSnapshot> {
    let path = config_file_path();
    save_config_document_at(&path, content, expected_revision)
}

fn save_config_document_at(
    path: &Path,
    content: &str,
    expected_revision: &str,
) -> std::io::Result<ConfigDocumentSnapshot> {
    let current = std::fs::read_to_string(&path)?;
    let actual_revision = config_revision(&current);
    if actual_revision != expected_revision {
        return Err(Error::new(
            ErrorKind::AlreadyExists,
            format!("config revision conflict: expected {expected_revision}, current {actual_revision}"),
        ));
    }
    validate_config_document(content)
        .map_err(|message| Error::new(ErrorKind::InvalidData, message))?;
    let parent = path.parent().ok_or_else(|| {
        Error::new(ErrorKind::InvalidInput, "config path has no parent")
    })?;
    std::fs::create_dir_all(parent)?;
    let temporary = parent.join(format!(".config.json.{}.tmp", std::process::id()));
    let result: std::io::Result<()> = (|| {
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)?;
        file.write_all(content.as_bytes())?;
        file.sync_all()?;
        std::fs::rename(&temporary, &path)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    result?;
    read_config_document_at(&path)
}

fn config_revision(content: &str) -> String {
    // Stable FNV-1a; the revision is an opaque concurrency token, not a security hash.
    let mut hash = 0xcbf29ce484222325_u64;
    for byte in content.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    format!("{hash:016x}")
}

pub fn write_neoism_preferences(
    theme: Option<&str>,
    mashup_pack: Option<&str>,
) -> std::io::Result<()> {
    let mut updates: Vec<(&str, serde_json::Value)> = Vec::new();
    if let Some(theme) = theme {
        updates.push((
            "appearance.theme",
            serde_json::Value::String(theme.to_string()),
        ));
    }
    if let Some(pack) = mashup_pack {
        // Empty string persists "no pack" while keeping the key's spot
        // in the file.
        updates.push((
            "appearance.mashup-pack",
            serde_json::Value::String(pack.to_string()),
        ));
    }
    write_settings(&updates)
}

/// Persist every config field owned by one Mash Up Pack activation in one
/// JSONC edit and one filesystem write. `None` clears the corresponding pack,
/// baseline, or font field.
/// Theme/font values are the complete accepted candidate state, including
/// unchanged user values when a pack does not own that slot.
pub fn write_mashup_pack_settings(
    mashup_pack: Option<&str>,
    mashup_baseline: Option<&mashup::MashupBaseline>,
    theme: &str,
    font_family: Option<&str>,
) -> std::io::Result<()> {
    let updates = vec![
        (
            "appearance.mashup-pack",
            mashup_pack
                .map(|id| serde_json::Value::String(id.to_string()))
                .unwrap_or(serde_json::Value::Null),
        ),
        (
            "appearance.mashup-baseline",
            mashup_baseline
                .map(serde_json::to_value)
                .transpose()
                .map_err(std::io::Error::other)?
                .unwrap_or(serde_json::Value::Null),
        ),
        (
            "appearance.theme",
            serde_json::Value::String(theme.to_string()),
        ),
        (
            "appearance.fonts.family",
            font_family
                .map(|family| serde_json::Value::String(family.to_string()))
                .unwrap_or(serde_json::Value::Null),
        ),
    ];
    write_settings(&updates)
}

/// Persist a direct desktop theme choice. While a pack is active the choice is
/// also the restoration target, composed into the same crash-atomic write.
pub fn write_manual_theme_selection(theme: &str) -> std::io::Result<()> {
    let config = Config::load();
    let mut updates = vec![(
        "appearance.theme",
        serde_json::Value::String(theme.to_string()),
    )];
    if config
        .appearance
        .mashup_pack
        .as_deref()
        .is_some_and(|id| !id.trim().is_empty())
    {
        let mut baseline =
            config
                .appearance
                .mashup_baseline
                .unwrap_or(mashup::MashupBaseline {
                    theme: theme.to_string(),
                    font_family: config.appearance.fonts.family,
                });
        baseline.theme = theme.to_string();
        updates.push((
            "appearance.mashup-baseline",
            serde_json::to_value(baseline).map_err(std::io::Error::other)?,
        ));
    }
    write_settings(&updates)
}

/// Persist one setting to `config.json` for the GUI settings panel. The
/// dotted `key` is the golden grouped path (`appearance.fonts.family`,
/// `ui.window.background-image`, `editor.vim-mode`) and each segment nests an
/// object. The fs-watcher then hot-reloads it.
pub fn write_setting(key: &str, value: serde_json::Value) -> std::io::Result<()> {
    write_settings(&[(key, value)])
}

/// Persist one setting only when the user has not configured it yet.
///
/// The check and write share one document edit, so first-run UI choices
/// cannot overwrite a preference that was already present. Empty strings
/// and `null` count as unset; a non-object parent is left untouched.
pub fn write_setting_if_absent(
    key: &str,
    value: serde_json::Value,
) -> std::io::Result<bool> {
    let root = load_config_json_value();
    let mut current = &root;
    for segment in key.split('.') {
        let Some(next) = current.get(segment) else {
            write_setting(key, value)?;
            return Ok(true);
        };
        current = next;
    }
    if current.is_null()
        || current
            .as_str()
            .is_some_and(|value| value.trim().is_empty())
    {
        write_setting(key, value)?;
        Ok(true)
    } else {
        Ok(false)
    }
}

/// Persist several golden-path settings with targeted JSONC edits.
fn write_settings(updates: &[(&str, serde_json::Value)]) -> std::io::Result<()> {
    if updates.is_empty() {
        return Ok(());
    }
    let path = create_config_file(None)?;
    let content = std::fs::read_to_string(&path)?;
    let content = settings_content_after_updates(&content, updates)?;
    atomic_replace(&path, content.as_bytes())?;
    invalidate_config_json_cache();
    Ok(())
}

fn atomic_replace(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

    let parent = path.parent().ok_or_else(|| {
        Error::new(ErrorKind::InvalidInput, "config path has no parent")
    })?;
    let suffix = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
    let temporary = parent.join(format!(
        ".config.json.{}.{}.tmp",
        std::process::id(),
        suffix
    ));
    let permissions = std::fs::metadata(path)
        .ok()
        .map(|metadata| metadata.permissions());
    let result = (|| {
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)?;
        if let Some(permissions) = permissions {
            file.set_permissions(permissions)?;
        }
        file.write_all(bytes)?;
        file.sync_all()?;
        std::fs::rename(&temporary, path)?;
        #[cfg(unix)]
        std::fs::File::open(parent)?.sync_all()?;
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    result
}

fn settings_content_after_updates(
    content: &str,
    updates: &[(&str, serde_json::Value)],
) -> std::io::Result<String> {
    let mut content = content.to_string();
    for (key, value) in updates {
        content = jsonc_edit::set_path(
            &content,
            &key.split('.').collect::<Vec<_>>(),
            value.clone(),
        )?;
    }
    Ok(content)
}

/// Upsert (or clear) a `keybinds.keys` binding override for `action` in
/// config.json — backs the GUI Keybinds section. Replaces any existing
/// binding for the same action; an empty `key` removes the override so
/// the built-in default applies again. Bindings are read at launch, so a
/// change here takes effect on the next start.
pub fn write_keybind(action: &str, key: &str, with: &str) -> std::io::Result<()> {
    let path = create_config_file(None)?;
    let content = std::fs::read_to_string(&path)?;
    let output = jsonc_edit::edit_keybind(&content, action, key, with)?;
    if output != content {
        std::fs::write(path, output)?;
        invalidate_config_json_cache();
    }
    Ok(())
}

/// Load the active `config.json` as a raw JSON value (all keys — terminal
/// AND agent) so the GUI settings panel can reflect current values,
/// including keys the terminal `Config` struct doesn't model.
pub fn load_config_json_value() -> serde_json::Value {
    let path = config_file_path();
    let fingerprint = std::fs::metadata(&path)
        .ok()
        .map(|metadata| (metadata.len(), metadata.modified().ok()));
    if let Some(value) = config_json_cache().lock().ok().and_then(|cache| {
        cache
            .as_ref()
            .filter(|entry| entry.fingerprint == fingerprint)
            .map(|entry| entry.value.clone())
    }) {
        return value;
    }
    let content = std::fs::read_to_string(&path).unwrap_or_default();
    let cleaned = strip_trailing_commas(&strip_json_comments(&content));
    let value = if cleaned.trim().is_empty() {
        serde_json::Value::Object(serde_json::Map::new())
    } else {
        serde_json::from_str(&cleaned)
            .unwrap_or_else(|_| serde_json::Value::Object(serde_json::Map::new()))
    };
    if let Ok(mut cache) = config_json_cache().lock() {
        *cache = Some(ConfigJsonCache {
            fingerprint,
            value: value.clone(),
        });
    }
    value
}

#[derive(Clone)]
struct ConfigJsonCache {
    fingerprint: Option<(u64, Option<std::time::SystemTime>)>,
    value: serde_json::Value,
}

fn config_json_cache() -> &'static std::sync::Mutex<Option<ConfigJsonCache>> {
    static CACHE: std::sync::OnceLock<std::sync::Mutex<Option<ConfigJsonCache>>> =
        std::sync::OnceLock::new();
    CACHE.get_or_init(|| std::sync::Mutex::new(None))
}

fn invalidate_config_json_cache() {
    if let Ok(mut cache) = config_json_cache().lock() {
        *cache = None;
    }
}

/// Persist `appearance.fonts.family` for individual font changes. Mash Up
/// Pack activation uses `write_mashup_pack_settings` so pack-owned fields
/// share one write.
pub fn write_fonts_family(family: &str) -> std::io::Result<()> {
    write_setting(
        "appearance.fonts.family",
        serde_json::Value::String(family.to_string()),
    )
}

impl Config {
    /// Apply a complete typed patch produced by another configuration source
    /// Missing fields retain their existing values; unknown or
    /// invalid values reject the whole candidate so callers can keep the last
    /// known-good configuration.
    pub fn apply_json_patch(&mut self, patch: &serde_json::Value) -> Result<(), String> {
        // An empty patch is a true no-op: do not roundtrip unrelated typed
        // settings (some config
        // types have different serialization and user-input representations).
        if patch.is_null() || patch.as_object().is_some_and(|patch| patch.is_empty()) {
            return Ok(());
        }
        if !patch.is_object() {
            return Err("configuration patch root must be an object".into());
        }
        let old_appearance = self.appearance.clone();
        let mut value =
            serde_json::to_value(&*self).map_err(|error| error.to_string())?;
        merge_json_patch(&mut value, patch);
        let mut candidate: Config =
            serde_json::from_value(value).map_err(|error| error.to_string())?;

        if candidate.appearance.palette == old_appearance.palette {
            candidate.appearance.colors = old_appearance.colors;
        } else if !candidate.appearance.palette.is_empty() {
            let path = config_dir_path()
                .join("themes")
                .join(&candidate.appearance.palette)
                .with_extension("json");
            candidate.appearance.colors = Self::load_theme(&path)?.colors;
        }
        if candidate.appearance.adaptive_theme.is_none() {
            candidate.appearance.adaptive_theme = old_appearance.adaptive_theme;
            candidate.appearance.adaptive_colors = old_appearance.adaptive_colors;
        }
        *self = candidate;
        Ok(())
    }

    fn load_theme(path: &PathBuf) -> Result<Theme, String> {
        if path.exists() {
            let content = std::fs::read_to_string(path).unwrap();
            parse_config_content::<Theme>(path, &content)
                .map_err(|err_message| format!("error parsing: {err_message:?}"))
        } else {
            Err(String::from("filepath does not exist"))
        }
    }

    pub fn load() -> Self {
        let config_path = config_dir_path();
        let path = config_file_path();
        if path.exists() {
            let content = std::fs::read_to_string(&path).unwrap();
            match deserialize_config(&content) {
                Ok(mut decoded) => {
                    let palette = &decoded.appearance.palette;
                    if palette.is_empty() {
                        return decoded;
                    }

                    let path = config_path
                        .join("themes")
                        .join(palette)
                        .with_extension("json");
                    if let Ok(loaded_theme) = Config::load_theme(&path) {
                        decoded.appearance.colors = loaded_theme.colors;
                    } else {
                        warn!("failed to load palette: {}", palette);
                    }

                    decoded
                }
                Err(err_message) => {
                    warn!("failure to parse config file, falling back to default...\n{err_message:?}");
                    Config::default()
                }
            }
        } else {
            Config::default()
        }
    }

    pub fn try_load() -> Result<Self, ConfigError> {
        let path = config_file_path();
        if path.exists() {
            match std::fs::read_to_string(&path) {
                Ok(content) => match deserialize_config(&content) {
                    Ok(mut decoded) => {
                        let palette = &decoded.appearance.palette;
                        let theme_path = config_dir_path().join("themes");
                        if !palette.is_empty() {
                            let path = theme_path.join(palette).with_extension("json");
                            match Config::load_theme(&path) {
                                Ok(loaded_theme) => {
                                    decoded.appearance.colors = loaded_theme.colors;
                                }
                                Err(err_message) => {
                                    return Err(ConfigError::ErrLoadingTheme(
                                        err_message,
                                    ));
                                }
                            }
                        }

                        if let Some(adaptive_theme) = &decoded.appearance.adaptive_theme {
                            let mut adaptive_colors = AdaptiveColors {
                                dark: None,
                                light: None,
                            };

                            let light_theme = &adaptive_theme.light;
                            let path =
                                theme_path.join(light_theme).with_extension("json");
                            match Config::load_theme(&path) {
                                Ok(light_loaded_theme) => {
                                    adaptive_colors.light =
                                        Some(light_loaded_theme.colors)
                                }
                                Err(err_message) => {
                                    warn!("failed to load light theme: {}", light_theme);
                                    return Err(ConfigError::ErrLoadingTheme(
                                        err_message,
                                    ));
                                }
                            }

                            let dark_theme = &adaptive_theme.dark;
                            let path = theme_path.join(dark_theme).with_extension("json");
                            match Config::load_theme(&path) {
                                Ok(dark_loaded_theme) => {
                                    adaptive_colors.dark = Some(dark_loaded_theme.colors)
                                }
                                Err(err_message) => {
                                    warn!("failed to load dark theme: {}", dark_theme);
                                    return Err(ConfigError::ErrLoadingTheme(
                                        err_message,
                                    ));
                                }
                            }

                            if adaptive_colors.light.is_some()
                                && adaptive_colors.dark.is_some()
                            {
                                decoded.appearance.adaptive_colors =
                                    Some(adaptive_colors);
                            }
                        }

                        Ok(decoded)
                    }
                    Err(err_message) => {
                        Err(ConfigError::ErrLoadingConfig(err_message.to_string()))
                    }
                },
                Err(err_message) => {
                    Err(ConfigError::ErrLoadingConfig(err_message.to_string()))
                }
            }
        } else {
            Err(ConfigError::PathNotFound)
        }
    }
}

fn merge_json_patch(target: &mut serde_json::Value, patch: &serde_json::Value) {
    match (target, patch) {
        (serde_json::Value::Object(target), serde_json::Value::Object(patch)) => {
            for (key, value) in patch {
                merge_json_patch(
                    target.entry(key.clone()).or_insert(serde_json::Value::Null),
                    value,
                );
            }
        }
        (target, patch) => *target = patch.clone(),
    }
}

impl Default for Config {
    fn default() -> Self {
        Config {
            appearance: Appearance::default(),
            editor: EditorConfig::default(),
            terminal: TerminalConfig::default(),
            ui: UiConfig::default(),
            presence: Presence::default(),
            agent: AgentPreferences::default(),
            keybinds: Bindings::default(),
            developer: Developer::default(),
        }
    }
}
