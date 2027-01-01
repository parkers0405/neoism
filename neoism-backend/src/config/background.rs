//! Background selection, catalog discovery and durable JSONC persistence.
use super::Config;
use serde::{Deserialize, Serialize};
use std::path::Path;

#[derive(Clone, Copy, Serialize, Deserialize, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum BackgroundImageFit {
    #[default]
    Cover,
    Contain,
}

#[derive(Clone, Serialize, Deserialize, Debug, PartialEq)]
#[serde(default, rename_all = "kebab-case")]
pub struct ImageProperties {
    pub path: String,
    pub opacity: f32,
    #[serde(deserialize_with = "deserialize_image_blur")]
    pub blur: f32,
    pub fit: BackgroundImageFit,
    pub position_x: f32,
    pub position_y: f32,
}

impl Default for ImageProperties {
    fn default() -> Self {
        Self {
            path: String::new(),
            opacity: 1.0,
            blur: 0.0,
            fit: BackgroundImageFit::default(),
            position_x: 0.5,
            position_y: 0.5,
        }
    }
}

fn deserialize_image_blur<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<f32, D::Error> {
    let blur = f32::deserialize(deserializer)?;
    if (0.0..=100.0).contains(&blur) {
        Ok(blur)
    } else {
        Err(serde::de::Error::custom(
            "image blur must be between 0 and 100 pixels",
        ))
    }
}

/// Pack assets have already been resolved by the backend pack loader.
pub type ResolvedMashUpPack = super::mashup::MashupPack;

#[derive(Clone, Debug, PartialEq)]
pub enum BackgroundSelection {
    Inherit,
    None,
    Image(ImageProperties),
}

/// Disabled wins over an explicit image, which wins over the supplied pack.
/// This never loads the active pack again.
pub fn resolve_background(
    config: &Config,
    pack: Option<&ResolvedMashUpPack>,
) -> Option<ImageProperties> {
    if config.ui.window.background_image_disabled {
        return None;
    }
    let configured = config.ui.window.background_image.as_ref();
    if let Some(image) = configured.filter(|image| !image.path.trim().is_empty()) {
        return Some(normalize_image(image, &super::config_dir_path()));
    }
    let mut image = pack.and_then(|pack| pack.wallpaper.clone())?;
    // Settings can adjust blur and framing without replacing the inherited pack image.
    if let Some(framing) = configured {
        image.blur = framing.blur;
        image.fit = framing.fit;
        image.position_x = framing.position_x;
        image.position_y = framing.position_y;
    }
    Some(normalize_image(&image, &super::config_dir_path()))
}

mod catalog;
pub use catalog::BackgroundEntry;
use catalog::normalize_image;

fn entries_at(config: &Config, base: &Path, packs: &[ResolvedMashUpPack]) -> Vec<BackgroundEntry> {
    let packs=packs.iter().map(|pack|catalog::PackWallpaper{id:pack.id.clone(),name:pack.name.clone(),description:pack.description.clone(),wallpaper:pack.wallpaper.clone()}).collect::<Vec<_>>();
    catalog::entries_at(config.ui.window.background_image.as_ref(), base, &packs)
}

/// Discover config-dir/bg, declared pack wallpapers, and the explicit image.
/// Missing directories or invalid pack manifests do not fail the catalog.
pub fn background_entries(config: &Config) -> Vec<BackgroundEntry> {
    entries_at(
        config,
        &super::config_dir_path(),
        &super::mashup::load_mashup_packs(),
    )
}

fn selection_updates(
    selection: &BackgroundSelection,
) -> std::io::Result<Vec<(&'static str, serde_json::Value)>> {
    let (disabled, image) = match selection {
        BackgroundSelection::Inherit => (false, serde_json::Value::Null),
        BackgroundSelection::None => (true, serde_json::Value::Null),
        BackgroundSelection::Image(image) => {
            if ![image.opacity, image.position_x, image.position_y]
                .into_iter()
                .all(f32::is_finite)
            {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "background opacity and position must be finite",
                ));
            }
            if !image.blur.is_finite() || !(0.0..=100.0).contains(&image.blur) {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "background image blur must be finite and between 0 and 100",
                ));
            }
            (
                false,
                serde_json::to_value(image).map_err(std::io::Error::other)?,
            )
        }
    };
    Ok(vec![
        ("ui.window.background-image-disabled", disabled.into()),
        ("ui.window.background-image", image),
    ])
}

/// Atomically write both selection fields, retaining unrelated JSONC comments.
pub fn write_background_selection(
    selection: &BackgroundSelection,
) -> std::io::Result<()> {
    super::write_settings(&selection_updates(selection)?)
}
