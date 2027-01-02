//! Local observations, not a device inventory or a global completion signal.
//! No observation means unknown. Never sum independent links or successive rounds.
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Snapshot {
    pub projects: Vec<Round<Batch>>,
    pub replicas: Vec<Round<Replicas>>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Round<T> {
    /// Daemon-local sequence, not a peer identifier.
    pub round: u64,
    pub age_ms: u64,
    /// Interrupted/stale supersede all nested phase states.
    pub state: State,
    pub progress: T,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    Discovering,
    Active,
    /// Exchange returned normally, possibly with conflicts, pauses or more work.
    Observed,
    Interrupted,
    Stale,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Batch {
    /// Only the initiator knows the full intersection before batch rotation.
    pub matching: Option<usize>,
    pub batch_total: Option<usize>,
    pub started: Vec<Project>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Project {
    pub phase: Phase,
    /// Local baseline at the start of worktree reconciliation, not peer state.
    pub had_baseline: Option<bool>,
    /// Local worktree manifest, not necessarily the final target.
    pub scanned_files: Option<usize>,
    /// Unique payload bytes in both directions, excluding metadata. Received
    /// blobs count only after validation. Not evidence of peer application.
    pub git_bytes: Units,
    pub worktree_bytes: Units,
    /// Local worktree changes (including deletions), excluding Git fast-forward.
    pub applied_paths: Units,
    /// Final worktree manifest, credited only on successful reconciliation.
    pub verified_files: Units,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    #[default]
    Discovering,
    FastForward,
    Scanning,
    Transferring,
    Applying,
    Verifying,
    Verified,
    Paused,
    Conflict,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Units {
    pub done: usize,
    pub total: Option<usize>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Replicas {
    /// Incoming catalog streams at the advertised cursor, not message counts.
    /// A partial page does not count. Unsupported/unobserved totals stay null.
    pub history: Units,
    pub cabinet: Units,
    pub preferences: Preferences,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Preferences {
    #[default]
    Unknown,
    Exchanging,
    /// Local merge only. There is no remote merge receipt.
    Merged,
    Unavailable,
}
