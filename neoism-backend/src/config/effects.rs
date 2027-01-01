use serde::{Deserialize, Serialize};

#[derive(Debug, Default, PartialEq, Clone, Serialize, Deserialize)]
pub struct Effects {
    /// Render the cursor with a liquid-glass effect (opt-in).
    #[serde(default, rename = "liquid-glass-cursor")]
    pub liquid_glass_cursor: bool,
    /// Active rail selection material, independent of the keyboard cursor.
    #[serde(default, rename = "liquid-glass-selection")]
    pub liquid_glass_selection: bool,
}
