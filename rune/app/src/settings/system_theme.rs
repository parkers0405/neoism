//! System is a saved theme ID, not a separate palette.
use crate::app::App;
use std::time::{Duration, SystemTime};

pub(crate) const SYSTEM: &str = "system";

#[derive(Default)]
pub(crate) struct SystemTheme {
    enabled: bool,
    dark: bool,
    checked: Option<SystemTime>,
    #[cfg(target_os = "ios")]
    activation: u64,
}

impl SystemTheme {
    pub fn new(name: &str) -> Self { Self { enabled: name == SYSTEM, dark: true, ..Default::default() } }
}

fn default_theme(dark: bool) -> &'static str {
    if dark { "neoism_dark" } else { "neoism_light" }
}

impl super::Settings {
    pub(super) fn theme_matches(&self) -> Vec<&'static str> {
        let query = self.theme_search.text.trim().to_lowercase();
        crate::palette::theme_names().filter(|name| query.is_empty() || name.contains(&query)
            || crate::palette::theme_display_name(name).to_lowercase().contains(&query)).collect()
    }
}

impl App {
    pub fn load_mobile_theme(&mut self, path: &std::path::Path) {
        if let Ok(value) = std::fs::read_to_string(path)
            && let Some(name) = crate::palette::theme_names().find(|&n| n == value.trim()) {
            self.select_theme(name);
        }
    }

    pub fn save_mobile_theme(&self, path: &std::path::Path) -> std::io::Result<()> {
        if let Some(dir) = path.parent() { std::fs::create_dir_all(dir)?; }
        std::fs::write(path, self.theme_selection())
    }

    pub fn theme_preview(&self, name: &str) -> &'static crate::ui::theme::Palette {
        crate::ui::theme::palette(if name == SYSTEM { default_theme(self.system_theme.dark) } else { name })
    }

    pub fn theme_key(&mut self, event: &rune::KeyEvent) -> bool {
        use rune::Key;
        if !matches!(event.key, Key::Up | Key::Down | Key::Enter) { return false; }
        let selected = self.theme_selection();
        let Some(s) = self.settings.as_mut().filter(|s| s.category == super::Category::Themes && !s.searching()) else { return false };
        let names = s.theme_matches();
        if names.is_empty() { return true; }
        let current = s.theme_hover.unwrap_or(selected);
        let at = names.iter().position(|&name| name == current);
        if event.key == Key::Enter {
            self.apply_theme(names[at.unwrap_or(0)]);
        } else {
            let next = match (&event.key, at) {
                (_, None) => 0,
                (Key::Up, Some(i)) => i.saturating_sub(1),
                (_, Some(i)) => (i + 1).min(names.len() - 1),
            };
            s.theme_hover = Some(names[next]);
            s.reveal = true;
        }
        true
    }

    pub fn theme_selection(&self) -> &'static str {
        if self.system_theme.enabled { SYSTEM } else { self.pal.name }
    }

    pub fn select_theme(&mut self, name: &str) -> bool {
        let changed = self.system_theme.enabled != (name == SYSTEM);
        self.system_theme.enabled = name == SYSTEM;
        if self.system_theme.enabled { self.sync_appearance(device_dark()) || changed }
        else { self.show_theme(name) || changed }
    }

    fn sync_appearance(&mut self, dark: bool) -> bool {
        let changed = self.system_theme.dark != dark;
        self.system_theme.dark = dark;
        if self.system_theme.enabled { self.show_theme(default_theme(dark)) } else { changed }
    }

    pub fn poll_system_theme(&mut self, tx: &mut rune::Tx) -> bool {
        if !self.system_theme.enabled && !self.settings.as_ref().is_some_and(|s| s.category == super::Category::Themes)
            && !self.picker.as_ref().is_some_and(|p| p.mode == crate::palette::Mode::Themes) { return false; }
        #[cfg(target_os = "ios")]
        if self.system_theme.activation != rune::activation_count() as u64 {
            self.system_theme.activation = rune::activation_count() as u64;
            self.system_theme.checked = None;
        }
        // Wall time includes sleep. Only poll while System is active or previewed.
        let now = SystemTime::now();
        let interval = Duration::from_secs(1);
        if let Some(elapsed) = self.system_theme.checked.and_then(|t| now.duration_since(t).ok())
            && elapsed < interval {
            tx.wake_after(interval - elapsed);
            return false;
        }
        self.system_theme.checked = Some(now);
        tx.wake_after(interval);
        self.sync_appearance(device_dark())
    }
}

#[test]
fn system_theme_mobile_file_preserves_selected_id() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("mobile-theme");
    let mut app = App::new_surface(String::new(), true);
    for name in ["tokyo_night", SYSTEM, "neoism_light"] {
        app.select_theme(name);
        app.save_mobile_theme(&path).unwrap();
        app.select_theme("neoism_dark");
        app.load_mobile_theme(&path);
        assert_eq!(app.theme_selection(), name);
    }
}

#[test]
fn system_theme_survives_desktop_restart() {
    if std::env::var_os("NEO_THEME_TEST_CHILD").is_none() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("config.json"), r#"{"appearance":{"theme":"system"}}"#).unwrap();
        assert!(std::process::Command::new(std::env::current_exe().unwrap())
            .arg("system_theme_survives_desktop_restart")
            .env("NEOISM_CONFIG_HOME", dir.path()).env("NEO_THEME_TEST_CHILD", "1")
            .status().unwrap().success());
        return;
    }
    let mut app = App::new_surface(String::new(), true);
    assert_eq!(app.theme_selection(), SYSTEM);
    app.open_settings();
    assert_eq!(app.theme_selection(), SYSTEM);
}

#[test]
fn system_theme_tracks_appearance_without_changing_selection() {
    let mut app = App::new_surface(String::new(), true);
    app.select_theme(SYSTEM);
    for dark in [false, true, false] {
        app.sync_appearance(dark);
        assert_eq!(app.pal.name, if dark { "neoism_dark" } else { "neoism_light" });
        assert_eq!(app.theme_selection(), SYSTEM);
    }
    app.select_theme("tokyo_night");
    app.sync_appearance(true);
    assert_eq!(app.theme_selection(), "tokyo_night");
}

#[cfg(target_os = "macos")]
fn device_dark() -> bool {
    use objc2::{msg_send, runtime::AnyObject};
    unsafe extern "C" { static NSApp: *mut AnyObject; }
    // Do not create an application in offscreen runs.
    unsafe {
        let app = NSApp;
        if app.is_null() { return true; }
        let appearance: *mut AnyObject = msg_send![app, effectiveAppearance];
        let name: *mut objc2_foundation::NSString = msg_send![appearance, name];
        name.as_ref().is_none_or(|s| s.to_string().contains("Dark"))
    }
}

#[cfg(target_os = "ios")]
fn device_dark() -> bool {
    use objc2::{class, msg_send, runtime::AnyObject};
    unsafe {
        let screen: *mut AnyObject = msg_send![class!(UIScreen), mainScreen];
        let traits: *mut AnyObject = msg_send![screen, traitCollection];
        let style: isize = msg_send![traits, userInterfaceStyle];
        style == 2
    }
}

#[cfg(windows)]
fn device_dark() -> bool {
    #[link(name = "advapi32")]
    unsafe extern "system" {
        fn RegGetValueA(key: isize, path: *const i8, name: *const i8, flags: u32, kind: *mut u32, data: *mut u32, size: *mut u32) -> i32;
    }
    let mut light = 1;
    unsafe {
        RegGetValueA(0x80000001u32 as i32 as isize, c"Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize".as_ptr(),
            c"AppsUseLightTheme".as_ptr(), 0x10, std::ptr::null_mut(), &mut light, &mut 4) == 0 && light == 0
    }
}

#[cfg(not(any(target_vendor = "apple", windows)))]
fn device_dark() -> bool {
    use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
    static DARK: AtomicBool = AtomicBool::new(true);
    static BUSY: AtomicBool = AtomicBool::new(false);
    if !BUSY.swap(true, Relaxed) {
        std::thread::spawn(|| {
            if let Ok(output) = std::process::Command::new("gdbus").args(["call", "--session", "--timeout", "3",
                "--dest", "org.freedesktop.portal.Desktop", "--object-path", "/org/freedesktop/portal/desktop",
                "--method", "org.freedesktop.portal.Settings.Read", "org.freedesktop.appearance", "color-scheme"]).output()
                && output.status.success() {
                DARK.store(String::from_utf8_lossy(&output.stdout).contains("uint32 1"), Relaxed);
            }
            BUSY.store(false, Relaxed);
        });
    }
    DARK.load(Relaxed)
}
