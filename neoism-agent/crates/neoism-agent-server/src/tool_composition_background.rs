//! Process-local lifecycle for detached interactive compositions.
use super::{run_program, Program, ProgramResult};
use crate::{caller, error::ApiError, state::AppState, tool::ToolExecutionResult};
use axum::{
    extract::{OriginalUri, Path, State},
    http::header,
    Extension, Json,
};
use futures::FutureExt;
use neoism_agent_core::{
    event_type, EventPayload, Id, IdKind, PermissionAction, PermissionRule, SessionInfo, UserModel,
};
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    panic::AssertUnwindSafe,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};

const MAX_RUNNING: usize = 4;
const MAX_COMPLETED: usize = 32;
const RETENTION: Duration = Duration::from_secs(15 * 60);
const RESULT_BYTES: usize = 256 * 1024;
const STOP_GRACE: Duration = Duration::from_secs(3);

pub(crate) fn explicitly_allowed(rules: &[PermissionRule]) -> bool {
    let rule = crate::permission::evaluate("compose_background", "local_interactive", rules);
    rule.permission == "compose_background"
        && rule.pattern == "local_interactive"
        && rule.action == PermissionAction::Allow
}

pub(crate) fn continuation_allowed(rules: &[PermissionRule]) -> bool {
    let rule = crate::permission::evaluate("compose_background", "local_interactive", rules);
    rule.action != PermissionAction::Deny
        && !(rule.action == PermissionAction::Ask && rules.iter().any(|r| {
            r.permission == rule.permission && r.pattern == rule.pattern && r.action == rule.action
        }))
}

#[derive(Clone)]
pub(crate) struct Owner {
    pub(crate) session: Id,
    tenant: String,
    pub(crate) directory: String,
    project: String,
    workspace: Option<String>,
    stored_rules: Value,
    // Only automatic live runs may use foreground approvals. The first
    // approval pins the run foreground, atomically excluding transfer.
    pub(crate) automatic: Option<Arc<Mutex<Continuation>>>,
}

#[derive(Default)]
pub(crate) enum Continuation {
    #[default]
    Eligible,
    Foreground,
    Detached,
}

impl Owner {
    pub(crate) fn pin_foreground(&self) -> bool {
        let Some(mode) = &self.automatic else { return false };
        let mut mode = mode.lock().unwrap();
        if matches!(*mode, Continuation::Detached) { return false; }
        *mode = Continuation::Foreground;
        true
    }

    pub(crate) fn new(
        state: &AppState,
        session: &SessionInfo,
        directory: &str,
    ) -> Result<Self, String> {
        let owner = Self {
            session: session.id.clone(),
            tenant: caller::session_tenant(session).into(),
            directory: directory.into(),
            project: session.project_id.to_string(),
            workspace: session.workspace_id.as_ref().map(ToString::to_string),
            stored_rules: json!(session.permission),
            automatic: None,
        };
        if !owner.admits(state, session, directory) {
            return Err(
                "background compose requires an interactive local root session in its own directory".into(),
            );
        }
        Ok(owner)
    }

    pub(crate) fn admits(&self, state: &AppState, session: &SessionInfo, directory: &str) -> bool {
        !state.services().hosted
            && state.services().workspace_worker.is_none()
            && caller::local_collaboration_session(false, session)
            && session.parent_id.is_none()
            && !session.extra.contains_key("workflowRunID")
            && caller::native_execution_allowed(&caller::session_execution_policy(state.services(), session))
            && self.session == session.id
            && self.tenant == caller::session_tenant(session)
            && self.project == session.project_id
            && self.workspace == session.workspace_id
            && self.directory == directory
            && crate::workspace_runtime::canonical_location(&session.directory).as_os_str()
                 == std::ffi::OsStr::new(directory)
    }

    pub(crate) fn ensure_dispatch(
        &self, state: &AppState, session: &SessionInfo, directory: &str,
        snapshot: &crate::workspace_runtime::PluginGenerationLease,
    ) -> Result<(), String> {
        if !self.admits(state, session, directory) {
            return Err("background composition no longer owns this session/directory".into());
        }
        if self.stored_rules != json!(session.permission) {
            return Err("background composition session permissions changed".into());
        }
        if snapshot.is_retiring() {
            return Err("background composition plugin generation is retiring".into());
        }
        snapshot.ensure_active().map_err(|error| error.to_string())
    }

    fn visible_to(
        &self,
        state: &AppState,
        session: &SessionInfo,
        claims: Option<&caller::CallerClaims>,
    ) -> bool {
        self.admits(state, session, &self.directory)
            && claims.is_none_or(|claims| caller::allows_directory(claims, &self.directory))
    }
}

/// Closed catalogs of restart-capable native providers, independent of the
/// workspace registry. Incompatible provider changes require a new mode version.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum RestartMode {
    WaitV1,
    SessionV1,
}

impl RestartMode {
    pub(crate) fn argument(self) -> &'static str {
        match self {
            Self::WaitV1 => "backgroundWait",
            Self::SessionV1 => "backgroundSession",
        }
    }

    pub(crate) fn table(self) -> &'static str {
        match self {
            Self::WaitV1 => "composition_detached_wait_checkpoints",
            Self::SessionV1 => "composition_detached_session_checkpoints",
        }
    }

    fn version(self) -> &'static str {
        match self {
            Self::WaitV1 => "detached_wait_v1",
            Self::SessionV1 => "detached_session_v1",
        }
    }

    pub(crate) fn descriptors(self) -> Vec<neoism_agent_composition::ToolDescriptor> {
        let mut descriptors = vec![super::wait::descriptor()];
        if self == Self::SessionV1 {
            descriptors.push(super::session_title::descriptor());
        }
        descriptors
    }
}

/// Private, versioned authority. Array equality preserves last-match-wins order.
#[derive(Clone)]
pub(crate) struct WaitAuthority {
    mode: RestartMode,
    turn: Value,
    session: Value,
}

impl WaitAuthority {
    pub(crate) fn new(mode: RestartMode, session: &SessionInfo, permissions: &[PermissionRule], model: &UserModel) -> Result<Self, String> {
        let stored = session.permission.as_deref().unwrap_or_default();
        if !explicitly_allowed(permissions)
            || !super::wait::explicitly_allowed(permissions)
            || !super::wait::explicitly_allowed(stored)
            || model.provider_id.is_empty() || model.model_id.is_empty()
        {
            return Err("restartable background compose requires exact background and durable wait grants and a resolved provider/model".into());
        }
        if mode == RestartMode::SessionV1 {
            crate::ensure_tool_permission(permissions, "compose", "*").map_err(|error| error.to_string())?;
            if !super::session_title::explicitly_allowed(permissions) || !super::session_title::explicitly_allowed(stored) {
                return Err("backgroundSession requires an exact read_session_title / owned_session allow rule in both the turn and stored session".into());
            }
        }
        Ok(Self {
            mode,
            turn: json!({"rules": permissions, "model": model}),
            session: Self::session_authority(session),
        })
    }

    pub(crate) fn mode(&self) -> RestartMode {
        self.mode
    }

    fn session_authority(session: &SessionInfo) -> Value {
        json!({"rules": session.permission.as_deref().unwrap_or_default(), "model": session.model, "agent": session.agent})
    }

    pub(crate) fn metadata(&self, owner: &Owner) -> String {
        json!({"mode": self.mode.version(), "session": owner.session, "tenant": owner.tenant,
            "directory": owner.directory, "project": owner.project, "workspace": owner.workspace,
            "turn": self.turn, "stored": self.session}).to_string()
    }

    pub(crate) fn check_session(&self, state: &AppState, owner: &Owner, session: &SessionInfo,
        snapshot: &crate::workspace_runtime::PluginGenerationLease,
    ) -> Result<(), String> {
        super::wait::ensure_available(state)?;
        owner.ensure_dispatch(state, session, &owner.directory, snapshot)?;
        if state.is_retired()
            || crate::windows_process::canonicalize_path(std::path::Path::new(&session.directory))
                .ok().as_deref() != Some(std::path::Path::new(&owner.directory))
            || !super::wait::explicitly_allowed(session.permission.as_deref().unwrap_or_default())
            || self.session != Self::session_authority(session)
        {
            return Err("restartable background composition authority changed".into());
        }
        Ok(())
    }

    pub(crate) async fn authorize(&self, state: &AppState, owner: &Owner,
        snapshot: &crate::workspace_runtime::PluginGenerationLease,
    ) -> Result<(), String> {
        self.authorized_session(state, owner, snapshot).await.map(|_| ())
    }

    pub(super) async fn authorized_session(&self, state: &AppState, owner: &Owner,
        snapshot: &crate::workspace_runtime::PluginGenerationLease,
    ) -> Result<SessionInfo, String> {
        let session = state.inner.store.get_session(owner.session.as_str()).await
            .map_err(|_| "could not verify restartable background authorization")?
            .ok_or("background composition session not found")?;
        self.check_session(state, owner, &session, snapshot)?;
        Ok(session)
    }
}

#[derive(Default)]
pub(crate) struct BackgroundRuns(Mutex<Registry>);

#[derive(Default)]
struct Registry {
    closed: bool,
    jobs: BTreeMap<String, Job>,
}

struct Job {
    owner: Owner,
    cancel: Arc<AtomicBool>,
    started_at: u64,
    accepted: bool,
    finished: Option<(Instant, u64, Outcome)>,
}

impl Job {
    fn active_status(&self) -> &'static str {
        if self.cancel.load(Ordering::SeqCst) {
            "stopping"
        } else {
            "running"
        }
    }

    fn summary(&self, id: &str) -> Value {
        let (status, finished_at) = match &self.finished {
            Some((_, at, outcome)) => (outcome.status, Some(*at)),
            None => (self.active_status(), None),
        };
        let mut summary = json!({"jobId": id, "status": status, "startedAt": self.started_at});
        if let Some(at) = finished_at {
            summary["finishedAt"] = json!(at);
        }
        summary
    }
}

struct Outcome {
    status: &'static str,
    result: Option<ToolExecutionResult>,
    error: Option<String>,
    result_omitted: bool,
    checkpoint_id: Option<String>,
}

impl Outcome {
    fn error(status: &'static str, error: &str) -> Self {
        Self {
            status,
            result: None,
            error: Some(error.chars().take(4096).collect()),
            result_omitted: false,
            checkpoint_id: None,
        }
    }

    fn from_result(result: Result<ProgramResult, String>, stopped: bool) -> Self {
        let ProgramResult { result, checkpoint_id } = match result {
            Ok(result) => result,
            Err(error) => return Self::error(if stopped { "cancelled" } else { "error" }, &error),
        };
        // A checkpoint already committed when stop raced with suspension.
        let status = if checkpoint_id.is_some() {
            "suspended"
        } else if stopped {
            "cancelled"
        } else if result.is_error() {
            "error"
        } else {
            "completed"
        };
        let result_omitted = super::serialized_size(&result, RESULT_BYTES).is_err();
        Self {
            status,
            result: (!result_omitted).then_some(result),
            error: None,
            result_omitted,
            checkpoint_id,
        }
    }
}

impl Registry {
    fn prune(&mut self) {
        self.jobs.retain(|_, job| job.finished.as_ref().is_none_or(|(at, _, _)| at.elapsed() < RETENTION));
        let mut completed: Vec<_> = self.jobs.iter().filter_map(|(id, job)| {
            job.finished.as_ref().map(|(at, _, _)| (*at, id.clone()))
        }).collect();
        completed.sort_unstable();
        let excess = completed.len().saturating_sub(MAX_COMPLETED);
        for (_, id) in completed.into_iter().take(excess) {
            self.jobs.remove(&id);
        }
    }
}

impl BackgroundRuns {
    pub(crate) async fn running_for_family(
        &self,
        state: &AppState,
        family: &std::collections::HashSet<String>,
    ) -> Vec<neoism_agent_core::BackgroundJobRuntimeSnapshot> {
        let running: Vec<_> = {
            let registry = self.0.lock().unwrap();
            if registry.closed { return Vec::new(); }
            registry.jobs.iter().filter(|(_, job)| {
                job.accepted && job.finished.is_none() && family.contains(job.owner.session.as_str())
            }).map(|(id, job)| (id.clone(), job.owner.clone(), job.started_at)).collect()
        };
        let mut jobs = Vec::new();
        for (job_id, owner, started_at) in running {
            let session_id = owner.session.as_str();
            if state.inner.store.get_session(session_id).await.ok().flatten()
                .is_some_and(|session| owner.admits(state, &session, &owner.directory))
            {
                jobs.push(neoism_agent_core::BackgroundJobRuntimeSnapshot {
                    job_id, session_id: session_id.to_owned(), started_at,
                });
            }
        }
        jobs
    }
    pub(crate) fn cancel_session(&self, session_id: &str) {
        for job in self.0.lock().unwrap().jobs.values() {
            if job.owner.session.as_str() == session_id && job.finished.is_none() {
                job.cancel.store(true, Ordering::SeqCst);
            }
        }
    }

    pub(crate) async fn shutdown(&self) -> Result<(), String> {
        {
            let mut registry = self.0.lock().unwrap();
            registry.closed = true;
            for job in registry.jobs.values() {
                job.cancel.store(true, Ordering::SeqCst);
            }
        }
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                {
                    let mut registry = self.0.lock().unwrap();
                    if registry.jobs.values().all(|job| job.finished.is_some()) {
                        registry.jobs.clear();
                        break;
                    }
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }).await.map_err(|_| "background compositions did not stop during shutdown".into())
    }

    fn list(
        &self,
        state: &AppState,
        session: &SessionInfo,
        claims: Option<&caller::CallerClaims>,
    ) -> Vec<Value> {
        let mut registry = self.0.lock().unwrap();
        registry.prune();
        let mut jobs: Vec<_> = registry
            .jobs
            .iter()
            .filter(|(_, job)| job.accepted && job.owner.visible_to(state, session, claims))
            .collect();
        jobs.sort_unstable_by_key(|(id, job)| std::cmp::Reverse((job.started_at, *id)));
        jobs.into_iter().map(|(id, job)| job.summary(id)).collect()
    }

    fn access(&self, state: &AppState, session: &SessionInfo, claims: Option<&caller::CallerClaims>, id: &str, stop: bool) -> Option<Value> {
        let mut registry = self.0.lock().unwrap();
        registry.prune();
        let job = registry.jobs.get(id)?;
        if !job.accepted || !job.owner.visible_to(state, session, claims) {
            return None;
        }
        if let Some((_, finished_at, outcome)) = &job.finished {
            let mut response = json!({"jobId": id, "status": outcome.status, "startedAt": job.started_at,
                "finishedAt": finished_at, "result": outcome.result, "error": outcome.error,
                "resultOmitted": outcome.result_omitted});
            if let Some(checkpoint_id) = &outcome.checkpoint_id {
                response["checkpointId"] = json!(checkpoint_id);
            }
            return Some(response);
        }
        if stop {
            job.cancel.store(true, Ordering::SeqCst);
        }
        Some(job.summary(id))
    }
}

pub(crate) struct Launch {
    pub owner: Owner,
    pub message: Id,
    pub model: String,
    pub permissions: Vec<PermissionRule>,
    pub snapshot: crate::workspace_runtime::PluginGenerationLease,
    pub work: Work,
}

pub(crate) enum Work {
    Start { code: String, input: Option<Value>, durable: bool, wait: Option<WaitAuthority> },
    ResumeWait { id: String, value: Value, authority: WaitAuthority },
}

pub(crate) struct LiveLaunch {
    pub owner: Owner,
    pub message: Id,
    pub model: String,
    pub permissions: Vec<PermissionRule>,
    pub snapshot: crate::workspace_runtime::PluginGenerationLease,
    pub code: String,
    pub input: Option<Value>,
    pub cutoff: Duration,
    pub progress: Option<super::ProgressSink>,
}

type LiveScript = futures::future::BoxFuture<'static, Result<ProgramResult, String>>;

impl LiveLaunch {
    pub(crate) async fn run(
        self,
        state: &AppState,
        turn: &crate::state::SessionRun,
        caller_cancel: Option<&AtomicBool>,
        after: impl FnOnce(&mut ToolExecutionResult) -> Result<(), String>,
    ) -> Result<ToolExecutionResult, String> {
        let limits = neoism_agent_composition::Limits::default();
        if self.code.len() > limits.max_source_bytes {
            return Err("composition source exceeds the bounded source limit".into());
        }
        if self.input.as_ref().is_some_and(|input| super::serialized_size(input, neoism_agent_composition::MAX_INPUT_BYTES).is_err()) {
            return Err("composition input exceeds 64 KiB".into());
        }
        let coordinator = &state.inner.session_coordinator;
        coordinator.with_live_run(self.owner.session.as_str(), turn, || ()).await
            .ok_or("live composition lost its interactive turn before starting")?;
        let started = tokio::time::Instant::now();
        let started_at = crate::now_millis();
        let cancel = Arc::new(AtomicBool::new(false));
        let finishing = Arc::new(AtomicBool::new(false));
        let id = Id::ascending(IdKind::Tool).into_string();
        let generation = self.snapshot.clone();
        let owner = self.owner.clone();
        let origin_run = turn.id.clone();
        let worker_state = state.clone();
        let worker_id = id.clone();
        let worker_cancel = cancel.clone();
        let worker_finishing = finishing.clone();
        let cutoff = self.cutoff;
        // Keep one pinned future and one program cancellation flag. The turn
        // drives that flag only while it owns the foreground future; neither
        // the host nor any child ever holds the originating turn's flag.
        let mut script: Option<LiveScript> = Some(Box::pin(async move {
            run_program(&worker_state, &self.owner.session, &self.message, &self.owner.directory,
                &self.permissions, false, Program::Immediate(&self.code, self.input.as_ref()),
                self.snapshot, Some(worker_cancel), self.progress, limits,
                Some(super::BackgroundContext { owner: &self.owner, model: &self.model,
                    wait_authority: None, job_id: &worker_id, origin_run: &origin_run,
                    live_finishing: Some(worker_finishing) })).await
        }));
        let stopped = || {
            turn.cancel.load(Ordering::SeqCst)
                || caller_cancel.is_some_and(|flag| flag.load(Ordering::SeqCst))
                || cancel.load(Ordering::SeqCst)
                || generation.is_retiring() || state.is_retired()
        };
        let wait_foreground_stop = || async {
            loop {
                if stopped() || coordinator.with_live_run(owner.session.as_str(), turn, || ()).await.is_none() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        };
        let mut after = Some(after);
        let foreground = async {
            tokio::select! {
                biased;
                _ = wait_foreground_stop() => {
                    return stop_live(script.as_mut().unwrap(), &cancel).await.map(|result| result.result);
                }
                result = script.as_mut().unwrap() => return result.map(|result| result.result),
                _ = tokio::time::sleep_until(started + cutoff) => {}
            }
            if !finishing.load(Ordering::SeqCst) {
                let transfer = async {
                    let runs = &state.inner.composition_background;
                    {
                        let mut registry = runs.0.lock().unwrap();
                        registry.prune();
                        let running = registry.jobs.values().filter(|job| job.finished.is_none());
                        if registry.closed || stopped() || running.clone().count() >= MAX_RUNNING
                            || running.clone().any(|job| job.owner.session == owner.session)
                        {
                            // Capacity is best effort. Keep waiting in foreground.
                            return Ok(None);
                        }
                        if let Some(mode) = &owner.automatic {
                            let mut mode = mode.lock().unwrap();
                            if !matches!(*mode, Continuation::Eligible) { return Ok(None); }
                            *mode = Continuation::Detached;
                        }
                        registry.jobs.insert(id.clone(), Job { owner: owner.clone(), cancel: cancel.clone(),
                            started_at, accepted: false, finished: None });
                    }
                    let mut reservation = Reservation { registry: runs, id: Some(id.clone()) };
                    let output = json!({"jobId": id, "status": "accepted",
                        "url": format!("/v2/sessions/{}/compose-jobs/{id}", owner.session),
                        "notification": "Session event only; no automatic follow-up turn"}).to_string();
                    let mut ack = ToolExecutionResult { title: "Live composition handed off".into(), output: output.clone(), metadata: None };
                    after.take().unwrap()(&mut ack)?;
                    ack.output = output;
                    super::serialized_size(&ack, RESULT_BYTES)
                        .map_err(|_| "background composition acknowledgment exceeds its size limit")?;

                    let Some(_admission) = crate::execution_activity::admission_guard(state, owner.session.as_str()).await else {
                        return Err("live composition no longer owns its session".into());
                    };
                    let session = state.inner.store.get_session(owner.session.as_str()).await
                        .map_err(|error| error.to_string())?.ok_or("live composition session not found")?;
                    owner.ensure_dispatch(state, &session, &owner.directory, &generation)?;
                    if !state.inner.store.fresh_interactive_prompt_claim(owner.session.as_str(), &turn.id).await
                        .map_err(|error| error.to_string())?
                    {
                        return Err("live composition no longer owns its interactive turn".into());
                    }
                    state.inner.session_coordinator.with_live_run(owner.session.as_str(), turn, || {
                        let mut registry = runs.0.lock().unwrap();
                        if registry.closed || stopped()
                        {
                            return Err("live composition handoff cancelled".into());
                        }
                        let job = registry.jobs.get_mut(&id).ok_or("live composition reservation lost")?;
                        // No await between removing the foreground owner and
                        // publishing the job. Stop/shutdown sees either side
                        // of this commit, never an accepted ownerless job.
                        let script = script.take().expect("foreground still owns the live composition");
                        tokio::spawn(run_live_job(state.clone(), owner.clone(), id.clone(), cancel.clone(), generation.clone(), script));
                        job.accepted = true;
                        reservation.id = None;
                        state.inner.background_jobs_revision.fetch_add(1, Ordering::Release);
                        Ok(Some(ack))
                    }).await.unwrap_or_else(|| Err("live composition handoff lost its interactive turn".into()))
                };
                let attempted = tokio::select! {
                    biased;
                    _ = wait_foreground_stop() => Err("live composition handoff cancelled".into()),
                    result = transfer => result,
                };
                match attempted {
                    Ok(Some(ack)) => return Ok(ack),
                    Ok(None) => {}
                    Err(error) => {
                        let _ = stop_live(script.as_mut().unwrap(), &cancel).await;
                        return Err(error);
                    }
                }
            }
            let script = script.as_mut().unwrap();
            tokio::select! {
                biased;
                _ = wait_foreground_stop() => stop_live(script, &cancel).await,
                result = &mut *script => result,
            }.map(|result| result.result)
        };
        let mut result = foreground.await?;
        if let Some(after) = after {
            after(&mut result)?;
            if let Some(session) = state.inner.store.get_session(owner.session.as_str()).await.map_err(|e| e.to_string())? {
                crate::tool_runtime::apply_central_metadata_bounds(state, &session, &mut result).await?;
            }
            crate::tool_runtime::apply_central_output_truncation(&mut result)?;
            crate::tool_runtime::publish_lsp_updated_if_needed(state, &result);
        }
        Ok(result)
    }
}

async fn wait_until_stopped(stopped: impl Fn() -> bool) {
    while !stopped() {
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

async fn stop_live(script: &mut LiveScript, cancel: &AtomicBool) -> Result<ProgramResult, String> {
    cancel.store(true, Ordering::SeqCst);
    tokio::time::timeout(STOP_GRACE, script).await.unwrap_or_else(|_| {
        Err("live composition stopped after its cleanup deadline; external effects may be partial or unknown".into())
    })
}

async fn run_live_job(
    state: AppState, owner: Owner, id: String, cancel: Arc<AtomicBool>,
    generation: crate::workspace_runtime::PluginGenerationLease, mut script: LiveScript,
) {
    let notify_state = state.clone();
    let notify_session = owner.session.clone();
    tokio::spawn(async move {
        crate::background_job::publish_background_jobs_updated(&notify_state, notify_session.as_str()).await;
    });
    let execute = async {
        tokio::select! {
            biased;
            _ = wait_until_stopped(|| cancel.load(Ordering::SeqCst) || generation.is_retiring() || state.is_retired()) =>
                stop_live(&mut script, &cancel).await,
            _ = async {
                loop {
                    tokio::time::sleep(Duration::from_secs(1)).await;
                    let Ok(Some(session)) = state.inner.store.get_session(owner.session.as_str()).await else { break };
                    if owner.ensure_dispatch(&state, &session, &owner.directory, &generation).is_err() { break; }
                }
            } => stop_live(&mut script, &cancel).await,
            result = &mut script => result,
        }
    };
    let result = match AssertUnwindSafe(execute).catch_unwind().await {
        Ok(result) => result,
        Err(_) => Err("background composition worker failed; external effects may be partial or unknown".into()),
    };
    // Drop the future and its children before publishing terminal status.
    drop(script);
    finish_job(&state, &owner, &id, &cancel, result).await;
}

// Reserve capacity before claiming a checkpoint. An error or dropped handoff
// must not leave a running job in the registry.
struct Reservation<'a> { registry: &'a BackgroundRuns, id: Option<String> }

impl Drop for Reservation<'_> {
    fn drop(&mut self) {
        if let Some(id) = &self.id {
            self.registry.0.lock().unwrap().jobs.remove(id);
        }
    }
}

impl Launch {
    pub(crate) async fn start(
        self,
        state: &AppState,
        active: &str,
        turn_cancel: &AtomicBool,
        after: impl FnOnce(&mut ToolExecutionResult) -> Result<(), String>,
    ) -> Result<ToolExecutionResult, String> {
        let limits = neoism_agent_composition::Limits::default();
        let restartable = match &self.work {
            Work::Start { code, input, wait, .. } => {
                if code.len() > limits.max_source_bytes {
                    return Err("composition source exceeds the bounded source limit".into());
                }
                if input.as_ref().is_some_and(|input| super::serialized_size(input, neoism_agent_composition::MAX_INPUT_BYTES).is_err()) {
                    return Err("composition input exceeds 64 KiB".into());
                }
                if let Some(authority) = wait {
                    authority.authorize(state, &self.owner, &self.snapshot).await?;
                }
                wait.is_some()
            }
            Work::ResumeWait { value, .. } => {
                super::serialized_size(value, neoism_agent_composition::MAX_RESUME_VALUE_BYTES)
                    .map_err(|_| "SillyScript resumeValue exceeds 64 KiB")?;
                true
            }
        };
        self.snapshot.ensure_active().map_err(|err| err.to_string())?;
        if self.snapshot.is_retiring() {
            return Err("background composition plugin generation is retiring".into());
        }
        let id = Id::ascending(IdKind::Tool).into_string();
        let mut output = json!({"jobId": id, "status": "accepted",
            "url": format!("/v2/sessions/{}/compose-jobs/{id}", self.owner.session),
            "notification": "Session event only; no automatic follow-up turn"});
        if restartable {
            output["pauseUrl"] = json!(format!("/v2/sessions/{}/compose/{id}/pause", self.owner.session));
        }
        let mut ack = ToolExecutionResult {
            title: "Background composition accepted".into(),
            output: output.to_string(),
            metadata: None,
        };
        after(&mut ack)?;
        // A hook may annotate the acknowledgment but cannot hide the job's handle.
        ack.output = output.to_string();
        if super::serialized_size(&ack, RESULT_BYTES).is_err() {
            return Err("background composition acknowledgment exceeds its size limit".into());
        }
        let cancel = Arc::new(AtomicBool::new(false));
        let runs = &state.inner.composition_background;
        {
            let mut registry = runs.0.lock().unwrap();
            registry.prune();
            if registry.closed || state.is_retired() || turn_cancel.load(Ordering::SeqCst) {
                return Err("background composition handoff cancelled".into());
            }
            let running = registry.jobs.values().filter(|job| job.finished.is_none());
            if running.clone().count() >= MAX_RUNNING
                || running.clone().any(|job| job.owner.session == self.owner.session)
            {
                return Err("background composition concurrency limit reached".into());
            }
            registry.jobs.insert(id.clone(), Job {
                owner: self.owner.clone(), cancel: cancel.clone(),
                started_at: crate::now_millis(), accepted: false, finished: None,
            });
        }
        let mut reservation = Reservation { registry: runs, id: Some(id.clone()) };
        let claimed = match &self.work {
            Work::ResumeWait { id, authority, .. } => Some(crate::state::composition_checkpoints::take_restartable(
                state, &self.owner, authority, &self.snapshot, active, turn_cancel, &cancel, id, &limits,
            ).await?),
            Work::Start { .. } => None,
        };
        {
            let mut registry = runs.0.lock().unwrap();
            if let Some(job) = registry.jobs.get_mut(&id) {
                job.accepted = true;
                state.inner.background_jobs_revision.fetch_add(1, Ordering::Release);
            }
        }
        reservation.id = None;
        let notify_state = state.clone();
        let notify_session = self.owner.session.clone();
        tokio::spawn(async move {
            crate::background_job::publish_background_jobs_updated(&notify_state, notify_session.as_str()).await;
        });
        tokio::spawn(self.run(state.clone(), id, cancel, limits, claimed, active.to_owned()));
        Ok(ack)
    }

    async fn run(
        self,
        state: AppState,
        id: String,
        cancel: Arc<AtomicBool>,
        limits: neoism_agent_composition::Limits,
        claimed: Option<Vec<u8>>,
        origin_run: String,
    ) {
        let Self { owner, message, model, permissions, snapshot, work } = self;
        let execute = async {
            let generation = snapshot.clone();
            let (program, wait_authority) = match &work {
                Work::Start { code, input, durable, wait } => (
                    if *durable { Program::Durable(code, input.as_ref()) } else { Program::Immediate(code, input.as_ref()) },
                    wait.as_ref(),
                ),
                Work::ResumeWait { value, authority, .. } => (
                    Program::ClaimedWait(claimed.as_deref().ok_or("background checkpoint was not claimed")?, value),
                    Some(authority),
                ),
            };
            let script = run_program(&state, &owner.session, &message, &owner.directory, &permissions,
                wait_authority.is_some(), program, snapshot, Some(cancel.clone()), None, limits,
                Some(super::BackgroundContext { owner: &owner, model: &model, wait_authority, job_id: &id, origin_run: &origin_run, live_finishing: None }));
            tokio::pin!(script);
            tokio::select! {
                biased;
                _ = async {
                    while !cancel.load(Ordering::SeqCst) && !generation.is_retiring() {
                        tokio::time::sleep(Duration::from_millis(25)).await;
                    }
                } => {
                    cancel.store(true, Ordering::SeqCst);
                    tokio::time::timeout(STOP_GRACE, &mut script).await.unwrap_or_else(|_| {
                        Err("background composition stopped after its cleanup deadline; external effects may be partial or unknown".into())
                    })
                }
                result = &mut script => result,
            }
        };
        let result = match AssertUnwindSafe(execute).catch_unwind().await {
            Ok(result) => result,
            Err(_) => Err("background composition worker failed; external effects may be partial or unknown".into()),
        };
        finish_job(&state, &owner, &id, &cancel, result).await;
    }
}

async fn finish_job(
    state: &AppState,
    owner: &Owner,
    id: &str,
    cancel: &AtomicBool,
    result: Result<ProgramResult, String>,
) {
    let notify = tokio::time::timeout(STOP_GRACE, state.inner.store.get_session(owner.session.as_str()))
        .await.ok().and_then(Result::ok).flatten()
        .is_some_and(|session| owner.admits(state, &session, &owner.directory));
    let updated = {
        let mut registry = state.inner.composition_background.0.lock().unwrap();
        let closed = registry.closed;
        if let Some(job) = registry.jobs.get_mut(id) {
            let outcome = Outcome::from_result(result, cancel.load(Ordering::SeqCst));
            let status = outcome.status;
            job.finished = Some((Instant::now(), crate::now_millis(), outcome));
            state.inner.background_jobs_revision.fetch_add(1, Ordering::Release);
            if notify && !closed {
                // Never use the shell-job path that enqueues a model turn.
                state.publish_live(EventPayload::new(event_type::SESSION_BACKGROUND_TASK_COMPLETED, json!({
                    "sessionID": owner.session, "parentSessionID": owner.session,
                    "jobID": id, "taskID": id, "title": "Background composition",
                    "status": status, "command": "compose", "cwd": owner.directory,
                    "exitCode": null, "result": "See the background composition status endpoint."
                })));
            }
        }
        registry.prune();
        notify && !closed
    };
    if updated {
        crate::background_job::publish_background_jobs_updated(state, owner.session.as_str()).await;
    }
}

pub(crate) async fn list(
    State(state): State<AppState>,
    OriginalUri(uri): OriginalUri,
    Path(session_id): Path<String>,
    claims: Option<Extension<caller::CallerClaims>>,
) -> Result<impl axum::response::IntoResponse, ApiError> {
    let not_found = || ApiError::not_found("Background composition session not found");
    // The middleware authorizes the raw path, not the decoded Axum capture.
    if crate::app_router::session_id_from_path(uri.path()) != Some(session_id.as_str()) {
        return Err(not_found());
    }
    let session = state.inner.store.get_session(&session_id).await?.ok_or_else(not_found)?;
    let claims = claims.as_ref().map(|Extension(claims)| claims);
    let directory = crate::workspace_runtime::canonical_location(&session.directory);
    let directory = directory.to_str().ok_or_else(not_found)?;
    Owner::new(&state, &session, directory).map_err(|_| not_found())?;
    if claims.is_some_and(|claims| !caller::allows_directory(claims, directory)) {
        return Err(not_found());
    }
    let jobs = state.inner.composition_background.list(&state, &session, claims);
    Ok(([(header::CACHE_CONTROL, "no-store")], Json(jobs)))
}

pub(crate) async fn status(
    State(state): State<AppState>, OriginalUri(uri): OriginalUri,
    Path((session, id)): Path<(String, String)>, claims: Option<Extension<caller::CallerClaims>>,
) -> Result<impl axum::response::IntoResponse, ApiError> {
    access(state, uri, session, id, claims, false).await
}

pub(crate) async fn stop(
    State(state): State<AppState>, OriginalUri(uri): OriginalUri,
    Path((session, id)): Path<(String, String)>, claims: Option<Extension<caller::CallerClaims>>,
) -> Result<impl axum::response::IntoResponse, ApiError> {
    access(state, uri, session, id, claims, true).await
}

async fn access(state: AppState, uri: axum::http::Uri, session_id: String, id: String,
    claims: Option<Extension<caller::CallerClaims>>, stop: bool,
) -> Result<([(header::HeaderName, &'static str); 1], Json<Value>), ApiError> {
    let not_found = || ApiError::not_found("Background composition not found");
    if crate::app_router::session_id_from_path(uri.path()) != Some(session_id.as_str()) {
        return Err(not_found());
    }
    let session = state.inner.store.get_session(&session_id).await?.ok_or_else(not_found)?;
    let status = state.inner.composition_background.access(&state, &session, claims.as_ref().map(|Extension(claims)| claims), &id, stop)
        .ok_or_else(not_found)?;
    Ok(([(header::CACHE_CONTROL, "no-store")], Json(status)))
}