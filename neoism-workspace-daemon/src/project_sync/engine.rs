//! Both sides run this protocol after the transport checks pairing and enrollment.
use anyhow::{ensure, Result};
use std::path::Path;

pub(crate) trait Wire {
    fn send(&mut self, frame: Vec<u8>) -> Result<()>;
    fn recv(&mut self) -> Result<Vec<u8>>;
}

#[cfg(any(target_os = "macos", target_os = "linux", windows))]
#[path = "engine/live.rs"]
mod live;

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
