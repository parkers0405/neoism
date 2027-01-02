//! Desktop personal-history replication. No project file-sync plane, prompt
//! route, appointment mutation or remote choice of a local path.
mod pairing;
mod store;
mod timeline;
mod trust;
mod unsync;
mod wire;

pub(crate) use unsync::unsync;
pub(crate) use store::revoke;

use anyhow::{Result, ensure};
use neoism_protocol::office_sync::{Entry, Operation, Record, Reply};
use neoism_protocol::all_devices::{Feature, Policy};
use parking_lot::Mutex;
use sha2::{Digest, Sha256};
use std::{collections::{BTreeMap, BTreeSet}, path::{Path, PathBuf}, sync::LazyLock, time::Duration};
use tokio::time::{sleep, timeout};

pub(crate) use pairing::{enabled, policy};
pub(crate) const PROTOCOL: &str = "neoism.office-sync.v1";
pub(crate) const WORKSPACE_PROTOCOL: &str = "neoism.office-sync.v3";
pub(crate) const VERSION: &str = "x-neoism-replica-version";
pub(crate) use trust::desktop;
pub(crate) const LIMIT: usize = 512 * 1024;
const ROUND: Duration = Duration::from_secs(60);
static ACTIVE: LazyLock<Mutex<BTreeSet<String>>> = LazyLock::new(Default::default);
static OUTBOUND: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(3);

pub(crate) fn peer(token: &str) -> String {
    peer_digest(&Sha256::digest(token))
}

pub(crate) fn peer_digest(hash: &[u8]) -> String {
    format!("{:x}", Sha256::new().chain_update(b"neoism/office-sync/v1\0").chain_update(hash).finalize())
}

pub(super) fn workspace_peers() -> Vec<String> {
    if !policy().allows(Feature::History) { return vec![]; }
    let saved = pairing::devices().into_values().filter(|d| d.grant.is_some()).map(|d| d.peer);
    let granted = crate::server::mobile_device::office_upgrade::grants().into_iter()
        .filter_map(|(id, _, grant)| grant.map(|_| id));
    saved.chain(granted).collect::<BTreeSet<_>>().into_iter().collect()
}

struct Lease(String);
impl Lease {
    fn acquire(peer: &str) -> Result<Self> {
        let mut active = ACTIVE.lock();
        ensure!(active.len() < 8 && active.insert(peer.into()));
        Ok(Self(peer.to_owned()))
    }
}
impl Drop for Lease {
    fn drop(&mut self) { ACTIVE.lock().remove(&self.0); }
}

pub(crate) struct Task(tokio::task::JoinHandle<()>);
impl Drop for Task {
    fn drop(&mut self) { self.0.abort(); }
}

pub(crate) fn start() -> Task {
    Task(tokio::spawn(async {
        let mut jobs = BTreeMap::<String, Task>::new();
        loop {
            let devices = tokio::task::spawn_blocking(pairing::devices).await.unwrap_or_default();
            timeline::refresh_sources().await;
            jobs.retain(|id, task| {
                if devices.contains_key(id) && !task.0.is_finished() { return true; }
                crate::sync_progress::REPLICAS.forget(id);
                false
            });
            for (id, device) in devices {
                jobs.entry(id).or_insert_with(|| Task(tokio::spawn(worker(device))));
            }
            sleep(Duration::from_secs(2)).await;
        }
    }))
}

async fn worker(device: pairing::Device) {
    let mut backoff = 4;
    loop {
        let run = async {
            let _lease = Lease::acquire(&device.peer)?;
            ensure!(desktop(device.addr.ip()).await);
            let permit = OUTBOUND.acquire().await?;
            let Some((socket, v2)) = timeout(Duration::from_secs(5), device.connect()).await?? else {
                crate::sync_progress::REPLICAS.forget(&device.id);
                store::revoke(device.peer.clone()).await?;
                return Ok(None);
            };
            drop(permit);
            Ok::<_, anyhow::Error>(Some((socket, v2)))
        };
        let delay = match timeout(ROUND, run).await {
            Ok(Ok(None)) => return std::future::pending().await,
            Ok(Ok(Some((socket, v2)))) => {
                let mut link = wire::Link::Client(socket);
                loop {
                    let round = async {
                        let _permit = OUTBOUND.acquire().await?;
                        let _lease = Lease::acquire(&device.peer)?;
                        ensure!(desktop(device.addr.ip()).await);
                        let projects = store::projects(None).await?;
                        let local = store::Local::new(device.peer.clone(), projects, Some(device.id.clone()), device.grant.clone())?;
                        wire::exchange(&mut link, local, v2, device.addr.ip()).await
                    };
                    let Ok(Ok(more)) = timeout(ROUND, round).await else { break (backoff * 2).min(30) };
                    backoff = 4;
                    let delay = if more { 1 } else { 10 };
                    if device.grant.is_none() { break delay; }
                    // Workspace rounds are client initiated. A close (including
                    // grant revocation) must be reauthenticated, not treated as
                    // an empty catalog or an instruction to delete local data.
                    if timeout(Duration::from_secs(delay), link.recv()).await.is_ok() { break 1; }
                }
            }
            _ => (backoff * 2).min(30),
        };
        backoff = delay.max(4);
        sleep(Duration::from_secs(delay)).await;
    }
}

pub(crate) async fn serve(socket: axum::extract::ws::WebSocket, peer: String, scope: PathBuf, v2: bool, workspace: bool, ip: std::net::IpAddr) {
    let Ok(_lease) = Lease::acquire(&peer) else { return };
    let mut link = wire::Link::Host(socket);
    let grant = workspace.then(|| format!("{:x}", Sha256::digest(scope.to_string_lossy().as_bytes())));
    loop {
        let round = async {
            ensure!(desktop(ip).await);
            let projects = store::projects(Some(&scope)).await?;
            let local = store::Local::new(peer.clone(), projects, None, grant.clone())?;
            wire::exchange(&mut link, local, v2, ip).await
        };
        if !matches!(timeout(ROUND, round).await, Ok(Ok(_))) || !workspace { break; }
    }
}

async fn eligible() -> Result<Vec<store::Local>> {
    let (devices, grants) = tokio::task::spawn_blocking(|| {
        let choices = policy();
        if !choices.allows(Feature::History) && !choices.allows(Feature::Cabinet) { return (BTreeMap::new(), vec![]); }
        (pairing::devices(), crate::server::mobile_device::office_upgrade::grants())
    }).await?;
    if devices.is_empty() && grants.is_empty() { return Ok(vec![]); }
    let projects = store::projects(None).await?;
    let mut peers = vec![];
    for (id, device) in devices {
        peers.push(store::Local::new(device.peer, projects.clone(), Some(id), device.grant)?);
    }
    for (peer, root, grant) in grants {
        let mut allowed = projects.clone();
        allowed.retain(|dir, _| Path::new(dir).starts_with(&root));
        if !allowed.is_empty() { peers.push(store::Local::new(peer, allowed, None, grant)?); }
    }
    Ok(peers)
}

async fn recovered() -> Result<BTreeMap<String, (Entry, std::sync::Arc<store::Local>)>> {
    use futures::{stream, StreamExt};
    let mut reads = stream::iter(eligible().await?).map(|local| async move {
        let Reply::Replicas { entries } = local.call(Operation::Replicas).await? else { anyhow::bail!("replicas") };
        local.verify(None).await?;
        Ok::<_, anyhow::Error>((std::sync::Arc::new(local), entries))
    }).buffer_unordered(4);
    let mut records = BTreeMap::new();
    let mut ambiguous = BTreeSet::new();
    while let Some(result) = reads.next().await {
        let (peer, entries) = result?;
        for entry in entries {
            if !entry.office.revoked && peer.directory(&entry.office.git_repo_key)? == entry.directory {
                let id = entry.office.id();
                if let Some((other, _)) = records.get(&id) {
                    let other: &Entry = other;
                    if other.office.source_id() != entry.office.source_id() || other.directory != entry.directory
                        || other.office.kind != entry.office.kind || other.office.git_repo_key != entry.office.git_repo_key
                        || (other.cursor.revision == entry.cursor.revision && *other != entry) {
                        ambiguous.insert(id);
                        continue;
                    }
                    if other.cursor.revision >= entry.cursor.revision { continue; }
                }
                records.insert(id, (entry, peer.clone()));
            }
        }
    }
    records.retain(|k, _| !ambiguous.contains(k));
    Ok(records)
}

pub(crate) async fn replicas() -> Vec<Entry> {
    recovered().await.unwrap_or_default().into_values().map(|(e,_)| e).collect()
}

pub(crate) async fn history(office_id: &str, before: Option<String>) -> Option<(Vec<Record>, bool)> {
    let (entry, peer) = recovered().await.ok()?.remove(office_id)?;
    let op = Operation::History { office: entry.office.clone(), cursor: entry.cursor, before };
    let Reply::History { records, more } = peer.call(op).await.ok()? else { return None };
    peer.verify(Some(&entry.office.git_repo_key)).await.ok()?;
    Some((records, more))
}