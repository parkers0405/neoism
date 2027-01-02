use super::engine::Measurement;
use crate::sync_progress::Meter;
use neoism_protocol::sync_progress::{Batch, Phase};

impl Meter<Batch> {
    pub fn batch(&self, matching: Option<usize>, selected: usize) {
        self.update(|b| {
            b.matching = matching;
            b.batch_total = Some(selected);
        });
    }

    pub fn project(&self) {
        self.update(|b| b.started.push(Default::default()));
    }

    // The transport runs one project at a time per batch, awaiting the
    // blocking engine before advancing. An error aborts the entire batch.
    pub fn measure(&self, event: Measurement) {
        use Measurement::*;
        self.update(|batch| {
            let Some(p) = batch.started.last_mut() else {
                return;
            };
            match event {
                FastForward => p.phase = Phase::FastForward,
                Scanning => {
                    if p.phase != Phase::FastForward {
                        p.git_bytes.total = Some(0);
                    }
                    p.phase = Phase::Scanning;
                }
                Scanned(n) => p.scanned_files = Some(n),
                Baseline(present) => p.had_baseline = Some(present),
                Payload(n) if p.phase == Phase::FastForward => {
                    p.git_bytes.total = Some(n)
                }
                Transferred(n) if p.phase == Phase::FastForward => p.git_bytes.done += n,
                Payload(n) => {
                    p.phase = Phase::Transferring;
                    p.worktree_bytes.total = Some(n);
                }
                Transferred(n) => p.worktree_bytes.done += n,
                Target(n) => p.verified_files.total = Some(n),
                Applying(n) => {
                    p.phase = Phase::Applying;
                    p.applied_paths.total = Some(n);
                }
                Applied(n) => p.applied_paths.done += n,
                Verifying => p.phase = Phase::Verifying,
            }
        });
    }

    pub fn result(&self, state: &str) {
        self.update(|batch| {
            let Some(p) = batch.started.last_mut() else {
                return;
            };
            p.phase = match (state, p.verified_files.total) {
                ("synced", Some(n)) => {
                    p.verified_files.done = n;
                    Phase::Verified
                }
                ("conflict", _) => Phase::Conflict,
                _ => Phase::Paused,
            };
        });
    }
}
