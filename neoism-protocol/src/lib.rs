//! `neoism-protocol` — pure, dependency-light wire-format crate.
//!
//! This crate intentionally contains no I/O and no async runtime; it just
//! defines the serializable message shapes shared between the neoism client
//! and the workspace daemon.

pub mod agent;
pub mod all_devices;
pub mod office_sync;
pub mod sync_progress;
pub mod auth;
pub mod config;
pub mod config_intelligence;
pub mod jsonc_edit;
pub mod crdt;
pub mod cursor;
pub mod diagnostics;
pub mod database;
pub mod editor;
pub mod files;
pub mod git;
pub mod host_path;
pub mod issue;
pub mod ide_tools;
pub mod pairing;
pub mod plugin_resource;
pub mod pull_request;
pub mod pty;
pub mod search;
pub mod workspace;

pub use crdt::{
    CrdtBufferEdit, CrdtBufferId, CrdtBufferUpdate, CrdtClientId, CrdtClientMessage,
    CrdtCompactionStatus, CrdtCursorPosition, CrdtEditTransaction, CrdtPeerPresence,
    CrdtPresenceColor, CrdtPresencePeerId, CrdtPresenceUpdate, CrdtSelectionRange,
    CrdtServerMessage, CrdtSyncEnvelope, CrdtTextOffset,
};
pub use cursor::{
    CursorOverlayClientMessage, CursorOverlayServerMessage, CursorShape, YankFlashRegion,
};
pub use diagnostics::{
    DiagnosticItem as LspDiagnosticItem, DiagnosticRelatedInformation,
    DiagnosticsClientMessage, DiagnosticsServerMessage, LspState, RouteId,
};
pub use workspace::{
    ClipboardPayload, EditorSurfaceSummary, HostSummary, PaneFocusDir, PaneLayoutOp,
    PaneSplitAxis, PaneSplitPlacement, ProjectRootSummary, SessionSummary,
    WorkplacePreferences, WorkspaceAction, WorkspaceClientMessage,
    WorkspaceServerMessage, WorkspaceSummary, WorkspaceTabSummary,
};
