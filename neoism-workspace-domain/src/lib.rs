//! Workspace algorithms shared by server and clients, without a UI runtime.

pub mod agent;
pub use neoism_crdt as crdt;
pub mod git;
pub mod lsp;
pub mod syntax;