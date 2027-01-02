//! Ephemeral last round per link. Only the exchange owns the terminal state;
//! a cancelled blocking engine cannot resurrect a report or finish a retry.
use neoism_protocol::sync_progress::{Batch, Replicas, Round, Snapshot, State};
use parking_lot::Mutex;
use std::{
    collections::BTreeMap,
    sync::{
        Arc, LazyLock,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

type Row<T> = Arc<Mutex<(Instant, Round<T>)>>;
#[derive(Default)]
pub(crate) struct Recent<T>(Mutex<BTreeMap<String, Row<T>>>);

pub(crate) static PROJECTS: LazyLock<Recent<Batch>> = LazyLock::new(Default::default);
pub(crate) static REPLICAS: LazyLock<Recent<Replicas>> = LazyLock::new(Default::default);

pub(crate) fn snapshot() -> Snapshot {
    let now = Instant::now();
    Snapshot {
        projects: PROJECTS.read_at(now),
        replicas: REPLICAS.read_at(now),
    }
}

impl<T: Default + Clone> Recent<T> {
    pub fn start(&self, peer: &str) -> Run<T> {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let row = Arc::new(Mutex::new((
            Instant::now(),
            Round {
                round: NEXT.fetch_add(1, Ordering::Relaxed),
                age_ms: 0,
                state: State::Discovering,
                progress: T::default(),
            },
        )));
        let mut rows = self.0.lock();
        rows.insert(peer.to_owned(), row.clone());
        if rows.len() > 32 {
            let oldest = rows
                .iter()
                .min_by_key(|(_, r)| r.lock().0)
                .unwrap()
                .0
                .clone();
            rows.remove(&oldest);
        }
        Run(Meter(row))
    }

    pub fn forget(&self, peer: &str) {
        self.0.lock().remove(peer);
    }

    pub fn clear(&self) {
        self.0.lock().clear();
    }

    pub(crate) fn read_at(&self, now: Instant) -> Vec<Round<T>> {
        let mut result: Vec<_> = self
            .0
            .lock()
            .values()
            .filter_map(|row| {
                let row = row.lock();
                let age = now.saturating_duration_since(row.0);
                if age >= Duration::from_secs(120) {
                    return None;
                }
                let mut report = row.1.clone();
                report.age_ms = age.as_millis() as u64;
                if age >= Duration::from_secs(45) {
                    report.state = State::Stale;
                }
                Some(report)
            })
            .collect();
        result.sort_by_key(|r| r.round);
        result
    }
}

pub(crate) struct Run<T>(pub Meter<T>);
#[derive(Clone)]
pub(crate) struct Meter<T>(Row<T>);

impl<T> Meter<T> {
    pub fn update(&self, change: impl FnOnce(&mut T)) {
        let mut row = self.0.lock();
        if matches!(row.1.state, State::Discovering | State::Active) {
            change(&mut row.1.progress);
            row.1.state = State::Active;
            row.0 = Instant::now();
        }
    }
}

impl<T> Run<T> {
    pub fn observed(self) {
        let mut row = self.0.0.lock();
        row.1.state = State::Observed;
        row.0 = Instant::now();
    }
}

impl<T> Drop for Run<T> {
    fn drop(&mut self) {
        let mut row = self.0.0.lock();
        if row.1.state != State::Observed {
            row.1.state = State::Interrupted;
            row.0 = Instant::now();
        }
    }
}
