//! `neoism-sync` — CRDT-backed collaborative documents for Neoism.
//!
//! The design goal: "live", "offline-merge", and "multiplayer" are one
//! mechanism. A [`SyncDoc`] is a thin, **document-agnostic** wrapper over
//! a Loro CRDT. It produces and consumes opaque update blobs; every
//! transport (LAN peer, a future cloud relay)
//! just shuttles those blobs. Nothing in the core knows what schema the
//! payload carries.
//!
//! On top of the core sit thin **schemas**:
//! - [`NoteDoc`] — markdown text + an ink layer whose strokes are
//!   anchored to relative text positions, so handwriting follows the
//!   words as the markdown reflows.
//! - A future `CodeDoc` (live collaborative source editing) would embed
//!   the very same [`SyncDoc`] and reuse discovery/transport/presence
//!   wholesale.

mod core;
#[cfg(feature = "lan")]
pub mod discovery;
pub mod export;
pub mod net;
mod note;
mod peer;
mod stroke;
pub mod sync_plan;

pub use core::{SyncDoc, SyncError};
pub use export::{markdown_to_pdf, stable_uuid, RenderedPdf};
pub use net::{NetError, TcpPeer};
pub use note::{NoteDoc, TextEdit};
pub use peer::{PeerId, SyncPeer};
pub use stroke::{Color, Stroke, StrokePoint};
pub use sync_plan::{plan_sync, LocalNote, SyncManifest, SyncOp, SyncRecord};

/// Shared page coordinates for stored ink and rendered notes.
pub const PAGE_WIDTH: f32 = 1404.0;
pub const PAGE_HEIGHT: f32 = 1872.0;
