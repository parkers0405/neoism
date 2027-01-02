use super::*;
use crate::sync_progress::Meter;
use neoism_protocol::sync_progress::Batch;
use axum::extract::ws::{Message, WebSocket};
use futures::{SinkExt, StreamExt};
use std::collections::BTreeSet;
use tokio_tungstenite::tungstenite::Message as ClientFrame;

pub(crate) const PROTOCOL: &str = "neoism.project-sync.v2";
pub(crate) const MAX_FRAME: usize = 512 * 1024;
pub(crate) const SESSION_TIMEOUT: Duration = Duration::from_secs(120);
const IO_TIMEOUT: Duration = Duration::from_secs(20);
static SLOTS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(6);

struct Hello {
    key: String,
    branch: String,
}

enum Socket {
    Host(WebSocket),
    Client(pairing::Socket),
}

impl Socket {
    async fn send(&mut self, bytes: Vec<u8>) -> Result<()> {
        ensure!(bytes.len() <= MAX_FRAME);
        match self {
            Self::Client(s) => s.send(ClientFrame::Binary(bytes)).await?,
            Self::Host(s) => s.send(Message::Binary(bytes)).await?,
        }
        Ok(())
    }

    async fn recv(&mut self) -> Result<Vec<u8>> {
        let bytes = match self {
            Self::Client(s) => {
                let Some(Ok(ClientFrame::Binary(bytes))) = s.next().await else { anyhow::bail!("connection closed") };
                bytes
            }
            Self::Host(s) => {
                let Some(Ok(Message::Binary(bytes))) = s.recv().await else { anyhow::bail!("connection closed") };
                bytes
            }
        };
        ensure!(bytes.len() <= MAX_FRAME);
        Ok(bytes)
    }
}

// A single outstanding operation, acknowledged only after actual network I/O.
// Dropping either side wakes its blocked counterpart, including on revocation.
enum Op {
    Send(Vec<u8>, oneshot::Sender<()>),
    Recv(oneshot::Sender<Vec<u8>>),
}

struct Bridge<'a>(mpsc::Sender<Op>, &'a str, Meter<Batch>);
impl engine::Wire for Bridge<'_> {
    fn observe(&self, event: engine::Measurement) { self.2.measure(event); }

    fn send(&mut self, bytes: Vec<u8>) -> Result<()> {
        ensure!(bytes.len() <= MAX_FRAME && pairing::allowed(self.1));
        let (tx, rx) = oneshot::channel();
        self.0.blocking_send(Op::Send(bytes, tx)).map_err(|_| anyhow::anyhow!("cancelled"))?;
        Ok(rx.blocking_recv()?)
    }

    fn recv(&mut self) -> Result<Vec<u8>> {
        let (tx, rx) = oneshot::channel();
        self.0.blocking_send(Op::Recv(tx)).map_err(|_| anyhow::anyhow!("cancelled"))?;
        let frame = rx.blocking_recv()?;
        ensure!(pairing::allowed(self.1));
        Ok(frame)
    }
}

async fn reconcile(socket: &mut Socket, root: PathBuf, hello: Hello, peer: String, progress: Meter<Batch>) -> Result<Status> {
    let first = matches!(socket, Socket::Client(_));
    let slot = SLOTS.try_acquire()?;
    let (tx, mut rx) = mpsc::channel(1);
    let engine = tokio::task::spawn_blocking(move || {
        let _slot = slot;
        let _participation = super::PARTICIPATION.read();
        let state = state_dir();
        let lock = fs::File::options().write(true).create(true).truncate(false)
            .open(state.join(format!("{}.lock", &hello.key[7..])))?;
        lock.try_lock()?;
        ensure!(!tx.is_closed() && pairing::allowed(&hello.key) && branch(&root, &hello.key).as_ref() == Some(&hello.branch));
        engine::reconcile(&root, &hello.key, &peer, &state, first, &mut Bridge(tx, &hello.key, progress))
    });
    while let Some(operation) = timeout(IO_TIMEOUT, rx.recv()).await? {
        match operation {
            Op::Send(bytes, ack) => {
                timeout(IO_TIMEOUT, socket.send(bytes)).await??;
                let _ = ack.send(());
            }
            Op::Recv(reply) => { let _ = reply.send(timeout(IO_TIMEOUT, socket.recv()).await??); }
        }
    }
    let (state, detail) = engine.await??;
    Ok(Status::new(match state.as_str() {
        "synced" => "synced", "conflict" => "conflict", "paused" => "paused", "waiting" => "waiting", _ => "error",
    }, &detail))
}

// No paths or source catalog cross the wire. The host advertises only
// pair-specific fingerprints of unique catalog roots inside its grant.
fn fingerprint(pair: &str, value: &str) -> String {
    format!("{:x}", Sha256::new().chain_update(pair).chain_update(value).finalize())
}

const BATCH: usize = 16;
type Offers = BTreeMap<String, (String, PathBuf)>;

async fn offers(pair: &str, roots: &Catalog, scope: Option<&Path>) -> Result<Offers> {
    let choices = tokio::task::spawn_blocking(crate::office_sync::policy).await?;
    Ok(roots.iter().filter_map(|(key, dirs)| {
        if !choices.allows_project(neoism_protocol::all_devices::Feature::Files, key) { return None; }
        let mut paths = dirs.iter().filter(|p| scope.is_none_or(|grant| p.starts_with(grant)));
        let root = paths.next()?;
        if paths.next().is_some() { return None; }
        Some((fingerprint(pair, key), (key.clone(), root.clone())))
    }).collect())
}

async fn run_project(socket: &mut Socket, pair: &str, peer: &str, key: &str, root: &Path, progress: &Meter<Batch>) -> Result<()> {
    progress.project();
    let repo = key.to_owned();
    let path = root.to_owned();
    let name = tokio::task::spawn_blocking(move || {
        ensure!(pairing::allowed(&repo));
        Ok::<_, anyhow::Error>(branch(&path, &repo))
    }).await??;
    let tag = name.as_ref().map(|n| fingerprint(pair, n)).unwrap_or_default();
    let checkout = fingerprint(pair, root.to_str().context("checkout")?);
    socket.send(serde_json::to_vec(&(&tag, &checkout))?).await?;
    let (other, remote_checkout): (String, String) = serde_json::from_slice(&socket.recv().await?)?;
    ensure!(remote_checkout.len() == 64 && remote_checkout.bytes().all(|b| b.is_ascii_hexdigit()));
    if tag.is_empty() || tag != other {
        progress.result("paused");
        report(peer, key, root, name, Status::new("paused", "Branches differ or checkout is detached"));
        return Ok(());
    }
    let hello = Hello { key: key.into(), branch: name.clone().context("detached")? };
    // Never reuse a baseline from a different checkout of the same origin.
    let history = fingerprint(peer, &format!("{checkout}{remote_checkout}"));
    report(peer, key, root, name.clone(), Status::new("syncing", ""));
    let result = reconcile(socket, root.to_owned(), hello, history, progress.clone()).await?;
    progress.result(result.state);
    report(peer, key, root, name, result);
    Ok(())
}

pub(super) async fn discover(device: &pairing::Device, roots: Arc<Catalog>, cursor: &mut usize, progress: &Meter<Batch>) -> Result<BTreeSet<PathBuf>> {
    let mut socket = Socket::Client(timeout(Duration::from_secs(4), device.connect()).await??);
    socket.send(device.grant.as_bytes().to_vec()).await?;
    let frame = timeout(Duration::from_secs(8), socket.recv()).await??;
    let remote: BTreeSet<String> = serde_json::from_slice(&frame)?;
    ensure!(remote.len() <= 4096);
    let mut shared = offers(&device.pair, &roots, None).await?;
    shared.retain(|tag, _| remote.contains(tag));
    let keys: BTreeSet<_> = shared.values().map(|(k, _)| k).collect();
    REPORTS.lock().retain(|(id, key), _| id != &device.id || keys.contains(key));
    let mut matches: Vec<_> = shared.keys().collect();
    let count = matches.len().max(1);
    matches.rotate_left(*cursor % count);
    matches.truncate(BATCH);
    *cursor = (*cursor + matches.len()) % count;
    ensure!(pairing::devices().await.is_some_and(|d| d.contains_key(&device.id)));
    progress.batch(Some(shared.len()), matches.len());
    socket.send(serde_json::to_vec(&matches)?).await?;
    for tag in matches {
        let (key, root) = &shared[tag];
        run_project(&mut socket, &device.pair, &device.id, key, root, progress).await?;
    }
    Ok(shared.into_values().take(64).map(|(_, p)| p).collect())
}

pub(crate) async fn serve(socket: WebSocket, scope: String, peer: String) {
    let run = accept(Socket::Host(socket), scope, &peer);
    tokio::pin!(run);
    loop {
        tokio::select! {
            result = &mut run => {
                if result.is_err() { forget(&peer); }
                return;
            }
            _ = sleep(Duration::from_secs(1)) => if !ready() { return; },
        }
    }
}

async fn accept(mut socket: Socket, scope: String, peer: &str) -> Result<()> {
    let grant = timeout(Duration::from_secs(5), socket.recv()).await??;
    ensure!(grant == format!("{:x}", Sha256::digest(scope.as_bytes())).as_bytes());
    ensure!(tokio::task::spawn_blocking(pairing::enabled).await?);
    let progress = PROJECTS.start(peer);
    let roots = catalog().await?;
    let allowed = offers(peer, &roots, Some(Path::new(&scope))).await?;
    socket.send(serde_json::to_vec(&allowed.keys().collect::<Vec<_>>())?).await?;
    let frame = timeout(Duration::from_secs(5), socket.recv()).await??;
    ensure!(frame.len() <= BATCH * 70);
    let matches: Vec<String> = serde_json::from_slice(&frame)?;
    ensure!(matches.len() <= BATCH && matches.iter().collect::<BTreeSet<_>>().len() == matches.len());
    ensure!(matches.iter().all(|tag| allowed.contains_key(tag)));
    progress.0.batch(None, matches.len());
    let eligible: BTreeSet<_> = allowed.values().map(|(key, _)| key).collect();
    REPORTS.lock().retain(|(id, key), _| id != peer || eligible.contains(key));
    for tag in matches {
        let (key, path) = &allowed[&tag];
        run_project(&mut socket, peer, peer, key, path, &progress.0).await?;
    }
    progress.observed();
    Ok(())
}
