//! Nonblocking native facade over the separately packaged Chromium worker.
//! This module has no browser/native graphics dependency. Pipe I/O never runs on the GUI thread.
use std::collections::HashMap;
use std::io::{BufReader, BufWriter, Write};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::{
    atomic::{AtomicBool, AtomicUsize, Ordering},
    mpsc::{self, SyncSender, TrySendError},
    Arc, Mutex,
};
use std::thread;

use crate::{
    ipc::{self, Control, Output},
    ArtifactDocument, ArtifactFrame, ArtifactInput, ArtifactLayoutMetrics, Error,
    PumpOutput, SandboxStatus, Viewport, MAX_VIEWS, SANDBOX_STATUS,
};
const QUEUE_BYTES: usize = 64 * 1024 * 1024;
const QUEUE_COMMANDS: usize = 32;
type Wake = Arc<dyn Fn() + Send + Sync>;

struct Notification {
    pending: AtomicBool,
    wake: Wake,
}
impl Notification {
    fn new(wake: Wake) -> Self {
        Self {
            pending: AtomicBool::new(false),
            wake,
        }
    }
    // Publish and reset only while holding Inbound's mutex. A producer after
    // drain always observes false; a producer before drain is included in it.
    fn publish(&self) -> bool {
        !self.pending.swap(true, Ordering::AcqRel)
    }
    fn reset(&self) {
        self.pending.store(false, Ordering::Release);
    }
    fn wake_if(&self, notify: bool) {
        if notify {
            (self.wake)();
        }
    }
}

#[derive(Default)]
struct Inbound {
    desired: HashMap<String, (u64, u64, Viewport, bool)>,
    frames: HashMap<String, ArtifactFrame>,
    sequences: HashMap<String, u64>,
    metrics: HashMap<String, ArtifactLayoutMetrics>,
    metric_heights: HashMap<String, f32>,
    diagnostics: Vec<String>,
    animating: bool,
    error: Option<String>,
}
impl Inbound {
    fn note(&mut self, message: String) {
        if self.diagnostics.len() < 64 {
            self.diagnostics.push(message.chars().take(2048).collect());
        }
    }
    fn drain(&mut self, alive: bool) -> Result<PumpOutput, Error> {
        if let Some(error) = &self.error {
            return Err(Error::Backend(error.clone()));
        }
        if !alive {
            return Err(Error::Backend("Chromium helper is not running".into()));
        }
        Ok(PumpOutput {
            frames: std::mem::take(&mut self.frames).into_values().collect(),
            layout_metrics: std::mem::take(&mut self.metrics).into_values().collect(),
            diagnostics: std::mem::take(&mut self.diagnostics),
            animating: self.animating
                && self.desired.values().any(|(_, _, _, visible)| *visible),
        })
    }
    fn accept_metric(
        &mut self,
        key: String,
        generation: u64,
        revision: u64,
        height: f32,
    ) -> bool {
        if key.is_empty()
            || key.len() > 1024
            || !height.is_finite()
            || height <= 0.0
            || height > 8192.0
        {
            return false;
        }
        if !self.desired.get(&key).is_some_and(|(g, r, _, visible)| {
            *g == generation && *r == revision && *visible
        }) {
            return false;
        }
        if self.metric_heights.get(&key) == Some(&height) {
            return false;
        }
        self.metric_heights.insert(key.clone(), height);
        self.metrics.insert(
            key.clone(),
            ArtifactLayoutMetrics {
                key,
                revision,
                height,
            },
        );
        true
    }
    fn accept(&mut self, frame: ArtifactFrame, generation: u64) -> bool {
        if let Some((expected_generation, revision, viewport, visible)) =
            self.desired.get(&frame.key)
        {
            if *expected_generation == generation
                && *revision == frame.revision
                && *visible
                && viewport.width == frame.width
                && viewport.height == frame.height
            {
                if self
                    .sequences
                    .get(&frame.key)
                    .is_some_and(|old| *old >= frame.sequence)
                {
                    return false;
                }
                self.sequences.insert(frame.key.clone(), frame.sequence);
                self.frames.insert(frame.key.clone(), frame);
                return true;
            }
        }
        false
    }
}

/// Thread-affine facade with bounded asynchronous request and latest-per-key frame mailboxes.
/// `new` launches the helper, but never blocks awaiting its engine initialization or frames.
/// The caller can disable page execution; the worker requests sandboxing by default.
pub struct Host {
    sender: Option<SyncSender<Vec<u8>>>,
    queued: Arc<AtomicUsize>,
    alive: Arc<AtomicBool>,
    inbound: Arc<Mutex<Inbound>>,
    notification: Arc<Notification>,
    child: Arc<Mutex<Child>>,
    documents: HashMap<String, ArtifactDocument>,
    pending_destroy: Vec<String>,
    next_generation: u64,
    latest: HashMap<String, ArtifactFrame>,
    // Enforce event-thread usage independently of the thread-safe mailbox internals.
    _thread_affine: std::marker::PhantomData<std::rc::Rc<()>>,
}
impl Host {
    pub fn new(waker: Wake) -> Result<Self, Error> {
        let notification = Arc::new(Notification::new(waker));
        let path = runtime_path()?;
        let mut child = spawn_worker(&path)?;
        let Some(stdin) = child.stdin.take() else {
            let _ = child.kill();
            let _ = child.wait();
            return Err(Error::Backend("Helper stdin unavailable".into()));
        };
        let Some(stdout) = child.stdout.take() else {
            let _ = child.kill();
            let _ = child.wait();
            return Err(Error::Backend("Helper stdout unavailable".into()));
        };
        let child = Arc::new(Mutex::new(child));
        let inbound = Arc::new(Mutex::new(Inbound::default()));
        let queued = Arc::new(AtomicUsize::new(0));
        let alive = Arc::new(AtomicBool::new(true));
        let (sender, receiver) = mpsc::sync_channel::<Vec<u8>>(QUEUE_COMMANDS);
        let writer_queued = queued.clone();
        let writer_alive = alive.clone();
        let writer_inbound = inbound.clone();
        let writer_child = child.clone();
        let writer_wake = notification.clone();
        if let Err(error) = thread::Builder::new()
            .name("cef-artifacts-write".into())
            .spawn(move || {
                let mut writer = BufWriter::new(stdin);
                while let Ok(bytes) = receiver.recv() {
                    writer_queued.fetch_sub(bytes.len(), Ordering::AcqRel);
                    if let Err(error) = ipc::write_encoded_json(&mut writer, &bytes)
                        .and_then(|_| writer.flush())
                    {
                        fail(
                            &writer_inbound,
                            &writer_alive,
                            &writer_wake,
                            format!("Chromium helper input pipe: {error}"),
                        );
                        terminate(writer_child.clone());
                        break;
                    }
                }
            })
        {
            terminate(child.clone());
            return Err(Error::Backend(format!(
                "Cannot start Chromium IPC writer: {error}"
            )));
        }
        let reader_inbound = inbound.clone();
        let reader_alive = alive.clone();
        let reader_child = child.clone();
        let reader_wake = notification.clone();
        if let Err(error) = thread::Builder::new()
            .name("cef-artifacts-read".into())
            .spawn(move || {
                let mut reader = BufReader::new(stdout);
                let result = read_worker(&mut reader, &reader_inbound, &reader_wake);
                let message = match result {
                    Ok(()) => "Chromium helper exited or closed its output pipe".into(),
                    Err(error) => format!("Chromium helper protocol failure: {error}"),
                };
                if reader_alive.load(Ordering::Acquire) {
                    fail(&reader_inbound, &reader_alive, &reader_wake, message);
                }
                // Close/reap failed workers too; never leave zombie child processes behind.
                terminate(reader_child);
            })
        {
            alive.store(false, Ordering::Release);
            drop(sender);
            terminate(child.clone());
            return Err(Error::Backend(format!(
                "Cannot start Chromium IPC reader: {error}"
            )));
        }
        Ok(Self {
            sender: Some(sender),
            queued,
            alive,
            inbound,
            notification,
            child,
            documents: HashMap::new(),
            pending_destroy: Vec::new(),
            next_generation: 1,
            latest: HashMap::new(),
            _thread_affine: std::marker::PhantomData,
        })
    }
    pub fn sandbox_status(&self) -> SandboxStatus {
        SANDBOX_STATUS
    }
    fn send(&self, control: &Control) -> Result<(), Error> {
        if !self.alive.load(Ordering::Acquire) {
            return Err(Error::Backend(
                "Chromium helper is not running; inspect pump diagnostics".into(),
            ));
        }
        let bytes =
            ipc::encode_json(control).map_err(|e| Error::Backend(e.to_string()))?;
        let size = bytes.len();
        self.queued
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |used| {
                used.checked_add(size).filter(|sum| *sum <= QUEUE_BYTES)
            })
            .map_err(|_| {
                Error::Backend(
                    "Chromium helper request byte budget full; retry on next tick".into(),
                )
            })?;
        let Some(sender) = &self.sender else {
            self.queued.fetch_sub(size, Ordering::AcqRel);
            return Err(Error::Backend("Chromium helper shut down".into()));
        };
        match sender.try_send(bytes) {
            Ok(()) => Ok(()),
            Err(error) => {
                self.queued.fetch_sub(size, Ordering::AcqRel);
                Err(Error::Backend(
                    match error {
                        TrySendError::Full(_) => {
                            "Chromium helper request queue full; retry on next tick"
                        }
                        TrySendError::Disconnected(_) => {
                            "Chromium helper request pipe disconnected"
                        }
                    }
                    .into(),
                ))
            }
        }
    }
    fn generation(&mut self) -> Result<u64, Error> {
        let generation = self.next_generation;
        self.next_generation = generation.checked_add(1).ok_or_else(|| {
            Error::Backend("Chromium request generation exhausted".into())
        })?;
        Ok(generation)
    }
    fn flush_destroy(&mut self) {
        while let Some(key) = self.pending_destroy.last() {
            if self.send(&Control::Destroy { key: key.clone() }).is_err() {
                break;
            }
            self.pending_destroy.pop();
        }
    }
    pub fn reconcile(&mut self, document: ArtifactDocument) -> Result<(), Error> {
        document.validate()?;
        self.flush_destroy();
        if !self.pending_destroy.is_empty() {
            return Err(Error::Backend(
                "Pending Chromium destroys; retry next tick".into(),
            ));
        }
        if let Some(previous) = self.documents.get(&document.key) {
            if previous.revision == document.revision && previous.html != document.html {
                return Err(Error::RevisionConflict);
            }
            if previous.revision == document.revision
                && previous.viewport == document.viewport
                && previous.visible == document.visible
                && previous.theme == document.theme
                && previous.styles == document.styles
            {
                return Ok(());
            }
        } else if self.documents.len() >= MAX_VIEWS {
            return Err(Error::TooManyViews);
        }
        // Lock only short mailbox updates, never OS pipe reads/writes. Register before send
        // so a very fast worker cannot publish a frame before the desired revision exists.
        let generation = self.generation()?;
        let mut state = self
            .inbound
            .lock()
            .map_err(|_| Error::Backend("Chromium mailbox poisoned".into()))?;
        self.send(&Control::Reconcile {
            document: document.clone(),
            generation,
        })?;
        self.latest.remove(&document.key);
        state.frames.remove(&document.key);
        state.sequences.remove(&document.key);
        state.metrics.remove(&document.key);
        state.metric_heights.remove(&document.key);
        state.desired.insert(
            document.key.clone(),
            (
                generation,
                document.revision,
                document.viewport,
                document.visible,
            ),
        );
        self.documents.insert(document.key.clone(), document);
        Ok(())
    }
    pub fn resize(&mut self, key: &str, viewport: Viewport) -> Result<(), Error> {
        viewport.validate()?;
        if self
            .documents
            .get(key)
            .is_some_and(|document| document.viewport == viewport)
        {
            return Ok(());
        }
        let generation = self.generation()?;
        if !self.documents.contains_key(key) {
            return Err(Error::UnknownArtifact);
        }
        let mut state = self
            .inbound
            .lock()
            .map_err(|_| Error::Backend("Chromium mailbox poisoned".into()))?;
        self.send(&Control::Resize {
            key: key.into(),
            viewport,
            generation,
        })?;
        if let Some(document) = self.documents.get_mut(key) {
            document.viewport = viewport;
            state.desired.insert(
                key.into(),
                (generation, document.revision, viewport, document.visible),
            );
        }
        state.frames.remove(key);
        state.sequences.remove(key);
        state.metrics.remove(key);
        state.metric_heights.remove(key);
        self.latest.remove(key);
        Ok(())
    }
    pub fn input(&mut self, key: &str, input: ArtifactInput) -> Result<(), Error> {
        input.validate()?;
        if !self.documents.contains_key(key) {
            return Err(Error::UnknownArtifact);
        }
        self.send(&Control::Input {
            key: key.into(),
            input,
        })
    }
    /// Drains already received frames only; never waits on the helper or its pipes.
    /// The helper pumps independently on wakes/display ticks, so this sends no poll command.
    pub fn pump(&mut self) -> Result<PumpOutput, Error> {
        self.flush_destroy();
        let mut state = self
            .inbound
            .lock()
            .map_err(|_| Error::Backend("Chromium mailbox poisoned".into()))?;
        self.notification.reset();
        let output = state.drain(self.alive.load(Ordering::Acquire))?;
        for frame in &output.frames {
            self.latest.insert(frame.key.clone(), frame.clone());
        }
        Ok(output)
    }
    pub fn snapshot(&self, key: &str) -> Option<ArtifactFrame> {
        self.latest.get(key).cloned()
    }
    pub fn destroy(&mut self, key: &str) -> bool {
        if !self.documents.contains_key(key) {
            return false;
        }
        // API compatibility: destroy cannot return a queue error. Report it via diagnostics;
        // clear the local key immediately so late worker frames can never resurrect it.
        let result = self.send(&Control::Destroy { key: key.into() });
        if result.is_err() {
            self.pending_destroy.push(key.into());
        }
        self.documents.remove(key);
        self.latest.remove(key);
        let notify = if let Ok(mut state) = self.inbound.lock() {
            state.desired.remove(key);
            state.frames.remove(key);
            state.sequences.remove(key);
            state.metrics.remove(key);
            state.metric_heights.remove(key);
            if let Err(error) = result {
                let before = state.diagnostics.len();
                state.note(format!("Destroy: {error}"));
                state.diagnostics.len() != before && self.notification.publish()
            } else {
                false
            }
        } else {
            false
        };
        self.notification.wake_if(notify);
        true
    }
    pub fn shutdown(self) {
        drop(self);
    }
}
impl Drop for Host {
    fn drop(&mut self) {
        let _ = self.send(&Control::Shutdown);
        self.alive.store(false, Ordering::Release);
        self.sender.take();
        // Never join blocked pipe threads or wait for Chromium on the GUI thread. Shutdown
        // gets 500ms for graceful drain, then the background reaper kills/waits the worker.
        let child = self.child.clone();
        let _ = thread::Builder::new()
            .name("cef-artifacts-reap".into())
            .spawn(move || {
                thread::sleep(std::time::Duration::from_millis(500));
                terminate(child);
            });
    }
}
fn spawn_worker(path: &std::path::Path) -> Result<Child, Error> {
    let mut command = Command::new(path);
    command
        .args(["--stdio", "--experimental"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit());
    // Development CEF binaries live outside the executable directory. Set the
    // loader path for this child only; never change the desktop's library path.
    if let Some(directory) = cef_directory() {
        // Keep Chromium libraries and resource lookup in the worker process.
        command.env("NEOISM_CEF_DIR", &directory);
        #[cfg(target_os = "linux")]
        let variable = "LD_LIBRARY_PATH";
        #[cfg(target_os = "macos")]
        let variable = "DYLD_FALLBACK_LIBRARY_PATH";
        #[cfg(target_os = "windows")]
        let variable = "PATH";
        #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
        {
            let mut paths = vec![PathBuf::from(directory)];
            if let Some(existing) = std::env::var_os(variable) {
                paths.extend(std::env::split_paths(&existing));
            }
            let joined = std::env::join_paths(paths).map_err(|error| {
                Error::Backend(format!("Invalid CEF library path: {error}"))
            })?;
            command.env(variable, joined);
        }
    }
    command.spawn().map_err(|e| Error::Backend(format!("Cannot launch Chromium helper {}: {e}. Set NEOISM_CEF_RUNTIME to the separately installed neoism-cef-runtime executable", path.display())))
}
fn cef_directory() -> Option<PathBuf> {
    if let Some(path) =
        std::env::var_os("NEOISM_CEF_DIR").or_else(|| std::env::var_os("CEF_PATH"))
    {
        return Some(PathBuf::from(path));
    }
    #[cfg(debug_assertions)]
    if let Some(home) = std::env::var_os("HOME") {
        let cached = PathBuf::from(home).join(".local/share/cef");
        if cached.is_dir() {
            return Some(cached);
        }
    }
    None
}
/// Desktop auto-activation only checks worker presence, not launchability or
/// sandbox readiness. Cache the probe so rendering never stats the filesystem.
/// Explicit `=1` bypasses it: Host::new re-resolves the path on every attempt,
/// preserving unavailable-worker diagnostics and the existing edit-to-retry path.
/// Installations made after the first automatic probe require an app restart.
pub fn html_artifacts_enabled() -> bool {
    static AVAILABLE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let flag = std::env::var("NEOISM_HTML_ARTIFACTS").ok();
    html_artifacts_enabled_with(flag.as_deref(), || {
        *AVAILABLE.get_or_init(|| worker_present(runtime_path().ok().as_deref()))
    })
}

fn worker_present(path: Option<&std::path::Path>) -> bool {
    path.is_some_and(std::path::Path::is_file)
}

fn html_artifacts_enabled_with(
    flag: Option<&str>,
    available: impl FnOnce() -> bool,
) -> bool {
    match flag {
        Some("0") => false,
        Some("1") => true,
        _ => available(),
    }
}

fn runtime_path() -> Result<PathBuf, Error> {
    if let Some(path) = std::env::var_os("NEOISM_CEF_RUNTIME") {
        if path.is_empty() {
            return Err(Error::Backend("NEOISM_CEF_RUNTIME is empty".into()));
        }
        return Ok(PathBuf::from(path));
    }
    let executable =
        std::env::current_exe().map_err(|e| Error::Backend(e.to_string()))?;
    let parent = executable.parent().ok_or_else(|| {
        Error::Backend("Cannot locate Neoism executable directory".into())
    })?;
    let name = if cfg!(windows) {
        "neoism-cef-runtime.exe"
    } else {
        "neoism-cef-runtime"
    };
    let bundled = parent.join(name);
    // A native debug build prepares this worker automatically. Prefer it over
    // an older packaged helper left beside the desktop executable.
    #[cfg(debug_assertions)]
    {
        let development = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../cef-runtime/target/debug")
            .join(name);
        if development.is_file() {
            return Ok(development);
        }
    }
    Ok(bundled)
}
fn terminate(child: Arc<Mutex<Child>>) {
    if let Ok(mut child) = child.lock() {
        if !matches!(child.try_wait(), Ok(Some(_))) {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}
fn fail(
    state: &Mutex<Inbound>,
    alive: &AtomicBool,
    wake: &Notification,
    message: String,
) {
    alive.store(false, Ordering::Release);
    let notify = if let Ok(mut state) = state.lock() {
        state.error = Some(message);
        state.animating = false;
        wake.publish()
    } else {
        true
    };
    wake.wake_if(notify);
}
fn read_worker(
    reader: &mut impl std::io::Read,
    inbound: &Mutex<Inbound>,
    wake: &Notification,
) -> std::io::Result<()> {
    match ipc::read_json::<Output>(reader)? {
        Some(Output::Hello { version }) if version == ipc::PROTOCOL_VERSION => (),
        _ => {
            return Err(ipc::invalid(
                "Missing/incompatible worker protocol handshake",
            ))
        }
    }
    loop {
        let Some(message) = ipc::read_json::<Output>(reader)? else {
            return Ok(());
        };
        match message {
            Output::Hello { .. } => {
                return Err(ipc::invalid("Repeated worker handshake"))
            }
            Output::Fatal(message) => {
                return Err(ipc::invalid(
                    &message.chars().take(2048).collect::<String>(),
                ))
            }
            Output::Frame(meta) => {
                let bytes = ipc::read_frame(reader, &meta)?;
                let frame = ArtifactFrame {
                    key: meta.key,
                    revision: meta.revision,
                    sequence: meta.sequence,
                    width: meta.width,
                    height: meta.height,
                    stride: meta.stride,
                    rgba: bytes.into(),
                };
                let notify = if let Ok(mut state) = inbound.lock() {
                    state.accept(frame, meta.generation) && wake.publish()
                } else {
                    false
                };
                wake.wake_if(notify);
            }
            Output::ContentHeight {
                key,
                generation,
                revision,
                height,
            } => {
                let notify = if let Ok(mut state) = inbound.lock() {
                    state.accept_metric(key, generation, revision, height)
                        && wake.publish()
                } else {
                    false
                };
                wake.wake_if(notify);
            }
            Output::Status {
                animating,
                diagnostics,
            } => {
                let notify = if let Ok(mut state) = inbound.lock() {
                    state.animating = animating;
                    let before = state.diagnostics.len();
                    for diagnostic in diagnostics.into_iter().take(64) {
                        state.note(diagnostic);
                    }
                    state.diagnostics.len() != before && wake.publish()
                } else {
                    false
                };
                wake.wake_if(notify);
            }
        }
    }
}
