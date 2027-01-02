//! Both sides run this protocol after the transport checks pairing and enrollment.
use anyhow::{ensure, Result};
use std::path::Path;

pub(crate) enum Measurement {
    FastForward,
    Scanning,
    Scanned(usize),
    Baseline(bool),
    Payload(usize),
    Transferred(usize),
    Target(usize),
    Applying(usize),
    Applied(usize),
    Verifying,
}

pub(crate) trait Wire {
    fn observe(&self, _event: Measurement) {}
    // Local diagnostics only: never include filesystem details in peer frames.
    #[cfg(windows)]
    fn local_setup_error(&self, _error: &anyhow::Error) {}
    fn send(&mut self, frame: Vec<u8>) -> Result<()>;
    fn recv(&mut self) -> Result<Vec<u8>>;
}

#[cfg(any(target_os = "macos", target_os = "linux", windows))]
#[path = "engine/live.rs"]
mod live;

pub(super) fn unsync(state: &Path) -> Result<()> {
    #[cfg(any(target_os = "macos", target_os = "linux", windows))]
    return live::undo::restore(state);
    #[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
    {
        ensure!(!state.try_exists()?, "Project restore unavailable on this platform");
        Ok(())
    }
}

pub(crate) fn reconcile(
    root: &Path,
    repo_key: &str,
    peer_id: &str,
    state_dir: &Path,
    initiator: bool,
    wire: &mut dyn Wire,
) -> Result<(String, String)> {
    ensure!(
        !peer_id.is_empty() && !repo_key.is_empty(),
        "Missing sync identity"
    );
    #[cfg(any(target_os = "macos", target_os = "linux", windows))]
    return live::run(root, repo_key, peer_id, state_dir, initiator, wire);
    #[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
    {
        let _ = (root, state_dir, initiator, wire);
        Ok((
            "paused".into(),
            "Safe filesystem updates unavailable on this platform".into(),
        ))
    }
}
