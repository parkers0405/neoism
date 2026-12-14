use std::collections::{HashMap, VecDeque};
use std::io::Read;
#[cfg(unix)]
use std::os::unix::process::ExitStatusExt;
use std::path::{Component, Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::{mpsc, oneshot};

pub(crate) const ACP_PROTOCOL_VERSION: u16 = 1;
const JSONRPC: &str = "2.0";
const DEFAULT_REQUEST_TIMEOUT: Duration = Duration::from_secs(45);
pub(crate) const PROMPT_TIMEOUT: Duration = Duration::from_secs(24 * 60 * 60);
const DEFAULT_TERMINAL_OUTPUT_LIMIT: usize = 1024 * 1024;
const STDERR_TAIL_LIMIT: usize = 8 * 1024;

#[derive(Clone, Debug)]
pub(crate) struct AcpServerConfig {
    pub(crate) id: String,
    pub(crate) name: String,
    pub(crate) command: String,
    pub(crate) args: Vec<String>,
    pub(crate) cwd: PathBuf,
    pub(crate) env: Vec<(String, String)>,
}

impl AcpServerConfig {
    pub(crate) fn new(
        id: impl Into<String>,
        name: impl Into<String>,
        command: impl Into<String>,
        cwd: PathBuf,
    ) -> Self {
        Self {
            id: id.into(),
            name: name.into(),
            command: command.into(),
            args: Vec::new(),
            cwd,
            env: Vec::new(),
        }
    }

    pub(crate) fn args(
        mut self,
        args: impl IntoIterator<Item = impl Into<String>>,
    ) -> Self {
        self.args = args.into_iter().map(Into::into).collect();
        self
    }
}

#[derive(Debug)]
pub(crate) enum AcpEvent {
    /// Ordered fence: all updates queued before this have been applied.
    Barrier(oneshot::Sender<()>),
    Started {
        server_id: String,
        name: String,
        pid: Option<u32>,
    },
    SessionUpdate {
        server_id: String,
        session_id: String,
        update: Value,
    },
    Request {
        server_id: String,
        id: Value,
        method: String,
        params: Value,
    },
    Stderr {
        server_id: String,
        line: String,
    },
    Exited {
        server_id: String,
        status: Option<i32>,
    },
    Error {
        server_id: String,
        message: String,
    },
}

#[derive(Clone, Debug)]
pub(crate) struct AcpRpcError {
    pub(crate) code: i64,
    pub(crate) message: String,
}

type PendingReply = oneshot::Sender<Result<Value, AcpRpcError>>;
type PendingMap = Arc<tokio::sync::Mutex<PendingRequests>>;

#[derive(Default)]
struct PendingRequests {
    replies: HashMap<u64, PendingReply>,
    closed: Option<AcpRpcError>,
}

#[derive(Clone)]
pub(crate) struct AcpClient {
    server_id: String,
    write_tx: mpsc::UnboundedSender<Value>,
    pending: PendingMap,
    next_request_id: Arc<AtomicU64>,
    // Last client clone disappearing terminates the adapter even on abort.
    _lifetime: Arc<AcpLifetime>,
    event_tx: mpsc::UnboundedSender<AcpEvent>,
}

struct AcpLifetime(Mutex<Option<oneshot::Sender<()>>>);
impl Drop for AcpLifetime {
    fn drop(&mut self) {
        if let Ok(slot) = self.0.get_mut() {
            if let Some(tx) = slot.take() {
                let _ = tx.send(());
            }
        }
    }
}

impl AcpClient {
    pub(crate) fn spawn(
        config: AcpServerConfig,
    ) -> Result<(Self, mpsc::UnboundedReceiver<AcpEvent>), String> {
        let cwd = normalize_existing_dir(&config.cwd)
            .map_err(|err| format!("Invalid ACP cwd {}: {err}", config.cwd.display()))?;
        let mut workload = crate::workload::Workload::sync(&config.command, true);
        let command = &mut workload.command;
        command
            .args(&config.args)
            .envs(config.env.iter().map(|(key, value)| (key, value)))
            .current_dir(&cwd)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        crate::tool::process::set_new_process_group(command);

        let (mut child, guard) = workload.spawn().map_err(|err| {
            format!("Could not start ACP server `{}`: {err}", config.command)
        })?;
        let pid = child.id();
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| "ACP server stdin was not available".to_string())?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| "ACP server stdout was not available".to_string())?;
        let stderr = child
            .stderr
            .take()
            .ok_or_else(|| "ACP server stderr was not available".to_string())?;

        let (event_tx, event_rx) = mpsc::unbounded_channel();
        let (write_tx, write_rx) = mpsc::unbounded_channel();
        let pending = Arc::new(tokio::sync::Mutex::new(PendingRequests::default()));
        let (shutdown_tx, shutdown_rx) = oneshot::channel();
        let stderr_tail = Arc::new(Mutex::new(VecDeque::new()));
        let command_label = std::iter::once(config.command.as_str())
            .chain(config.args.iter().map(String::as_str))
            .collect::<Vec<_>>()
            .join(" ");
        let client = Self {
            server_id: config.id.clone(),
            write_tx,
            pending: pending.clone(),
            next_request_id: Arc::new(AtomicU64::new(1)),
            _lifetime: Arc::new(AcpLifetime(Mutex::new(Some(shutdown_tx)))),
            event_tx: event_tx.clone(),
        };

        let _ = event_tx.send(AcpEvent::Started {
            server_id: config.id.clone(),
            name: config.name,
            pid,
        });
        spawn_writer(config.id.clone(), stdin, write_rx, event_tx.clone());
        let stdout_done =
            spawn_reader(config.id.clone(), stdout, pending.clone(), event_tx.clone());
        let stderr_done = spawn_stderr(
            config.id.clone(),
            stderr,
            event_tx.clone(),
            stderr_tail.clone(),
        );
        spawn_waiter(
            config.id,
            child,
            guard,
            pending,
            event_tx,
            shutdown_rx,
            stdout_done,
            stderr_tail,
            stderr_done,
            command_label,
        );

        Ok((client, event_rx))
    }

    pub(crate) async fn initialize(&self, client_managed_mutations: bool) -> Result<Value, AcpRpcError> {
        let result = self
            .request(
                "initialize",
                json!({
                    "protocolVersion": ACP_PROTOCOL_VERSION,
                    "clientCapabilities": {
                        "fs": {
                            "readTextFile": true,
                            "writeTextFile": client_managed_mutations,
                        },
                        "terminal": client_managed_mutations,
                        "_meta": {
                            "terminal_output": true,
                            "terminal_output_delta": true,
                        },
                    },
                    "clientInfo": {
                        "name": "neoism-agent",
                        "title": "Neoism",
                        "version": env!("CARGO_PKG_VERSION"),
                    },
                }),
                DEFAULT_REQUEST_TIMEOUT,
            )
            .await?;
        Ok(result)
    }

    pub(crate) async fn request(
        &self,
        method: &str,
        params: Value,
        timeout_duration: Duration,
    ) -> Result<Value, AcpRpcError> {
        let id = self.next_request_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        {
            let mut pending = self.pending.lock().await;
            if let Some(error) = &pending.closed {
                return Err(error.clone());
            }
            pending.replies.insert(id, tx);
        }
        if let Err(err) = self.write_tx.send(json!({
            "jsonrpc": JSONRPC,
            "id": id,
            "method": method,
            "params": params,
        })) {
            self.pending.lock().await.replies.remove(&id);
            return Err(AcpRpcError {
                code: -32000,
                message: format!("ACP write queue closed: {err}"),
            });
        }
        match tokio::time::timeout(timeout_duration, rx).await {
            Ok(Ok(result)) => result,
            Ok(Err(_)) => Err(AcpRpcError {
                code: -32000,
                message: format!("ACP {method} response channel closed"),
            }),
            Err(_) => {
                self.pending.lock().await.replies.remove(&id);
                Err(AcpRpcError {
                    code: -32000,
                    message: format!("ACP {method} timed out"),
                })
            }
        }
    }

    pub(crate) fn notify(&self, method: &str, params: Value) -> Result<(), String> {
        self.write_tx
            .send(json!({
                "jsonrpc": JSONRPC,
                "method": method,
                "params": params,
            }))
            .map_err(|err| format!("ACP write queue closed: {err}"))
    }

    pub(crate) fn respond(
        &self,
        id: Value,
        response: Result<Value, AcpRpcError>,
    ) -> Result<(), String> {
        let message = match response {
            Ok(result) => json!({
                "jsonrpc": JSONRPC,
                "id": id,
                "result": result,
            }),
            Err(err) => json!({
                "jsonrpc": JSONRPC,
                "id": id,
                "error": {
                    "code": err.code,
                    "message": err.message,
                },
            }),
        };
        self.write_tx
            .send(message)
            .map_err(|err| format!("ACP write queue closed: {err}"))
    }

    pub(crate) async fn drain_events(&self) -> Result<(), &'static str> {
        let (tx, rx) = oneshot::channel();
        self.event_tx
            .send(AcpEvent::Barrier(tx))
            .map_err(|_| "ACP event receiver closed")?;
        rx.await
            .map_err(|_| "ACP event barrier was not acknowledged")
    }

    pub(crate) fn server_id(&self) -> &str {
        &self.server_id
    }
}

fn spawn_writer(
    server_id: String,
    mut stdin: tokio::process::ChildStdin,
    mut write_rx: mpsc::UnboundedReceiver<Value>,
    event_tx: mpsc::UnboundedSender<AcpEvent>,
) {
    tokio::spawn(async move {
        while let Some(message) = write_rx.recv().await {
            let Ok(line) = serde_json::to_string(&message) else {
                let _ = event_tx.send(AcpEvent::Error {
                    server_id: server_id.clone(),
                    message: "Could not encode ACP JSON-RPC message".to_string(),
                });
                continue;
            };
            if let Err(err) = stdin.write_all(line.as_bytes()).await {
                let _ = event_tx.send(AcpEvent::Error {
                    server_id: server_id.clone(),
                    message: format!("ACP write failed: {err}"),
                });
                break;
            }
            if let Err(err) = stdin.write_all(b"\n").await {
                let _ = event_tx.send(AcpEvent::Error {
                    server_id: server_id.clone(),
                    message: format!("ACP newline write failed: {err}"),
                });
                break;
            }
            if let Err(err) = stdin.flush().await {
                let _ = event_tx.send(AcpEvent::Error {
                    server_id: server_id.clone(),
                    message: format!("ACP flush failed: {err}"),
                });
                break;
            }
        }
    });
}

fn spawn_reader(
    server_id: String,
    stdout: tokio::process::ChildStdout,
    pending: PendingMap,
    event_tx: mpsc::UnboundedSender<AcpEvent>,
) -> oneshot::Receiver<()> {
    let (done_tx, done_rx) = oneshot::channel();
    tokio::spawn(async move {
        let mut lines = BufReader::new(stdout).lines();
        loop {
            let line = match lines.next_line().await {
                Ok(Some(line)) => line,
                Ok(None) => break,
                Err(err) => {
                    let _ = event_tx.send(AcpEvent::Error {
                        server_id: server_id.clone(),
                        message: format!("ACP read failed: {err}"),
                    });
                    break;
                }
            };
            if line.trim().is_empty() {
                continue;
            }
            let value = match serde_json::from_str::<Value>(&line) {
                Ok(value) => value,
                Err(err) => {
                    let _ = event_tx.send(AcpEvent::Error {
                        server_id: server_id.clone(),
                        message: format!("ACP JSON parse failed: {err}: {line}"),
                    });
                    continue;
                }
            };
            let method = value.get("method").and_then(Value::as_str);
            let id = value.get("id").cloned();
            match (id, method) {
                (Some(id), Some(method)) => {
                    let _ = event_tx.send(AcpEvent::Request {
                        server_id: server_id.clone(),
                        id,
                        method: method.to_string(),
                        params: value.get("params").cloned().unwrap_or(Value::Null),
                    });
                }
                (Some(id), None) => {
                    let Some(id) = id.as_u64() else {
                        continue;
                    };
                    let Some(tx) = pending.lock().await.replies.remove(&id) else {
                        continue;
                    };
                    let reply = match (value.get("result"), value.get("error")) {
                        (Some(result), None)
                            if value["jsonrpc"] == JSONRPC && value.get("method").is_none() =>
                        {
                            Ok(result.clone())
                        }
                        (None, Some(error)) => Err(AcpRpcError {
                            code: error
                                .get("code")
                                .and_then(Value::as_i64)
                                .unwrap_or(-32000),
                            message: error
                                .get("message")
                                .and_then(Value::as_str)
                                .unwrap_or("ACP request failed")
                                .to_string(),
                        }),
                        _ => Err(AcpRpcError {
                            code: -32000,
                            message: "Malformed ACP JSON-RPC response".into(),
                        }),
                    };
                    let _ = tx.send(reply);
                }
                (None, Some("session/update")) => {
                    let params = value.get("params").cloned().unwrap_or(Value::Null);
                    let session_id = params
                        .get("sessionId")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string();
                    let update = params.get("update").cloned().unwrap_or(Value::Null);
                    let _ = event_tx.send(AcpEvent::SessionUpdate {
                        server_id: server_id.clone(),
                        session_id,
                        update,
                    });
                }
                (None, Some("_auth/status_update")) => {
                    // Claude advertises this extension and sends auth state as
                    // a notification, not an RPC failure.
                    tracing::debug!(server_id, "ACP auth status updated");
                }
                (None, Some(method)) => {
                    let _ = event_tx.send(AcpEvent::Error {
                        server_id: server_id.clone(),
                        message: format!(
                            "Unhandled ACP notification {method}: {}",
                            value.get("params").cloned().unwrap_or(Value::Null)
                        ),
                    });
                }
                (None, None) => {
                    let _ = event_tx.send(AcpEvent::Error {
                        server_id: server_id.clone(),
                        message: "ACP message had neither id nor method".to_string(),
                    });
                }
            }
        }
        let _ = done_tx.send(());
    });
    done_rx
}

fn spawn_stderr(
    server_id: String,
    stderr: tokio::process::ChildStderr,
    event_tx: mpsc::UnboundedSender<AcpEvent>,
    tail: Arc<Mutex<VecDeque<String>>>,
) -> oneshot::Receiver<()> {
    let (done_tx, done_rx) = oneshot::channel();
    tokio::spawn(async move {
        let mut lines = BufReader::new(stderr).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            if let Ok(mut tail) = tail.lock() {
                tail.push_back(line.clone());
                while tail.iter().map(String::len).sum::<usize>() > STDERR_TAIL_LIMIT {
                    tail.pop_front();
                }
            }
            let _ = event_tx.send(AcpEvent::Stderr {
                server_id: server_id.clone(),
                line,
            });
        }
        let _ = done_tx.send(());
    });
    done_rx
}

fn spawn_waiter(
    server_id: String,
    mut child: tokio::process::Child,
    guard: crate::workload::Guard,
    pending: PendingMap,
    event_tx: mpsc::UnboundedSender<AcpEvent>,
    shutdown: oneshot::Receiver<()>,
    mut stdout_done: oneshot::Receiver<()>,
    stderr_tail: Arc<Mutex<VecDeque<String>>>,
    stderr_done: oneshot::Receiver<()>,
    command_label: String,
) {
    tokio::spawn(async move {
        let exit = async {
            tokio::select! {
                result = child.wait() => result.ok().and_then(|status| status.code()),
                never = guard.regulate() => match never {},
                _ = shutdown => {
                    crate::tool::process::kill_process_group(child.id());
                    let _ = child.kill().await;
                    child.wait().await.ok().and_then(|status| status.code())
                }
            }
        };
        tokio::pin!(exit);
        let status = tokio::select! {
            status = &mut exit => {
                // Let the reader dispatch a final reply already written to the pipe.
                let _ = tokio::time::timeout(Duration::from_millis(100), &mut stdout_done).await;
                Some(status)
            }
            _ = &mut stdout_done => {
                // Preserve exit diagnostics when the process is exiting, but do
                // not wait for the prompt deadline if it only closed stdout.
                tokio::time::timeout(Duration::from_millis(100), &mut exit).await.ok()
            }
        };
        let _ = tokio::time::timeout(Duration::from_millis(100), stderr_done).await;
        let stderr = stderr_tail
            .lock()
            .ok()
            .map(|tail| tail.iter().cloned().collect::<Vec<_>>().join("\n"))
            .unwrap_or_default();
        let detail = if stderr.trim().is_empty() {
            String::new()
        } else {
            format!("; stderr: {}", stderr.trim())
        };
        let error = AcpRpcError {
            code: -32000,
            message: match status {
                Some(status) => {
                    format!("ACP server `{command_label}` exited (status {status:?}){detail}")
                }
                None => format!("ACP server `{command_label}` closed stdout before replying{detail}"),
            },
        };
        {
            let mut pending = pending.lock().await;
            pending.closed = Some(error.clone());
            for (_, tx) in pending.replies.drain() {
                let _ = tx.send(Err(error.clone()));
            }
        }
        let status = match status {
            Some(status) => status,
            None => exit.await,
        };
        let _ = event_tx.send(AcpEvent::Exited { server_id, status });
    });
}

pub(crate) fn normalize_existing_dir(path: &Path) -> std::io::Result<PathBuf> {
    let path = crate::windows_process::canonicalize_path(path)?;
    if path.is_dir() {
        Ok(path)
    } else {
        Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "path is not a directory",
        ))
    }
}

pub(crate) fn workspace_path(
    cwd: &Path,
    raw: Option<&str>,
) -> Result<PathBuf, AcpRpcError> {
    let raw = raw.ok_or_else(|| AcpRpcError {
        code: -32602,
        message: "ACP request missing path".to_string(),
    })?;
    let path = normalize_absolute_path(Path::new(raw)).ok_or_else(|| AcpRpcError {
        code: -32602,
        message: format!("ACP path must be absolute: {raw}"),
    })?;
    if !path.is_absolute() {
        return Err(AcpRpcError {
            code: -32602,
            message: format!("ACP path must be absolute: {raw}"),
        });
    }

    let root =
        crate::windows_process::canonicalize_path(cwd).map_err(|err| AcpRpcError {
            code: -32000,
            message: format!("Could not resolve workspace {}: {err}", cwd.display()),
        })?;
    let existing_ancestor = nearest_existing_ancestor(
        path.parent().unwrap_or(path.as_path()),
    )
    .ok_or_else(|| AcpRpcError {
        code: -32000,
        message: format!("Could not resolve parent for {}", path.display()),
    })?;
    let existing_ancestor = crate::windows_process::canonicalize_path(&existing_ancestor)
        .map_err(|err| AcpRpcError {
            code: -32000,
            message: format!(
                "Could not resolve ancestor {}: {err}",
                existing_ancestor.display()
            ),
        })?;
    if !existing_ancestor.starts_with(&root) {
        return Err(AcpRpcError {
            code: -32000,
            message: format!(
                "ACP file access outside workspace is blocked: {}",
                path.display()
            ),
        });
    }
    Ok(path)
}

fn normalize_absolute_path(path: &Path) -> Option<PathBuf> {
    if !path.is_absolute() {
        return None;
    }
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Prefix(prefix) => out.push(prefix.as_os_str()),
            Component::RootDir => out.push(component.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            Component::Normal(part) => out.push(part),
        }
    }
    Some(out)
}

fn nearest_existing_ancestor(path: &Path) -> Option<PathBuf> {
    let mut current = path;
    loop {
        if current.exists() {
            return Some(current.to_path_buf());
        }
        current = current.parent()?;
    }
}

#[derive(Clone)]
pub(crate) struct AcpTerminalManager {
    cwd: PathBuf,
    services: neoism_agent_service_api::AgentServices,
    next_id: Arc<AtomicU64>,
    terminals: Arc<Mutex<HashMap<String, Arc<AcpTerminal>>>>,
}

impl AcpTerminalManager {
    pub(crate) fn new(
        cwd: PathBuf,
        services: neoism_agent_service_api::AgentServices,
    ) -> Self {
        Self {
            cwd,
            services,
            next_id: Arc::new(AtomicU64::new(1)),
            terminals: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub(crate) fn create(&self, params: &Value) -> Result<Value, AcpRpcError> {
        let command = params
            .get("command")
            .and_then(Value::as_str)
            .ok_or_else(|| AcpRpcError {
                code: -32602,
                message: "terminal/create missing command".to_string(),
            })?
            .to_string();
        let args = params
            .get("args")
            .and_then(Value::as_array)
            .map(|args| {
                args.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let cwd = params
            .get("cwd")
            .and_then(Value::as_str)
            .map(PathBuf::from)
            .unwrap_or_else(|| self.cwd.clone());
        let cwd = normalize_terminal_cwd(&self.cwd, &cwd)?;
        let output_limit = params
            .get("outputByteLimit")
            .and_then(Value::as_u64)
            .map(|v| v as usize)
            .unwrap_or(DEFAULT_TERMINAL_OUTPUT_LIMIT);

        let executable = resolve_acp_terminal_command(&self.services, &command, &cwd)
            .map_err(|error| AcpRpcError {
                code: -32000,
                message: error.to_string(),
            })?;
        let mut child_cmd = Command::new(executable);
        child_cmd
            .args(&args)
            .current_dir(&cwd)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        if let Some(env) = params.get("env").and_then(Value::as_array) {
            for item in env {
                if let (Some(name), Some(value)) = (
                    item.get("name").and_then(Value::as_str),
                    item.get("value").and_then(Value::as_str),
                ) {
                    child_cmd.env(name, value);
                }
            }
        }
        crate::windows_process::hide_std_command(&mut child_cmd);

        let mut child = child_cmd.spawn().map_err(|err| AcpRpcError {
            code: -32000,
            message: format!("Could not create ACP terminal `{command}`: {err}"),
        })?;
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let terminal_id =
            format!("neoism-{}", self.next_id.fetch_add(1, Ordering::Relaxed));
        let terminal = Arc::new(AcpTerminal::new(output_limit));
        if let Ok(mut terminals) = self.terminals.lock() {
            terminals.insert(terminal_id.clone(), terminal.clone());
        }
        if let Some(stdout) = stdout {
            terminal.capture(stdout);
        }
        if let Some(stderr) = stderr {
            terminal.capture(stderr);
        }
        terminal.wait(child);
        Ok(json!({ "terminalId": terminal_id }))
    }

    pub(crate) fn output(&self, params: &Value) -> Result<Value, AcpRpcError> {
        let terminal = self.terminal(params)?;
        let (output, truncated) = terminal.output();
        Ok(json!({
            "output": output,
            "truncated": truncated,
            "exitStatus": terminal.exit_status_json(),
        }))
    }

    pub(crate) fn wait_for_exit(&self, params: &Value) -> Result<Value, AcpRpcError> {
        Ok(self.terminal(params)?.wait_for_exit_json())
    }

    pub(crate) fn kill(&self, params: &Value) -> Result<Value, AcpRpcError> {
        self.terminal(params)?.kill();
        Ok(json!({}))
    }

    pub(crate) fn release(&self, params: &Value) -> Result<Value, AcpRpcError> {
        let id = params
            .get("terminalId")
            .and_then(Value::as_str)
            .ok_or_else(|| AcpRpcError {
                code: -32602,
                message: "terminal request missing terminalId".to_string(),
            })?;
        let terminal = self
            .terminals
            .lock()
            .ok()
            .and_then(|mut terminals| terminals.remove(id));
        if let Some(terminal) = terminal {
            terminal.kill();
        }
        Ok(json!({}))
    }

    fn terminal(&self, params: &Value) -> Result<Arc<AcpTerminal>, AcpRpcError> {
        let id = params
            .get("terminalId")
            .and_then(Value::as_str)
            .ok_or_else(|| AcpRpcError {
                code: -32602,
                message: "terminal request missing terminalId".to_string(),
            })?;
        self.terminals
            .lock()
            .ok()
            .and_then(|terminals| terminals.get(id).cloned())
            .ok_or_else(|| AcpRpcError {
                code: -32000,
                message: format!("Unknown ACP terminal id `{id}`"),
            })
    }
}

fn resolve_acp_terminal_command(
    services: &neoism_agent_service_api::AgentServices,
    command: &str,
    cwd: &Path,
) -> anyhow::Result<PathBuf> {
    let requested_command = crate::executable::in_directory(command, cwd);
    crate::executable::resolve_command(
        services,
        requested_command,
        neoism_agent_service_api::ExecutablePurpose::ExternalAgent,
        "ACP terminal command",
    )
}

#[cfg(test)]
mod executable_tests {
    use super::*;
    use crate::executable::test_support::FakeExecutableService;

    #[test]
    fn acp_terminal_honors_injected_path_and_reports_missing_executable() {
        let injected = PathBuf::from("/injected/acp-command");
        let mut services = crate::standard_services();
        services.executables =
            Arc::new(FakeExecutableService::with("acp-command", &injected));
        assert_eq!(
            resolve_acp_terminal_command(&services, "acp-command", Path::new("."))
                .unwrap(),
            injected
        );

        services.executables = Arc::new(FakeExecutableService::default());
        let error =
            resolve_acp_terminal_command(&services, "acp-command", Path::new("."))
                .unwrap_err()
                .to_string();
        assert!(error
            .contains("ACP terminal command executable `acp-command` is unavailable"));
        assert!(error.contains("install it"));
    }
}

struct AcpTerminal {
    output: Mutex<String>,
    truncated: Mutex<bool>,
    limit: usize,
    exit_status: Mutex<Option<AcpTerminalExit>>,
    child: Mutex<Option<Child>>,
    condvar: Condvar,
}

#[derive(Clone, Debug)]
struct AcpTerminalExit {
    exit_code: Option<i32>,
    signal: Option<String>,
}

impl AcpTerminal {
    fn new(limit: usize) -> Self {
        Self {
            output: Mutex::new(String::new()),
            truncated: Mutex::new(false),
            limit,
            exit_status: Mutex::new(None),
            child: Mutex::new(None),
            condvar: Condvar::new(),
        }
    }

    fn capture(self: &Arc<Self>, mut reader: impl Read + Send + 'static) {
        let this = self.clone();
        std::thread::spawn(move || {
            let mut buffer = [0_u8; 8192];
            loop {
                match reader.read(&mut buffer) {
                    Ok(0) => break,
                    Ok(n) => this.append_output(&String::from_utf8_lossy(&buffer[..n])),
                    Err(_) => break,
                }
            }
        });
    }

    fn wait(self: &Arc<Self>, child: Child) {
        if let Ok(mut slot) = self.child.lock() {
            *slot = Some(child);
        }
        let this = self.clone();
        std::thread::spawn(move || {
            let status = loop {
                let maybe_status = {
                    let mut slot = match this.child.lock() {
                        Ok(slot) => slot,
                        Err(_) => return,
                    };
                    slot.as_mut()
                        .and_then(|child| child.try_wait().ok())
                        .flatten()
                };
                if maybe_status.is_some() {
                    break maybe_status;
                }
                std::thread::sleep(Duration::from_millis(50));
            };
            let exit = AcpTerminalExit {
                exit_code: status.as_ref().and_then(|status| status.code()),
                signal: status.as_ref().and_then(acp_exit_signal),
            };
            if let Ok(mut exit_status) = this.exit_status.lock() {
                *exit_status = Some(exit);
            }
            this.condvar.notify_all();
        });
    }

    fn append_output(&self, text: &str) {
        let Ok(mut output) = self.output.lock() else {
            return;
        };
        output.push_str(text);
        if output.len() > self.limit {
            let drop_bytes = output.len().saturating_sub(self.limit);
            let mut split = drop_bytes.min(output.len());
            while !output.is_char_boundary(split) && split < output.len() {
                split += 1;
            }
            output.drain(..split);
            if let Ok(mut truncated) = self.truncated.lock() {
                *truncated = true;
            }
        }
    }

    fn output(&self) -> (String, bool) {
        let output = self.output.lock().map(|s| s.clone()).unwrap_or_default();
        let truncated = self.truncated.lock().map(|value| *value).unwrap_or(false);
        (output, truncated)
    }

    fn exit_status_json(&self) -> Value {
        self.exit_status
            .lock()
            .ok()
            .and_then(|status| status.clone())
            .map(|status| {
                json!({
                    "exitCode": status.exit_code,
                    "signal": status.signal,
                })
            })
            .unwrap_or(Value::Null)
    }

    fn wait_for_exit_json(&self) -> Value {
        let mut guard = match self.exit_status.lock() {
            Ok(guard) => guard,
            Err(_) => return json!({ "exitCode": null, "signal": null }),
        };
        let started = Instant::now();
        while guard.is_none() {
            let Ok((next_guard, _)) =
                self.condvar.wait_timeout(guard, Duration::from_millis(100))
            else {
                return json!({ "exitCode": null, "signal": null });
            };
            guard = next_guard;
            if started.elapsed() > PROMPT_TIMEOUT {
                break;
            }
        }
        guard
            .clone()
            .map(|status| {
                json!({
                    "exitCode": status.exit_code,
                    "signal": status.signal,
                })
            })
            .unwrap_or_else(|| json!({ "exitCode": null, "signal": null }))
    }

    fn kill(&self) {
        if let Ok(mut child) = self.child.lock() {
            if let Some(child) = child.as_mut() {
                let _ = child.kill();
            }
        }
    }
}

#[cfg(unix)]
fn acp_exit_signal(status: &std::process::ExitStatus) -> Option<String> {
    status.signal().map(|signal| signal.to_string())
}

#[cfg(not(unix))]
fn acp_exit_signal(_status: &std::process::ExitStatus) -> Option<String> {
    None
}

fn normalize_terminal_cwd(workspace: &Path, cwd: &Path) -> Result<PathBuf, AcpRpcError> {
    let cwd =
        crate::windows_process::canonicalize_path(cwd).map_err(|err| AcpRpcError {
            code: -32000,
            message: format!("Could not resolve terminal cwd {}: {err}", cwd.display()),
        })?;
    let workspace =
        crate::windows_process::canonicalize_path(workspace).map_err(|err| {
            AcpRpcError {
                code: -32000,
                message: format!(
                    "Could not resolve workspace {}: {err}",
                    workspace.display()
                ),
            }
        })?;
    if cwd.starts_with(&workspace) {
        Ok(cwd)
    } else {
        Err(AcpRpcError {
            code: -32000,
            message: format!(
                "ACP terminal cwd outside workspace is blocked: {}",
                cwd.display()
            ),
        })
    }
}

#[cfg(all(test, unix))]
mod lifetime_tests {
    use super::*;

    #[tokio::test]
    async fn event_barrier_drains_updates_before_success_response() {
        let update = json!({"jsonrpc":"2.0", "method":"session/update", "params":{
            "sessionId":"sess", "update":{"sessionUpdate":"agent_message_chunk", "content":{"text":"final"}}
        }}).to_string();
        let response =
            json!({"jsonrpc":"2.0", "id":1, "result":{"stopReason":"end_turn"}})
                .to_string();
        let script = format!("read line; printf '%s\\n' '{update}' '{response}'");
        let config =
            AcpServerConfig::new("mock", "Mock", "/bin/sh", std::env::temp_dir())
                .args(["-c", &script]);
        let (client, mut events) = AcpClient::spawn(config).unwrap();
        let updates = Arc::new(Mutex::new(Vec::new()));
        let seen = updates.clone();
        let handler = tokio::spawn(async move {
            while let Some(event) = events.recv().await {
                match event {
                    AcpEvent::SessionUpdate { update, .. } => {
                        seen.lock().unwrap().push(update)
                    }
                    AcpEvent::Barrier(reply) => {
                        let _ = reply.send(());
                    }
                    _ => {}
                }
            }
        });
        let response = client
            .request("session/prompt", json!({}), Duration::from_secs(3))
            .await
            .unwrap();
        assert_eq!(response["stopReason"], "end_turn");
        tokio::time::timeout(Duration::from_secs(2), client.drain_events())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(updates.lock().unwrap()[0]["content"]["text"], "final");
        handler.abort();
    }

    #[tokio::test]
    async fn acp_prompt_stdout_eof_fails_while_process_is_still_alive() {
        let config = AcpServerConfig::new("mock", "Mock", "/bin/sh", std::env::temp_dir())
            .args(["-c", "read line; exec 1>&-; read line"]);
        let (client, _events) = AcpClient::spawn(config).unwrap();
        for _ in 0..2 {
            let error = tokio::time::timeout(
                Duration::from_secs(2),
                client.request("session/prompt", json!({}), Duration::from_secs(30)),
            )
            .await
            .expect("stdout EOF must not wait for the RPC deadline")
            .unwrap_err();
            assert!(error.message.contains("closed stdout before replying"));
        }
    }

    #[tokio::test]
    async fn acp_prompt_rejects_conflicting_rpc_result_and_error() {
        let reply = json!({"jsonrpc":"2.0", "id":1, "result":{"stopReason":"end_turn"},
            "error":{"code":-32000,"message":"failed"}});
        let script = format!("read line; printf '%s\\n' '{reply}'");
        let config = AcpServerConfig::new("mock", "Mock", "/bin/sh", std::env::temp_dir())
            .args(["-c", &script]);
        let (client, _events) = AcpClient::spawn(config).unwrap();
        let error = client
            .request("session/prompt", json!({}), Duration::from_secs(3))
            .await
            .unwrap_err();
        assert!(error.message.contains("Malformed ACP JSON-RPC response"));
    }

    #[tokio::test]
    async fn dropping_last_client_terminates_adapter_process() {
        let config =
            AcpServerConfig::new("test", "Test", "/bin/sh", std::env::temp_dir())
                .args(["-c", "sleep 30"]);
        let (client, mut events) = AcpClient::spawn(config).unwrap();
        let pid = match events.recv().await.unwrap() {
            AcpEvent::Started { pid: Some(pid), .. } => pid,
            _ => panic!("expected ACP process"),
        };
        drop(client);
        tokio::time::timeout(Duration::from_secs(3), async {
            while let Some(event) = events.recv().await {
                if matches!(event, AcpEvent::Exited { .. }) {
                    return;
                }
            }
            panic!("no exit event");
        })
        .await
        .expect("client drop must stop process");
        assert_ne!(unsafe { libc::kill(pid as libc::pid_t, 0) }, 0);
    }

    #[tokio::test]
    async fn process_exit_error_includes_bounded_stderr() {
        let config =
            AcpServerConfig::new("test", "Test", "/bin/sh", std::env::temp_dir())
                .args(["-c", "read line; echo 'requires Node 22' >&2; exit 254"]);
        let (client, _events) = AcpClient::spawn(config).unwrap();
        let error = client
            .request("initialize", json!({}), Duration::from_secs(3))
            .await
            .unwrap_err();
        assert!(error.message.contains("status Some(254)"));
        assert!(error.message.contains("requires Node 22"));
        assert!(error.message.contains("/bin/sh"));
    }
}
