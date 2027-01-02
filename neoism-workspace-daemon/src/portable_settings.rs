//! Local-first preferences, invoked only by the authenticated office link.
//! Concurrent versions stay in a multi-value register until a local edit
//! observes and supersedes them. Neither clocks nor values use wall time.
use anyhow::{ensure, Context, Result};
use neoism_agent_service_api::server_registry::{config_directory, state_for};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
};

#[path = "portable_settings/config.rs"]
mod config;
#[path = "portable_settings/store.rs"]
mod store;

const MAX: usize = 64 * 1024;
type Clock = BTreeMap<String, u64>;
type Preferences = BTreeMap<Key, Value>;

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord)]
enum Key {
    #[serde(rename = "agent.model")]
    Model,
    #[serde(rename = "agent.variant")]
    Effort,
    #[serde(rename = "appearance.chat-font-family")]
    Font,
    #[serde(rename = "appearance.agent-focused-view")]
    Focus,
    #[serde(rename = "appearance.agent-turn-at-top")]
    Top,
}
const KEYS: [Key; 5] = [Key::Model, Key::Effort, Key::Font, Key::Focus, Key::Top];

#[derive(Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct Revision {
    clock: Clock,
    // A null revision is an explicit tombstone, not an unset default.
    value: Value,
}

#[derive(Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct Envelope {
    version: u8,
    keys: BTreeMap<Key, Vec<Revision>>,
}

fn dominates(a: &Clock, b: &Clock) -> bool {
    b.iter().all(|(id, n)| a.get(id).is_some_and(|v| v >= n))
}

impl Envelope {
    fn encode(&self) -> Result<Vec<u8>> {
        ensure!(self.version == 1, "Unsupported preferences version");
        for (&key, rows) in &self.keys {
            ensure!(
                (1..=32).contains(&rows.len()),
                "Invalid preference siblings"
            );
            for (i, row) in rows.iter().enumerate() {
                ensure!(key.valid(&row.value), "Invalid portable preference");
                ensure!(
                    (1..=64).contains(&row.clock.len())
                        && row.clock.iter().all(|(id, n)| {
                            id.len() == 32
                                && id.bytes().all(|b| {
                                    b.is_ascii_hexdigit() && !b.is_ascii_uppercase()
                                })
                                && (1..=i64::MAX as u64).contains(n)
                        }),
                    "Invalid preference clock"
                );
                ensure!(
                    rows[..i]
                        .iter()
                        .all(|other| !dominates(&other.clock, &row.clock)
                            && !dominates(&row.clock, &other.clock)),
                    "Redundant preference revision"
                );
            }
        }
        let data = serde_json::to_vec(self)?;
        ensure!(data.len() <= MAX, "Preferences exceed wire limit");
        Ok(data)
    }

    fn join(&mut self, incoming: Self, origin: &str) -> Result<()> {
        for (key, remote) in incoming.keys {
            let local = self.keys.entry(key).or_default();
            let issued = local
                .iter()
                .filter_map(|r| r.clock.get(origin))
                .max()
                .copied()
                .unwrap_or(0);
            for next in remote {
                ensure!(
                    next.clock.get(origin).copied().unwrap_or(0) <= issued,
                    "Unissued local revision"
                );
                if let Some(old) = local.iter().find(|r| dominates(&r.clock, &next.clock))
                {
                    ensure!(
                        old.clock != next.clock || old.value == next.value,
                        "Conflicting revision identity"
                    );
                    continue;
                }
                local.retain(|r| !dominates(&next.clock, &r.clock));
                local.push(next);
            }
            local.sort_by(|a, b| a.clock.cmp(&b.clock));
        }
        Ok(())
    }
}

#[derive(Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct State {
    origin: String,
    data: Envelope,
    observed: Preferences,
    pending: Preferences,
    // Local only. Save just values replaced by peers, never the config or credentials.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    before: Preferences,
}

impl State {
    fn new() -> Self {
        Self {
            origin: uuid::Uuid::new_v4().simple().to_string(),
            data: Envelope {
                version: 1,
                keys: BTreeMap::new(),
            },
            observed: Preferences::new(),
            pending: Preferences::new(),
            before: Preferences::new(),
        }
    }

    fn observe(&mut self, current: &Preferences) {
        for (&key, value) in current {
            let expected = self.pending.remove(&key);
            let previous = self.observed.insert(key, value.clone());
            if expected.as_ref() == Some(value)
                || previous.as_ref() == Some(value)
                || (previous.is_none() && value.is_null())
            {
                continue;
            }
            // This machine edited the value independently. A later Unsync must
            // preserve that edit, even after another remote write.
            self.before.remove(&key);
            let rows = self.data.keys.entry(key).or_default();
            let mut clock = Clock::new();
            for row in rows.iter() {
                for (id, n) in &row.clock {
                    let count = clock.entry(id.clone()).or_default();
                    *count = (*count).max(*n);
                }
            }
            *clock.entry(self.origin.clone()).or_default() += 1;
            *rows = vec![Revision {
                clock,
                value: value.clone(),
            }];
        }
    }
}

pub(crate) async fn snapshot() -> Result<Vec<u8>> {
    reconcile(None).await
}

pub(crate) async fn merge(bytes: Vec<u8>) -> Result<()> {
    ensure!(bytes.len() <= MAX, "Oversized preferences");
    let incoming: Envelope =
        serde_json::from_slice(&bytes).context("Malformed preferences")?;
    // Both ends emit this canonical format. Reject duplicate keys, aliases and
    // ignored trailing data rather than normalizing ambiguous peer documents.
    ensure!(incoming.encode()? == bytes, "Noncanonical preferences");
    reconcile(Some(incoming)).await?;
    Ok(())
}

async fn reconcile(incoming: Option<Envelope>) -> Result<Vec<u8>> {
    let root = config_directory();
    let path = root.join("config.json");
    let mut cache = store::CACHE.lock().await;
    let config = config::read(&path)?;
    let guard_dir = state_for(&root);
    fs::create_dir_all(&guard_dir)?;
    let lock = fs::File::options()
        .write(true)
        .create(true)
        .truncate(false)
        .open(guard_dir.join("config.lock"))?;
    lock.try_lock().context("Preferences busy")?;
    config.check(&path)?;
    let db =
        store::open(&mut cache, &crate::persistence::resolve_state_dir(None)).await?;
    let old = db.read().await?;
    let mut state = old.clone().unwrap_or_else(State::new);
    let current = config.preferences();
    state.observe(&current);
    if let Some(remote) = incoming {
        state.data.join(remote, &state.origin)?;
    }
    let bytes = state.data.encode()?;
    for (&key, rows) in &state.data.keys {
        let Some(local) = current.get(&key) else {
            continue;
        };
        let desired = &rows[0].value;
        if local == desired || rows.iter().any(|r| r.value != *desired) {
            continue;
        }
        if key == Key::Model && !desired.is_null() && !config.available(desired).await {
            continue;
        }
        state.before.entry(key).or_insert_with(|| local.clone());
        state.pending.insert(key, desired.clone());
    }
    state.pending.retain(|key, _| current.contains_key(key));
    config.check(&path)?;
    if old.as_ref() != Some(&state) {
        db.write(&state).await?;
    }
    if !state.pending.is_empty() {
        config.apply(&path, &state.pending)?;
        state.observed.append(&mut state.pending);
        db.write(&state).await?;
    }
    Ok(bytes)
}

pub(crate) fn require_disabled(path: &Path) -> Result<()> {
    config::read_disabled(path).map(|_| ())
}

/// Called under the same config.lock as reconcile, after All Devices is off.
/// If power fails after apply, a retry sees the restored values and only has
/// to clear the local revision history. An unobserved manual edit wins.
pub(crate) async fn unsync(path: &Path) -> Result<()> {
    let root = crate::persistence::resolve_state_dir(None);
    if !root.join("portable-settings/preferences.db").try_exists()? { return Ok(()); }
    let mut cache = store::CACHE.lock().await;
    let db = store::open(&mut cache, &root).await?;
    let Some(state) = db.read().await? else { return Ok(()) };
    let cfg = config::read_disabled(path)?;
    let current = cfg.preferences();
    let mut updates = Preferences::new();
    for (&key, before) in &state.before {
        let Some(now) = current.get(&key) else { continue };
        if now != before && (state.observed.get(&key) == Some(now) || state.pending.get(&key) == Some(now)) {
            updates.insert(key, before.clone());
        }
    }
    if !updates.is_empty() { cfg.apply(path, &updates)?; }
    let restored = config::read_disabled(path)?.preferences();
    ensure!(updates.iter().all(|(key, value)| restored.get(key) == Some(value)), "Settings changed while restoring");
    db.clear().await
}
