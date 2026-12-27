//! `.neodraw` — a homegrown, Excalidraw-style vector sketch surface.
//!
//! A `.neodraw` file is a JSON [`Scene`]: a z-ordered list of hand-drawn
//! [`Shape`]s (rect / ellipse / line / arrow / freehand / text). It opens
//! in a full interactive [`DrawPane`] editor, and the same [`Scene`] can be
//! rendered read-only inside markdown via a ```draw fence that references a
//! `.neodraw` file.
//!
//! The host supplies rendering, text measurements and platform events.

mod create;
mod edit;
mod geometry;
mod graph_sim;
mod history;
mod input;
mod pane;
mod scene;
mod sidecar;
mod text;
pub mod text_layout;
pub mod toolbar;

pub use create::Draft;
pub use edit::Handle;
pub use geometry::Bounds;
pub use graph_sim::{GraphNode, GraphSim};
pub use history::History;
pub use input::DrawGesture;
pub use pane::{is_neodraw_path, Camera, DrawPane, Tool};
pub use scene::{
    ArrowHead, Color, Scene, Shape, ShapeId, ShapeKind, Style, Vec2, SCENE_VERSION,
};
pub use sidecar::{
    ink_sidecar_path, legacy_ink_sidecar_path, load_ink_layer, migrate_legacy_ink,
    strokes_only, try_load_ink_layer,
};

/// Half-size of a selection handle in screen pixels.
pub const HANDLE_HALF_PX: f32 = 4.5;
