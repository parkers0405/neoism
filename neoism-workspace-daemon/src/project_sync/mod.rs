//! Desktop-only, bilateral opt-in. Discovery runs per pairing, never per project.
mod engine;
mod pairing;
mod progress;
mod transport;

use crate::sync_progress::PROJECTS;

use std::{
    collections::BTreeMap,
    fs, io::Read,
    path::{Path, PathBuf},
    sync::{Arc, LazyLock},
    time::{Duration, Instant},
};
use anyhow::{Context, Result, ensure};
use neoism_protocol::agent::AgentServerMessage as Reply;
use notify::{RecursiveMode, Watcher};
use parking_lot::Mutex;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use tokio::{sync::{mpsc, oneshot}, time::{sleep, timeout}};

pub(crate) use transport::{MAX_FRAME, PROTOCOL, SESSION_TIMEOUT, serve};

pub(crate) fn peer_id(token: &str) -> String {
    peer_from_digest(&Sha256::digest(token))
}

fn peer_from_digest(digest: &[u8]) -> String {
    format!("{:x}", Sha256::new().chain_update(b"neoism/project-sync/v2\0").chain_update(digest).finalize())
}

pub(crate) fn revoked(digest: &[u8]) {
    let peer = peer_from_digest(digest);
    PROJECTS.forget(&peer);
    crate::sync_progress::REPLICAS.forget(&crate::office_sync::peer_digest(digest));
    forget(&peer);
}

fn state_dir() -> PathBuf {
    crate::persistence::resolve_state_dir(None).join("project-sync")
}

// Include blocking engines that outlive a cancelled discovery/transport task.
static PARTICIPATION: parking_lot::RwLock<()> = parking_lot::RwLock::new(());

/// Called by the local orchestrator after disabling participation.
pub(crate) async fn unsync() -> anyhow::Result<()> {
    tokio::task::spawn_blocking(|| {
        let _exclusive = PARTICIPATION.write();
        REPORTS.lock().clear();
        engine::unsync(&state_dir())
    }).await?
}

fn valid_key(key: &str) -> bool {
    key.strip_prefix("git:v1:").is_some_and(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()))
}

pub(crate) fn canonical(path: &Path) -> Option<PathBuf> {
    #[cfg(windows)]
    let dir = dunce::canonicalize(path).ok()?;
    #[cfg(not(windows))]
    let dir = path.canonicalize().ok()?;
    (path.is_absolute() && path.as_os_str() == dir.as_os_str() && dir.is_dir()).then_some(dir)
}

// Read repository-local files only. Never run git helpers or follow worktree
// pointers, includes, links or the UI's cached display identity.
fn read_file(path: PathBuf, max: u64) -> Option<String> {
    let meta = path.symlink_metadata().ok()?;
    if !meta.is_file() || meta.len() > max { return None; }
    let mut opts = fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::custom_flags(&mut opts, libc::O_NOFOLLOW | libc::O_NONBLOCK);
    let mut data = String::new();
    opts.open(path).ok()?.take(max + 1).read_to_string(&mut data).ok()?;
    (data.len() <= max as usize).then_some(data)
}

fn identity(dir: &Path) -> Option<String> {
    let root = canonical(dir)?;
    if root.parent().is_none() || state_dir().starts_with(&root) || root.starts_with(state_dir()) { return None; }
    let git = canonical(&root.join(".git"))?;
    crate::agent::catalog_git::from_config(&read_file(git.join("config"), 256 * 1024)?)
}

pub(crate) fn branch(dir: &Path, key: &str) -> Option<String> {
    if identity(dir).as_deref() != Some(key) { return None; }
    let head = read_file(dir.join(".git/HEAD"), 1024)?;
    let name = head.trim_end_matches(['\r','\n']).strip_prefix("ref: refs/heads/")?;
    if name.is_empty() || name.starts_with('-') || name.contains("..") || name.contains("@{")
        || name.ends_with('.') || name.chars().any(|c| c.is_control() || " ~^:?*[\\".contains(c))
        || name.split('/').any(|s| s.is_empty() || s.starts_with('.') || s.ends_with(".lock")) { return None; }
    Some(name.into())
}

// Shared between simultaneous inbound/outbound discovery passes. On failure
// never fall back to a stale set of roots or a partial catalog.
type Catalog = BTreeMap<String, Vec<PathBuf>>;
static CATALOG: tokio::sync::Mutex<Option<(Instant, Arc<Catalog>)>> = tokio::sync::Mutex::const_new(None);

async fn catalog() -> Result<Arc<Catalog>> {
    let mut cache = CATALOG.lock().await;
    if let Some((time, projects)) = cache.as_ref() {
        if time.elapsed() < Duration::from_secs(2) { return Ok(projects.clone()); }
    }
    let paths = timeout(Duration::from_secs(5), crate::agent::sync_projects()).await?.context("catalog unavailable")?;
    ensure!(paths.len() <= 4096);
    let projects = tokio::task::spawn_blocking(move || {
        let mut projects = Catalog::new();
        for path in paths.into_iter().map(PathBuf::from) {
            if let Some(key) = identity(&path) {
                let dirs = projects.entry(key).or_default();
                if !dirs.contains(&path) { dirs.push(path); }
            }
        }
        Arc::new(projects)
    }).await?;
    *cache = Some((Instant::now(), projects.clone()));
    Ok(projects)
}

#[derive(Clone)]
struct Status {
    state: &'static str,
    detail: Option<String>,
}

impl Status {
    fn new(state: &'static str, detail: &str) -> Self {
        Self { state, detail: (!detail.is_empty()).then(|| detail.chars().take(512).collect()) }
    }
}

// A phone or catalog refresh can only read recent observations. Never perform
// discovery, dial a peer, or touch a supplied path in response to a query.
struct Observation {
    at: Instant,
    root: PathBuf,
    branch: Option<String>,
    status: Status,
}

type Reports = BTreeMap<(String, String), Observation>;
static REPORTS: LazyLock<Mutex<Reports>> = LazyLock::new(Default::default);

fn report(peer: &str, key: &str, root: &Path, branch: Option<String>, status: Status) {
    let mut reports = REPORTS.lock();
    let index = (peer.to_owned(), key.to_owned());
    if reports.len() >= 4096 && !reports.contains_key(&index) { return; }
    reports.insert(index, Observation { at: Instant::now(), root: root.to_owned(), branch, status });
}

fn forget(peer: &str) {
    REPORTS.lock().retain(|(id, _), _| id != peer);
}

pub(crate) async fn request(directory: String, key: String, enabled: Option<bool>) -> Reply {
    if enabled.is_some() || !valid_key(&key) || directory.len() > 4096 || !Path::new(&directory).is_absolute() {
        return Reply::Error { message: "Project sync status is read-only".into() };
    }
    let reports = REPORTS.lock();
    let observation = reports.iter()
        .filter(|((_, k), row)| *k == key && row.root.as_os_str() == directory.as_str())
        .map(|(_, row)| row)
        .max_by_key(|row| match row.status.state {
            "conflict" => 5, "error" => 4, "paused" => 3, "syncing" => 2, _ => 1,
        });
    Reply::ProjectSyncStatus {
        directory, git_repo_key: key, enabled: observation.is_some(),
        state: observation.map_or("off", |o| o.status.state).into(),
        branch: observation.and_then(|o| o.branch.clone()),
        detail: observation.and_then(|o| o.status.detail.clone()),
    }
}

pub(crate) struct Task(tokio::task::JoinHandle<()>);
impl Drop for Task {
    fn drop(&mut self) { self.0.abort(); }
}

fn owner() -> Result<fs::File> {
    let dir = state_dir();
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.recursive(true).create(&dir)?;
    ensure!(!dir.is_symlink());
    let lock = fs::File::options().create(true).truncate(false).write(true).open(dir.join("owner.lock"))?;
    lock.try_lock()?;
    Ok(lock)
}

static READY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub(crate) fn ready() -> bool {
    READY.load(std::sync::atomic::Ordering::Acquire)
}

pub(crate) fn start() -> Task {
    Task(tokio::spawn(async {
        let Ok(Ok(_lock)) = tokio::task::spawn_blocking(owner).await else { return };
        let mut pairs = BTreeMap::<String, Task>::new();
        loop {
            let devices = pairing::devices().await;
            READY.store(devices.is_some(), std::sync::atomic::Ordering::Release);
            if devices.is_none() { REPORTS.lock().clear(); PROJECTS.clear(); }
            let devices = devices.unwrap_or_default();
            pairs.retain(|id, task| {
                if devices.contains_key(id) && !task.0.is_finished() { return true; }
                task.0.abort();
                PROJECTS.forget(id);
                forget(id);
                false
            });
            for (id, device) in devices {
                pairs.entry(id).or_insert_with(|| Task(tokio::spawn(watch(device))));
            }
            REPORTS.lock().retain(|_, row| row.at.elapsed() < Duration::from_secs(45));
            sleep(Duration::from_secs(1)).await;
        }
    }))
}

// A single debounce queue and discovery connection per paired desktop. A
// periodic pass also catches remote-only changes, new matches and wakeups.
async fn watch(device: pairing::Device) {
    static DIALS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(4);
    let (tx, mut rx) = mpsc::channel(1);
    let mut watcher = notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
        if !matches!(event, Ok(e) if e.kind.is_access()) { let _ = tx.try_send(()); }
    }).ok();
    let mut watched = std::collections::BTreeSet::<PathBuf>::new();
    let mut cursor = 0;
    loop {
        let run = async {
            let _permit = DIALS.acquire().await?;
            let progress = PROJECTS.start(&device.id);
            let local = catalog().await?;
            if local.is_empty() {
                forget(&device.id);
                progress.0.batch(Some(0), 0);
                progress.observed();
                return Ok(Default::default());
            }
            let next = transport::discover(&device, local, &mut cursor, &progress.0).await?;
            progress.observed();
            Ok::<_, anyhow::Error>(next)
        };
        let next = match timeout(SESSION_TIMEOUT, run).await {
            Ok(Ok(next)) => next,
            _ => { forget(&device.id); Default::default() }
        };
        if let Some(mut w) = watcher.take() {
            let update = tokio::task::spawn_blocking(move || {
                for old in watched.difference(&next) { let _ = w.unwatch(old); }
                for new in next.difference(&watched) { let _ = w.watch(new, RecursiveMode::Recursive); }
                (w, next)
            }).await;
            let Ok((w, updated)) = update else { return };
            watcher = Some(w);
            watched = updated;
        }
        tokio::select! {
            _ = sleep(Duration::from_secs(10)) => {},
            Some(()) = rx.recv() => {
                sleep(Duration::from_secs(2)).await;
                let _ = rx.try_recv();
            }
        }
    }
}