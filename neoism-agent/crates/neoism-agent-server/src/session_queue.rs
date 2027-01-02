use axum::extract::{Path, State};
use axum::Json;
use neoism_agent_core::{
    event_type, EventPayload, PromptPart, PromptRequest, SessionStatus, UserModel,
};
use serde::Serialize;
use serde_json::json;

use crate::ensure_session;
use crate::error::ApiError;
use crate::session_run::{busy_status, publish_idle_if_no_run, session_status_payload};
use crate::state::AppState;

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SessionQueueInfo {
    session_id: String,
    count: usize,
    running: bool,
    worker: bool,
    compaction_queued: bool,
    #[serde(rename = "primaryMessageID")]
    primary_message_id: Option<String>,
    preview: Option<String>,
    items: Vec<serde_json::Value>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct SessionQueueItem {
    index: usize,
    text: Option<String>,
    no_reply: bool,
    agent: Option<String>,
    model: Option<UserModel>,
    part_count: usize,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SessionQueueMutation {
    session_id: String,
    removed: usize,
    queue: SessionQueueInfo,
}

pub(crate) async fn enqueue_manual_compaction(
    state: &AppState,
    session_id: &str,
) -> Result<(), ApiError> {
    let state = state.clone();
    let session_id = session_id.to_string();
    tokio::spawn(async move { admit_manual_compaction(&state, &session_id).await })
        .await
        .map_err(|error| ApiError::internal(error.to_string()))?
}

async fn admit_manual_compaction(
    state: &AppState,
    session_id: &str,
) -> Result<(), ApiError> {
    ensure_session(state, session_id).await?;
    let admission = crate::execution_activity::admission_guard(state, session_id).await;
    crate::neo::writable(state, session_id).await?;
    let inserted = state.inner.store.enqueue_compact(session_id).await?;
    wake_prompt_queue(state, session_id).await;
    // Keep admission event/snapshot ordering consistent with Stop and claims.
    if inserted {
        state.publish(EventPayload::new(
            event_type::SESSION_COMPACTION_QUEUED,
            json!({"sessionID": session_id}),
        ));
    }
    publish_prompt_queue_changed(state, session_id, "compact", None, None, 0).await;
    drop(admission);
    publish_prompt_queue_status(state, session_id, 0).await;
    Ok(())
}

pub(crate) async fn session_queue(
    State(state): State<AppState>,
    Path(session_id): Path<String>,
) -> Result<Json<SessionQueueInfo>, ApiError> {
    ensure_session(&state, &session_id).await?;
    Ok(Json(session_queue_info(&state, &session_id).await))
}

pub(crate) async fn session_queue_clear(
    State(state): State<AppState>,
    Path(session_id): Path<String>,
) -> Result<Json<SessionQueueMutation>, ApiError> {
    ensure_session(&state, &session_id).await?;
    // Visible cancellation shares admission with compact claims. Internal
    // clear-all helpers deliberately remain lock-free for already-locked callers.
    // Do not let a visible queue mutation remove a recovery token midway
    // through initialization. Lock order matches append: prompt, then execution.
    let _prompt_admission = state
        .inner
        .session_coordinator
        .prompt_admission_guard(&session_id)
        .await;
    let admission = crate::execution_activity::admission_guard(&state, &session_id).await;
    let removed = clear_queued_prompts(&state, &session_id).await;
    publish_prompt_queue_changed(&state, &session_id, "clear", None, None, removed).await;
    drop(admission);
    publish_prompt_queue_status(&state, &session_id, 0).await;
    Ok(Json(SessionQueueMutation {
        session_id: session_id.clone(),
        removed,
        queue: session_queue_info(&state, &session_id).await,
    }))
}

pub(crate) async fn session_queue_pop(
    State(state): State<AppState>,
    Path(session_id): Path<String>,
) -> Result<Json<SessionQueueMutation>, ApiError> {
    ensure_session(&state, &session_id).await?;
    // Do not let a visible queue mutation remove a recovery token midway
    // through initialization. Lock order matches append: prompt, then execution.
    let _prompt_admission = state
        .inner
        .session_coordinator
        .prompt_admission_guard(&session_id)
        .await;
    let admission = crate::execution_activity::admission_guard(&state, &session_id).await;
    let compact_removed = state.inner.store.take_queued_compact(&session_id).await?;
    let popped = if compact_removed {
        None
    } else {
        state
            .inner
            .store
            .pop_user_queued_prompt(&session_id)
            .await?
    };
    let removed = usize::from(compact_removed || popped.is_some());
    publish_prompt_queue_changed(
        &state,
        &session_id,
        "pop",
        popped.as_ref(),
        None,
        removed,
    )
    .await;
    let queue_len = queued_prompt_count(&state, &session_id).await;
    drop(admission);
    publish_prompt_queue_status(&state, &session_id, queue_len).await;
    Ok(Json(SessionQueueMutation {
        session_id: session_id.clone(),
        removed,
        queue: session_queue_info(&state, &session_id).await,
    }))
}

/// Commit and schedule independently of the caller's lifetime. The legacy
/// `start_worker` return slot is always false: ownership now includes spawning.
pub(crate) async fn enqueue_prompt_request_with_delivery(
    state: &AppState,
    session_id: &str,
    request: PromptRequest,
    delivery: &str,
) -> Result<(bool, usize), ApiError> {
    if !matches!(delivery, "steer" | "queue" | "continue" | "if-idle") {
        return Err(ApiError::bad_request(format!(
            "delivery must be steer, queue, or continue, got {delivery}"
        )));
    }
    // The detached admission owns commit -> wake -> spawn even if the HTTP
    // caller goes away after the durable commit.
    let state = state.clone();
    let session_id = session_id.to_string();
    let delivery = delivery.to_string();
    tokio::spawn(
        async move { admit_prompt(&state, &session_id, request, &delivery, None, None).await },
    )
    .await
    .map_err(|error| ApiError::internal(error.to_string()))?
    .map(|len| (false, len.unwrap_or_default()))
}

/// None means a durable replay: don't wake the worker or publish another enqueue.
pub(crate) async fn enqueue_client_prompt(
    state: &AppState,
    session_id: &str,
    request: PromptRequest,
    delivery: &str,
    mobile: bool,
    direct: Option<(neoism_agent_core::Id, bool)>,
) -> Result<Option<usize>, ApiError> {
    use sha2::{Digest, Sha256};
    let state = state.clone();
    let session_id = session_id.to_owned();
    let delivery = delivery.to_owned();
    tokio::spawn(async move {
        if !mobile {
            return admit_prompt(&state, &session_id, request, &delivery, None, direct).await;
        }
        let id = request.message_id.as_ref()
            .ok_or_else(|| ApiError::bad_request("missing messageId"))?.to_string();
        // The event journal is pruned. Retain only a fingerprint of the effective
        // request (including authenticated author and delivery) for the session.
        let mut value = json!([delivery, request]);
        value.sort_all_objects();
        let digest = format!("{:x}", Sha256::digest(value.to_string()));
        admit_prompt(&state, &session_id, request, &delivery, Some((&id, &digest)), direct).await
    }).await.map_err(|error| ApiError::internal(error.to_string()))?
}

async fn already_accepted(
    state: &AppState,
    session_id: &str,
    (id, digest): (&str, &str),
) -> Result<bool, ApiError> {
    match state.inner.store.mobile_prompt_receipt(id).await? {
        None => Ok(false),
        Some((session, hash)) if session == session_id && hash == digest => Ok(true),
        Some(_) => Err(ApiError::conflict("messageId already used for another prompt")),
    }
}

async fn admit_prompt(
    state: &AppState,
    session_id: &str,
    mut request: PromptRequest,
    delivery: &str,
    receipt: Option<(&str, &str)>,
    mut direct: Option<(neoism_agent_core::Id, bool)>,
) -> Result<Option<usize>, ApiError> {
    let _execution_admission =
        crate::execution_activity::admission_guard(state, session_id).await;
    crate::neo::writable(state, session_id).await?;
    if let Some(key) = receipt {
        if _execution_admission.is_none() {
            return Err(ApiError::not_found("Session unavailable"));
        }
        if already_accepted(state, session_id, key).await? {
            return Ok(None);
        }
    }
    // The same guard serializes ordinary prompt/compaction admissions and
    // run startup. Keep it through the durable enqueue and worker wake.
    let delivery = if delivery == "if-idle" {
        if _execution_admission.is_none() {
            return Err(ApiError::not_found("Session unavailable"));
        }
        let (run, worker, _) = state.inner.session_coordinator.queue_identity(session_id).await;
        if run.is_some() || worker || state.inner.store.queued_prompt_count(session_id).await? != 0
            || state.inner.store.compaction_queued(session_id).await?
        {
            return Err(ApiError::session_not_idle());
        }
        "queue"
    } else {
        delivery
    };
    // Give even legacy admissions a stable identity before publishing them.
    // The visible queue can identify its starting row before run claim without
    // mutating or consuming the durable recovery token.
    if request.message_id.is_none() {
        request.message_id = Some(neoism_agent_core::Id::ascending(
            neoism_agent_core::IdKind::Message,
        ));
    }
    if let Some(message_id) = request.message_id.as_ref() {
        if state.inner.store.neo_imported(session_id).await? && state.inner.store.message_id_exists(message_id.as_str()).await? {
            return Err(ApiError::conflict("Personal Neo has already recorded this message"));
        }
        let queued = state
            .inner
            .store
            .list_queued_prompt_entries(session_id)
            .await?;
        if let Some((existing, existing_delivery)) = queued
            .iter()
            .find(|(queued, _)| queued.message_id.as_ref() == Some(message_id))
        {
            // An unrelated legacy admission cannot establish a mobile receipt.
            if receipt.is_some() || existing_delivery != delivery
                || serde_json::to_value(existing).ok()
                    != serde_json::to_value(&request).ok()
            {
                return Err(ApiError::conflict(format!(
                    "message {message_id} is already queued with different prompt content"
                )));
            }
            wake_prompt_queue(state, session_id).await;
            return Ok(Some(queued.len()));
        }
        if (receipt.is_some() || direct.is_some()) && state.inner.store.message_id_exists(message_id.as_str()).await? {
            if receipt.is_some() { return Err(ApiError::conflict("messageId already exists")); }
            direct = None;
        }
        if direct.is_some() && receipt.is_none() && state.inner.store.mobile_prompt_receipt(message_id.as_str()).await?.is_some() {
            return Err(ApiError::conflict("messageId already used by mobile prompt"));
        }
    }
    #[cfg(test)]
    if let Some(started) = state
        .inner
        .session_coordinator
        .prompt_admission_started
        .lock()
        .await
        .remove(session_id)
    {
        let _ = started.send(());
    }
    // Serialize provenance with the commit, including for an already running
    // consumer. Never take the traffic lock here: peer sends hold it on enqueue.
    let mut provenance = match direct {
        Some(source) => {
            let slots = state.inner.direct_prompt.lock().await;
            let chat = state.inner.store.get_session(session_id).await?.ok_or_else(|| ApiError::bad_request("Missing sender"))?;
            let generation = crate::state::cabinet::governor(state, &chat).await?;
            Some((source, slots, generation))
        }
        None => None,
    };
    let commit = state
        .enqueue_prompt_with_event(
            session_id,
            &request,
            delivery,
            EventPayload::new(
                event_type::SESSION_PROMPT_ADMITTED,
                json!({
                    "sessionID": session_id,
                    "delivery": delivery,
                    "request": request,
                }),
            ),
            receipt,
        )
        .await;
    let queue_len = match commit {
        Ok(len) => len,
        Err(error) => {
            // Another writer may have won the unique receipt insert.
            if let Some(key) = receipt {
                if already_accepted(state, session_id, key).await? {
                    return Ok(None);
                }
            }
            return Err(error.into());
        }
    };
    if let Some(((source, desktop), mut slots, generation)) = provenance.take() {
        crate::session_messaging::record_direct(&mut slots, source, &request, generation, desktop);
    }
    wake_prompt_queue(state, session_id).await;
    let queue_len = state
        .inner
        .store
        .queued_prompt_count(session_id)
        .await
        .unwrap_or(queue_len);
    // Ownership and spawning are internal; legacy callers must not spawn twice.
    Ok(Some(queue_len))
}

async fn wake_prompt_queue(state: &AppState, session_id: &str) {
    if state.inner.session_coordinator.wake(session_id).await {
        spawn_drain_prompt_queue(state.clone(), session_id.to_string());
    }
}

pub(crate) async fn queue_status_snapshot(
    state: &AppState,
    session_id: &str,
) -> serde_json::Value {
    let info = session_queue_info(state, session_id).await;
    json!({
        "count": info.count,
        "preview": info.preview,
        "compactionQueued": info.compaction_queued,
        "primaryMessageID": info.primary_message_id,
    })
}

pub(crate) async fn visible_prompt_queue(
    state: &AppState,
    session_id: &str,
) -> (usize, Option<String>) {
    let info = session_queue_info(state, session_id).await;
    (info.count, info.preview)
}

async fn session_queue_info(state: &AppState, session_id: &str) -> SessionQueueInfo {
    // Never take admission locks here: publishers also call us while holding
    // them. Read ownership on both sides of I/O instead. The generation also
    // invalidates rows if a whole run starts and finishes between observations.
    // Worker ownership also matters now: it selects the preclaim starting row.
    let (entries, identity, worker, compaction_queued) = loop {
        let (before, before_worker, before_generation) = state
            .inner
            .session_coordinator
            .queue_identity(session_id)
            .await;
        let entries = state
            .inner
            .store
            .list_queued_prompt_entries(session_id)
            .await
            .unwrap_or_default();
        let compaction_queued = state
            .inner
            .store
            .compaction_queued(session_id)
            .await
            .unwrap_or(false);
        #[cfg(test)]
        {
            // One-shot handshake after reading rows, without holding any lock
            // while the test drives a complete ownership cycle.
            let gate = state.inner.session_coordinator.queue_snapshot_gates
                .lock().await.remove(session_id);
            if let Some((sampled, resume)) = gate {
                let _ = sampled.send(());
                let _ = resume.await;
            }
        }
        let (after, worker, after_generation) = state
            .inner
            .session_coordinator
            .queue_identity(session_id)
            .await;
        if before_generation == after_generation && before == after && before_worker == worker {
            break (entries, after, worker, compaction_queued);
        }
    };
    let primary_message_id = identity.as_ref().and_then(|(_, primary)| primary.as_deref());
    // An idle worker owns the next durable row even before it can claim a run
    // (for example while prompt initialization is locked). That row is starting,
    // not waiting. Do not consume it: it remains the crash-recovery token until
    // handoff. Compact runs take precedence, and an internal continuation at the
    // head must not hide the first *user* prompt behind it.
    let starting = identity.is_none() && worker && !compaction_queued;
    let primary_message_id = primary_message_id.map(ToOwned::to_owned).or_else(|| {
        if starting {
            entries.first().and_then(|(request, _)| {
                request.message_id.as_ref().map(ToString::to_string)
            })
        } else {
            None
        }
    });
    let items = entries.into_iter()
        .enumerate()
        .filter_map(|(index, (request, delivery))| {
            let is_primary = primary_message_id.as_deref().is_some_and(|primary| {
                request.message_id.as_ref().is_some_and(|id| id.as_str() == primary)
            });
            (delivery != "continue"
                && !is_internal_peer_note(&request)
                && !is_primary
                && !(starting && index == 0))
                .then_some(request)
        })
        .collect::<Vec<_>>();
    // Preview and count must describe the same rows, not a second store read.
    let preview = if compaction_queued {
        Some("Compaction queued".to_string())
    } else {
        items.first().and_then(queued_prompt_text)
    };
    let running = identity.is_some();
    let mut items = items
        .into_iter()
        .enumerate()
        .map(|(index, request)| json!(queued_prompt_item(index, request)))
        .collect::<Vec<_>>();
    if compaction_queued {
        items.insert(
            0,
            json!({"type": "compact", "preview": "Compaction queued"}),
        );
    }
    SessionQueueInfo {
        session_id: session_id.to_string(),
        count: items.len(),
        running,
        worker,
        compaction_queued,
        primary_message_id,
        preview,
        items,
    }
}

/// Inter-session notes are durable steering input, not human queued prompts.
/// They still drain normally but never appear in visible queue projections.
pub(crate) fn is_internal_peer_note(request: &PromptRequest) -> bool {
    request.system.as_deref() == Some(crate::session_messaging::SYSTEM)
        || request
            .message_id
            .as_ref()
            .is_some_and(|id| id.as_str().starts_with("msg_peer_"))
}

fn queued_prompt_item(index: usize, request: PromptRequest) -> SessionQueueItem {
    let text = queued_prompt_text(&request);
    SessionQueueItem {
        index,
        text,
        no_reply: request.no_reply,
        agent: request.agent,
        model: request.model,
        part_count: request.parts.len(),
    }
}

fn queued_prompt_text(request: &PromptRequest) -> Option<String> {
    request.parts.iter().find_map(|part| match part {
        PromptPart::Text { text } => Some(truncate_queue_preview(text)),
        PromptPart::Agent { name, .. } => Some(format!("@{name}")),
        PromptPart::Subtask {
            description,
            agent,
            prompt,
            ..
        } => {
            let label = if description.trim().is_empty() {
                truncate_queue_preview(prompt)
            } else {
                truncate_queue_preview(description)
            };
            Some(format!("@{agent} {label}"))
        }
        PromptPart::File { filename, .. } => Some(format!("@{filename}")),
    })
}

fn truncate_queue_preview(text: &str) -> String {
    const MAX: usize = 120;
    let text = text.trim().replace('\n', " ");
    let mut preview = text.chars().take(MAX).collect::<String>();
    if text.chars().count() > MAX {
        preview.push_str("...");
    }
    preview
}

/// Clears any queued prompts for a session and publishes the resulting empty
/// queue, returning how many were removed. Used when forcibly stopping a
/// subagent so its pending follow-ups do not start after cancellation.
pub(crate) async fn clear_session_prompt_queue(
    state: &AppState,
    session_id: &str,
) -> usize {
    let removed = state
        .inner
        .store
        .clear_queued_prompts(session_id)
        .await
        .unwrap_or(0);
    publish_prompt_queue_changed(state, session_id, "clear-all", None, None, removed)
        .await;
    publish_prompt_queue_status(state, session_id, 0).await;
    removed
}

async fn clear_queued_prompts(state: &AppState, session_id: &str) -> usize {
    let removed = state
        .inner
        .store
        .clear_user_queued_prompts(session_id)
        .await
        .unwrap_or(0);
    removed
}

pub(crate) async fn queued_prompt_count(state: &AppState, session_id: &str) -> usize {
    state
        .inner
        .store
        .user_queued_prompt_count(session_id)
        .await
        .unwrap_or(0)
}

pub(crate) async fn queued_prompt_preview(
    state: &AppState,
    session_id: &str,
) -> Option<String> {
    if state
        .inner
        .store
        .compaction_queued(session_id)
        .await
        .unwrap_or(false)
    {
        return Some("Compaction queued".to_string());
    }
    state
        .inner
        .store
        .list_queued_prompt_entries(session_id)
        .await
        .ok()
        .and_then(|queue| {
            queue.into_iter().find_map(|(request, delivery)| {
                (delivery != "continue" && !is_internal_peer_note(&request))
                    .then_some(request)
            })
        })
        .as_ref()
        .and_then(queued_prompt_text)
}

pub(crate) async fn publish_prompt_queue_status(
    state: &AppState,
    session_id: &str,
    queue_len: usize,
) {
    let active_worker = state
        .inner
        .session_coordinator
        .worker_active(session_id)
        .await;
    let total_queue_len = state
        .inner
        .store
        .queued_prompt_count(session_id)
        .await
        .unwrap_or(queue_len);
    let (visible_queue_len, preview) = visible_prompt_queue(state, session_id).await;
    let status = if active_worker
        || total_queue_len > 0
        || state
            .inner
            .session_coordinator
            .active_run(session_id)
            .await
            .is_some()
    {
        busy_status(visible_queue_len, preview)
    } else {
        SessionStatus::Idle
    };
    let busy = matches!(status, SessionStatus::Busy { .. });
    if busy {
        state
            .inner
            .statuses
            .write()
            .await
            .insert(session_id.to_string(), status.clone());
    } else {
        state.inner.statuses.write().await.remove(session_id);
    }
    let mut payload = session_status_payload(state, session_id, &status).await;
    payload["queue"] = json!(visible_queue_len);
    state.publish(EventPayload::new(event_type::SESSION_STATUS, payload));
}

pub(crate) async fn acknowledge_prompt_admission(
    state: &AppState,
    session_id: &str,
    id: &str,
    request: Option<&PromptRequest>,
    delivery: &str,
) -> Result<(), ApiError> {
    state.inner.store.acknowledge_prompt_admission(id).await?;
    publish_prompt_queue_changed(
        state,
        session_id,
        "dequeue",
        request,
        Some(delivery),
        1,
    )
    .await;
    publish_prompt_queue_status(state, session_id, 0).await;
    Ok(())
}

pub(crate) async fn publish_prompt_queue_changed(
    state: &AppState,
    session_id: &str,
    action: &str,
    request: Option<&PromptRequest>,
    delivery: Option<&str>,
    removed: usize,
) {
    let mut payload = json!({
        "sessionID": session_id,
        "action": action,
        "removed": removed,
        "queue": session_queue_info(state, session_id).await,
    });
    if let Some(request) = request {
        payload["request"] = json!(request);
        if let Some(message_id) = request.message_id.as_ref() {
            payload["messageID"] = json!(message_id);
        }
    }
    if let Some(delivery) = delivery {
        payload["delivery"] = json!(delivery);
    }
    state.publish(EventPayload::new(
        event_type::SESSION_QUEUE_UPDATED,
        payload,
    ));
}

#[cfg(test)]
pub(crate) async fn drain_queued_prompts_into_active_run(
    state: &AppState,
    session_id: &str,
) -> usize {
    drain_with_last_prompt(state, session_id).await.0
}

pub(crate) async fn drain_with_last_prompt(
    state: &AppState,
    session_id: &str,
) -> (usize, Option<neoism_agent_core::Id>) {
    let mut drained = 0;
    let mut last = None;
    loop {
        if let Some(run) = state.inner.session_coordinator.active_run(session_id).await {
            crate::session_context::drain_manual_compaction_for_run(
                state, session_id, &run.id,
            )
            .await;
            if run.cancel.load(std::sync::atomic::Ordering::SeqCst) {
                break;
            }
        }
        let admission = state
            .inner
            .store
            .peek_prompt_admission(session_id, true)
            .await;
        let (id, request, delivery, saved) = match admission {
            Ok(Some(entry)) => entry,
            Ok(None) => break,
            Err(error) => {
                tracing::warn!(%error, session_id, "cannot read active prompt admission");
                break;
            }
        };
        if let Err(error) = crate::session_prompt::append_prompt_admission(
            state,
            session_id,
            request.clone(),
            false,
            Some((&id, saved, &delivery)),
        )
        .await
        {
            state.publish(EventPayload::new(
                event_type::SESSION_ERROR,
                json!({ "sessionID": session_id, "error": { "code": "prompt.failed", "message": error.to_string(), "retryable": true, "details": {} } }),
            ));
            break; // Retain failed admission; never hot-loop it.
        }
        drained += 1;
        last = request.message_id.clone();
        publish_prompt_queue_changed(
            state,
            session_id,
            "snapshot",
            Some(&request),
            Some(&delivery),
            1,
        )
        .await;
        publish_prompt_queue_status(state, session_id, 0).await;
    }
    (drained, last)
}

async fn wait_until_session_not_running(state: &AppState, session_id: &str) {
    state
        .inner
        .session_coordinator
        .wait_until_idle(session_id)
        .await;
}

pub(crate) async fn drain_prompt_queue(state: AppState, session_id: String) {
    let mut prompt_failed = false;
    let mut no_reply_completion = None;
    loop {
        wait_until_session_not_running(&state, &session_id).await;
        if state.is_retired() {
            state.inner.session_coordinator.park_failed_worker(&session_id).await;
            return;
        }
        let compact = match state.inner.store.pending_compact_id(&session_id).await {
            Ok(compact) => compact,
            Err(error) => {
                tracing::warn!(%error, session_id, "queue control read failed; retaining durable work");
                prompt_failed = true;
                if state
                    .inner
                    .session_coordinator
                    .park_failed_worker(&session_id)
                    .await
                {
                    continue;
                }
                break;
            }
        };
        if let Some(control_id) = compact {
            match crate::session_context::compact_queued_session_context(
                &state,
                &session_id,
            )
            .await
            {
                Ok(_) => {}
                // Claim-before-consume leaves the control durable on this race.
                Err(error)
                    if error.is_conflict()
                        && error.to_string() == "Session is already running" =>
                {
                    continue;
                }
                Err(error) => {
                    state.publish(EventPayload::new(event_type::SESSION_ERROR, json!({"sessionID": session_id, "error": {"code": "compaction.failed", "message": error.to_string(), "retryable": false, "details": {}}})));
                    prompt_failed = true;
                    // Terminally remove only the failed admission, never a new
                    // compact admitted while its predecessor was executing.
                    if let Err(cleanup_error) =
                        state.inner.store.remove_compact_control(&control_id).await
                    {
                        tracing::warn!(%cleanup_error, session_id, "compact cleanup failed; parking worker until a later wake or restart");
                        if state
                            .inner
                            .session_coordinator
                            .park_failed_worker(&session_id)
                            .await
                        {
                            continue;
                        }
                        break;
                    }
                    publish_prompt_queue_changed(
                        &state,
                        &session_id,
                        "compact-failed",
                        None,
                        None,
                        0,
                    )
                    .await;
                }
            }
            continue;
        }
        let admission = state
            .inner
            .store
            .peek_prompt_admission(&session_id, false)
            .await;
        let entry = match admission {
            Ok(entry) => entry,
            Err(error) => {
                tracing::warn!(%error, session_id, "queue read failed; retaining durable work");
                if state
                    .inner
                    .session_coordinator
                    .park_failed_worker(&session_id)
                    .await
                {
                    continue;
                }
                prompt_failed = true;
                break;
            }
        };
        let Some((id, request, delivery, saved)) = entry else {
            if state
                .inner
                .session_coordinator
                .finish_worker_cycle(&session_id)
                .await
            {
                continue;
            }
            break;
        };
        let create_reply = !request.no_reply;
        let peer_note = request.no_reply
            && request.system.as_deref() == Some(crate::session_messaging::SYSTEM);
        if !peer_note { no_reply_completion = None; }
        match crate::session_prompt::append_prompt_admission(
            &state,
            &session_id,
            request.clone(),
            create_reply,
            Some((&id, saved, &delivery)),
        )
        .await
        {
            Ok(message) => {
                if !create_reply && !peer_note {
                    if let neoism_agent_core::MessageInfo::User(info) = message.info {
                        no_reply_completion = Some(info.id);
                    }
                }
                publish_prompt_queue_changed(
                    &state,
                    &session_id,
                    "snapshot",
                    Some(&request),
                    Some(&delivery),
                    1,
                )
                .await;
                publish_prompt_queue_status(&state, &session_id, 0).await;
                if let Err(error) = crate::session_actions::acknowledge_parent_subtask_completion_delivery(
                    &state,
                    &session_id,
                    &request,
                )
                .await
                {
                    tracing::warn!(session_id = %session_id, %error, "failed to acknowledge delivered subtask completion");
                }
            }
            Err(error) => {
                // The original row remains durable until initialization hands
                // off. Run-claim races can retry without deleting/reinserting.
                let session_running = error.is_conflict()
                    && error.to_string()
                        == crate::session_prompt::SESSION_RUNNING_CONFLICT;
                if session_running {
                    continue;
                }
                state.publish(EventPayload::new(
                event_type::SESSION_ERROR,
                json!({ "sessionID": session_id, "error": { "code": "prompt.failed", "message": error.to_string(), "retryable": false, "details": {} } }),
            ));
                prompt_failed = true;
                // Once handed off, an execution error must not strand unrelated
                // later admissions, nor cause this turn to be replayed.
                if matches!(
                    state.inner.store.prompt_admission_saved(&id).await,
                    Ok(None)
                ) {
                    continue;
                }
                if state
                    .inner
                    .session_coordinator
                    .park_failed_worker(&session_id)
                    .await
                {
                    continue;
                }
                break;
            }
        }
    }
    // An explicit no-reply admission can finish without an assistant message.
    // The worker's successful return, not merely idle state, is the evidence.
    if let Some(generation) = no_reply_completion {
        crate::session_actions::publish_background_subtask_finished(
            &state, &session_id, &generation, "completed", "",
        ).await;
    }
    publish_idle_if_no_run(&state, &session_id).await;
    // The worker exiting with an empty queue is the reliable "truly idle"
    // point for a child that ran a QUEUED continue-prompt (during the run's
    // own teardown this worker still holds ownership, so the deferred
    // completion check no-ops there and must fire here).
    crate::session_actions::publish_deferred_subtask_completion_if_idle(
        &state,
        &session_id,
    )
    .await;
    // Same reasoning for execution activity: run teardown happens inside
    // `append_prompt` on this worker's stack, so its quiescence check always
    // sees this worker as active and bails. Settle here — the worker released
    // ownership above — or the execution stays unfinished and the next
    // top-level prompt inherits the previous run's timer.
    crate::execution_activity::finish_if_quiescent(&state, &session_id).await;
    // A completion can arrive while this worker owns the dequeue/in-flight
    // window. Reconcile only after ownership is released, so it is neither
    // duplicated nor stranded. Hard failures stay pending for a later run or
    // restart instead of immediately hot-looping the same poisoned prompt.
    if !prompt_failed {
        crate::session_actions::reconcile_pending_subtask_completions_for_parent(
            &state,
            &session_id,
        )
        .await;
    }
}

pub(crate) fn spawn_drain_prompt_queue(state: AppState, session_id: String) {
    tokio::spawn(drain_prompt_queue(state, session_id));
}

pub(crate) async fn resume_prompt_queues(state: AppState) -> anyhow::Result<()> {
    for session_id in state.inner.store.queued_session_ids().await? {
        if state.inner.session_coordinator.wake(&session_id).await {
            tokio::spawn(drain_prompt_queue(state.clone(), session_id));
        }
    }
    Ok(())
}
