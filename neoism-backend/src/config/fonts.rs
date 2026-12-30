use serde::{Deserialize, Serialize};

#[inline]
pub fn default_font_size() -> f32 {
    14.
}

#[derive(Debug, Serialize, Deserialize, PartialEq, Clone)]
pub struct FontConfig {
    #[serde(default = "default_font_size")]
    pub size: f32,
    #[serde(default = "Option::default")]
    pub family: Option<String>,
    /// Global base weight (100–900).
    #[serde(default = "Option::default")]
    pub weight: Option<u16>,
}

impl Default for FontConfig {
    fn default() -> FontConfig {
        FontConfig {
            size: default_font_size(),
            family: None,
            weight: None,
        }
    }
}