use super::background::ImageProperties;
use serde::{Deserialize, Serialize};

#[derive(Default, PartialEq, Serialize, Deserialize, Clone, Debug)]
pub struct Window {
    #[serde(default, rename = "background-image")]
    pub background_image: Option<ImageProperties>,
    /// Suppress both explicit images and the active pack's wallpaper.
    #[serde(default, rename = "background-image-disabled")]
    pub background_image_disabled: bool,
}
