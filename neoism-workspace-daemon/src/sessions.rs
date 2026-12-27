//! Session registry backed by real PTYs (via `neoism-terminal-pty`).
//!
//! Each session owns a `PtySession` plus a reader task that pumps PTY output
//! only to connections subscribed to that session. PTYs still survive client
//! reconnects and can be viewed by multiple clients, while unrelated noisy
//! sessions cannot overflow a connection's output queue.
//!
//! ## Workspace-session vs PTY-session id
//!
//! The id this registry mints in [`SessionRegistry::create`] names a
//! *live shell process*. It is distinct from a workspace-registry tab
//! id ([`neoism_protocol::workspace::SessionSummary::id`], owned by
//! [`crate::workspace::WorkspaceManager`]), which names a *logical tab*
//! that outlives any single shell. The two were historically unlinked,
//! so a roaming client could not tell which live PTY backed a tab.
//!
//! [`SessionRegistry::link_workspace_session`] records the bridge from
//! this side (PTY id -> workspace tab id); the workspace manager keeps
//! the inverse map. Both registries sit on `AppState`, so a caller
//! holding both can resolve a tab to its shell and back.
//!
//! ## Respawn-in-cwd policy
//!
//! PTYs never migrate (locked architecture decision #3). On a host move
//! or a tab `cwd` change the live shell is dropped and a fresh one is
//! spawned in the recorded `cwd` — `create` already takes a `cwd`, so a
//! respawn is just another `create` followed by a re-`link`. Agents
//! resume from serialized state.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use dashmap::DashMap;
use neoism_protocol::pty::{ClientMessage, ServerMessage, Presentation};
use neoism_terminal_pty::{PtySession, PtySessionConfig};
use parking_lot::{Mutex, RwLock};
use tokio::sync::{broadcast, mpsc};
use uuid::Uuid;

/// How long the reader task sleeps between empty (`Ok(0)`) reads. Small
/// enough to feel responsive, large enough not to spin a tokio worker.
const READER_IDLE_SLEEP: Duration = Duration::from_millis(5);

/// Minimum gap between foreground-cwd polls per session. The reader loop
/// already wakes every few ms; this throttles the `/proc/<pgrp>/cwd`
/// readlink + `tcgetpgrp` syscalls to a human-perceptible cadence so a
/// `cd` re-roots the tree promptly without spinning syscalls on idle
/// shells. Only a *changed* cwd is broadcast, so steady state is silent.
const CWD_POLL_INTERVAL: Duration = Duration::from_millis(400);

/// How many bytes the reader task pulls per read syscall.
const READ_BUFFER_SIZE: usize = 4096;
const BACKLOG_LIMIT_BYTES: usize = 1024 * 1024;
const SUBSCRIBER_QUEUE_MESSAGES: usize = 256;

#[derive(Default)]
struct OutputBacklog {
    bytes: Vec<u8>,
    start_offset: u64,
    next_offset: u64,
}

impl OutputBacklog {
    fn replay_from(&self, cursor: Option<u64>) -> (u64, Vec<u8>) {
        let requested = cursor.unwrap_or(self.start_offset);
        let offset = requested.max(self.start_offset).min(self.next_offset);
        let index = (offset - self.start_offset) as usize;
        (offset, self.bytes[index..].to_vec())
    }
}

#[path = "directory_control.rs"]
mod directory_control;
#[path = "terminal_completion.rs"]
mod terminal_completion;
use directory_control::DirectoryControl;

struct SessionEntry {
    completion: Option<Arc<terminal_completion::Snapshot>>,
    presentation: Presentation,
    control: Arc<Mutex<DirectoryControl>>,
    pty: Arc<Mutex<PtySession>>,
    backlog: Arc<Mutex<OutputBacklog>>,
    workspace_root: Option<String>,
    shell: Option<String>,
    /// Workspace-registry tab id this live PTY backs, once bridged. See
    /// the module-level "Workspace-session vs PTY-session id" note. A
    /// PTY can exist before it is attached to a logical tab (web spawns
    /// a shell first, then binds it), so this starts `None` and is set
    /// by [`SessionRegistry::link_workspace_session`]. It rides on the
    /// entry so closing the PTY drops the link with no extra bookkeeping.
    workspace_session_id: Option<String>,
}

#[derive(Clone)]
pub struct SessionRegistry {
    inner: Arc<DashMap<String, SessionEntry>>,
    subscribers: Arc<DashMap<u64, Arc<SessionSubscriber>>>,
    next_subscriber_id: Arc<AtomicU64>,
}

/// An owned, prevalidated completion job. No PTY/subscription/registry lock is
/// retained, so the websocket can dispatch it without blocking its receive pump.
pub(crate) struct TerminalCompletionJob {
    pub(crate) session_id: String,
    pub(crate) revision: u64,
    registry: SessionRegistry,
    snapshot: Arc<terminal_completion::Snapshot>,
    line: String,
    cursor: u32,
}
impl TerminalCompletionJob {
    pub(crate) async fn run(self) -> ServerMessage {
        let result = async {
            let (entries, provider) = tokio::time::timeout(std::time::Duration::from_secs(2),
                terminal_completion::complete(&self.snapshot, &self.line, self.cursor)).await
                .map_err(|_| "Host completion exceeded its request deadline".to_owned())??;
            if !self.registry.completion_is_current(&self.session_id, self.revision) {
                return Err("Host shell changed during completion".to_owned());
            }
            Ok(ServerMessage::TerminalCompletions { session_id: self.session_id, line: self.line, cursor: self.cursor, entries, provider })
        }.await;
        result.unwrap_or_else(|message| ServerMessage::Error { message })
    }
}

struct SessionSubscriber {
    all_sessions: bool,
    sessions: RwLock<HashSet<String>>,
    tx: mpsc::Sender<ServerMessage>,
    overflowed: AtomicBool,
}

pub struct SessionOutputSubscription {
    id: u64,
    subscribers: Arc<DashMap<u64, Arc<SessionSubscriber>>>,
    subscriber: Arc<SessionSubscriber>,
    rx: mpsc::Receiver<ServerMessage>,
}

impl SessionOutputSubscription {
    pub fn subscribe(&self, session_id: impl Into<String>) {
        self.subscriber.sessions.write().insert(session_id.into());
    }

    pub async fn recv(&mut self) -> Result<ServerMessage, broadcast::error::RecvError> {
        if self.subscriber.overflowed.load(Ordering::Acquire) {
            return Err(broadcast::error::RecvError::Lagged(1));
        }
        self.rx
            .recv()
            .await
            .ok_or(broadcast::error::RecvError::Closed)
    }
}

impl Drop for SessionOutputSubscription {
    fn drop(&mut self) {
        self.subscribers.remove(&self.id);
    }
}

impl SessionRegistry {
    /// Construct a registry plus an initial output receiver. Additional
    /// websocket clients should call [`Self::subscribe`] on the shared
    /// registry stored in daemon state.
    pub fn new() -> (Self, SessionOutputSubscription) {
        let registry = Self {
            inner: Arc::new(DashMap::new()),
            subscribers: Arc::new(DashMap::new()),
            next_subscriber_id: Arc::new(AtomicU64::new(1)),
        };
        let subscription = registry.subscribe_all();
        (registry, subscription)
    }

    /// Construct a shared registry when the caller does not need the
    /// first receiver immediately.
    pub fn shared() -> Self {
        Self::new().0
    }

    /// Create an initially empty per-connection subscription. A socket adds a
    /// session before Create/Attach/Input so unrelated PTYs never enter its
    /// queue and cannot make it lose its own output or OSC completion marks.
    pub fn subscribe(&self) -> SessionOutputSubscription {
        self.new_subscription(false)
    }

    fn subscribe_all(&self) -> SessionOutputSubscription {
        self.new_subscription(true)
    }

    fn new_subscription(&self, all_sessions: bool) -> SessionOutputSubscription {
        let id = self.next_subscriber_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = mpsc::channel(SUBSCRIBER_QUEUE_MESSAGES);
        let subscriber = Arc::new(SessionSubscriber {
            all_sessions,
            sessions: RwLock::new(HashSet::new()),
            tx,
            overflowed: AtomicBool::new(false),
        });
        self.subscribers.insert(id, subscriber.clone());
        SessionOutputSubscription {
            id,
            subscribers: self.subscribers.clone(),
            subscriber,
            rx,
        }
    }

    fn publish(&self, message: ServerMessage) {
        let Some(session_id) = server_message_session_id(&message) else {
            return;
        };
        self.subscribers.retain(|_, subscriber| {
            if !subscriber.all_sessions
                && !subscriber.sessions.read().contains(session_id)
            {
                return true;
            }
            match subscriber.tx.try_send(message.clone()) {
                Ok(()) => true,
                Err(mpsc::error::TrySendError::Closed(_)) => false,
                Err(mpsc::error::TrySendError::Full(_)) => {
                    // Never silently drop terminal bytes. Retire this socket's
                    // subscription; recv() reports Lagged and the socket is
                    // forced through cursor-based attach recovery.
                    subscriber.overflowed.store(true, Ordering::Release);
                    false
                }
            }
        });
    }

    /// Bridge a live PTY to the workspace tab it backs. Returns `false`
    /// if `pty_session_id` is unknown (the shell already exited, or the
    /// id is wrong) — callers should treat that as "respawn needed".
    /// Idempotent and last-write-wins, so re-binding a tab to a freshly
    /// respawned shell just overwrites the previous association.
    ///
    /// The inverse half of the link lives on
    /// [`crate::workspace::WorkspaceManager::link_pty_session`]; a caller
    /// holding both (they share `AppState`) keeps the two in step.
    pub fn link_workspace_session(
        &self,
        pty_session_id: &str,
        workspace_session_id: String,
    ) -> bool {
        match self.inner.get_mut(pty_session_id) {
            Some(mut entry) => {
                entry.workspace_session_id = Some(workspace_session_id);
                true
            }
            None => {
                tracing::warn!(
                    %pty_session_id,
                    "link_workspace_session for unknown pty session"
                );
                false
            }
        }
    }

    /// Resolve the workspace tab id this live PTY is bridged to, if any.
    /// `None` means the shell exists but has not been attached to a tab.
    pub fn workspace_session_for(&self, pty_session_id: &str) -> Option<String> {
        self.inner
            .get(pty_session_id)
            .and_then(|entry| entry.workspace_session_id.clone())
    }

    /// Reverse lookup: find the live PTY currently backing workspace tab
    /// `workspace_session_id`. `None` means the tab has no live shell and
    /// the caller should respawn one in the tab's recorded `cwd`.
    pub fn pty_for_workspace_session(
        &self,
        workspace_session_id: &str,
    ) -> Option<String> {
        self.inner.iter().find_map(|entry| {
            (entry.value().workspace_session_id.as_deref() == Some(workspace_session_id))
                .then(|| entry.key().clone())
        })
    }

    /// Test-only constructor that drops the output stream.
    #[cfg(test)]
    pub fn new_for_test() -> Self {
        Self::new().0
    }

    /// Handle a client message. Control replies (PtyCreated, PtyClosed,
    /// Error) are returned synchronously; PtyOutput flows through the
    /// registry's output channel as bytes arrive from the shell.
    pub fn handle(&self, msg: ClientMessage) -> Vec<ServerMessage> {
        self.handle_subscribed(msg, None)
    }

    /// Completion has its own isolated worker; never hold registry/control/PTY
    /// locks across its await and never put completion text on the PTY input.
    pub async fn handle_subscribed_async(&self, msg: ClientMessage, subscription: Option<&SessionOutputSubscription>) -> Vec<ServerMessage> {
        if !matches!(msg, ClientMessage::CompleteTerminal { .. }) {
            return self.handle_subscribed(msg, subscription);
        }
        vec![match self.prepare_terminal_completion(msg, subscription) {
            Ok(job) => job.run().await,
            Err(message) => ServerMessage::Error { message },
        }]
    }

    /// Called synchronously by the authenticated socket BEFORE spawning a task.
    pub(crate) fn prepare_terminal_completion(&self, msg: ClientMessage, subscription: Option<&SessionOutputSubscription>) -> Result<TerminalCompletionJob, String> {
        let ClientMessage::CompleteTerminal { session_id, line, cursor } = msg else {
            return Err("Not a terminal completion request".into());
        };
        terminal_completion::validate(&line, cursor)?;
        let subscription = subscription.ok_or("Completion requires an attached terminal")?;
        if !subscription.subscriber.sessions.read().contains(&session_id) {
            return Err("Completion requires an attached terminal".into());
        }
        let (snapshot, revision) = {
            let entry = self.inner.get(&session_id).ok_or("Unknown host terminal session")?;
            let control = entry.control.lock();
            if !control.completion_ready(&entry.pty.lock()) {
                return Err("Host shell is busy or has no fresh prompt snapshot".into());
            }
            (entry.completion.clone().ok_or("This shell has no safe completion integration")?, control.completion_revision())
        };
        Ok(TerminalCompletionJob { session_id, revision, registry: self.clone(), snapshot, line, cursor })
    }

    pub(crate) fn completion_is_current(&self, session_id: &str, revision: u64) -> bool {
        let Some(entry) = self.inner.get(session_id) else { return false; };
        let control = entry.control.lock();
        control.completion_revision() == revision && control.completion_ready(&entry.pty.lock())
    }

    pub fn handle_subscribed(
        &self,
        msg: ClientMessage,
        subscription: Option<&SessionOutputSubscription>,
    ) -> Vec<ServerMessage> {
        match msg {
            ClientMessage::GetHarnessStatus {} => vec![ServerMessage::Error { message: "Harness status requires the service request route".into() }],
            ClientMessage::CompleteTerminal { .. } => vec![ServerMessage::Error { message: "Completion requires the asynchronous attached request route".into() }],
            ClientMessage::CreatePty {
                cwd,
                cols,
                rows,
                shell,
                shell_args,
                presentation,
            } => match (presentation,shell_args) { (None,None)=>self.create(cwd,cols,rows,shell,subscription), (mode,args)=>self.create_with_presentation(cwd,cols,rows,shell,subscription,mode.unwrap_or_default(),args) },
            ClientMessage::ChangeTerminalDirectory {
                session_id,
                directory,
                request_id,
            } => {
                let Some(subscription) = subscription else {
                    return vec![ServerMessage::TerminalDirectoryChangeFailed {
                        session_id, request_id, message: "Directory control requires a captured client reply route".into(),
                    }];
                };
                // Same authenticated PTY-write capability as Input; requiring an
                // existing attach additionally captures this client's reply route.
                let Some(entry) = self.inner.get(&session_id) else {
                    return vec![ServerMessage::TerminalDirectoryChangeFailed {
                        session_id, request_id, message: "Unknown host terminal session".into(),
                    }];
                };
                if !subscription.subscriber.sessions.read().contains(&session_id) {
                    return vec![ServerMessage::TerminalDirectoryChangeFailed {
                        session_id, request_id, message: "Attach the authorized host terminal before directory control".into(),
                    }];
                }
                let replies = entry.control.lock().request(session_id, request_id, directory,
                    subscription.id, subscription.subscriber.tx.clone());
                replies
            }
            ClientMessage::PtyInput { session_id, bytes } => {
                self.input(session_id, bytes)
            }
            ClientMessage::Resize {
                session_id,
                cols,
                rows,
            } => self.resize(session_id, cols, rows),
            ClientMessage::ClosePty { session_id } => self.close(session_id),
            ClientMessage::AttachPty { session_id, cursor } => {
                self.attach(session_id, cursor)
            }
        }
    }

    /// One-shot backlog replay for a client binding to an
    /// already-running session mid-stream (8C adopt). The reply goes
    /// only to the requesting connection; live broadcasts continue
    /// unaffected. A racing live chunk can, worst case, appear once
    /// out of order around the snapshot — cosmetic, self-corrects on
    /// the next output.
    fn attach(&self, session_id: String, cursor: Option<u64>) -> Vec<ServerMessage> {
        let Some(entry) = self.inner.get(&session_id) else {
            return vec![ServerMessage::Error {
                message: format!("unknown session {session_id}"),
            }];
        };
        let mut messages = vec![ServerMessage::PtyCreated {
            session_id: session_id.clone(),
            presentation:Some(entry.presentation),
            workspace_root: entry.workspace_root.clone(),
            shell: entry.shell.clone(),
        }];
        let backlog = entry.backlog.lock();
        let (offset, bytes) = backlog.replay_from(cursor);
        if !bytes.is_empty() {
            messages.push(ServerMessage::PtyOutput {
                session_id,
                bytes,
                offset: Some(offset),
            });
        }
        messages
    }

    fn create(
        &self,
        cwd: Option<String>,
        cols: u16,
        rows: u16,
        explicit_shell: Option<String>,
        subscription: Option<&SessionOutputSubscription>,
    ) -> Vec<ServerMessage> {
        self.create_with_presentation(cwd,cols,rows,explicit_shell,subscription,Presentation::Blocks,None)
    }
    fn create_with_presentation(&self,cwd:Option<String>,cols:u16,rows:u16,explicit_shell:Option<String>,subscription:Option<&SessionOutputSubscription>,presentation:Presentation,shell_args:Option<Vec<String>>)->Vec<ServerMessage>{
        let (shell, args, integrated) = if presentation==Presentation::Grid || shell_args.is_some() { match shell_for_grid(explicit_shell,shell_args,presentation) { Ok(spawn)=>spawn, Err(message)=>return vec![ServerMessage::Error{message}] } }else{let (shell,args)=shell_for_create(explicit_shell);(shell,args,true)};
        // Recognize only wrappers installed by this spawn, never an arbitrary
        // legacy/published PTY whose program happens to be named bash or zsh.
        let integrated_program = match shell.as_deref().filter(|_|integrated).and_then(|s| Path::new(s).file_name()).and_then(|s| s.to_str()) {
            Some("bash") if args.first().is_some_and(|s| s == "--rcfile") => shell.clone(),
            Some("env") if args.first().is_some_and(|s| s.starts_with("ZDOTDIR=")) => args.get(1).cloned(),
            _ => None,
        };
        let actual_shell = integrated_program.clone().or_else(|| shell.clone());
        let completion = integrated_program.as_ref().and_then(|program| terminal_completion::Snapshot::new(program).ok()).map(Arc::new);
        let executable = integrated_program.and_then(|s| {
            let program = if Path::new(&s).is_absolute() { s } else { command_in_path(&s)? };
            fs::canonicalize(program).ok()
        });
        let control_token = executable.as_ref().map(|_| Uuid::new_v4().to_string());
        let control = Arc::new(Mutex::new(DirectoryControl::new(control_token.clone(), executable)));
        let mut env: Vec<(String, String)> = std::env::vars().collect();
        if let Some(executable) = actual_shell.as_ref().and_then(|shell| {
            let program = if Path::new(shell).is_absolute() { shell.clone() } else { command_in_path(shell)? };
            fs::canonicalize(program).ok()
        }) {
            crate::shell_environment::prepare_shell_environment(&mut env, &executable);
        }
        env.retain(|(key, _)| key != "NEOISM_COMPLETION_DIR");
        if let Some(snapshot) = &completion { env.push(("NEOISM_COMPLETION_DIR".into(), snapshot.directory().to_string_lossy().into_owned())); }
        env.retain(|(key, _)| key != "NEOISM_DIRECTORY_CONTROL_TOKEN");
        if let Some(token) = control_token { env.push(("NEOISM_DIRECTORY_CONTROL_TOKEN".into(), token)); }
        // Headless daemons (containers, systemd units) often run with no
        // TERM at all — child shells then break every curses program and
        // even `clear` ("TERM environment variable not set"). The client
        // renders xterm-256color escapes, so advertise that when the
        // daemon's own environment has nothing better.
        if !env.iter().any(|(key, _)| key == "TERM") {
            env.push(("TERM".to_string(), "xterm-256color".to_string()));
        }
        ensure_neoism_pty_env(&mut env);
        // The macOS PTY launcher gives its direct child a login argv[0]. Bash
        // then ignores --rcfile, so none of our authenticated hooks are loaded.
        // Like the zsh wrapper, use env's exec (same PID, no monitor process) to
        // preserve the explicitly integrated interactive/non-login invocation.
        // Identity was captured above from bash itself, not this launcher.
        #[cfg(target_os = "macos")]
        let (shell, args) = if shell.as_deref().and_then(|s| Path::new(s).file_name()).is_some_and(|s| s == "bash")
            && args.first().is_some_and(|s| s == "--rcfile") {
            let mut forwarded = vec![shell.unwrap()];
            forwarded.extend(args);
            (Some("/usr/bin/env".into()), forwarded)
        } else {
            (shell, args)
        };
        let config = PtySessionConfig {
            shell,
            args,
            cwd: cwd.map(std::path::PathBuf::from),
            env,
            cols,
            rows,
        };

        // Native spawning also frames interactive cmd's PROMPT environment;
        // unlike a desktop-only factory this covers daemon prepared PTYs.
        let pty = match PtySession::spawn(config) {
            Ok(p) => p,
            Err(err) => {
                tracing::warn!(error = %err, "failed to spawn pty");
                return vec![ServerMessage::Error {
                    message: format!("failed to spawn pty: {err}"),
                }];
            }
        };

        let session_id = Uuid::new_v4().to_string();
        if let Some(subscription) = subscription {
            subscription.subscribe(session_id.clone());
        }
        let backlog = Arc::new(Mutex::new(OutputBacklog::default()));
        let workspace_root = Some(workspace_root_label());
        let entry = SessionEntry {
            completion,
            presentation,
            control: control.clone(),
            pty: Arc::new(Mutex::new(pty)),
            backlog: backlog.clone(),
            shell: actual_shell.clone(),
            workspace_root: workspace_root.clone(),
            // Bridged later by `link_workspace_session` once the client
            // attaches this shell to a workspace tab.
            workspace_session_id: None,
        };
        let pty_arc = entry.pty.clone();
        self.inner.insert(session_id.clone(), entry);
        tracing::info!(%session_id, cols, rows, "spawned pty session");

        let id_for_task = session_id.clone();
        let registry = self.clone();
        tokio::task::spawn_blocking(move || {
            reader_loop(id_for_task, pty_arc, backlog, registry, control);
        });

        // Creation belongs only to the requesting client. Broadcasting this
        // control reply let another client with a pending terminal consume
        // the session id and bind its input to the wrong shell. Live output
        // remains broadcast by `reader_loop`, and late explicit attaches use
        // `backlog_messages` / `AttachPty`.
        vec![ServerMessage::PtyCreated {
            session_id,
            presentation:Some(presentation),
            workspace_root,
            shell: actual_shell,
        }]
    }

    fn input(&self, session_id: String, bytes: Vec<u8>) -> Vec<ServerMessage> {
        let Some(entry) = self.inner.get(&session_id) else {
            tracing::warn!(%session_id, "input for unknown session");
            return vec![ServerMessage::Error {
                message: format!("unknown session {session_id}"),
            }];
        };
        let byte_count = bytes.len();
        let mut control = entry.control.lock();
        if control.blocks_input() {
            return vec![ServerMessage::Error { message: "Terminal directory change pending; input paused until confirmation or cancellation".into() }];
        }
        control.input(&bytes);
        if let Err(err) = entry.pty.lock().write(&bytes) {
            tracing::warn!(%session_id, error = %err, "pty write failed");
            return vec![ServerMessage::Error {
                message: format!("pty write failed: {err}"),
            }];
        }
        tracing::trace!(%session_id, byte_count, "forwarded pty input");
        Vec::new()
    }

    fn resize(&self, session_id: String, cols: u16, rows: u16) -> Vec<ServerMessage> {
        let Some(entry) = self.inner.get(&session_id) else {
            return vec![ServerMessage::Error {
                message: format!("unknown session {session_id}"),
            }];
        };
        if let Err(err) = entry.pty.lock().resize(cols, rows) {
            tracing::warn!(%session_id, error = %err, "pty resize failed");
            return vec![ServerMessage::Error {
                message: format!("pty resize failed: {err}"),
            }];
        }
        tracing::debug!(%session_id, cols, rows, "resized pty");
        Vec::new()
    }

    fn close(&self, session_id: String) -> Vec<ServerMessage> {
        // Removal tells reader_loop to stop; its final Arc releases the PTY
        // and queues worker shutdown. The PTY worker owns child teardown and
        // reaping, so the daemon never waits for an OS process here.
        let removed = self.inner.remove(&session_id);
        match removed {
            Some((_, _)) => {
                tracing::info!(%session_id, "closed pty session");
                self.publish(ServerMessage::PtyClosed {
                    session_id: session_id.clone(),
                    exit_code: None,
                });
                vec![ServerMessage::PtyClosed {
                    session_id,
                    exit_code: None,
                }]
            }
            None => vec![ServerMessage::Error {
                message: format!("unknown session {session_id}"),
            }],
        }
    }
}

fn ensure_neoism_pty_env(env: &mut Vec<(String, String)>) {
    if let Some((_, value)) = env.iter_mut().find(|(key, _)| key == "NEOISM") {
        *value = "1".to_string();
    } else {
        env.push(("NEOISM".to_string(), "1".to_string()));
    }
}

#[cfg(test)]
mod pty_env_tests {
    use neoism_protocol::pty::ServerMessage;

    #[tokio::test]
    async fn per_connection_output_ignores_unrelated_pty_floods() {
        let registry = super::SessionRegistry::shared();
        let mut first = registry.subscribe();
        let second = registry.subscribe();
        first.subscribe("first");
        second.subscribe("second");

        for _ in 0..2_000 {
            registry.publish(ServerMessage::PtyOutput {
                session_id: "second".into(),
                bytes: vec![b'x'; 4_096],
                offset: None,
            });
        }
        registry.publish(ServerMessage::PtyOutput {
            session_id: "first".into(),
            bytes: b"ls\r\n\x1b]133;D;0\x07".to_vec(),
            offset: None,
        });

        let message =
            tokio::time::timeout(std::time::Duration::from_millis(100), first.recv())
                .await
                .expect("first socket must receive its completion")
                .expect("first socket subscription remains open");
        assert!(matches!(
            message,
            ServerMessage::PtyOutput { session_id, bytes, .. }
                if session_id == "first" && bytes.ends_with(b"\x1b]133;D;0\x07")
        ));
    }

    #[tokio::test]
    async fn slow_subscriber_is_disconnected_instead_of_losing_output() {
        let registry = super::SessionRegistry::shared();
        let mut slow = registry.subscribe();
        slow.subscribe("shell");
        for offset in 0..=super::SUBSCRIBER_QUEUE_MESSAGES {
            registry.publish(ServerMessage::PtyOutput {
                session_id: "shell".into(),
                bytes: vec![b'x'],
                offset: Some(offset as u64),
            });
        }
        assert!(matches!(
            slow.recv().await,
            Err(tokio::sync::broadcast::error::RecvError::Lagged(_))
        ));
    }

    #[test]
    fn cursor_replay_is_exactly_once_and_reports_retention_start() {
        let backlog = parking_lot::Mutex::new(super::OutputBacklog::default());
        assert_eq!(super::append_backlog(&backlog, b"abc"), 0);
        assert_eq!(super::append_backlog(&backlog, b"def"), 3);
        let backlog = backlog.lock();
        assert_eq!(backlog.replay_from(Some(3)), (3, b"def".to_vec()));
        assert_eq!(backlog.replay_from(Some(6)), (6, Vec::new()));

        let retained = super::OutputBacklog {
            bytes: b"tail".to_vec(),
            start_offset: 10,
            next_offset: 14,
        };
        assert_eq!(retained.replay_from(Some(2)), (10, b"tail".to_vec()));
    }

    #[cfg(windows)]
    #[test]
    fn daemon_windows_shell_selection_installs_the_shared_hook() {
        for program in ["pwsh.exe", "powershell.exe"] {
            let (shell, args) = super::shell_for_create(Some(program.into()));
            assert_eq!(shell.as_deref(), Some(program));
            assert!(args.iter().any(|arg| arg == "-EncodedCommand"));
            assert!(!args.iter().any(|arg| arg == "-NoProfile"));
        }
        let (shell, args) = super::shell_for_create(Some("cmd.exe".into()));
        assert_eq!(shell.as_deref(), Some("cmd.exe"));
        assert!(args.is_empty());
    }

    #[test]
    fn daemon_pty_environment_preserves_shell_env_and_marks_neoism() {
        let mut env = vec![
            ("PATH".to_string(), "/bin".to_string()),
            ("TERM".to_string(), "screen".to_string()),
        ];
        super::ensure_neoism_pty_env(&mut env);
        assert!(env.contains(&("PATH".into(), "/bin".into())));
        assert!(env.contains(&("TERM".into(), "screen".into())));
        assert!(env.contains(&("NEOISM".into(), "1".into())));
    }
}

fn workspace_root_label() -> String {
    let root = crate::files::workspace_root();
    if root.is_absolute() {
        return root.to_string_lossy().into_owned();
    }
    std::env::current_dir()
        .unwrap_or_else(|_| PathBuf::from("."))
        .join(root)
        .to_string_lossy()
        .into_owned()
}

/// Grid clients keep the configured shell's visible prompt while retaining
/// authenticated command lifecycle/cwd integration for safe directory changes.
fn shell_for_grid(explicit_shell:Option<String>,shell_args:Option<Vec<String>>,presentation:Presentation)->Result<(Option<String>,Vec<String>,bool),String>{
    #[cfg(windows)]
    let requested=explicit_shell.unwrap_or_else(default_windows_shell);
    #[cfg(not(windows))]
    let requested=explicit_shell.or_else(||std::env::var("SHELL").ok().filter(|s|!s.is_empty())).or_else(preferred_zsh).or_else(preferred_bash).unwrap_or_else(||"/bin/sh".into());
    let name=Path::new(&requested).file_name().and_then(|name|name.to_str()).unwrap_or("").to_ascii_lowercase();
    #[cfg(not(windows))]
    if matches!(name.as_str(),"bash"|"zsh") && shell_args.as_ref().is_none_or(|args| args.iter().all(|arg| {
        matches!(arg.as_str(),"-i"|"--interactive") || name=="zsh" && matches!(arg.as_str(),"-l"|"--login"|"-il"|"-li")
    })) {
        // Bash login/command options bypass --rcfile. Preserve those argv
        // verbatim instead of claiming to have installed an inactive hook.
        let spawn=if name=="bash" { integrated_bash_for_spawn(&requested,presentation) }else{ integrated_zsh_for_spawn(&requested,presentation) };
        return spawn.map(|(program,mut args)| {
            if let Some(configured)=shell_args { args.pop();args.extend(configured);args.push("-i".into()); }
            (Some(program),args,true)
        }).ok_or_else(||format!("failed to install shell integration for {requested}"));
    }
    let configured=shell_args.unwrap_or_else(||match name.as_str(){"sh"|"fish"=>vec!["-i".into()],_=>vec![]});
    let args=neoism_terminal_pty::shell_integration::powershell_args(&requested,&configured).unwrap_or(configured);
    Ok((Some(requested),args,false))
}

fn shell_for_create(explicit_shell: Option<String>) -> (Option<String>, Vec<String>) {
    #[cfg(windows)]
    {
        let requested = explicit_shell.unwrap_or_else(default_windows_shell);
        let args =
            neoism_terminal_pty::shell_integration::powershell_args(&requested, &[])
                .unwrap_or_default();
        return (Some(requested), args);
    }

    #[cfg(not(windows))]
    {
        // Only zsh and bash get OSC 133 block-prompt integration (see
        // `block_shell_for_spawn`). A shell without it makes every command
        // show as perpetually running — the block's timer never stops
        // because no `OSC 133;D` is ever emitted. So prefer an integrable
        // shell over `$SHELL` whenever one exists, rather than only as a
        // last resort: a daemon launched over `ssh host cmd` runs with a
        // stripped env where `$SHELL` is unset or points at `/bin/sh`, yet
        // the absolute-path probes in `preferred_*` still resolve bash/zsh
        // (they stat fixed paths, so they don't need PATH).
        let requested = explicit_shell
            .or_else(preferred_zsh)
            .or_else(preferred_bash)
            .or_else(|| std::env::var("SHELL").ok())
            .unwrap_or_else(|| "/bin/sh".to_string());

        match block_shell_for_spawn(&requested) {
            Some((program, args)) => (Some(program), args),
            None => (Some(requested), Vec::new()),
        }
    }
}

#[cfg(windows)]
fn default_windows_shell() -> String {
    if let Some(pwsh) = command_in_path("pwsh.exe") {
        return pwsh;
    }

    if let Some(powershell) = command_in_path("powershell.exe") {
        return powershell;
    }

    std::env::var("COMSPEC").unwrap_or_else(|_| "cmd.exe".to_string())
}

#[cfg(not(windows))]
fn preferred_zsh() -> Option<String> {
    ["/usr/bin/zsh", "/bin/zsh"]
        .iter()
        .find(|path| Path::new(path).exists())
        .map(|path| (*path).to_string())
        .or_else(|| command_in_path("zsh"))
}

#[cfg(not(windows))]
fn preferred_bash() -> Option<String> {
    ["/usr/bin/bash", "/bin/bash"]
        .iter()
        .find(|path| Path::new(path).exists())
        .map(|path| (*path).to_string())
        .or_else(|| command_in_path("bash"))
}

fn command_in_path(command: &str) -> Option<String> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|dir| dir.join(command))
        .find(|candidate| candidate.exists())
        .map(|candidate| candidate.to_string_lossy().into_owned())
}

#[cfg(not(windows))]
fn block_shell_for_spawn(shell: &str) -> Option<(String, Vec<String>)> {
    let name = Path::new(shell)
        .file_name()
        .and_then(|name| name.to_str())?;
    match name {
        "zsh" => block_zsh_for_spawn(shell),
        "bash" => block_bash_for_spawn(shell),
        _ => None,
    }
}

#[cfg(not(windows))]
fn block_bash_for_spawn(shell: &str) -> Option<(String, Vec<String>)> {
    integrated_bash_for_spawn(shell,Presentation::Blocks)
}

#[cfg(not(windows))]
fn integrated_bash_for_spawn(shell: &str,presentation:Presentation) -> Option<(String, Vec<String>)> {
    let dir = std::env::temp_dir().join(format!(
        "neoism-web-shell-{}-{}",
        std::process::id(),
        Uuid::new_v4()
    ));
    fs::create_dir_all(&dir).ok()?;
    let bash_rc = dir.join("bashrc");
    let script = format!("{}\n{}", if presentation==Presentation::Grid {grid_bash_script()}else{block_bash_script().to_owned()}, terminal_completion::BASH_HOOK);
    fs::write(&bash_rc, script).ok()?;
    Some((
        shell.to_string(),
        vec![
            "--rcfile".to_string(),
            bash_rc.display().to_string(),
            "-i".to_string(),
        ],
    ))
}

#[cfg(not(windows))]
fn block_bash_script() -> &'static str {
    r#"if [ -r "$HOME/.bashrc" ]; then
  . "$HOME/.bashrc"
fi
__neoism_hidden_ps1=$'\001\033]133;A\007\002\001\033]133;B\007\002'
neoism() {
  if [ "${1:-}" = cd ]; then
    shift
    if [ "$#" -gt 1 ]; then printf 'usage: neoism cd [directory]\n' >&2; return 2; fi
    if [ "$#" -eq 0 ]; then builtin cd
    elif [ "$1" = - ]; then builtin cd -
    else builtin cd -- "$1"; fi || return
    printf '\033]7;file://%s%s\007' "${HOSTNAME:-localhost}" "$PWD"
  else
    command neoism "$@"
  fi
}
__neoism_preexec() {
  [ "${__neoism_in_prompt:-0}" = 1 ] && return
  case "$BASH_COMMAND" in
    __neoism_prompt_command*|PS1=*) return ;;
  esac
  [ "${__neoism_command_started:-0}" = 1 ] && return
  __neoism_command_started=1
  printf '\033]133;C\007'
  printf '\033]777;neoism-control;%s;C\007' "${NEOISM_DIRECTORY_CONTROL_TOKEN:-}"
}
__neoism_prompt_command() {
  local __neoism_status=$?
  __neoism_in_prompt=1
  local __neoism_saved_command
  for __neoism_saved_command in ${__neoism_saved_prompt_commands[@]+"${__neoism_saved_prompt_commands[@]}"}; do
    eval "$__neoism_saved_command"
  done
  PS1="$__neoism_hidden_ps1"
  __neoism_completion_snapshot >/dev/null 2>&1
  printf '\033]7;file://%s%s\007' "${HOSTNAME:-localhost}" "$PWD"
  printf '\033]133;D;%d\007' "$__neoism_status"
  printf '\033]777;neoism-control;%s;D\007' "${NEOISM_DIRECTORY_CONTROL_TOKEN:-}"
  __neoism_command_started=0
  printf '\033]777;neoism-control;%s;B\007' "${NEOISM_DIRECTORY_CONTROL_TOKEN:-}"
  __neoism_in_prompt=0
}
# Bash 3.2 with nounset rejects direct expansion of an unset or empty array.
__neoism_saved_prompt_commands=(${PROMPT_COMMAND[@]+"${PROMPT_COMMAND[@]}"})
# Replace the whole array, not only element zero: leftover title/zoxide hooks
# would otherwise run AFTER our ready marker and produce a false preexec.
unset PROMPT_COMMAND
bind '"\C-p": kill-whole-line'
PROMPT_COMMAND=__neoism_prompt_command
PS1="$__neoism_hidden_ps1"
trap '__neoism_preexec' DEBUG
"#
}

#[cfg(not(windows))]
fn grid_bash_script() -> String {
    block_bash_script()
        .replace("  PS1=\"$__neoism_hidden_ps1\"\n", "")
        .replace("PS1=\"$__neoism_hidden_ps1\"\n", "")
        .replace("bind '\"\\C-p\": kill-whole-line'\n", "")
        .replace("  __neoism_in_prompt=0\n}", "  __neoism_in_prompt=0\n  return \"$__neoism_status\"\n}")
        .replace("  __neoism_command_started=0", "  printf '\\033]133;A\\007\\033]133;B\\007'\n  __neoism_command_started=0")
}

#[cfg(not(windows))]
fn block_zsh_for_spawn(shell: &str) -> Option<(String, Vec<String>)> {
    integrated_zsh_for_spawn(shell,Presentation::Blocks)
}

#[cfg(not(windows))]
fn integrated_zsh_for_spawn(shell: &str,presentation:Presentation) -> Option<(String, Vec<String>)> {
    let dir = std::env::temp_dir().join(format!(
        "neoism-web-shell-{}-{}",
        std::process::id(),
        Uuid::new_v4()
    ));
    let zsh_rc_dir = dir.join("zsh");
    fs::create_dir_all(&zsh_rc_dir).ok()?;
    let zsh_rc = zsh_rc_dir.join(".zshrc");
    let original = std::env::var_os("ZDOTDIR").filter(|dir| !dir.is_empty())
        .map(PathBuf::from).or_else(dirs::home_dir)?;
    let quote = |path: &Path| format!("'{}'", path.to_string_lossy().replace('\'', "'\"'\"'"));
    // Load the user's .zshenv, then keep the wrapper reachable until .zshrc runs.
    fs::write(zsh_rc_dir.join(".zshenv"), format!(
        "ZDOTDIR={}\nif [ -r \"$ZDOTDIR/.zshenv\" ]; then source \"$ZDOTDIR/.zshenv\"; fi\n__neoism_user_zdotdir=${{ZDOTDIR:-$HOME}}\nZDOTDIR={}\n",
        quote(&original), quote(&zsh_rc_dir),
    )).ok()?;
    let script = if presentation==Presentation::Grid {
        // Login zsh reads .zprofile before .zshrc, while ZDOTDIR still
        // points at our wrapper. Forward it, retaining any user ZDOTDIR change.
        fs::write(zsh_rc_dir.join(".zprofile"),format!("ZDOTDIR=$__neoism_user_zdotdir\nif [ -r \"$ZDOTDIR/.zprofile\" ]; then source \"$ZDOTDIR/.zprofile\"; fi\n__neoism_user_zdotdir=$ZDOTDIR\nZDOTDIR={}\n",quote(&zsh_rc_dir))).ok()?;
        grid_zsh_script(&zsh_rc_dir)
    }else{block_zsh_script(&zsh_rc_dir)};
    fs::write(&zsh_rc, format!("{}\n{}", script, terminal_completion::ZSH_HOOK)).ok()?;
    Some((
        "env".to_string(),
        vec![
            format!("ZDOTDIR={}", zsh_rc_dir.display()),
            shell.to_string(),
            "-i".to_string(),
        ],
    ))
}

#[cfg(not(windows))]
fn block_zsh_script(zsh_rc_dir: &PathBuf) -> String {
    format!(
        r#"# macOS /etc/zshrc derives HISTFILE from the temporary ZDOTDIR.
# Repair that default before loading user settings, which may override it.
if [[ -n ${{HISTFILE:-}} && $HISTFILE == "$ZDOTDIR/.zsh_history" ]]; then
  HISTFILE="${{__neoism_user_zdotdir:-$HOME}}/.zsh_history"
fi
ZDOTDIR=${{__neoism_user_zdotdir:-$HOME}}
if [ -r "$ZDOTDIR/.zshrc" ]; then
  source "$ZDOTDIR/.zshrc"
fi
# A tab can be closed without zsh reaching its normal exit-time history save.
# Let zsh append its own entries, keeping the user's history filters and modes.
if [[ -n ${{HISTFILE:-}} && $SAVEHIST -gt 0 && ! -o SHARE_HISTORY && ! -o INC_APPEND_HISTORY_TIME ]]; then
  setopt INC_APPEND_HISTORY
fi
neoism() {{
  if [ "${{1:-}}" = cd ]; then
    shift
    if [ "$#" -gt 1 ]; then printf 'usage: neoism cd [directory]\n' >&2; return 2; fi
    if [ "$#" -eq 0 ]; then builtin cd
    elif [ "$1" = - ]; then builtin cd -
    else builtin cd -- "$1"; fi || return
    printf '\033]7;file://%s%s\007' "$HOST" "$PWD"
  else
    command neoism "$@"
  fi
}}
__neoism_precmd() {{
  local __neoism_status=$?
  __neoism_completion_snapshot >/dev/null 2>&1
  printf '\033]7;file://%s%s\007' "$HOST" "$PWD"
  printf '\033]133;D;%d\007' "$__neoism_status"
  printf '\033]777;neoism-control;%s;D\007' "${{NEOISM_DIRECTORY_CONTROL_TOKEN:-}}"
  # Emit prompt-ready from precmd as well as PROMPT. Frameworks such as
  # Starship replace PROMPT dynamically after this wrapper loads; keeping
  # A/B here preserves Neoism's composer lifecycle in that case.
  printf '\033]133;A\007\033]133;B\007'
  printf '\033]777;neoism-control;%s;B\007' "${{NEOISM_DIRECTORY_CONTROL_TOKEN:-}}"
  # This hook is deliberately last. Prompt frameworks run before it and may
  # rebuild PROMPT/RPROMPT on every command; clear those values here so their
  # raw prompt (including command-duration timers) never paints behind the
  # Neoism-owned composer.
  PROMPT=''
  RPROMPT=''
}}
__neoism_preexec() {{
  printf '\033]133;C\007'
  printf '\033]777;neoism-control;%s;C\007' "${{NEOISM_DIRECTORY_CONTROL_TOKEN:-}}"
}}
typeset -ga precmd_functions
typeset -ga preexec_functions
precmd_functions=(${{precmd_functions:#__neoism_precmd}} __neoism_precmd)
preexec_functions=(${{preexec_functions:#__neoism_preexec}} __neoism_preexec)
bindkey '^P' kill-buffer
unsetopt PROMPT_SP
PROMPT_EOL_MARK=''
PROMPT=''
RPROMPT=''
__neoism_zdotdir="{zsh_dir}"
bash() {{
  command bash "$@"
}}
zsh() {{
  if [ "$#" -eq 0 ]; then
    ZDOTDIR="$__neoism_zdotdir" command zsh -i
  else
    command zsh "$@"
  fi
}}
"#,
        zsh_dir = zsh_rc_dir.display(),
    )
}

#[cfg(not(windows))]
fn grid_zsh_script(zsh_rc_dir:&PathBuf)->String {
    block_zsh_script(zsh_rc_dir)
        .replace("  PROMPT=''\n", "")
        .replace("  RPROMPT=''\n", "")
        .replace("RPROMPT=''\n", "")
        .replace("PROMPT=''\n", "")
        .replace("bindkey '^P' kill-buffer\n", "")
        .replace("unsetopt PROMPT_SP\n", "")
        .replace("PROMPT_EOL_MARK=''\n", "")
}

fn reader_loop(
    session_id: String,
    pty: Arc<Mutex<PtySession>>,
    backlog: Arc<Mutex<OutputBacklog>>,
    registry: SessionRegistry,
    control: Arc<Mutex<DirectoryControl>>,
) {
    let mut buf = vec![0u8; READ_BUFFER_SIZE];
    // Foreground-cwd tracking state. The fd/pid are stable for the
    // session's lifetime, so grab them once and avoid locking the pty on
    // every poll. `last_cwd_poll` is back-dated so the first iteration
    // emits the shell's initial cwd immediately.
    #[cfg(unix)]
    let (cwd_main_fd, cwd_shell_pid) = {
        let guard = pty.lock();
        (*guard.main_fd(), guard.shell_pid())
    };
    #[cfg(unix)]
    let mut last_cwd: Option<String> = None;
    #[cfg(unix)]
    let mut last_program: Option<String> = None;
    #[cfg(unix)]
    let mut last_cwd_poll = std::time::Instant::now()
        .checked_sub(CWD_POLL_INTERVAL)
        .unwrap_or_else(std::time::Instant::now);
    loop {
        if !registry.inner.contains_key(&session_id) {
            break;
        }
        #[cfg(unix)]
        if last_cwd_poll.elapsed() >= CWD_POLL_INTERVAL {
            last_cwd_poll = std::time::Instant::now();
            let program = neoism_terminal_pty::foreground_process_name(cwd_main_fd, cwd_shell_pid);
            if last_program.as_deref() != Some(program.as_str()) {
                last_program = Some(program.clone());
                registry.publish(ServerMessage::SessionProgram { session_id: session_id.clone(), program });
            }
            if let Ok(path) =
                neoism_terminal_pty::foreground_process_path(cwd_main_fd, cwd_shell_pid)
            {
                let cwd = path.to_string_lossy().into_owned();
                // Only broadcast genuine changes; a `cd` flips this, an
                // idle shell stays silent.
                if last_cwd.as_deref() != Some(cwd.as_str()) {
                    last_cwd = Some(cwd.clone());
                    registry.publish(ServerMessage::SessionCwd {
                        session_id: session_id.clone(),
                        cwd,
                    });
                }
            }
        }
        let read_result = {
            let mut state = control.lock();
            let mut terminal = pty.lock();
            let result = terminal.read(&mut buf);
            if let Ok(n) = &result { if *n > 0 { state.output(&buf[..*n]); } }
            state.tick(&mut terminal);
            result
        };
        match read_result {
            Ok(0) => {
                let exited = pty.lock().exit_code();
                if let Some(code) = exited {
                    if registry.inner.remove(&session_id).is_some() {
                        registry.publish(ServerMessage::PtyClosed {
                            session_id: session_id.clone(),
                            exit_code: Some(code),
                        });
                    }
                    break;
                }
                std::thread::sleep(READER_IDLE_SLEEP);
            }
            Ok(n) => {
                let bytes = buf[..n].to_vec();
                let offset = append_backlog(&backlog, &bytes);
                tracing::trace!(%session_id, byte_count = n, "forwarded pty output");
                registry.publish(ServerMessage::PtyOutput {
                    session_id: session_id.clone(),
                    bytes,
                    offset: Some(offset),
                });
            }
            Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(READER_IDLE_SLEEP);
            }
            Err(err) => {
                tracing::warn!(%session_id, error = %err, "pty read error");
                if registry.inner.remove(&session_id).is_some() {
                    registry.publish(ServerMessage::PtyClosed {
                        session_id: session_id.clone(),
                        exit_code: None,
                    });
                }
                break;
            }
        }
    }
}

fn server_message_session_id(message: &ServerMessage) -> Option<&str> {
    match message {
        ServerMessage::TerminalCompletions { session_id, .. } => Some(session_id),
        ServerMessage::PtyCreated { session_id, .. }
        | ServerMessage::PtyOutput { session_id, .. }
        | ServerMessage::PtyClosed { session_id, .. }
        | ServerMessage::TerminalDirectoryChanged { session_id, .. }
        | ServerMessage::TerminalDirectoryChangeFailed { session_id, .. }
        | ServerMessage::SessionCwd { session_id, .. } => Some(session_id),
        ServerMessage::SessionProgram { session_id, .. } => Some(session_id),
        ServerMessage::Ack | ServerMessage::Error { .. } | ServerMessage::HarnessStatuses { .. } => None,
    }
}

fn append_backlog(backlog: &Mutex<OutputBacklog>, bytes: &[u8]) -> u64 {
    let mut backlog = backlog.lock();
    let offset = backlog.next_offset;
    backlog.next_offset = backlog.next_offset.saturating_add(bytes.len() as u64);
    backlog.bytes.extend_from_slice(bytes);
    if backlog.bytes.len() > BACKLOG_LIMIT_BYTES {
        let extra = backlog.bytes.len() - BACKLOG_LIMIT_BYTES;
        backlog.bytes.drain(..extra);
        backlog.start_offset = backlog.start_offset.saturating_add(extra as u64);
    }
    offset
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    async fn lifecycle_wait_reaped(pid: u32) {
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if unsafe { libc::kill(pid as i32, 0) } == -1
                    && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
                { break; }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }).await.expect("PTY leader remained alive or zombie");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn lifecycle_close_reaps_four_owned_ptys() {
        let (reg, mut subscription) = SessionRegistry::new();
        for _ in 0..4 {
            let created = reg.create_with_presentation(None, 80, 24,
                Some("/bin/sh".into()), None, Presentation::Grid,
                Some(vec!["-c".into(), "trap '' HUP; while :; do :; done".into()]));
            let ServerMessage::PtyCreated { session_id, .. } = &created[0] else { panic!("{created:?}"); };
            let pid = reg.inner.get(session_id).unwrap().pty.lock().shell_pid();
            let start = std::time::Instant::now();
            let reply = reg.handle(ClientMessage::ClosePty { session_id: session_id.clone() });
            assert!(matches!(&reply[..], [ServerMessage::PtyClosed { .. }]));
            assert!(start.elapsed() < Duration::from_secs(1));
            lifecycle_wait_reaped(pid).await;
            assert!(!reg.inner.contains_key(session_id));
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
        let mut closed = 0;
        while let Ok(message) = subscription.rx.try_recv() {
            if matches!(message, ServerMessage::PtyClosed { .. }) { closed += 1; }
        }
        assert_eq!(closed, 4, "one broadcast per closed session");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn lifecycle_natural_exit_preserves_output_and_exit_notification() {
        let (reg, mut subscription) = SessionRegistry::new();
        let created = reg.create_with_presentation(None, 80, 24,
            Some("/bin/sh".into()), None, Presentation::Grid,
            Some(vec!["-c".into(), "read line; printf final-output; exit 7".into()]));
        let ServerMessage::PtyCreated { session_id, .. } = &created[0] else { panic!("{created:?}"); };
        let (pid, backlog) = {
            let entry = reg.inner.get(session_id).unwrap();
            let pid = entry.pty.lock().shell_pid();
            entry.pty.lock().write(b"go\n").unwrap();
            (pid, entry.backlog.clone())
        };
        let mut output = Vec::new();
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                match subscription.recv().await.unwrap() {
                    ServerMessage::PtyOutput { bytes, .. } => output.extend(bytes),
                    ServerMessage::PtyClosed { exit_code, .. } => {
                        assert_eq!(libc::WEXITSTATUS(exit_code.unwrap()), 7);
                        break;
                    }
                    _ => {}
                }
            }
        }).await.unwrap();
        assert!(output.windows(12).any(|bytes| bytes == b"final-output"));
        assert_eq!(backlog.lock().replay_from(None).1, output);
        assert!(!reg.inner.contains_key(session_id));
        lifecycle_wait_reaped(pid).await;
        assert!(!matches!(subscription.rx.try_recv(), Ok(ServerMessage::PtyClosed { .. })));
    }

    #[test]
    fn configured_shell_arguments_preserve_command_argv() {
        let configured=vec!["-c".to_owned(),"printf '%s' \"$1\"".to_owned(),"neoism-test".to_owned(),"literal $HOME; argument with spaces".to_owned()];
        let (program,args,integrated)=shell_for_grid(Some("/bin/sh".into()),Some(configured.clone()),Presentation::Grid).unwrap();
        assert!(!integrated);
        assert_eq!(program.as_deref(),Some("/bin/sh"));
        assert_eq!(args,configured);
        #[cfg(not(windows))]
        {
            let output=std::process::Command::new(program.unwrap()).args(args).output().unwrap();
            assert!(output.status.success());
            assert_eq!(String::from_utf8_lossy(&output.stdout),"literal $HOME; argument with spaces");
        }
    }

    #[test]
    fn configured_startup_options_are_not_mistaken_for_installed_integration() {
        for (program,configured) in [
            ("/bin/bash",vec!["--login"]),
            ("/bin/bash",vec!["--rcfile","/user/shellrc","-i"]),
            ("env",vec!["ZDOTDIR=/user/config","/bin/zsh","-i"]),
        ] {
            let configured:Vec<String>=configured.into_iter().map(str::to_owned).collect();
            let (actual,args,integrated)=shell_for_grid(Some(program.into()),Some(configured.clone()),Presentation::Grid).unwrap();
            assert_eq!(actual.as_deref(),Some(program));
            assert_eq!(args,configured);
            assert!(!integrated);
        }
    }

    #[cfg(not(windows))]
    #[test]
    fn grid_wrappers_preserve_visible_prompts_and_authenticated_lifecycle() {
        let bash=grid_bash_script();
        let zsh=grid_zsh_script(&PathBuf::from("/tmp/neoism-grid-zsh-test"));
        assert!(!bash.contains("PS1=\"$__neoism_hidden_ps1\""));
        assert!(!bash.contains("kill-whole-line"));
        assert!(!zsh.contains("PROMPT=''"));
        assert!(!zsh.contains("kill-buffer"));
        assert!(zsh.contains("$ZDOTDIR/.zshrc"));
        assert!(zsh.contains("__neoism_user_zdotdir"));
        for script in [bash,zsh] {
            for marker in ["133;A", "133;B", "133;C", "133;D", "neoism-control;%s;B", "neoism-control;%s;C", "neoism-control;%s;D", "033]7;file://", "builtin cd"] {
                assert!(script.contains(marker),"missing {marker}");
            }
        }
        assert!(block_bash_script().contains("PS1=\"$__neoism_hidden_ps1\""));
        assert!(block_zsh_script(&PathBuf::from("/tmp/legacy")).contains("RPROMPT=''"));
    }

    #[cfg(not(windows))]
    #[test]
    fn zsh_wrapper_emits_prompt_ready_markers_from_precmd() {
        let script = block_zsh_script(&PathBuf::from("/tmp/neoism-zsh-test"));
        let precmd = script
            .split("__neoism_preexec()")
            .next()
            .expect("precmd section");
        assert!(precmd.contains("133;D;%d"));
        assert!(precmd.contains("133;A\\007\\033]133;B"));
        assert!(precmd.contains("PROMPT=''"));
        assert!(precmd.contains("RPROMPT=''"));
    }

    #[cfg(unix)]
    #[test]
    fn zsh_history_survives_tab_close_without_saving_ignored_commands() {
        use std::io::Write;
        use std::os::unix::process::ExitStatusExt;
        use std::process::{Command, Stdio};

        let Some(zsh) = preferred_zsh() else { return };
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("home");
        let user = root.path().join("user config");
        let wrapper = root.path().join("wrapper");
        for dir in [&home, &user, &wrapper] {
            fs::create_dir(dir).unwrap();
        }
        let rc = wrapper.join(".zshrc");
        fs::write(&rc, block_zsh_script(&wrapper)).unwrap();
        let wrapper_history = wrapper.join(".zsh_history");
        let user_history = user.join(".zsh_history");

        for disabled in [false, true] {
            fs::write(user.join(".zshrc"), if disabled { "unset HISTFILE\n" } else { "setopt HIST_IGNORE_SPACE\n" }).unwrap();
            let mut child = Command::new(&zsh)
                // Disable host startup files and simulate the defaults from macOS /etc/zshrc.
                .args(["-d", "-f", "-i"])
                .env_clear()
                .env("HOME", &home)
                .env("ZDOTDIR", &wrapper)
                .env("HISTFILE", &wrapper_history)
                .env("__neoism_user_zdotdir", &user)
                .env("TEST_RC", &rc)
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap();
            let mut input = child.stdin.take().unwrap();
            input.write_all(b"HISTSIZE=1000 SAVEHIST=1000; source \"$TEST_RC\"\nprint kept-command\n print ignored-command\nbuiltin kill -KILL $$\n").unwrap();
            drop(input);
            assert_eq!(child.wait().unwrap().signal(), Some(libc::SIGKILL));
            assert!(!wrapper_history.exists());
            if disabled {
                assert!(!user_history.exists());
            } else {
                let history = fs::read_to_string(&user_history).unwrap();
                assert!(history.lines().any(|line| line == "print kept-command"));
                assert!(!history.contains("ignored-command"));
                fs::remove_file(&user_history).unwrap();
            }
        }
    }

    #[cfg(not(windows))]
    #[test]
    fn bash_shells_get_full_command_lifecycle_markers() {
        let (program, args) = block_shell_for_spawn("/bin/bash").expect("bash wrapper");
        assert_eq!(program, "/bin/bash");
        assert_eq!(args.first().map(String::as_str), Some("--rcfile"));
        let script = block_bash_script();
        assert!(script.contains("133;C"));
        assert!(script.contains("133;D;%d"));
        assert!(script.contains("133;A\\007\\002\\001\\033]133;B"));
    }

    #[cfg(not(windows))]
    #[test]
    fn integrated_shells_handle_neoism_cd_in_parent_shell() {
        let bash = block_bash_script();
        let zsh = block_zsh_script(&PathBuf::from("/tmp/neoism-zsh-test"));
        for script in [bash.to_string(), zsh] {
            assert!(script.contains("neoism()"));
            assert!(script.contains("builtin cd"));
            assert!(script.contains("command neoism"));
            assert!(script.contains("033]7;file://"));
        }
    }

    #[cfg(not(windows))]
    #[test]
    fn bash_wrapper_changes_the_parent_shell_and_preserves_oldpwd() {
        let root = std::env::temp_dir().join(format!(
            "neoism-cd-wrapper-test-{}-{}",
            std::process::id(),
            Uuid::new_v4(),
        ));
        let start = root.join("start");
        let target = root.join("target with spaces");
        std::fs::create_dir_all(&start).unwrap();
        std::fs::create_dir_all(&target).unwrap();
        let rc = root.join("bashrc");
        std::fs::write(&rc, block_bash_script()).unwrap();
        let status = std::process::Command::new("bash")
            .args(["--noprofile", "--norc", "-c"])
            .arg(
                r#"set -u
source "$1"
builtin cd "$2"
neoism cd "$3"
[ "$PWD" = "$3" ]
neoism cd - >/dev/null
[ "$PWD" = "$2" ]"#,
            )
            .arg("neoism-cd-test")
            .arg(&rc)
            .arg(&start)
            .arg(&target)
            .env("HOME", &root)
            .status()
            .unwrap();
        let _ = std::fs::remove_dir_all(&root);
        assert!(status.success());
    }

    #[test]
    fn unknown_session_input_errors() {
        let reg = SessionRegistry::new_for_test();
        let resp = reg.handle(ClientMessage::PtyInput {
            session_id: "nope".into(),
            bytes: vec![],
        });
        assert!(matches!(resp.first(), Some(ServerMessage::Error { .. })));
    }

    #[test]
    fn unknown_session_resize_errors() {
        let reg = SessionRegistry::new_for_test();
        let resp = reg.handle(ClientMessage::Resize {
            session_id: "nope".into(),
            cols: 80,
            rows: 24,
        });
        assert!(matches!(resp.first(), Some(ServerMessage::Error { .. })));
    }

    #[test]
    fn close_unknown_session_errors() {
        let reg = SessionRegistry::new_for_test();
        let resp = reg.handle(ClientMessage::ClosePty {
            session_id: "nope".into(),
        });
        assert!(matches!(resp.first(), Some(ServerMessage::Error { .. })));
    }

    #[test]
    fn link_unknown_pty_session_is_rejected() {
        let reg = SessionRegistry::new_for_test();
        assert!(
            !reg.link_workspace_session("ghost-pty", "tab-1".into()),
            "linking an unknown pty session must fail"
        );
        assert!(reg.workspace_session_for("ghost-pty").is_none());
        assert!(reg.pty_for_workspace_session("tab-1").is_none());
    }

    #[tokio::test]
    async fn link_bridges_pty_to_workspace_tab() {
        // `create` spawns a real shell + a `spawn_blocking` reader task,
        // so this test needs a tokio runtime.
        let reg = SessionRegistry::new_for_test();
        let created = reg.handle(ClientMessage::CreatePty {
            shell_args: None,
            presentation: None,
            cwd: None,
            cols: 80,
            rows: 24,
            shell: Some("/bin/sh".into()),
        });
        let pty_id = match created.first() {
            Some(ServerMessage::PtyCreated { session_id, .. }) => session_id.clone(),
            other => panic!("expected PtyCreated, got {other:?}"),
        };

        // Identity precedes replay bytes on explicit attach, including an
        // empty backlog. Fresh sockets no longer receive a global snapshot.
        for messages in [&created, &reg.attach(pty_id.clone(), None)] {
            assert!(matches!(messages.first(), Some(ServerMessage::PtyCreated {
                session_id, shell: Some(shell), ..
            }) if session_id.as_str() == pty_id.as_str() && shell == "/bin/sh"));
        }

        // Bridge it to a workspace tab and resolve both directions.
        assert!(reg.link_workspace_session(&pty_id, "tab-7".into()));
        assert_eq!(reg.workspace_session_for(&pty_id).as_deref(), Some("tab-7"));
        assert_eq!(
            reg.pty_for_workspace_session("tab-7").as_deref(),
            Some(pty_id.as_str())
        );

        // Closing the PTY drops the bridge with no extra bookkeeping.
        reg.handle(ClientMessage::ClosePty {
            session_id: pty_id.clone(),
        });
        assert!(reg.workspace_session_for(&pty_id).is_none());
        assert!(reg.pty_for_workspace_session("tab-7").is_none());
    }

    #[test]
    fn append_backlog_trims_oldest_bytes() {
        let backlog = Mutex::new(OutputBacklog::default());
        append_backlog(&backlog, &vec![b'a'; BACKLOG_LIMIT_BYTES + 16]);

        let retained = backlog.lock();
        assert_eq!(retained.bytes.len(), BACKLOG_LIMIT_BYTES);
        assert_eq!(retained.start_offset, 16);
        assert!(retained.bytes.iter().all(|b| *b == b'a'));
    }
}
