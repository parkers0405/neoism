//! Ghostty owns the parser, screen, scrollback, Unicode and replies. The Rune block
//! terminal reads cell runs and tracked marks through this libghostty-vt adapter.

#[cfg(not(target_os = "ios"))]
mod desktop;
#[cfg(not(target_os = "ios"))]
pub use desktop::{Vt, verify};
#[cfg(target_os = "ios")]
mod ios;
#[cfg(target_os = "ios")]
pub use ios::{Vt, verify};

/// One styled run of a captured row: `text` starts at cell `col` and spans `width` cells.
#[derive(Clone, Debug, PartialEq)]
pub struct Run {
    pub text: String,
    pub col: usize,
    pub width: usize,
    /// `0xRRGGBB`, or `None` for the theme default.
    pub fg: Option<u32>,
    pub bg: Option<u32>,
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
}

pub type Row = Vec<Run>;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Position {
    /// Absolute screen row (scrollback included).
    pub row: u64,
    pub col: u16,
    pub alt: bool,
}

/// What a viewport read returns: the visible rows and the cursor (when shown).
pub struct Screen {
    pub rows: Vec<Row>,
    pub cursor: Option<Cursor>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Cursor {
    pub col: u16,
    pub row: u16,
    pub shape: CursorShape,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CursorShape {
    Block,
    Beam,
    Underline,
}

/// A named key for the encoder ("enter", "up", "a", "f5", ...).
pub struct KeyInput<'a> {
    pub key: &'a str,
    /// The text the key types, if any (already shifted).
    pub text: &'a str,
    pub shift: bool,
    pub ctrl: bool,
    pub alt: bool,
    pub logo: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MouseAction {
    Press,
    Release,
    Motion,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MouseButton {
    Left,
    WheelUp,
    WheelDown,
}

pub struct MouseInput {
    pub action: MouseAction,
    pub button: Option<MouseButton>,
    pub col: u16,
    pub row: u16,
    pub ctrl: bool,
    pub alt: bool,
}

#[derive(Clone)]
/// Theme colours for the 16 ANSI slots plus default foreground/background, as `0xRRGGBB`.
pub struct Colors {
    pub palette: [u32; 16],
    pub fg: u32,
    pub bg: u32,
}

/// Text of a captured row with trailing blanks trimmed.
pub fn row_text(row: &[Run]) -> String {
    let mut text = String::new();
    let mut col = 0;
    for run in row {
        text.extend(std::iter::repeat_n(' ', run.col.saturating_sub(col)));
        text.push_str(&run.text);
        col = run.col + run.width;
    }
    text.trim_end().to_owned()
}

/// Whether a row shows anything (ink or a coloured background).
pub fn row_visible(row: &[Run]) -> bool {
    row.iter().any(|r| !r.text.trim().is_empty() || r.bg.is_some())
}