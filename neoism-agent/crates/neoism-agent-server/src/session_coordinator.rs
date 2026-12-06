use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use tokio::sync::{Mutex, Notify};

use crate::state::SessionRun;

#[derive(Default)]
pub(crate) struct SessionCoordinator {
    entries: Mutex<HashMap<String, Entry>>,
    // Read and advanced only under entries. Global so removed session entries
    // need no retained tombstone to detect idle -> run -> idle snapshot ABA.
    ownership_generation: AtomicU64,
    prompt_admissions: Mutex<HashMap<String, Arc<Mutex<()>>>>,
    context_reconciliations: Mutex<HashMap<String, std::sync::Weak<Mutex<()>>>>,
    #[cfg(test)]
    pub(crate) prompt_admission_started:
        Mutex<HashMap<String, tokio::sync::oneshot::Sender<()>>>,
    #[cfg(test)]
    pub(crate) fail_prompt_after_save: Mutex<std::collections::HashSet<String>>,
    #[cfg(test)]
    pub(crate) queue_snapshot_gates: Mutex<HashMap<String, (
        tokio::sync::oneshot::Sender<()>,
        tokio::sync::oneshot::Receiver<()>,
    )>>,
    // Per-state, per-session handshake: tests must not infer a suspension point
    // from a broadcast event (a ready stub can finish in the same task poll).
    #[cfg(test)]
    pub(crate) compaction_started_gates:
        Mutex<HashMap<String, tokio::sync::oneshot::Receiver<()>>>,
}

struct Entry {
    run: Option<SessionRun>,
    primary_message_id: Option<String>,
    worker: bool,
    pending_wake: bool,
    changed: Arc<Notify>,
}

impl Default for Entry {
    fn default() -> Self {
        Self {
            run: None,
            primary_message_id: None,
            worker: false,
            pending_wake: false,
            changed: Arc::new(Notify::new()),
        }
    }
}

impl SessionCoordinator {
    /// Independent of prompt admission: dispatch also refreshes instructions,
    /// and must not race an admitted steering prompt's epoch read/modify/write.
    pub(crate) async fn context_reconciliation_guard(
        &self,
        session_id: &str,
    ) -> tokio::sync::OwnedMutexGuard<()> {
        let gate = {
            let mut gates = self.context_reconciliations.lock().await;
            gates.retain(|_, gate| gate.strong_count() > 0);
            let entry = gates.entry(session_id.to_owned()).or_default();
            match entry.upgrade() {
                Some(gate) => gate,
                None => {
                    let gate = Arc::new(Mutex::new(()));
                    *entry = Arc::downgrade(&gate);
                    gate
                }
            }
        };
        gate.lock_owned().await
    }

    /// Serialize only prompt initialization, never model or tool execution.
    pub(crate) async fn prompt_admission_guard(
        &self,
        session_id: &str,
    ) -> tokio::sync::OwnedMutexGuard<()> {
        let gate = self
            .prompt_admissions
            .lock()
            .await
            .entry(session_id.to_string())
            .or_default()
            .clone();
        gate.lock_owned().await
    }

    /// Claim the one execution slot for a session. Different session keys do
    /// not contend, while a duplicate caller receives the active run to join
    /// or reject without ever replacing its cancellation handle.
    pub(crate) async fn try_start_run(
        &self,
        session_id: &str,
        run: SessionRun,
    ) -> Result<(), SessionRun> {
        self.try_start_prompt_run(session_id, run, None).await
    }

    pub(crate) async fn try_start_prompt_run(
        &self,
        session_id: &str,
        run: SessionRun,
        primary_message_id: Option<String>,
    ) -> Result<(), SessionRun> {
        let mut entries = self.entries.lock().await;
        let entry = entries.entry(session_id.to_string()).or_default();
        if let Some(active) = &entry.run {
            return Err(active.clone());
        }
        // Install identity with ownership, before Busy publication or handoff.
        entry.primary_message_id = primary_message_id;
        entry.run = Some(run);
        self.ownership_generation.fetch_add(1, Ordering::Relaxed);
        entry.changed.notify_waiters();
        Ok(())
    }

    pub(crate) async fn finish_run(&self, session_id: &str, run_id: &str) -> bool {
        let mut entries = self.entries.lock().await;
        let Some(entry) = entries.get_mut(session_id) else {
            return false;
        };
        if !entry.run.as_ref().is_some_and(|run| run.id == run_id) {
            return false;
        }
        entry.run = None;
        entry.primary_message_id = None;
        self.ownership_generation.fetch_add(1, Ordering::Relaxed);
        entry.changed.notify_waiters();
        if !entry.worker {
            entries.remove(session_id);
        }
        true
    }

    #[cfg(test)]
    pub(crate) async fn abort_run(&self, session_id: &str) -> Option<SessionRun> {
        let mut entries = self.entries.lock().await;
        let entry = entries.get_mut(session_id)?;
        let run = entry.run.take();
        entry.primary_message_id = None;
        if run.is_some() {
            self.ownership_generation.fetch_add(1, Ordering::Relaxed);
        }
        entry.changed.notify_waiters();
        if !entry.worker {
            entries.remove(session_id);
        }
        run
    }

    /// Request cancellation without releasing the execution slot. The owning
    /// run releases it after durable teardown, preventing a follow-up prompt
    /// from racing the still-running store row left by the cancelled run.
    pub(crate) async fn request_abort(&self, session_id: &str) -> Option<SessionRun> {
        self.entries
            .lock()
            .await
            .get(session_id)
            .and_then(|entry| entry.run.clone())
    }

    /// Linearize a synchronous ownership transfer against run replacement. The
    /// caller must also hold execution admission to serialize with session abort.
    pub(crate) async fn with_live_run<T>(
        &self,
        session_id: &str,
        expected: &SessionRun,
        transfer: impl FnOnce() -> T,
    ) -> Option<T> {
        let entries = self.entries.lock().await;
        let run = entries.get(session_id)?.run.as_ref()?;
        if run.id != expected.id || !Arc::ptr_eq(&run.cancel, &expected.cancel)
            || run.cancel.load(Ordering::SeqCst)
        {
            return None;
        }
        Some(transfer())
    }

    /// Coalesce any number of wakes into the existing worker. The durable
    /// queue remains the source of work; this only controls ownership.
    pub(crate) async fn wake(&self, session_id: &str) -> bool {
        let mut entries = self.entries.lock().await;
        let entry = entries.entry(session_id.to_string()).or_default();
        if entry.worker {
            entry.pending_wake = true;
            entry.changed.notify_waiters();
            return false;
        }
        entry.worker = true;
        entry.pending_wake = false;
        entry.changed.notify_waiters();
        true
    }

    /// Called only after a worker observes an empty queue. A wake racing with
    /// that observation makes the same worker loop once more; otherwise its
    /// ownership is released so a later wake starts a new worker.
    pub(crate) async fn finish_worker_cycle(&self, session_id: &str) -> bool {
        let mut entries = self.entries.lock().await;
        let Some(entry) = entries.get_mut(session_id) else {
            return false;
        };
        if entry.pending_wake {
            entry.pending_wake = false;
            entry.changed.notify_waiters();
            return true;
        }
        entry.worker = false;
        entry.changed.notify_waiters();
        if entry.run.is_none() {
            entries.remove(session_id);
        }
        false
    }

    /// A store outage must not spin on an unremovable control. Durable work is
    /// retained; a later admission/restart may retry after the store recovers.
    pub(crate) async fn park_failed_worker(&self, session_id: &str) -> bool {
        // Do not lose an admission racing the failed attempt. Consume at most
        // one coalesced wake, otherwise release ownership until a later wake.
        self.finish_worker_cycle(session_id).await
    }

    /// The active run for a session, if any. This is the single in-memory
    /// authority on run ownership.
    pub(crate) async fn active_run(&self, session_id: &str) -> Option<SessionRun> {
        self.entries
            .lock()
            .await
            .get(session_id)
            .and_then(|entry| entry.run.clone())
    }

    /// Snapshot of every session's active run, for status listings.
    pub(crate) async fn active_runs(&self) -> HashMap<String, SessionRun> {
        self.entries
            .lock()
            .await
            .iter()
            .filter_map(|(session_id, entry)| {
                entry.run.clone().map(|run| (session_id.clone(), run))
            })
            .collect()
    }

    /// Unconditionally install (or replace) a session's run. Test fixtures
    /// simulate pre-existing ownership with this; production claims runs
    /// exclusively through `try_start_run`.
    #[cfg(test)]
    pub(crate) async fn install_run(&self, session_id: &str, run: SessionRun) {
        let mut entries = self.entries.lock().await;
        let entry = entries.entry(session_id.to_string()).or_default();
        entry.run = Some(run);
        entry.primary_message_id = None;
        self.ownership_generation.fetch_add(1, Ordering::Relaxed);
        entry.changed.notify_waiters();
    }

    /// Run identity and the global ownership generation share one lock. The
    /// generation detects complete idle -> run -> idle cycles across store I/O,
    /// even if the session entry was removed, without taking admission locks.
    pub(crate) async fn queue_identity(
        &self,
        session_id: &str,
    ) -> (Option<(String, Option<String>)>, bool, u64) {
        let entries = self.entries.lock().await;
        let generation = self.ownership_generation.load(Ordering::Relaxed);
        let Some(entry) = entries.get(session_id) else {
            return (None, false, generation);
        };
        (
            entry.run.as_ref().map(|run| {
                (run.id.clone(), entry.primary_message_id.clone())
            }),
            entry.worker,
            generation,
        )
    }

    pub(crate) async fn worker_active(&self, session_id: &str) -> bool {
        self.entries
            .lock()
            .await
            .get(session_id)
            .is_some_and(|entry| entry.worker)
    }

    pub(crate) async fn wait_until_idle(&self, session_id: &str) {
        loop {
            let notified = {
                let entries = self.entries.lock().await;
                let Some(entry) = entries.get(session_id) else {
                    return;
                };
                if entry.run.is_none() {
                    return;
                }
                let mut notified = Box::pin(entry.changed.clone().notified_owned());
                notified.as_mut().enable();
                notified
            };
            notified.await;
        }
    }

    pub(crate) async fn wait_until_settled(&self, session_id: &str) {
        loop {
            let notified = {
                let entries = self.entries.lock().await;
                let Some(entry) = entries.get(session_id) else {
                    return;
                };
                if entry.run.is_none() && !entry.worker && !entry.pending_wake {
                    return;
                }
                let mut notified = Box::pin(entry.changed.clone().notified_owned());
                notified.as_mut().enable();
                notified
            };
            notified.await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicBool;

    fn run(id: &str) -> SessionRun {
        SessionRun {
            id: id.to_string(),
            started_at: 1,
            cancel: Arc::new(AtomicBool::new(false)),
        }
    }

    #[tokio::test]
    async fn queue_identity_tracks_only_the_owned_primary() {
        let coordinator = SessionCoordinator::default();
        coordinator
            .try_start_prompt_run("one", run("run-1"), Some("primary-1".into()))
            .await
            .unwrap();
        let first = coordinator.queue_identity("one").await.0;
        assert_eq!(first, Some(("run-1".into(), Some("primary-1".into()))));
        coordinator
            .try_start_prompt_run("one", run("run-2"), Some("primary-2".into()))
            .await
            .expect_err("a rejected claim must not replace primary identity");
        assert_eq!(coordinator.queue_identity("one").await.0, first);
        // Retain the Entry through teardown, exercising identity clearing too.
        assert!(coordinator.wake("one").await);
        assert!(coordinator.finish_run("one", "run-1").await);
        let (identity, worker, generation) = coordinator.queue_identity("one").await;
        assert_eq!((identity, worker), (None, true));
        assert_eq!(generation, 2);
        coordinator.try_start_run("one", run("run-3")).await.unwrap();
        assert_eq!(
            coordinator.queue_identity("one").await.0,
            Some(("run-3".into(), None)),
        );
        assert_eq!(coordinator.queue_identity("one").await.2, 3);
        assert!(coordinator.finish_run("one", "run-3").await);
        assert!(!coordinator.finish_worker_cycle("one").await);
        assert!(coordinator.entries.lock().await.is_empty());
        // Recreating an entry must not reset the snapshot generation.
        coordinator.try_start_run("one", run("run-4")).await.unwrap();
        assert_eq!(coordinator.queue_identity("one").await.2, 5);
    }

    #[tokio::test]
    async fn keyed_runs_join_and_wakes_coalesce() {
        let coordinator = Arc::new(SessionCoordinator::default());
        coordinator
            .try_start_run("one", run("run-1"))
            .await
            .unwrap();
        let active = coordinator
            .try_start_run("one", run("run-2"))
            .await
            .expect_err("same key must return the active run");
        assert_eq!(active.id, "run-1");
        coordinator
            .try_start_run("two", run("run-3"))
            .await
            .unwrap();

        assert!(coordinator.wake("one").await);
        assert!(!coordinator.wake("one").await);
        assert!(coordinator.finish_worker_cycle("one").await);
        assert!(!coordinator.finish_worker_cycle("one").await);

        let waiter = {
            let coordinator = coordinator.clone();
            tokio::spawn(async move { coordinator.wait_until_idle("one").await })
        };
        assert!(coordinator.finish_run("one", "run-1").await);
        tokio::time::timeout(std::time::Duration::from_secs(1), waiter)
            .await
            .expect("idle waiter should be notified")
            .unwrap();
        assert!(coordinator.finish_run("two", "run-3").await);
    }

    #[tokio::test]
    async fn failed_worker_preserves_a_racing_admission_wake() {
        let coordinator = SessionCoordinator::default();
        assert!(coordinator.wake("one").await);
        assert!(!coordinator.wake("one").await);
        assert!(coordinator.park_failed_worker("one").await);
        assert!(coordinator.worker_active("one").await);
        assert!(!coordinator.park_failed_worker("one").await);
        assert!(!coordinator.worker_active("one").await);
        assert!(coordinator.wake("one").await);
    }

    #[tokio::test]
    async fn settled_wait_includes_the_queue_worker_lifetime() {
        let coordinator = Arc::new(SessionCoordinator::default());
        assert!(coordinator.wake("one").await);
        let waiter = tokio::spawn({
            let coordinator = coordinator.clone();
            async move { coordinator.wait_until_settled("one").await }
        });
        tokio::task::yield_now().await;
        assert!(!waiter.is_finished());
        assert!(!coordinator.finish_worker_cycle("one").await);
        tokio::time::timeout(std::time::Duration::from_secs(1), waiter)
            .await
            .expect("settled waiter should finish with the worker")
            .unwrap();
    }
}
