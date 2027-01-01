use std::{
    collections::{HashMap, VecDeque},
    path::{Path, PathBuf},
    sync::{mpsc, Arc, Condvar, Mutex, OnceLock},
    thread,
    time::Duration,
};

use neoism_agent_server::language_server;

#[derive(Debug)]
enum LiveDocumentEvent {
    Sync { text: String },
    Save,
    Barrier { ready: mpsc::SyncSender<()> },
    Close,
}

/// Coalesce only adjacent snapshots. Saves, queries and closes are ordering
/// barriers: no edit may move across one, including during a cold initialize.
#[derive(Default)]
struct EventQueue {
    events: Mutex<VecDeque<LiveDocumentEvent>>,
    ready: Condvar,
}

impl EventQueue {
    fn push(&self, event: LiveDocumentEvent) {
        let mut events = self.events.lock().unwrap();
        if matches!(event, LiveDocumentEvent::Sync { .. })
            && matches!(events.back(), Some(LiveDocumentEvent::Sync { .. }))
        {
            events.pop_back();
        }
        events.push_back(event);
        self.ready.notify_one();
    }

    fn next(&self) -> Option<LiveDocumentEvent> {
        let events = self.events.lock().unwrap();
        let (mut events, _) = self.ready.wait_timeout_while(
            events, Duration::from_secs(60), |events| events.is_empty(),
        ).unwrap();
        events.pop_front()
    }
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
struct LiveDocumentKey {
    runtime: usize,
    workspace_root: PathBuf,
    file: PathBuf,
}

struct Route {
    queue: Arc<EventQueue>,
    owners: usize,
}

fn routes() -> &'static Mutex<HashMap<LiveDocumentKey, Route>> {
    static ROUTES: OnceLock<Mutex<HashMap<LiveDocumentKey, Route>>> = OnceLock::new();
    ROUTES.get_or_init(|| Mutex::new(HashMap::new()))
}

/// A surface lease, also released on socket disconnect/cancellation. Multiple
/// surfaces/connections share a route, not an independently closing worker.
pub(crate) struct LiveDocumentLease(LiveDocumentKey);

impl Drop for LiveDocumentLease {
    fn drop(&mut self) {
        let mut routes = routes().lock().unwrap();
        if let Some(route) = routes.get_mut(&self.0) {
            route.owners -= 1;
            if route.owners == 0 {
                route.queue.push(LiveDocumentEvent::Close);
            }
        }
    }
}

fn key(runtime: &language_server::LspRuntime, root: &Path, file: &Path) -> LiveDocumentKey {
    LiveDocumentKey {
        runtime: runtime.instance_key(),
        workspace_root: root.to_path_buf(),
        file: file.to_path_buf(),
    }
}

fn close_if_unleased(key: &LiveDocumentKey, queue: &EventQueue, close: impl FnOnce()) -> bool {
    {
        let registry = routes().lock().unwrap();
        let route = registry.get(key).expect("live route missing");
        if route.owners != 0 || !queue.events.lock().unwrap().is_empty() {
            return false;
        }
    }
    // Leave the route installed but never hold the global registry across an
    // engine/client lock or I/O. A reconnect reuses this FIFO: its new Sync is
    // processed by the same worker only AFTER the in-flight didClose finishes.
    close();
    let mut registry = routes().lock().unwrap();
    let route = registry.get(key).expect("live route missing");
    if route.owners == 0 && queue.events.lock().unwrap().is_empty() {
        registry.remove(key);
        true
    } else {
        false
    }
}

fn route<'a>(
    registry: &'a mut HashMap<LiveDocumentKey, Route>,
    key: &LiveDocumentKey,
    runtime: &language_server::LspRuntime,
) -> &'a mut Route {
    registry.entry(key.clone()).or_insert_with(|| {
        let queue = Arc::new(EventQueue::default());
        let worker_queue = queue.clone();
        let key = key.clone();
        let runtime = runtime.clone();
        // Pin before starting: even a queued, not-yet-scheduled editor open
        // must protect the unsaved document from the engine's idle sweeper.
        let pin = runtime.lease_document(&key.workspace_root, &key.file);
        thread::Builder::new().name("neoism-lsp-live".into()).spawn(move || {
            let _pin = pin;
            loop {
                match worker_queue.next() {
                    Some(LiveDocumentEvent::Sync { text }) => {
                        language_server::sync_document(&runtime, &key.workspace_root, &key.file, Some(&text));
                    }
                    Some(LiveDocumentEvent::Save) => {
                        language_server::save_document(&runtime, &key.workspace_root, &key.file);
                    }
                    Some(LiveDocumentEvent::Barrier { ready }) => { let _ = ready.send(()); }
                    Some(LiveDocumentEvent::Close) | None => {
                        if close_if_unleased(&key, &worker_queue, || {
                            let _ = language_server::close_document(&runtime, &key.workspace_root, &key.file);
                        }) {
                            break;
                        }
                    }
                }
            }
        }).expect("spawn ordered live-document LSP worker");
        Route { queue, owners: 0 }
    })
}

pub(crate) fn lease_document(
    runtime: &language_server::LspRuntime,
    root: &Path,
    file: &Path,
) -> LiveDocumentLease {
    let key = key(runtime, root, file);
    route(&mut routes().lock().unwrap(), &key, runtime).owners += 1;
    LiveDocumentLease(key)
}

fn submit(runtime: &language_server::LspRuntime, root: &Path, file: &Path, event: LiveDocumentEvent) {
    let key = key(runtime, root, file);
    route(&mut routes().lock().unwrap(), &key, runtime).queue.push(event);
}

pub fn sync_document(runtime: &language_server::LspRuntime, root: &Path, file: &Path, text: String) {
    if language_server::language_id_for_path_in(runtime, root, file).is_some() {
        submit(runtime, root, file, LiveDocumentEvent::Sync { text });
    }
}

pub fn save_document(runtime: &language_server::LspRuntime, root: &Path, file: &Path) {
    if language_server::language_id_for_path_in(runtime, root, file).is_some() {
        submit(runtime, root, file, LiveDocumentEvent::Save);
    }
}

pub fn flush_document_sync(runtime: &language_server::LspRuntime, root: &Path, file: &Path) {
    if language_server::language_id_for_path_in(runtime, root, file).is_none() { return; }
    let (ready, completed) = mpsc::sync_channel(0);
    submit(runtime, root, file, LiveDocumentEvent::Barrier { ready });
    let _ = completed.recv();
}