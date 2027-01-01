//! Authoritative daemon replicas for CRDT-backed editor buffers.
//!
//! The UI/shared crate owns the renderer-neutral Yrs text adapter. This
//! module adds daemon ownership: one authoritative replica per buffer id,
//! plus sync primitives that accept client update bytes and emit the
//! bytes K3/K4 can later broadcast over the websocket service envelope.

use std::collections::HashMap;
use std::sync::Arc;

use neoism_protocol::crdt::{
    CrdtBufferEdit, CrdtBufferId, CrdtBufferUpdate, CrdtClientId, CrdtServerMessage,
    CRDT_DAEMON_CLIENT_ID,
};
use neoism_workspace_domain::crdt::{CrdtTextBuffer, CrdtTextBufferError, CrdtTextEdit};
use parking_lot::Mutex;
use thiserror::Error;

pub mod sync;

/// Derive the daemon-authoritative CRDT buffer id for a file path.
///
/// Wave 5 item 5A keys shared documents by `file://<absolute-path>` so
/// every client (desktop, web, future peer) that opens the same file
/// converges on a single authoritative replica. This is a pure helper so
/// the scheme stays consistent and testable.
pub fn crdt_buffer_id_for_path(path: &std::path::Path) -> String {
    neoism_protocol::host_path::HostPath::new(path.to_string_lossy()).buffer_id()
}

/// Inverse of [`crdt_buffer_id_for_path`]: recover the absolute file
/// path a buffer id was derived from. Returns `None` for buffer ids
/// outside the `file://` scheme (those have no nvim-side counterpart).
pub fn crdt_path_for_buffer_id(buffer_id: &str) -> Option<&str> {
    buffer_id.strip_prefix("file://")
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CrdtBufferSnapshot {
    pub buffer_id: CrdtBufferId,
    pub update_v1: Vec<u8>,
    pub state_vector_v1: Vec<u8>,
    pub text: String,
}

#[derive(Clone)]
pub struct CrdtBufferRegistry {
    inner: Arc<Mutex<HashMap<CrdtBufferId, AuthoritativeCrdtBuffer>>>,
    daemon_client_id: CrdtClientId,
}

impl Default for CrdtBufferRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl CrdtBufferRegistry {
    pub fn new() -> Self {
        Self::with_daemon_client_id(CRDT_DAEMON_CLIENT_ID)
    }

    pub fn with_daemon_client_id(daemon_client_id: CrdtClientId) -> Self {
        Self {
            inner: Arc::new(Mutex::new(HashMap::new())),
            daemon_client_id,
        }
    }

    /// The Yrs client id the daemon's authoritative replicas edit under.
    /// Updates broadcast with this `origin_client_id` came FROM nvim, so
    /// the CRDT→nvim apply path must skip them (echo-loop guard).
    pub fn daemon_client_id(&self) -> CrdtClientId {
        self.daemon_client_id
    }

    /// Open a daemon-authoritative buffer replica.
    ///
    /// Re-opening an existing id is idempotent: the existing CRDT state
    /// wins and the returned snapshot describes that current state.
    pub fn open_buffer(
        &self,
        buffer_id: impl Into<CrdtBufferId>,
        initial_text: impl AsRef<str>,
    ) -> CrdtBufferSnapshot {
        self.open_buffer_with_ownership(buffer_id.into(), initial_text.as_ref(), true)
    }

    pub(super) fn open_buffer_with_ownership(
        &self,
        buffer_id: CrdtBufferId,
        initial_text: &str,
        unknown_owner: bool,
    ) -> CrdtBufferSnapshot {
        let mut inner = self.inner.lock();
        let entry = inner.entry(buffer_id.clone()).or_insert_with(|| {
            AuthoritativeCrdtBuffer::new(
                buffer_id.clone(),
                self.daemon_client_id,
                initial_text.as_ref(),
            )
        });
        entry.unknown_owner |= unknown_owner;
        entry.snapshot_full()
    }

    /// Called only under the hub operation gate, after verifying all leases
    /// and the disk baseline. Legacy registry users cannot be silently evicted.
    pub(super) fn remove_if_clean(&self, id: &str, baseline: &str) -> bool {
        let mut inner = self.inner.lock();
        if !inner.get(id).is_some_and(|buffer| {
            !buffer.unknown_owner && buffer.replica.text() == baseline
        }) {
            return false;
        }
        inner.remove(id);
        true
    }

    pub fn has_buffer(&self, buffer_id: &str) -> bool {
        self.inner.lock().contains_key(buffer_id)
    }

    pub fn text(&self, buffer_id: &str) -> Result<String, CrdtDaemonError> {
        let inner = self.inner.lock();
        let buffer =
            inner
                .get(buffer_id)
                .ok_or_else(|| CrdtDaemonError::UnknownBuffer {
                    buffer_id: buffer_id.to_string(),
                })?;
        Ok(buffer.replica.text())
    }

    pub fn state_vector_v1(&self, buffer_id: &str) -> Result<Vec<u8>, CrdtDaemonError> {
        let inner = self.inner.lock();
        let buffer =
            inner
                .get(buffer_id)
                .ok_or_else(|| CrdtDaemonError::UnknownBuffer {
                    buffer_id: buffer_id.to_string(),
                })?;
        Ok(buffer.replica.state_vector_v1())
    }

    pub fn snapshot_for(
        &self,
        buffer_id: &str,
        remote_state_vector_v1: &[u8],
    ) -> Result<CrdtBufferSnapshot, CrdtDaemonError> {
        self.snapshot_for_with_ownership(buffer_id, remote_state_vector_v1, true)
    }

    pub(super) fn snapshot_for_managed(
        &self,
        buffer_id: &str,
        remote_state_vector_v1: &[u8],
    ) -> Result<CrdtBufferSnapshot, CrdtDaemonError> {
        self.snapshot_for_with_ownership(buffer_id, remote_state_vector_v1, false)
    }

    fn snapshot_for_with_ownership(
        &self,
        buffer_id: &str,
        remote_state_vector_v1: &[u8],
        unknown_owner: bool,
    ) -> Result<CrdtBufferSnapshot, CrdtDaemonError> {
        let mut inner = self.inner.lock();
        let buffer =
            inner
                .get_mut(buffer_id)
                .ok_or_else(|| CrdtDaemonError::UnknownBuffer {
                    buffer_id: buffer_id.to_string(),
                })?;
        // Public snapshot callers can retain the Yrs clocks independently of
        // the socket lifecycle. Only the hub has a managed release contract.
        buffer.unknown_owner |= unknown_owner;
        let update_v1 = if remote_state_vector_v1.is_empty() {
            buffer.replica.encode_full_update_v1()
        } else {
            buffer.replica.encode_diff_v1(remote_state_vector_v1)?
        };
        Ok(CrdtBufferSnapshot {
            buffer_id: buffer.id.clone(),
            update_v1,
            state_vector_v1: buffer.replica.state_vector_v1(),
            text: buffer.replica.text(),
        })
    }

    /// Apply update bytes from a client replica to the authoritative daemon
    /// replica. The accepted update can be forwarded to every other peer.
    pub fn apply_client_update(
        &self,
        update: CrdtBufferUpdate,
    ) -> Result<CrdtBufferUpdate, CrdtDaemonError> {
        let mut inner = self.inner.lock();
        let buffer = inner.get_mut(&update.buffer_id).ok_or_else(|| {
            CrdtDaemonError::UnknownBuffer {
                buffer_id: update.buffer_id.clone(),
            }
        })?;
        buffer.replica.apply_update_v1(&update.update_v1)?;
        Ok(CrdtBufferUpdate {
            buffer_id: update.buffer_id,
            origin_client_id: update.origin_client_id,
            update_v1: update.update_v1,
            state_vector_v1: buffer.replica.state_vector_v1(),
        })
    }

    /// Apply a daemon-originated edit, for example a reconciliation patch
    /// coming back from nvim, and return update bytes for clients.
    pub fn apply_daemon_edit(
        &self,
        buffer_id: &str,
        edit: CrdtBufferEdit,
    ) -> Result<CrdtBufferUpdate, CrdtDaemonError> {
        let mut inner = self.inner.lock();
        let buffer =
            inner
                .get_mut(buffer_id)
                .ok_or_else(|| CrdtDaemonError::UnknownBuffer {
                    buffer_id: buffer_id.to_string(),
                })?;
        let update = buffer.replica.apply_local_edit(to_text_edit(edit))?;
        Ok(CrdtBufferUpdate {
            buffer_id: buffer.id.clone(),
            origin_client_id: update.origin_client_id,
            update_v1: update.update_v1,
            state_vector_v1: update.state_vector_v1,
        })
    }

    pub fn apply_daemon_edits(
        &self,
        buffer_id: &str,
        expected_state_vector_v1: &[u8],
        edits: Vec<CrdtBufferEdit>,
    ) -> Result<CrdtBufferUpdate, CrdtDaemonError> {
        let mut inner = self.inner.lock();
        let buffer =
            inner
                .get_mut(buffer_id)
                .ok_or_else(|| CrdtDaemonError::UnknownBuffer {
                    buffer_id: buffer_id.to_string(),
                })?;
        if !expected_state_vector_v1.is_empty()
            && buffer.replica.state_vector_v1() != expected_state_vector_v1
        {
            return Err(CrdtDaemonError::StaleTransaction {
                buffer_id: buffer_id.to_string(),
            });
        }
        let update = buffer
            .replica
            .apply_local_edits(edits.into_iter().map(to_text_edit))?;
        Ok(CrdtBufferUpdate {
            buffer_id: buffer.id.clone(),
            origin_client_id: update.origin_client_id,
            update_v1: update.update_v1,
            state_vector_v1: update.state_vector_v1,
        })
    }

    pub fn snapshot_message(
        &self,
        buffer_id: &str,
        remote_state_vector_v1: &[u8],
    ) -> Result<CrdtServerMessage, CrdtDaemonError> {
        let snapshot = self.snapshot_for(buffer_id, remote_state_vector_v1)?;
        Ok(CrdtServerMessage::Snapshot {
            buffer_id: snapshot.buffer_id,
            update_v1: snapshot.update_v1,
            state_vector_v1: snapshot.state_vector_v1,
        })
    }
}

struct AuthoritativeCrdtBuffer {
    id: CrdtBufferId,
    replica: CrdtTextBuffer,
    unknown_owner: bool,
}

impl AuthoritativeCrdtBuffer {
    fn new(id: CrdtBufferId, daemon_client_id: CrdtClientId, initial_text: &str) -> Self {
        Self {
            id,
            replica: CrdtTextBuffer::with_text(daemon_client_id, initial_text),
            unknown_owner: false,
        }
    }

    fn snapshot_full(&self) -> CrdtBufferSnapshot {
        CrdtBufferSnapshot {
            buffer_id: self.id.clone(),
            update_v1: self.replica.encode_full_update_v1(),
            state_vector_v1: self.replica.state_vector_v1(),
            text: self.replica.text(),
        }
    }
}

fn to_text_edit(edit: CrdtBufferEdit) -> CrdtTextEdit {
    match edit {
        CrdtBufferEdit::Insert { index, content } => {
            CrdtTextEdit::Insert { index, content }
        }
        CrdtBufferEdit::Delete { index, len } => CrdtTextEdit::Delete { index, len },
        CrdtBufferEdit::Replace {
            index,
            len,
            content,
        } => CrdtTextEdit::Replace {
            index,
            len,
            content,
        },
    }
}

#[derive(Debug, Error)]
pub enum CrdtDaemonError {
    #[error("unknown CRDT buffer: {buffer_id}")]
    UnknownBuffer { buffer_id: String },
    #[error("stale CRDT plugin transaction for buffer: {buffer_id}")]
    StaleTransaction { buffer_id: String },
    #[error(transparent)]
    Buffer(#[from] CrdtTextBufferError),
}
