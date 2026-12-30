//! Device-local pictures and settings. The paired workspace never receives either.
use crate::{app::App, palette::backgrounds::{self, Choice}, ui::wallpaper::Wallpaper};
use rune::Tx;
use serde_json::{Value, json};
#[cfg(not(target_os = "ios"))]
use std::io::Read;
use std::{path::{Path, PathBuf}, sync::{Arc, Mutex}};

const WINDOW: &str = "ui.window.";
const IMAGE: &str = "background-image";
const DISABLED: &str = "background-image-disabled";
const MAX_BYTES: usize = 32 * 1024 * 1024;

type ImportResult = Result<PathBuf, String>;

#[derive(Default)]
pub(crate) struct State {
    pub config: Value,
    pub error: Option<String>,
    pub busy: bool,
    result: Arc<Mutex<Option<ImportResult>>>,
}

fn directory() -> PathBuf {
    let root = crate::config::dir();
    let legacy = root.join("mobile-backgrounds");
    let assets = root.join("assets/mobile");
    if legacy.join("bg").is_dir() && !assets.exists() {
        if std::fs::create_dir_all(root.join("assets")).and_then(|_| std::fs::rename(&legacy, &assets)).is_err() {
            return legacy;
        }
    }
    assets
}

pub(crate) fn catalog() -> Vec<backgrounds::Background> {
    backgrounds::catalog(&directory(), None)
}

impl App {
    pub(crate) fn load_mobile_background(&mut self) {
        let local = crate::config::read();
        let mobile = &local["mobile"];
        self.mobile_backgrounds.config = json!({"ui": {"window": {
            "background-image": mobile[IMAGE], "background-image-disabled": mobile[DISABLED]
        }}});
        // Resolve against the current sandbox; iOS can change its absolute container path.
        if let Some(name) = self.mobile_backgrounds.config["ui"]["window"][IMAGE]["path"].as_str()
            .and_then(|path| Path::new(path).file_name()).map(|name| {
                let path = directory().join("bg").join(name);
                if path.is_file() { path } else { crate::config::dir().join("mobile-backgrounds/bg").join(name) }
            }) {
            self.mobile_backgrounds.config["ui"]["window"][IMAGE]["path"] = json!(name);
        }
        self.wallpaper = Wallpaper::from_config(&self.mobile_backgrounds.config);
    }

    fn update_mobile_background(&mut self, commit: bool) {
        let config = &self.mobile_backgrounds.config;
        self.wallpaper = Wallpaper::from_config(config);
        if let Some(settings) = self.settings.as_mut() {
            for key in [IMAGE, DISABLED] { settings.set_local(&format!("{WINDOW}{key}"), config["ui"]["window"][key].clone()); }
            settings.background_choice = None;
        }
        if commit {
            let window = &config["ui"]["window"];
            let result = crate::config::update_at(&crate::config::dir(), &[
                ("mobile.background-image", window[IMAGE].clone()),
                ("mobile.background-image-disabled", window[DISABLED].clone()),
            ]);
            self.mobile_backgrounds.error = result.err().map(|err| format!("Couldn't save background settings: {err}"));
        }
    }

    pub(crate) fn toggle_mobile_background(&mut self) {
        let window = &mut self.mobile_backgrounds.config["ui"]["window"];
        if !window[IMAGE]["path"].is_string() { return; }
        window[DISABLED] = json!(window[DISABLED].as_bool() != Some(true));
        self.update_mobile_background(true);
    }

    pub(crate) fn choose_mobile_background(&mut self, choice: Choice) {
        let window = &mut self.mobile_backgrounds.config["ui"]["window"];
        match choice {
            Choice::Image(path) => {
                window[IMAGE]["path"] = json!(path);
                window[DISABLED] = json!(false);
            }
            _ => window[DISABLED] = json!(true),
        }
        self.update_mobile_background(true);
    }

    pub(crate) fn set_mobile_background_field(&mut self, field: &str, value: Value, commit: bool) {
        let image = &mut self.mobile_backgrounds.config["ui"]["window"][IMAGE];
        image[field] = value;
        self.update_mobile_background(commit);
    }

    pub(crate) fn poll_background_import(&mut self) -> bool {
        let Some(result) = self.mobile_backgrounds.result.lock().unwrap().take() else { return false };
        self.mobile_backgrounds.busy = false;
        match result {
            Ok(path) => {
                if self.uses_shared_desktop_settings() {
                    let image = Choice::Image(path);
                    self.choose_background(image);
                    if let Some(settings) = self.settings.as_mut() {
                        settings.backgrounds = backgrounds::catalog(&crate::config::dir(), self.wallpaper.path.as_deref().and_then(Path::to_str));
                        settings.background_hover = None;
                    }
                    return true;
                }
                if let Some(settings) = self.settings.as_mut() {
                    settings.backgrounds = catalog();
                    settings.background_hover = None;
                }
                self.choose_mobile_background(Choice::Image(path));
            }
            Err(error) => self.mobile_backgrounds.error = Some(error),
        }
        true
    }

    fn import_background(&mut self, source: Source) {
        if self.mobile_backgrounds.busy { return; }
        self.mobile_backgrounds.busy = true;
        self.mobile_backgrounds.error = None;
        let result = self.mobile_backgrounds.result.clone();
        let wake = self.waker.clone();
        let destination = if self.uses_shared_desktop_settings() { crate::config::dir().join("assets/backgrounds") } else { directory().join("bg") };
        std::thread::spawn(move || {
            *result.lock().unwrap() = Some(import_into(source, &destination).map_err(|e| format!("Couldn't import picture: {e}")));
            if let Some(wake) = wake { wake(); }
        });
    }

    #[cfg(target_os = "ios")]
    pub(crate) fn import_background_photo(&mut self, name: String, bytes: Vec<u8>) {
        self.import_background(Source::Bytes(bytes, name));
    }
}

enum Source {
    #[cfg(not(target_os = "ios"))]
    Path(PathBuf),
    #[cfg(target_os = "ios")]
    Bytes(Vec<u8>, String),
}

fn import_into(source: Source, dir: &Path) -> Result<PathBuf, Box<dyn std::error::Error>> {
    let (bytes, name) = match source {
        #[cfg(not(target_os = "ios"))]
        Source::Path(path) => {
            let mut bytes = Vec::new();
            std::fs::File::open(&path)?.take(MAX_BYTES as u64 + 1).read_to_end(&mut bytes)?;
            (bytes, path.file_stem().unwrap_or_default().to_string_lossy().chars().take(80).collect::<String>())
        }
        #[cfg(target_os = "ios")]
        Source::Bytes(bytes, name) => {
            let stem = Path::new(&name).file_stem().and_then(|stem| stem.to_str()).unwrap_or("Picture");
            (bytes, stem.chars().take(80).collect::<String>())
        }
    };
    if bytes.len() > MAX_BYTES { return Err("the file exceeds 32 MB".into()); }
    let mut reader = image::ImageReader::new(std::io::Cursor::new(bytes)).with_guessed_format()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(8192);
    limits.max_image_height = Some(8192);
    limits.max_alloc = Some(256 * 1024 * 1024);
    reader.limits(limits);
    let picture = reader.decode()?.thumbnail(1920, 1920).into_rgba8();
    std::fs::create_dir_all(dir)?;
    let mut file = tempfile::Builder::new().prefix(&format!("{name}-")).suffix(".png").tempfile_in(dir)?;
    picture.write_to(file.as_file_mut(), image::ImageFormat::Png)?;
    let saved = file.keep()?.1;
    Ok(std::fs::canonicalize(&saved).unwrap_or(saved))
}

#[cfg(not(target_os = "ios"))]
pub(super) fn choose_picture(app: &mut App, tx: &mut Tx) {
    app.mobile_backgrounds.error = None;
    let options = rune::FileDialogOptions { title: "Choose a background picture".into(), ..Default::default() }
        .filter("Pictures", &["png", "jpg", "jpeg", "webp", "gif", "bmp"]);
    tx.open_file(options, |app: &mut App, result, _| match result {
        Ok(Some(path)) => app.import_background(Source::Path(path)),
        Ok(None) => {},
        Err(error) => app.mobile_backgrounds.error = Some(error.to_string()),
    });
}

#[cfg(target_os = "ios")]
pub(super) fn choose_picture(app: &mut App, _: &mut Tx) {
    crate::mobile_photo::choose_background(app);
}
