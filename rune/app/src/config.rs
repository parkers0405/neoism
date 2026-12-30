//! The user's appearance settings from `~/.config/neoism/config.json`, as GPUiX reads them.

/// `appearance.fonts.size` when the config has none.
pub const DEFAULT_FONT_SIZE: f32 = 15.0;

use serde_json::Value;

pub fn devices_dir(root: &std::path::Path) -> std::path::PathBuf {
    #[cfg(target_os = "ios")]
    { root.to_owned() }
    #[cfg(not(target_os = "ios"))]
    { neoism_agent_service_api::server_registry::ConfigGroup::Devices.directory(root) }
}

pub fn state_for(root: &std::path::Path) -> std::path::PathBuf {
    #[cfg(target_os = "ios")]
    { root.join("state") }
    #[cfg(not(target_os = "ios"))]
    { neoism_agent_service_api::server_registry::state_for(root) }
}

pub fn state_dir() -> std::path::PathBuf {
    #[cfg(target_os = "ios")]
    { state_for(&dir()) }
    #[cfg(not(target_os = "ios"))]
    { neoism_agent_service_api::server_registry::ConfigGroup::State.directory(&dir()) }
}

pub fn state_tree(name: &str) -> std::path::PathBuf {
    let root = dir();
    let dest = state_for(&root).join(name);
    let mut old = if name == "desktop" { state_for(&root).join("rune") } else { root.join(name) };
    if name == "desktop" && !old.exists() && cfg!(windows) && std::env::var_os("NEOISM_CONFIG_HOME").is_none()
        && std::env::var_os("NEOISM_STATE_HOME").is_none()
        && let Some(home) = dirs::home_dir() {
        old = std::env::var_os("XDG_STATE_HOME").map(std::path::PathBuf::from)
            .unwrap_or_else(|| home.join(".local/state")).join("neoism/rune");
    }
    if old != dest && old.is_dir() && !dest.exists() {
        if let Err(e) = std::fs::create_dir_all(dest.parent().unwrap()).and_then(|_| std::fs::rename(&old, &dest))
            && !dest.exists() {
            eprintln!("Keeping {} in place: {e}", old.display());
            return old;
        }
    }
    dest
}

use neoism_protocol::jsonc_edit;

pub(crate) fn update_at(root: &std::path::Path, updates: &[(&str, Value)]) -> std::io::Result<()> {
    use std::{fs, io::{Error, ErrorKind, Write}};
    let state = state_for(root);
    fs::create_dir_all(root)?;
    fs::create_dir_all(&state)?;
    let lock = fs::File::options().write(true).create(true).truncate(false).open(state.join("config.lock"))?;
    lock.try_lock().map_err(Error::other)?;
    let path = root.join("config.json");
    let path = if path.is_symlink() { path.canonicalize()? } else { path };
    let original = match fs::read_to_string(&path) {
        Ok(text) => Some(text),
        Err(e) if e.kind() == ErrorKind::NotFound => None,
        Err(e) => return Err(e),
    };
    let mut text = original.as_deref().unwrap_or("{}\n").to_owned();
    for (key, value) in updates {
        text = jsonc_edit::set_path(&text, &key.split('.').collect::<Vec<_>>(), value.clone())?;
    }
    if original.as_ref() == Some(&text) { return Ok(()); }
    let mut file = tempfile::NamedTempFile::new_in(path.parent().unwrap())?;
    file.write_all(text.as_bytes())?;
    if let Some(before) = original {
        if fs::read_to_string(&path)? != before { return Err(Error::other("config changed during edit")); }
        file.persist(path)?;
    } else {
        file.persist_noclobber(path)?;
    }
    Ok(())
}

pub struct Config {
    /// `presence.display-name`.
    pub display_name: Option<String>,
    pub gold_avatar: bool,
    pub theme: String,
    pub font_size: f32,
    pub font_weight: f32,
    pub font_families: (String, String),
    pub wordmark_fire: bool,
    pub focused_view: bool,
    pub turn_at_top: bool,
    pub liquid_glass_cursor: bool,
    pub liquid_glass_selection: bool,
    pub markdown_spellcheck: bool,
    pub editor_vi: bool,
    pub model: Option<String>,
    pub variant: Option<String>,
}

/// The shared desktop config directory, or the app's private Application Support on iOS.
pub fn dir() -> std::path::PathBuf {
    #[cfg(not(target_os = "ios"))]
    { neoism_agent_service_api::server_registry::config_directory() }
    #[cfg(target_os = "ios")]
    {
        use std::{ffi::{CStr, c_char, c_void}, os::unix::ffi::OsStrExt, path::Path};
        #[link(name = "Foundation", kind = "framework")]
        unsafe extern "C" { fn NSHomeDirectory() -> *mut c_void; }
        #[link(name = "objc")]
        unsafe extern "C" {
            fn sel_registerName(name: *const c_char) -> *const c_void;
            fn objc_msgSend();
        }
        // Foundation returns this application's sandbox, not the system user's home.
        unsafe {
            let send: unsafe extern "C" fn(*mut c_void, *const c_void) -> *const c_char = std::mem::transmute(objc_msgSend as *const ());
            let home = send(NSHomeDirectory(), sel_registerName(c"fileSystemRepresentation".as_ptr()));
            assert!(!home.is_null(), "iOS app sandbox path is unavailable");
            Path::new(std::ffi::OsStr::from_bytes(CStr::from_ptr(home).to_bytes())).join("Library/Application Support/Neoism")
        }
    }
}

pub fn read() -> Value {
    std::fs::read_to_string(dir().join("config.json")).ok()
        .and_then(|s| serde_json::from_str(&strip_trailing_commas(&strip_comments(&s))).ok())
        .unwrap_or(Value::Null)
}

/// `ui.window.background-image.path`, read fresh (the Backgrounds picker shows the live choice).
pub fn background_image() -> Option<String> {
    read()["ui"]["window"]["background-image"]["path"].as_str().map(str::to_owned)
}

pub fn load() -> Config {
    let value = read();
    let theme = theme_id(&value).to_owned();
    let (font_size, font_weight) = font_metrics(&value);
    let model = value["agent"]["model"].as_str().map(str::to_owned);
    let variant = value["agent"]["variant"].as_str().map(str::to_owned);
    let display_name = value["presence"]["display-name"].as_str().map(str::to_owned);
    let gold_avatar = value["presence"]["avatar-palette"].as_str() == Some("obsidian-gold");
    Config { display_name, gold_avatar, theme, font_size, font_weight, font_families: crate::ui::fonts::configured(&value), wordmark_fire: wordmark_fire(&value), focused_view: focused_view(&value), turn_at_top: turn_at_top(&value), liquid_glass_cursor: liquid_glass_cursor(&value), liquid_glass_selection: liquid_glass_selection(&value), markdown_spellcheck: markdown_spellcheck(&value), editor_vi: vim_mode(&value), model, variant }
}

pub(crate) fn font_metrics(value: &Value) -> (f32, f32) {
    let fonts = &value["appearance"]["fonts"];
    let metric = |key: &str, default: f32, min: f32, max: f32| {
        let raw = fonts[key].as_f64().or_else(|| value["fonts"][key].as_f64());
        raw.map_or(default, |n| (n as f32).clamp(min, max))
    };
    (metric("size", DEFAULT_FONT_SIZE, 8.0, 40.0), metric("weight", 400.0, 100.0, 900.0))
}

/// A sent message slides to the top of the view only when asked to (`agent/turn.rs`).
pub fn turn_at_top(value: &Value) -> bool {
    value["appearance"]["agent-turn-at-top"].as_bool().unwrap_or(false)
}

/// Turns fold to a work row and the reply unless this is turned off (`agent/focus.rs`).
pub fn focused_view(value: &Value) -> bool {
    value["appearance"]["agent-focused-view"].as_bool().unwrap_or(true)
}

/// Flames default on; an explicit grouped false disables them.
pub fn wordmark_fire(value: &Value) -> bool {
    value["appearance"]["wordmark-fire"].as_bool().unwrap_or(true)
}

pub const DEFAULT_LIQUID_GLASS_CURSOR: bool = cfg!(target_os = "macos");

/// The native renderer still decides whether optical glass is available.
pub fn liquid_glass_cursor(value: &Value) -> bool {
    value["appearance"]["effects"]["liquid-glass-cursor"].as_bool().unwrap_or(DEFAULT_LIQUID_GLASS_CURSOR)
}

pub fn liquid_glass_selection(value: &Value) -> bool {
    value["appearance"]["effects"]["liquid-glass-selection"].as_bool().unwrap_or(false)
}

pub fn markdown_spellcheck(value: &Value) -> bool {
    value["editor"]["markdown"]["spellcheck"].as_bool().unwrap_or(false)
}

/// Code and Markdown editors are modal by default; a literal false selects plain editing.
pub(crate) fn vim_mode(value: &Value) -> bool {
    value["editor"]["vim-mode"].as_bool().unwrap_or(true)
}

/// Canonicalize the legacy default in memory; never rewrite the user's config on load.
pub(crate) fn theme_id(value: &Value) -> &str {
    let name = value["appearance"]["theme"].as_str().or(value["theme"].as_str()).unwrap_or("neoism_dark");
    if name == "pastel_dark" { "neoism_dark" } else { name }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vi_defaults_on_and_preserves_an_explicit_false() {
        assert!(vim_mode(&serde_json::json!({})));
        assert!(vim_mode(&serde_json::json!({"editor":{"vim-mode":true}})));
        assert!(!vim_mode(&serde_json::json!({"editor":{"vim-mode":false}})));
    }

    #[test]
    fn markdown_spelling_only_accepts_explicit_true() {
        for value in [Value::Null, serde_json::json!({}), serde_json::json!({"editor":{"markdown":{}}}),
            serde_json::json!({"editor":{"markdown":{"spellcheck":"true"}}}), serde_json::json!({"editor":{"markdown":{"spellcheck":false}}})] {
            assert!(!markdown_spellcheck(&value));
        }
        assert!(markdown_spellcheck(&serde_json::json!({"editor":{"markdown":{"spellcheck":true}}})));
    }

    #[test]
    fn selection_is_independent_and_defaults_off() {
        assert!(!liquid_glass_selection(&Value::Null));
        assert!(!liquid_glass_selection(&serde_json::json!({"appearance":{"effects":{"liquid-glass-cursor":true}}})));
        assert!(!liquid_glass_selection(&serde_json::json!({"appearance":{"effects":{"liquid-glass-selection":"true"}}})));
        assert!(liquid_glass_selection(&serde_json::json!({"appearance":{"effects":{"liquid-glass-selection":true}}})));
    }

    #[test]
    fn liquid_glass_cursor_defaults_by_platform_and_reads_persisted_booleans() {
        for value in [Value::Null, serde_json::json!({}), serde_json::json!({"appearance": {"effects": {}}}), serde_json::json!({"appearance": {"effects": {"liquid-glass-cursor": "true"}}})] {
            assert_eq!(liquid_glass_cursor(&value), cfg!(target_os = "macos"));
        }
        for enabled in [false, true] {
            assert_eq!(liquid_glass_cursor(&serde_json::json!({"appearance": {"effects": {"liquid-glass-cursor": enabled}}})), enabled);
        }
    }

    #[test]
    fn trailing_commas_do_not_break_desktop_startup_config() {
        let source = r#"{"appearance":{"theme":"neoism_light", /* comment */}, "agent": ["a,]",],}"#;
        let value: Value = serde_json::from_str(&strip_trailing_commas(&strip_comments(source))).unwrap();
        assert_eq!(theme_id(&value), "neoism_light");
        assert_eq!(value["agent"][0], "a,]");
    }

    #[test]
    fn wordmark_fire_defaults_on_and_reads_persisted_booleans() {
        for value in [Value::Null, serde_json::json!({}), serde_json::json!({"appearance": {}}), serde_json::json!({"appearance": {"wordmark-fire": "true"}})] {
            assert!(wordmark_fire(&value));
        }
        for enabled in [false, true] {
            assert_eq!(wordmark_fire(&serde_json::json!({"appearance": {"wordmark-fire": enabled}})), enabled);
        }
    }

    #[test]
    fn theme_defaults_and_persisted_ids() {
        assert_eq!(theme_id(&Value::Null), "neoism_dark");
        for name in ["system", "pastel_dark", "neoism_dark", "neoism_light", "pastelDark", "one_light"] {
            let expected = if name == "pastel_dark" { "neoism_dark" } else { name };
            assert_eq!(theme_id(&serde_json::json!({"appearance": {"theme": name}})), expected);
            assert_eq!(theme_id(&serde_json::json!({"theme": name})), expected);
        }
    }
}

/// JSONC: drop `//` and `/* */` comments outside strings.
pub fn strip_comments(source: &str) -> String {
    let mut out = String::with_capacity(source.len());
    let mut chars = source.chars().peekable();
    let mut in_string = false;
    while let Some(c) = chars.next() {
        if in_string {
            out.push(c);
            if c == '\\' { if let Some(n) = chars.next() { out.push(n); } } else if c == '"' { in_string = false; }
            continue;
        }
        match (c, chars.peek()) {
            ('"', _) => { in_string = true; out.push(c); }
            ('/', Some('/')) => { for n in chars.by_ref() { if n == '\n' { out.push('\n'); break; } } }
            ('/', Some('*')) => { chars.next(); let mut prev = ' '; for n in chars.by_ref() { if prev == '*' && n == '/' { break; } prev = n; } }
            _ => out.push(c),
        }
    }
    out
}

/// JSONC permits one dangling comma before an array or object closes.
pub(crate) fn strip_trailing_commas(source: &str) -> String {
    let mut out = String::with_capacity(source.len());
    let mut chars = source.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '"' => {
                out.push(ch);
                while let Some(ch) = chars.next() {
                    out.push(ch);
                    if ch == '"' { break; }
                    if ch == '\\' && let Some(escaped) = chars.next() { out.push(escaped); }
                }
            }
            ',' => {
                if !matches!(chars.clone().find(|ch| !ch.is_ascii_whitespace()), Some('}' | ']')) {
                    out.push(ch);
                }
            }
            _ => out.push(ch),
        }
    }
    out
}
