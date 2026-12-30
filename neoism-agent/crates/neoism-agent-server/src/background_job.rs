use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context;
use axum::extract::{Path as AxumPath, State};
use axum::Json;
use futures::future::{FusedFuture, FutureExt};
use neoism_agent_core::{
    create, event_type, EventPayload, Id, IdDirection, IdKind, PermissionRule,
    PromptPart, PromptRequest,
};
use serde::Serialize;
use serde_json::{json, Value};
use tokio::io::AsyncReadExt;
#[cfg(test)]
use tokio::process::Command;
use tokio::sync::{oneshot, Notify, RwLock};

use crate::error::ApiError;
use crate::state::AppState;
use crate::tool::{self, process, shell_scan};
use crate::{ensure_tool_permission, now_millis};

pub(crate) const BACKGROUND_TASK_COMPLETION_SYSTEM_MARKER: &str =
    "Agent runtime notification: background shell task completion.";
const DEFAULT_TIMEOUT_MS: u64 = 30 * 60 * 1000;
const MODEL_SHELL_WAIT: Duration = Duration::from_secs(20);

tokio::task_local! {
    pub(crate) static SHELL_WAIT: Duration;
}

// Opt in at provider dispatch, not inside the generic tool runtime: a bash
// child of compose must return its actual output to the calling program.
pub(crate) async fn model_call<F: std::future::Future>(name: &str, call: F) -> F::Output {
    if name == "bash" {
        SHELL_WAIT.scope(MODEL_SHELL_WAIT, call).await
    } else {
        call.await
    }
}
const DEFAULT_OUTPUT_LIMIT_BYTES: usize = 256 * 1024;
const BACKGROUND_TASK_RESULT_INLINE_CHARS: usize = 32_000;

/// Lazily allocated background-process state for one workspace generation.
#[derive(Default)]
pub(crate) struct BackgroundWorkspaceRuntime {
    pub(crate) jobs: RwLock<HashMap<String, BackgroundJob>>,
    pub(crate) cancellations: RwLock<HashMap<String, oneshot::Sender<()>>>,
    closed: std::sync::atomic::AtomicBool,
    active_jobs: AtomicUsize,
    settled: Notify,
}

impl BackgroundWorkspaceRuntime {
    pub(crate) async fn cancel_and_clear(&self) {
        self.closed.store(true, std::sync::atomic::Ordering::SeqCst);
        let cancellations = std::mem::take(&mut *self.cancellations.write().await);
        for (_, cancel) in cancellations {
            let _ = cancel.send(());
        }
        let drained = async {
            loop {
                let settled = self.settled.notified();
                if self.active_jobs.load(Ordering::Acquire) == 0 {
                    break;
                }
                settled.await;
            }
        };
        if tokio::time::timeout(Duration::from_secs(10), drained)
            .await
            .is_err()
        {
            tracing::warn!(
                active_jobs = self.active_jobs.load(Ordering::Acquire),
                "timed out draining background jobs during workspace shutdown"
            );
        }
        self.jobs.write().await.clear();
    }
}

pub(crate) async fn family_has_running_jobs(
    state: &AppState,
    descendants: &std::collections::BTreeSet<String>,
    root_session_id: &str,
) -> bool {
    for runtime in state.inner.workspace_runtimes.runtimes().await {
        let Some(background) = runtime.background_if_allocated() else {
            continue;
        };
        if background.jobs.read().await.values().any(|job| {
            job.status == BackgroundJobStatus::Running
                && (job.session_id == root_session_id
                    || descendants.contains(&job.session_id))
        }) {
            return true;
        }
    }
    false
}

pub(crate) async fn running_jobs_for_family(
    state: &AppState,
    family: &std::collections::HashSet<String>,
) -> (u64, Vec<neoism_agent_core::BackgroundJobRuntimeSnapshot>) {
    loop {
        let before = state.inner.background_jobs_revision.load(Ordering::Acquire);
        let mut jobs = Vec::new();
        for runtime in state.inner.workspace_runtimes.runtimes().await {
            let Some(background) = runtime.background_if_allocated() else {
                continue;
            };
            jobs.extend(
                background
                    .jobs
                    .read()
                    .await
                    .values()
                    .filter(|job| {
                        job.status == BackgroundJobStatus::Running
                            && family.contains(&job.session_id)
                    })
                    .map(|job| neoism_agent_core::BackgroundJobRuntimeSnapshot {
                        job_id: job.id.clone(),
                        session_id: job.session_id.clone(),
                        started_at: job.started_at,
                    }),
            );
        }
        jobs.extend(state.inner.composition_background.running_for_family(state, family).await);
        let after = state.inner.background_jobs_revision.load(Ordering::Acquire);
        if before != after {
            continue;
        }
        jobs.sort_by(|left, right| {
            left.started_at
                .cmp(&right.started_at)
                .then_with(|| left.job_id.cmp(&right.job_id))
        });
        return (after, jobs);
    }
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct BackgroundJob {
    pub(crate) id: String,
    pub(crate) session_id: String,
    pub(crate) description: String,
    pub(crate) command: String,
    pub(crate) cwd: String,
    pub(crate) shell: String,
    pub(crate) status: BackgroundJobStatus,
    pub(crate) started_at: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) finished_at: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) exit_code: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) signal: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) pid: Option<u32>,
    pub(crate) timeout_ms: u64,
    pub(crate) output_limit_bytes: usize,
    pub(crate) output_truncated: bool,
    pub(crate) output: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) error: Option<String>,
    pub(crate) command_patterns: Vec<String>,
    pub(crate) always_patterns: Vec<String>,
    pub(crate) external_dirs: Vec<String>,
    #[serde(skip)]
    pub(crate) snapshot_metadata: Option<Arc<Value>>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum BackgroundJobStatus {
    Running,
    Completed,
    Cancelled,
    Error,
    TimedOut,
}

impl BackgroundJobStatus {
    fn as_str(&self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Completed => "completed",
            Self::Cancelled => "cancelled",
            Self::Error => "error",
            Self::TimedOut => "timed_out",
        }
    }

    fn result_tag(&self) -> &'static str {
        match self {
            Self::Completed | Self::Cancelled => "background_task_result",
            Self::Running | Self::Error | Self::TimedOut => "background_task_error",
        }
    }
}

struct JobFinish {
    status: BackgroundJobStatus,
    exit_code: Option<i32>,
    signal: Option<i32>,
    output: String,
    output_truncated: bool,
    error: Option<String>,
}

#[derive(Default)]
struct LimitedOutput {
    bytes: Vec<u8>,
    truncated: bool,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct BackgroundJobStopResponse {
    job_id: String,
    status: &'static str,
}

pub(crate) async fn start_background_task_tool(
    state: &AppState,
    generation: crate::workspace_runtime::PluginGenerationLease,
    session_id: &Id,
    permissions: &[PermissionRule],
    input: Value,
    env: BTreeMap<String, String>,
) -> Result<tool::ToolExecutionResult, String> {
    let parent = state
        .inner
        .store
        .get_session(session_id.as_str())
        .await
        .map_err(|error| error.to_string())?
        .ok_or_else(|| format!("session {session_id} not found"))?;
    let command = string_arg(&input, "command")
        .ok_or_else(|| "tool argument command is required".to_string())?;
    let description = string_arg(&input, "description")
        .unwrap_or_else(|| command.chars().take(80).collect::<String>());
    let cwd = resolve_job_cwd(&parent.directory, optional_cwd(&input), permissions)?;
    let background = generation.background().map_err(|error| error.to_string())?;
    let project_root =
        crate::windows_process::canonicalize_path(Path::new(&parent.directory))
            .map_err(|error| format!("failed to resolve project directory: {error}"))?;
    let scan = shell_scan::scan(
        &command,
        &cwd,
        &project_root,
        state.inner.utilities.shell.kind(),
    );
    for dir in &scan.external_dirs {
        ensure_tool_permission(permissions, "external_directory", dir)?;
    }
    if scan.command_patterns.is_empty() {
        ensure_tool_permission(permissions, "bash", command.trim())?;
    } else {
        for pattern in &scan.command_patterns {
            ensure_tool_permission(permissions, "bash", pattern)?;
        }
    }

    let timeout_ms = u64_arg(&input, "timeout")
        .or_else(|| u64_arg(&input, "timeoutMs"))
        .unwrap_or(DEFAULT_TIMEOUT_MS)
        .max(1);
    let output_limit_bytes = usize_arg(&input, "outputLimit")
        .or_else(|| usize_arg(&input, "output_limit"))
        .or_else(|| usize_arg(&input, "maxOutputBytes"))
        .unwrap_or(DEFAULT_OUTPUT_LIMIT_BYTES)
        .max(1);
    let runtime = &state.inner.utilities.shell;
    let shell = runtime.program().to_string_lossy().into_owned();
    let mut workload = crate::workload::Workload::new(&shell, true).await;
    let command_proc = &mut workload.command;
    runtime.apply_command(command_proc, &command, true);
    command_proc
        .current_dir(&cwd)
        .env("TERM", "xterm-256color")
        .env("NEOISM_TERMINAL", "1")
        .envs(env)
        .kill_on_drop(true)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    process::set_new_process_group(command_proc);
    let _execution_admission =
        crate::execution_activity::admission_guard(state, session_id.as_str()).await;
    let (child, guard) = workload
        .spawn()
        .with_context(|| format!("failed to spawn shell {shell}"))
        .map_err(|error| error.to_string())?;
    let job = shell_job(session_id, description, command, cwd, shell, child.id(), timeout_ms, output_limit_bytes, scan);
    let (cancel_tx, cancel_rx) = oneshot::channel();
    let execution = shell_execution(child, guard, job.clone(), cancel_rx);
    register_job(state, generation, background, job, cancel_tx, execution, None)
        .await.map_err(|error| error.to_string())
}

pub(crate) fn shell_job(
    session_id: &Id,
    description: String,
    command: String,
    cwd: PathBuf,
    shell: String,
    pid: Option<u32>,
    timeout_ms: u64,
    output_limit_bytes: usize,
    scan: shell_scan::ShellScan,
) -> BackgroundJob {
    let job_id = create("job", IdDirection::Ascending, None);
    BackgroundJob {
        id: job_id,
        session_id: session_id.to_string(),
        description,
        command,
        cwd: cwd.to_string_lossy().to_string(),
        shell,
        status: BackgroundJobStatus::Running,
        started_at: now_millis(),
        finished_at: None,
        exit_code: None,
        signal: None,
        pid,
        timeout_ms,
        output_limit_bytes,
        output_truncated: false,
        output: String::new(),
        error: None,
        command_patterns: scan.command_patterns.iter().cloned().collect(),
        always_patterns: scan.always_patterns.iter().cloned().collect(),
        external_dirs: scan.external_dirs.iter().cloned().collect(),
        snapshot_metadata: None,
    }
}

pub(crate) enum ShellOutcome {
    Inline(i32, String, bool, crate::snapshot::BashSnapshot),
    Running(tool::ToolExecutionResult),
}

pub(crate) async fn model_shell(
    state: &AppState,
    generation: crate::workspace_runtime::PluginGenerationLease,
    mut job: BackgroundJob,
    spec: crate::local_process::ProcessSpec,
    cancel: Option<Arc<std::sync::atomic::AtomicBool>>,
    wait: Duration,
    snapshot: crate::snapshot::BashSnapshot,
    handoff: impl Send + 'static,
) -> anyhow::Result<ShellOutcome> {
    let mut workload = crate::workload::Workload::new(&spec.executable, true).await;
    let command = &mut workload.command;
    command.args(spec.args).envs(spec.env).current_dir(spec.cwd.context("missing shell directory")?)
        .kill_on_drop(true).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    process::set_new_process_group(command);
    let cancelled = || cancel.as_ref().is_some_and(|flag| flag.load(Ordering::SeqCst));
    anyhow::ensure!(!cancelled(), "command aborted");
    let (child, guard) = workload.spawn().context("failed to spawn process")?;
    let started = tokio::time::Instant::now();
    job.started_at = now_millis();
    job.pid = child.id();
    let (cancel_tx, cancel_rx) = oneshot::channel();
    let process = shell_execution(child, guard, job.clone(), cancel_rx);
    // Keep the pairing file, timeout, pipes and workload guard in one owned
    // future. Moving the pin to the supervisor never re-spawns the process.
    let mut execution = Box::pin(async move {
        let _handoff = handoff;
        process.await
    });
    let admission = async {
        tokio::time::sleep_until(started + wait).await;
        // Termination can outlast the timeout. Don't promote cleanup work.
        if started.elapsed() >= Duration::from_millis(job.timeout_ms) {
            std::future::pending::<()>().await;
        }
        let admission = crate::execution_activity::admission_guard(state, &job.session_id).await;
        let background = generation.background().map_err(|err| anyhow::anyhow!(err.to_string()))?;
        Ok::<_, anyhow::Error>((admission, background))
    };
    tokio::select! {
        biased;
        _ = process::wait_for_cancel(cancel.clone()) => anyhow::bail!("command aborted"),
        finish = &mut execution => {
            if finish.status == BackgroundJobStatus::TimedOut {
                anyhow::bail!("process timed out after {}ms", job.timeout_ms);
            }
            Ok(ShellOutcome::Inline(finish.exit_code.unwrap_or(-1), finish.output, finish.output_truncated, snapshot))
        }
        ready = admission => {
            let (_admission, background) = ready?;
            anyhow::ensure!(!cancelled(), "command aborted");
            let result = register_job(state, generation, background, job, cancel_tx, execution, Some(snapshot)).await?;
            Ok(ShellOutcome::Running(result))
        }
    }
}

async fn register_job(
    state: &AppState,
    generation: crate::workspace_runtime::PluginGenerationLease,
    background: Arc<BackgroundWorkspaceRuntime>,
    job: BackgroundJob,
    cancel_tx: oneshot::Sender<()>,
    execution: impl std::future::Future<Output = JobFinish> + Send + 'static,
    snapshot: Option<crate::snapshot::BashSnapshot>,
) -> anyhow::Result<tool::ToolExecutionResult> {
    // No suspension between publishing ownership and spawning its supervisor.
    let mut cancellations = background.cancellations.write().await;
    let mut jobs = background.jobs.write().await;
    anyhow::ensure!(!background.closed.load(Ordering::SeqCst), "workspace is shutting down");
    cancellations.insert(job.id.clone(), cancel_tx);
    jobs.insert(job.id.clone(), job.clone());
    state.inner.background_jobs_revision.fetch_add(1, Ordering::AcqRel);
    background.active_jobs.fetch_add(1, Ordering::AcqRel);
    drop(jobs);
    drop(cancellations);
    let owner = state.clone();
    let running = job.clone();
    tokio::spawn(async move {
        let (_, finish) = tokio::join!(
            publish_background_jobs_updated(&owner, &running.session_id),
            execution,
        );
        run_background_job(owner, background, running, finish, generation, snapshot).await;
    });

    Ok(tool::ToolExecutionResult {
        title: job.description.clone(),
        output: background_task_started_output(&job),
        metadata: Some(job_metadata(&job)),
    })
}

pub(crate) async fn background_task_result_tool(
    background: Arc<BackgroundWorkspaceRuntime>,
    session_id: &Id,
    input: Value,
) -> Result<tool::ToolExecutionResult, String> {
    if let Some(job_id) = string_arg(&input, "job_id") {
        let job = background.jobs.read().await.get(&job_id).cloned().ok_or_else(|| {
                format!(
                    "background job {job_id} not found; background task state is only retained during this server lifetime"
                )
            })?;
        ensure_job_belongs_to_session(&job, session_id)?;
        let mut metadata = job_metadata(&job);
        if let (Some(target), Some(snapshot)) = (metadata.as_object_mut(), job.snapshot_metadata.as_deref().and_then(Value::as_object)) {
            target.extend(snapshot.clone());
        }
        return Ok(tool::ToolExecutionResult {
            title: job.description.clone(),
            output: background_task_result_output(&job),
            metadata: Some(metadata),
        });
    }

    let mut jobs = Vec::new();
    jobs.extend(
        background
            .jobs
            .read()
            .await
            .values()
            .filter(|job| job.session_id == session_id.to_string())
            .cloned(),
    );
    jobs.sort_by(|left, right| right.started_at.cmp(&left.started_at));
    if jobs.is_empty() {
        return Ok(tool::ToolExecutionResult {
            title: "Background tasks".to_string(),
            output: "No background tasks exist for this session yet.".to_string(),
            metadata: Some(json!({ "jobs": [] })),
        });
    }

    let mut lines = vec!["Background tasks for this session:".to_string()];
    let mut metadata = Vec::new();
    for job in jobs {
        lines.push(format!(
            "job_id: {} status: {} exit: {} description: {}",
            job.id,
            job.status.as_str(),
            job.exit_code
                .map(|code| code.to_string())
                .unwrap_or_else(|| "-".to_string()),
            job.description
        ));
        metadata.push(job_metadata(&job));
    }
    Ok(tool::ToolExecutionResult {
        title: "Background tasks".to_string(),
        output: lines.join("\n"),
        metadata: Some(json!({ "jobs": metadata })),
    })
}

pub(crate) async fn stop_background_task(
    State(state): State<AppState>,
    AxumPath((session_id, job_id)): AxumPath<(String, String)>,
) -> Result<Json<BackgroundJobStopResponse>, ApiError> {
    let Some((background, job)) = find_job(&state, &job_id).await else {
        if state.inner.store.get_session(&session_id).await?.is_none() {
            return Err(ApiError::not_found(format!(
                "session {session_id} not found"
            )));
        }
        let now = now_millis();
        let interrupted = BackgroundJob {
            id: job_id.clone(),
            session_id,
            description: "Interrupted background task".to_string(),
            command: "(process ownership was lost during restart)".to_string(),
            snapshot_metadata: None,
            cwd: "(unknown)".to_string(),
            shell: "(unknown)".to_string(),
            status: BackgroundJobStatus::Error,
            started_at: now,
            finished_at: Some(now),
            exit_code: None,
            signal: None,
            pid: None,
            timeout_ms: 0,
            output_limit_bytes: DEFAULT_OUTPUT_LIMIT_BYTES,
            output_truncated: false,
            output:
                "Background task was interrupted when its owning Neoism server stopped."
                    .to_string(),
            error: Some("background task owner is no longer available".to_string()),
            command_patterns: Vec::new(),
            always_patterns: Vec::new(),
            external_dirs: Vec::new(),
        };
        publish_background_job_completion(&state, &interrupted).await;
        return Ok(Json(BackgroundJobStopResponse {
            job_id,
            status: "interrupted",
        }));
    };
    if job.session_id != session_id {
        return Err(ApiError::not_found(format!(
            "background job {job_id} not found in session {session_id}"
        )));
    }
    if job.status != BackgroundJobStatus::Running {
        return Err(ApiError::conflict(format!(
            "background job {job_id} is already {}",
            job.status.as_str()
        )));
    }
    let cancel = background
        .cancellations
        .write()
        .await
        .remove(&job_id)
        .ok_or_else(|| {
            ApiError::conflict(format!("background job {job_id} is already finishing"))
        })?;
    cancel.send(()).map_err(|_| {
        ApiError::conflict(format!("background job {job_id} is already finishing"))
    })?;
    Ok(Json(BackgroundJobStopResponse {
        job_id,
        status: "stopping",
    }))
}

struct KillGroup(Option<u32>);

impl Drop for KillGroup {
    fn drop(&mut self) {
        process::kill_process_group(self.0);
    }
}

fn shell_execution(
    mut child: tokio::process::Child,
    guard: crate::workload::Guard,
    job: BackgroundJob,
    cancel_rx: tokio::sync::oneshot::Receiver<()>,
) -> impl std::future::Future<Output = JobFinish> {
    let cleanup = KillGroup(child.id());
    async move {
        let _cleanup = cleanup;
        tokio::select! {
            result = wait_for_background_job(&mut child, &job, cancel_rx) => result,
            never = guard.regulate() => match never {},
        }
    }
}

async fn run_background_job(
    state: AppState,
    background: Arc<BackgroundWorkspaceRuntime>,
    mut job: BackgroundJob,
    finish: JobFinish,
    generation: crate::workspace_runtime::PluginGenerationLease,
    snapshot: Option<crate::snapshot::BashSnapshot>,
) {
    background.cancellations.write().await.remove(&job.id);
    if let Some(before) = snapshot {
        let mut metadata = json!({});
        crate::snapshot::add_metadata_snapshots(&mut metadata, crate::snapshot::bash_after(before));
        if let Ok(Some(session)) = state.inner.store.get_session(&job.session_id).await {
            match crate::snapshot::externalize_metadata_snapshots(
                &state, crate::caller::session_tenant(&session), &job.session_id, &mut metadata,
            ).await {
                Ok(()) => job.snapshot_metadata = Some(Arc::new(metadata)),
                Err(error) => tracing::warn!(job_id = %job.id, %error, "failed to store shell job snapshots"),
            }
        }
    }
    job.status = finish.status;
    job.finished_at = Some(now_millis());
    job.exit_code = finish.exit_code;
    job.signal = finish.signal;
    job.output = finish.output;
    job.output_truncated = finish.output_truncated;
    job.error = finish.error;
    finish_background_job(&state, &background, job).await;
    drop(generation);
    background.active_jobs.fetch_sub(1, Ordering::AcqRel);
    background.settled.notify_waiters();
}

async fn wait_for_background_job(
    child: &mut tokio::process::Child,
    job: &BackgroundJob,
    mut cancel_rx: tokio::sync::oneshot::Receiver<()>,
) -> JobFinish {
    let child_id = child.id();
    let mut timed_out = false;
    let mut cancelled = false;
    let mut stdout = LimitedOutput::default();
    let mut stderr = LimitedOutput::default();
    let wait_result = {
        let stdout_pipe = child.stdout.take();
        let stderr_pipe = child.stderr.take();
        let output = async {
            tokio::join!(
                read_limited_child_output(stdout_pipe, job.output_limit_bytes, &mut stdout),
                read_limited_child_output(stderr_pipe, job.output_limit_bytes, &mut stderr),
            );
        }
        .fuse();
        tokio::pin!(output);

        // A descendant can keep the pipes open after the shell exits.
        let result = tokio::select! {
            biased;
            _ = &mut cancel_rx => {
                cancelled = true;
                Err(anyhow::anyhow!("background task cancelled"))
            }
            result = async {
                let (status, ()) = tokio::join!(child.wait(), &mut output);
                status.with_context(|| format!("failed to wait for shell {}", job.shell))
            } => result,
            _ = tokio::time::sleep(Duration::from_millis(job.timeout_ms)) => {
                timed_out = true;
                Err(anyhow::anyhow!("background task timed out after {}ms", job.timeout_ms))
            }
        };
        if cancelled || timed_out {
            process::terminate_child(child, child_id).await;
            // Preserve captured output without waiting forever for an escaped pipe holder.
            if !output.is_terminated() {
                let _ = tokio::time::timeout(Duration::from_millis(250), &mut output).await;
            }
        }
        result
    };

    let output_truncated = stdout.truncated || stderr.truncated;
    let mut error = None;
    let mut exit_code = None;
    let mut signal = None;
    let status = match wait_result {
        Ok(status) if status.success() => {
            exit_code = status.code();
            signal = exit_signal(&status);
            BackgroundJobStatus::Completed
        }
        Ok(status) => {
            exit_code = status.code();
            signal = exit_signal(&status);
            error = crate::workload::failure(status).map(str::to_owned);
            BackgroundJobStatus::Error
        }
        Err(wait_error) => {
            if cancelled {
                BackgroundJobStatus::Cancelled
            } else if timed_out {
                error = Some(wait_error.to_string());
                BackgroundJobStatus::TimedOut
            } else {
                error = Some(wait_error.to_string());
                BackgroundJobStatus::Error
            }
        }
    };
    let mut output = render_job_output(stdout.bytes, stderr.bytes);
    if output_truncated {
        output.push_str(&format!(
            "\n... output truncated after {} bytes.",
            job.output_limit_bytes
        ));
    }
    if let Some(message) = error.as_ref() {
        if output == "(no output)" {
            output.clear();
        } else {
            output.push('\n');
        }
        output.push_str(message);
    }

    JobFinish {
        status,
        exit_code,
        signal,
        output,
        output_truncated,
        error,
    }
}

async fn finish_background_job(
    state: &AppState,
    background: &BackgroundWorkspaceRuntime,
    job: BackgroundJob,
) {
    let session_id = job.session_id.clone();
    {
        let mut jobs = background.jobs.write().await;
        jobs.insert(job.id.clone(), job.clone());
        state
            .inner
            .background_jobs_revision
            .fetch_add(1, Ordering::AcqRel);
    }
    publish_background_jobs_updated(state, &session_id).await;
    publish_background_job_completion(state, &job).await;
}

pub(crate) async fn publish_background_jobs_updated(state: &AppState, session_id: &str) {
    let root_id = match state.inner.store.get_session(session_id).await {
        Ok(Some(session)) => {
            crate::execution_activity::root_session_id(state, &session).await
        }
        _ => session_id.to_string(),
    };
    let family = crate::v2_routes::session_family_ids(state, &root_id).await;
    // Match GET /v2/sessions/:id/runtime: a family can span workspaces
    // (for example a child running in a worktree). A full-list event must not
    // accidentally clear jobs owned by another workspace in the same family.
    let (revision, jobs) = running_jobs_for_family(state, &family).await;
    let jobs = jobs
        .into_iter()
        .map(|job| {
            json!({
                "jobID": job.job_id,
                "sessionID": job.session_id,
                "startedAt": job.started_at,
            })
        })
        .collect::<Vec<_>>();
    state.publish(EventPayload::new(
        event_type::SESSION_BACKGROUND_TASKS_UPDATED,
        json!({
            "sessionID": root_id,
            "backgroundJobsEpoch": state.inner.execution_owner_id,
            "backgroundJobsRevision": revision,
            "runningBackgroundTasks": jobs,
        }),
    ));
}

async fn publish_background_job_completion(state: &AppState, job: &BackgroundJob) {
    state.publish(EventPayload::new(
        event_type::SESSION_BACKGROUND_TASK_COMPLETED,
        json!({
            "sessionID": job.session_id.clone(),
            "parentSessionID": job.session_id.clone(),
            "jobID": job.id.clone(),
            "taskID": job.id.clone(),
            "status": job.status.as_str(),
            "title": job.description.clone(),
            "command": job.command.clone(),
            "cwd": job.cwd.clone(),
            "exitCode": job.exit_code,
            "result": job.output.clone(),
        }),
    ));
    if let Err(error) = enqueue_parent_background_task_completion_prompt(state, job).await
    {
        tracing::warn!(
            session_id = %job.session_id,
            job_id = %job.id,
            error = %error,
            "failed to notify session about completed background task"
        );
    }
    crate::execution_activity::finish_if_quiescent(state, &job.session_id).await;
}

async fn find_job(
    state: &AppState,
    job_id: &str,
) -> Option<(
    crate::workspace_runtime::LeasedResource<BackgroundWorkspaceRuntime>,
    BackgroundJob,
)> {
    for runtime in state.inner.workspace_runtimes.runtimes().await {
        let Some(background) = runtime.background_if_allocated() else {
            continue;
        };
        let job = background.jobs.read().await.get(job_id).cloned();
        if let Some(job) = job {
            return Some((background, job));
        }
    }
    None
}

async fn enqueue_parent_background_task_completion_prompt(
    state: &AppState,
    job: &BackgroundJob,
) -> Result<(), ApiError> {
    if state
        .inner
        .store
        .get_session(job.session_id.as_str())
        .await?
        .is_none()
    {
        return Ok(());
    }
    let request = background_task_completion_request(job);
    let event_request = request.clone();
    let (start_worker, queue_len) =
        crate::session_queue::enqueue_prompt_request_with_delivery(
            state,
            job.session_id.as_str(),
            request,
            "continue",
        )
        .await?;
    crate::session_queue::publish_prompt_queue_changed(
        state,
        job.session_id.as_str(),
        "enqueue",
        Some(&event_request),
        Some("continue"),
        0,
    )
    .await;
    crate::session_queue::publish_prompt_queue_status(
        state,
        job.session_id.as_str(),
        queue_len,
    )
    .await;
    if start_worker {
        crate::session_queue::spawn_drain_prompt_queue(
            state.clone(),
            job.session_id.clone(),
        );
    }
    Ok(())
}

fn background_task_completion_request(job: &BackgroundJob) -> PromptRequest {
    PromptRequest {
        message_id: Some(
            Id::parse(
                IdKind::Message,
                format!("msg_background_completion_{}", job.id),
            )
            .expect("runtime completion message id"),
        ),
        model: None,
        agent: None,
        no_reply: false,
        system: Some(background_task_completion_system()),
        tools: None,
        author: None,
        sender: None,
        parts: vec![PromptPart::Text {
            text: background_task_completion_prompt(job),
        }],
    }
}

fn background_task_completion_system() -> String {
    [
        BACKGROUND_TASK_COMPLETION_SYSTEM_MARKER.to_string(),
        "This message is generated by the Agent runtime, not by the user. Treat it as session state."
            .to_string(),
        "A background shell task has finished.".to_string(),
        "The job_id in the paired message is the in-memory handle for this server lifetime."
            .to_string(),
        "The paired message includes captured process output as system context, not a user request."
            .to_string(),
        "Call background_task_result with that job_id if you need to reread the retained output later."
            .to_string(),
    ]
    .join("\n")
}

fn background_task_completion_prompt(job: &BackgroundJob) -> String {
    let tag = job.status.result_tag();
    let mut lines = vec![
        "Background shell task finished.".to_string(),
        format!("job_id: {}", job.id),
        format!("description: {}", job.description),
        format!("status: {}", job.status.as_str()),
        format!("exit_code: {}", option_i32(job.exit_code)),
        format!("cwd: {}", job.cwd),
        format!("command: {}", job.command),
        String::new(),
        "The captured process output is included below as runtime system context.".to_string(),
        "Call background_task_result with this job_id to reread retained output during this server lifetime."
            .to_string(),
        String::new(),
        format!("<{tag}>"),
        background_task_result_inline(job),
        format!("</{tag}>"),
    ];
    if job.output_truncated {
        lines.insert(
            8,
            format!(
                "Captured output was truncated after {} bytes.",
                job.output_limit_bytes
            ),
        );
    }
    lines.join("\n")
}

fn background_task_result_inline(job: &BackgroundJob) -> String {
    let trimmed = job.output.trim();
    let output = if trimmed.is_empty() {
        "(background task produced no output)".to_string()
    } else if trimmed.chars().count() <= BACKGROUND_TASK_RESULT_INLINE_CHARS {
        trimmed.to_string()
    } else {
        let mut preview = trimmed
            .chars()
            .take(BACKGROUND_TASK_RESULT_INLINE_CHARS)
            .collect::<String>();
        preview.push_str(
            "\n... result truncated in notification; call background_task_result for retained output.",
        );
        preview
    };
    if let Some(error) = job.error.as_ref() {
        format!("{output}\nerror: {error}")
    } else {
        output
    }
}

fn background_task_started_output(job: &BackgroundJob) -> String {
    [
        format!("job_id: {} (use this with background_task_result)", job.id),
        "status: running".to_string(),
        format!("description: {}", job.description),
        format!("cwd: {}", job.cwd),
        format!("command: {}", job.command),
        String::new(),
        "The shell task is running in the background. The main session can keep working. A runtime notification will be queued when it exits."
            .to_string(),
    ]
    .join("\n")
}

fn background_task_result_output(job: &BackgroundJob) -> String {
    if job.status == BackgroundJobStatus::Running {
        return [
            format!("job_id: {}", job.id),
            "status: running".to_string(),
            format!("description: {}", job.description),
            format!("cwd: {}", job.cwd),
            format!("command: {}", job.command),
            String::new(),
            "The background task is still running. Keep working in the main session or call background_task_result later."
                .to_string(),
        ]
        .join("\n");
    }
    let tag = job.status.result_tag();
    let mut lines = vec![
        format!("job_id: {}", job.id),
        format!("status: {}", job.status.as_str()),
        format!("exit_code: {}", option_i32(job.exit_code)),
        format!("cwd: {}", job.cwd),
        format!("command: {}", job.command),
        String::new(),
    ];
    if job.output_truncated {
        lines.push(format!(
            "Captured output was truncated after {} bytes.",
            job.output_limit_bytes
        ));
        lines.push(String::new());
    }
    lines.extend([
        format!("<{tag}>"),
        background_task_result_inline(job),
        format!("</{tag}>"),
    ]);
    lines.join("\n")
}

fn job_metadata(job: &BackgroundJob) -> Value {
    json!({
        "jobId": &job.id,
        "sessionId": &job.session_id,
        "description": &job.description,
        "command": &job.command,
        "cwd": &job.cwd,
        "shell": &job.shell,
        "status": job.status.as_str(),
        "startedAt": job.started_at,
        "finishedAt": job.finished_at,
        "exitCode": job.exit_code,
        "signal": job.signal,
        "pid": job.pid,
        "timeout": job.timeout_ms,
        "outputLimit": job.output_limit_bytes,
        "outputTruncated": job.output_truncated,
        "commandPatterns": &job.command_patterns,
        "alwaysPatterns": &job.always_patterns,
        "externalDirectories": &job.external_dirs,
    })
}

fn ensure_job_belongs_to_session(
    job: &BackgroundJob,
    session_id: &Id,
) -> Result<(), String> {
    if job.session_id == session_id.to_string() {
        return Ok(());
    }
    Err(format!(
        "job_id {} is not a background task for session {}",
        job.id, session_id
    ))
}

fn resolve_job_cwd(
    project_directory: &str,
    cwd_arg: Option<String>,
    permissions: &[PermissionRule],
) -> Result<PathBuf, String> {
    let project_root =
        crate::windows_process::canonicalize_path(Path::new(project_directory))
            .map_err(|error| format!("failed to resolve project directory: {error}"))?;
    let candidate = match cwd_arg {
        Some(raw) if Path::new(&raw).is_absolute() => PathBuf::from(raw),
        Some(raw) => project_root.join(raw),
        None => project_root.clone(),
    };
    let cwd = crate::windows_process::canonicalize_path(&candidate).map_err(|error| {
        format!("failed to resolve cwd {}: {error}", candidate.display())
    })?;
    if !cwd.is_dir() {
        return Err(format!("cwd {} is not a directory", cwd.display()));
    }
    if !cwd.starts_with(&project_root) {
        ensure_tool_permission(
            permissions,
            "external_directory",
            &external_directory_pattern(&cwd),
        )?;
    }
    Ok(cwd)
}

fn external_directory_pattern(path: &Path) -> String {
    format!("{}/*", path.display())
}

fn optional_cwd(input: &Value) -> Option<String> {
    string_arg(input, "cwd")
}

fn string_arg(input: &Value, key: &str) -> Option<String> {
    input
        .get(key)
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
        .map(ToOwned::to_owned)
}

fn u64_arg(input: &Value, key: &str) -> Option<u64> {
    input.get(key).and_then(Value::as_u64)
}

fn usize_arg(input: &Value, key: &str) -> Option<usize> {
    input
        .get(key)
        .and_then(Value::as_u64)
        .and_then(|value| usize::try_from(value).ok())
}

fn option_i32(value: Option<i32>) -> String {
    value
        .map(|value| value.to_string())
        .unwrap_or_else(|| "-".to_string())
}

fn render_job_output(stdout: Vec<u8>, stderr: Vec<u8>) -> String {
    let stdout = String::from_utf8_lossy(&stdout);
    let stderr = String::from_utf8_lossy(&stderr);
    let mut rendered = String::new();
    if !stdout.is_empty() {
        rendered.push_str(&stdout);
    }
    if !stderr.is_empty() {
        if !rendered.is_empty() && !rendered.ends_with('\n') {
            rendered.push('\n');
        }
        rendered.push_str(&stderr);
    }
    if rendered.is_empty() {
        "(no output)".to_string()
    } else {
        rendered
    }
}

async fn read_limited_child_output<T>(
    pipe: Option<T>,
    limit: usize,
    output: &mut LimitedOutput,
) where
    T: tokio::io::AsyncRead + Unpin,
{
    let Some(mut pipe) = pipe else {
        return;
    };
    let mut buffer = [0_u8; 8192];
    loop {
        let count = match pipe.read(&mut buffer).await {
            Ok(0) => break,
            Ok(count) => count,
            Err(error) => {
                output.bytes = format!("failed to read process output: {error}").into_bytes();
                output.truncated = false;
                break;
            }
        };
        let keep = count.min(limit.saturating_sub(output.bytes.len()));
        output.bytes.extend_from_slice(&buffer[..keep]);
        output.truncated |= keep < count;
    }
}

#[cfg(unix)]
fn exit_signal(status: &ExitStatus) -> Option<i32> {
    use std::os::unix::process::ExitStatusExt;
    status.signal()
}

#[cfg(not(unix))]
fn exit_signal(_status: &ExitStatus) -> Option<i32> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_job(status: BackgroundJobStatus, output: &str) -> BackgroundJob {
        BackgroundJob {
            id: "job_test".to_string(),
            snapshot_metadata: None,
            session_id: "ses_test".to_string(),
            description: "Build project".to_string(),
            command: "cargo build".to_string(),
            cwd: "/tmp/project".to_string(),
            shell: "/bin/sh".to_string(),
            status,
            started_at: 1,
            finished_at: Some(2),
            exit_code: Some(0),
            signal: None,
            pid: Some(123),
            timeout_ms: DEFAULT_TIMEOUT_MS,
            output_limit_bytes: DEFAULT_OUTPUT_LIMIT_BYTES,
            output_truncated: false,
            output: output.to_string(),
            error: None,
            command_patterns: vec!["cargo build".to_string()],
            always_patterns: vec!["cargo *".to_string()],
            external_dirs: Vec::new(),
        }
    }

    #[cfg(unix)]
    async fn run_descendant_cleanup_case(cancel: bool) {
        let dir = tempfile::tempdir().unwrap();
        let ready = dir.path().join("ready");
        let mut command = Command::new("/bin/sh");
        command
            .args(["-c", r#"
                trap 'exit 0' TERM
                sh -c 'trap "" TERM; echo descendant-ready; echo $$ > "$READY"; sleep 30' &
                if [ "$CANCEL" = yes ]; then wait; fi
            "#])
            .env("READY", &ready)
            .env("CANCEL", if cancel { "yes" } else { "no" })
            .kill_on_drop(true)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        process::set_new_process_group(&mut command);
        let mut child = command.spawn().unwrap();
        let group = child.id();
        struct Cleanup(Option<u32>);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                if self.0.is_some() {
                    process::kill_process_group(self.0);
                }
            }
        }
        let mut cleanup = Cleanup(group);
        let pid = tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                if let Ok(pid) = std::fs::read_to_string(&ready) {
                    if let Ok(pid) = pid.trim().parse::<u32>() {
                        break pid.to_string();
                    }
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("descendant did not start");

        let (tx, rx) = oneshot::channel();
        let mut job = test_job(BackgroundJobStatus::Running, "");
        job.timeout_ms = 200;
        if cancel {
            tx.send(()).unwrap();
        }
        let finish = tokio::time::timeout(
            Duration::from_secs(3),
            wait_for_background_job(&mut child, &job, rx),
        )
        .await
        .expect("job hung waiting for inherited output pipes");
        assert_eq!(
            finish.status,
            if cancel {
                BackgroundJobStatus::Cancelled
            } else {
                BackgroundJobStatus::TimedOut
            }
        );
        assert!(finish.output.contains("descendant-ready"));

        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                // A killed orphan may still be visible as a zombie while awaiting reaping.
                let status = std::process::Command::new("ps")
                    .args(["-o", "stat=", "-p", &pid])
                    .output()
                    .unwrap();
                let state = String::from_utf8_lossy(&status.stdout);
                if state.trim().is_empty() || state.trim_start().starts_with('Z') {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("TERM-ignoring descendant survived cleanup");
        cleanup.0 = None;
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn cancellation_kills_descendant_when_shell_exits_on_term() {
        run_descendant_cleanup_case(true).await;
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn timeout_kills_descendant_holding_pipes_after_shell_exits() {
        run_descendant_cleanup_case(false).await;
    }

    #[tokio::test]
    async fn background_family_events_include_other_workspaces_and_clear_last_job() {
        let dir = std::env::temp_dir().join(format!(
            "background-family-{}",
            Id::ascending(IdKind::Event)
        ));
        let child_dir = dir.join("child");
        std::fs::create_dir_all(&child_dir).unwrap();
        let state = AppState::open_database(dir.join("state.db")).await.unwrap();
        let root = neoism_agent_core::SessionInfo {
            id: neoism_agent_core::new_session_id(),
            slug: "root".into(),
            project_id: "global".into(),
            workspace_id: None,
            directory: dir.to_string_lossy().into_owned(),
            path: None,
            parent_id: None,
            title: "Root".into(),
            agent: None,
            model: None,
            version: env!("CARGO_PKG_VERSION").into(),
            time: neoism_agent_core::TimeInfo {
                created: 1,
                updated: 1,
                compacting: None,
                archived: None,
            },
            permission: None,
            extra: BTreeMap::new(),
        };
        let mut child = root.clone();
        child.id = neoism_agent_core::new_session_id();
        child.parent_id = Some(root.id.clone());
        child.directory = child_dir.to_string_lossy().into_owned();
        state.inner.store.insert_session(&root).await.unwrap();
        state.inner.store.insert_session(&child).await.unwrap();
        let root_runtime = state.workspace_runtime(&root.directory).await.unwrap();
        let child_runtime = state.workspace_runtime(&child.directory).await.unwrap();
        let root_generation = root_runtime.snapshot();
        let child_generation = child_runtime.snapshot();
        let root_jobs = root_generation.background().unwrap();
        let child_jobs = child_generation.background().unwrap();
        let mut root_job = test_job(BackgroundJobStatus::Running, "");
        root_job.id = "root-job".into();
        root_job.session_id = root.id.to_string();
        let mut child_job = root_job.clone();
        child_job.id = "child-job".into();
        child_job.session_id = child.id.to_string();
        root_jobs
            .jobs
            .write()
            .await
            .insert(root_job.id.clone(), root_job);
        child_jobs
            .jobs
            .write()
            .await
            .insert(child_job.id.clone(), child_job);
        state
            .inner
            .background_jobs_revision
            .store(2, Ordering::Release);
        let mut events = state.subscribe();
        for (revision, expected) in [(2, 2), (3, 1), (4, 0)] {
            if revision == 3 {
                child_jobs.jobs.write().await.clear();
            }
            if revision == 4 {
                root_jobs.jobs.write().await.clear();
            }
            state
                .inner
                .background_jobs_revision
                .store(revision, Ordering::Release);
            publish_background_jobs_updated(&state, child.id.as_str()).await;
            let event = events.recv().await.unwrap();
            assert_eq!(event.kind, event_type::SESSION_BACKGROUND_TASKS_UPDATED);
            assert_eq!(
                event.properties["sessionID"],
                root.id.as_str(),
                "family root owns full-list events"
            );
            let jobs = event.properties["runningBackgroundTasks"]
                .as_array()
                .unwrap();
            assert_eq!(jobs.len(), expected);
            let family =
                crate::v2_routes::session_family_ids(&state, root.id.as_str()).await;
            let (snapshot_revision, snapshot_jobs) =
                running_jobs_for_family(&state, &family).await;
            assert_eq!(snapshot_revision, revision);
            assert_eq!(snapshot_jobs.len(), jobs.len());
            if expected == 1 {
                assert_eq!(jobs[0]["jobID"], "root-job");
            }
        }
        drop(root_generation);
        drop(child_generation);
        drop(root_jobs);
        drop(child_jobs);
        state.shutdown().await.unwrap();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn completion_request_is_runtime_system_notification() {
        let job = test_job(BackgroundJobStatus::Completed, "finished");
        let request = background_task_completion_request(&job);

        assert!(request.message_id.is_some());
        let system = request.system.as_deref().expect("system notification");
        assert!(system.contains(BACKGROUND_TASK_COMPLETION_SYSTEM_MARKER));
        assert!(system.contains("runtime, not by the user"));
        assert!(system.contains("background_task_result"));

        let PromptPart::Text { text } = &request.parts[0] else {
            panic!("expected text notification");
        };
        assert!(text.contains("Background shell task finished."));
        assert!(text.contains("job_id: job_test"));
        assert!(text.contains("<background_task_result>"));
        assert!(text.contains("finished"));
    }

    #[test]
    fn failed_completion_uses_error_result_tag() {
        let mut job = test_job(BackgroundJobStatus::Error, "failed");
        job.exit_code = Some(2);
        let output = background_task_result_output(&job);

        assert!(output.contains("status: error"));
        assert!(output.contains("<background_task_error>"));
        assert!(output.contains("failed"));
    }

    #[tokio::test]
    async fn shutdown_waits_for_background_jobs_to_settle_before_clearing() {
        let runtime = Arc::new(BackgroundWorkspaceRuntime::default());
        runtime.jobs.write().await.insert(
            "job_test".to_string(),
            test_job(BackgroundJobStatus::Running, ""),
        );
        runtime.active_jobs.store(1, Ordering::Release);
        let worker_runtime = runtime.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(25)).await;
            worker_runtime.active_jobs.fetch_sub(1, Ordering::AcqRel);
            worker_runtime.settled.notify_waiters();
        });

        runtime.cancel_and_clear().await;

        assert_eq!(runtime.active_jobs.load(Ordering::Acquire), 0);
        assert!(runtime.jobs.read().await.is_empty());
    }
}
