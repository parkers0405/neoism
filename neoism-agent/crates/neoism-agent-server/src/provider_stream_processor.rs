use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

#[cfg(test)]
use crate::message_part_mutation::append_tool_input_delta;

use futures::{stream::FuturesUnordered, StreamExt};
use neoism_agent_core::{
    event_type, EventPayload, Id, IdKind, MessageWithParts, Part, PartTime,
    PermissionRule, ProviderGenerationResponse, ProviderStreamEvent, ReasoningPart,
    ToolListItem, ToolPart, ToolState, UserModel,
};
use serde_json::json;

use crate::error::ApiError;
use crate::message_part_mutation::{
    append_text_delta, append_tool_input_delta_in_place, finish_text_part,
    set_tool_completed, set_tool_error, set_tool_running, upsert_part,
};
use crate::now_millis;
use crate::provider::ProviderStream;
use crate::provider_stream_message::{
    finish_provider_stream_success, finish_provider_stream_with_error,
};
use crate::session_loop::{
    next_provider_stream_event_or_wake, provider_stream_idle_timeout, provider_stream_wake_grace,
    ProviderEventPoll,
};
use crate::session_retry;
use crate::state::AppState;
use crate::tool_selection::normalize_provider_tool_name;

const TOOL_EXECUTION_CONCURRENCY: usize = 10;
pub(crate) struct ProviderStreamStepState {
    pub provider_response: ProviderGenerationResponse,
    pub reasoning_parts: HashMap<String, Id>,
    pub tool_parts: HashMap<String, Id>,
    pub executed_tool_calls: HashSet<String>,
    // One native model response, independent of execution concurrency or timing.
    tool_batch_id: Id,
    tool_tasks: VecDeque<(
        QueuedToolCall,
        tokio::task::JoinHandle<Result<crate::tool::ToolExecutionResult, String>>,
    )>,
    tool_semaphore: Arc<tokio::sync::Semaphore>,
}

impl ProviderStreamStepState {
    pub(crate) fn new(provider_id: String, model_id: String) -> Self {
        Self {
            provider_response: ProviderGenerationResponse {
                provider_id,
                model_id,
                text: String::new(),
                finish: None,
                total_tokens: None,
                input_tokens: 0,
                output_tokens: 0,
                reasoning_tokens: 0,
                cache_read_tokens: 0,
                cache_write_tokens: 0,
            },
            reasoning_parts: HashMap::new(),
            tool_parts: HashMap::new(),
            executed_tool_calls: HashSet::new(),
            tool_batch_id: Id::ascending(IdKind::Message),
            tool_tasks: VecDeque::new(),
            tool_semaphore: Arc::new(tokio::sync::Semaphore::new(
                TOOL_EXECUTION_CONCURRENCY,
            )),
        }
    }

    fn stamp_tool_batch(&self, part: &mut Part) {
        if let Part::Tool(tool) = part {
            let metadata = tool.metadata.get_or_insert_with(|| json!({}));
            if !metadata.is_object() {
                *metadata = json!({ "previous": metadata.take() });
            }
            metadata["toolBatchID"] = json!(self.tool_batch_id);
        }
    }
}

#[derive(Clone)]
struct QueuedToolCall {
    id: String,
    part_id: Id,
    name: String,
    input: serde_json::Value,
}

pub(crate) struct ProviderStreamEventContext<'a> {
    pub state: &'a AppState,
    pub session_id: &'a Id,
    pub session_id_text: &'a str,
    pub run_id: &'a str,
    pub assistant_id: &'a Id,
    pub text_part_id: &'a Id,
    pub live_message: &'a Arc<tokio::sync::Mutex<MessageWithParts>>,
    pub directory: &'a str,
    pub model: &'a UserModel,
    pub model_id: &'a str,
    pub provider_tools: &'a HashMap<String, ToolListItem>,
    pub tool_permissions: &'a [PermissionRule],
    pub plugin_snapshot: &'a crate::workspace_runtime::PluginGenerationLease,
    pub max_steps_reached: bool,
    pub recover_context_overflow: bool,
}

#[derive(Debug)]
pub(crate) struct ProviderStreamStepError {
    pub(crate) message: String,
    pub(crate) retryable: bool,
    pub(crate) retry_after_ms: Option<u64>,
    pub(crate) finalized: bool,
}

impl ProviderStreamStepError {
    fn finalized(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            retryable: false,
            retry_after_ms: None,
            finalized: true,
        }
    }

    fn unfinalized(message: impl Into<String>, retryable: bool) -> Self {
        Self {
            message: message.into(),
            retryable,
            retry_after_ms: None,
            finalized: false,
        }
    }

    fn retryable_provider_error(error: &anyhow::Error) -> Self {
        let retry_after_ms = error
            .downcast_ref::<crate::provider_error::ProviderError>()
            .and_then(|error| error.retry_after_ms)
            .or_else(|| {
                error
                    .downcast_ref::<neoism_agent_plugin_api::PluginRuntimeError>()
                    .and_then(|error| error.retry_after_ms)
            });
        Self {
            message: error.to_string(),
            retryable: true,
            retry_after_ms,
            finalized: false,
        }
    }

    pub(crate) fn into_api_error(self) -> ApiError {
        ApiError::internal(self.message)
    }
}

pub(crate) async fn run_provider_stream_step(
    ctx: &ProviderStreamEventContext<'_>,
    provider_stream: ProviderStream,
    cancellation: &Arc<AtomicBool>,
) -> Result<MessageWithParts, ProviderStreamStepError> {
    let stream_started = crate::perf::now();
    let mut event_count = 0usize;
    let mut progress_events = 0usize;
    let mut delta_bytes = 0usize;
    let mut provider_events = provider_stream.events;
    let mut stream_state = ProviderStreamStepState::new(
        provider_stream.provider_id,
        provider_stream.model_id,
    );
    let mut saw_progress = false;
    let idle_timeout = provider_stream_idle_timeout();
    let wake_grace = provider_stream_wake_grace();
    loop {
        // Giving up early on a stream that is in fact alive costs a re-streamed step,
        // which is only an option while no tool call of this step has run.
        let event = match next_provider_stream_event_or_wake(
            &mut provider_events,
            cancellation,
            idle_timeout,
            provider_stream_timeout_is_retryable(&stream_state).then_some(wake_grace),
        )
        .await
        {
            ProviderEventPoll::Event(event) => event,
            ProviderEventPoll::End => {
                let message = "Provider stream ended before a terminal event".to_string();
                if provider_stream_timeout_is_retryable(&stream_state) {
                    return Err(ProviderStreamStepError::unfinalized(message, true));
                }
                finish_provider_stream_with_error(
                    ctx.state,
                    ctx.session_id,
                    ctx.session_id_text,
                    ctx.run_id,
                    ctx.recover_context_overflow,
                    ctx.text_part_id.as_str(),
                    ctx.live_message,
                    message.clone(),
                )
                .await
                .map_err(|error| {
                    ProviderStreamStepError::unfinalized(error.to_string(), false)
                })?;
                return Err(ProviderStreamStepError::finalized(message));
            }
            ProviderEventPoll::Cancelled => {
                finish_provider_stream_with_error(
                    ctx.state,
                    ctx.session_id,
                    ctx.session_id_text,
                    ctx.run_id,
                    ctx.recover_context_overflow,
                    ctx.text_part_id.as_str(),
                    ctx.live_message,
                    "Session aborted".to_string(),
                )
                .await
                .map_err(|error| {
                    ProviderStreamStepError::unfinalized(error.to_string(), false)
                })?;
                return Err(ProviderStreamStepError::finalized("Session aborted"));
            }
            poll @ (ProviderEventPoll::TimedOut | ProviderEventPoll::SilentAfterWake) => {
                let message = if matches!(poll, ProviderEventPoll::SilentAfterWake) {
                    format!(
                        "Provider stream was silent for {} ms after the host woke from sleep",
                        wake_grace.as_millis()
                    )
                } else {
                    format!(
                        "Provider stream timed out after {} ms without an event",
                        idle_timeout.as_millis()
                    )
                };
                let tool_calls_started =
                    !provider_stream_timeout_is_retryable(&stream_state);
                tracing::warn!(
                    session_id = %ctx.session_id,
                    run_id = ctx.run_id,
                    timeout_ms = idle_timeout.as_millis(),
                    saw_progress,
                    tool_calls_started,
                    "provider stream idle timeout"
                );
                // Partial reasoning or text is safe to discard and re-stream.
                // A tool call is not: retrying the provider step could execute
                // the same mutation twice under a new provider call id. Keep
                // that case terminal, but do not turn ordinary long-reasoning
                // stalls into hard failures merely because some tokens arrived.
                if !tool_calls_started {
                    return Err(ProviderStreamStepError::unfinalized(message, true));
                }
                finish_provider_stream_with_error(
                    ctx.state,
                    ctx.session_id,
                    ctx.session_id_text,
                    ctx.run_id,
                    ctx.recover_context_overflow,
                    ctx.text_part_id.as_str(),
                    ctx.live_message,
                    message.clone(),
                )
                .await
                .map_err(|error| {
                    ProviderStreamStepError::unfinalized(error.to_string(), false)
                })?;
                return Err(ProviderStreamStepError::finalized(message));
            }
        };
        if cancellation.load(Ordering::SeqCst) {
            finish_provider_stream_with_error(
                ctx.state,
                ctx.session_id,
                ctx.session_id_text,
                ctx.run_id,
                ctx.recover_context_overflow,
                ctx.text_part_id.as_str(),
                ctx.live_message,
                "Session aborted".to_string(),
            )
            .await
            .map_err(|error| {
                ProviderStreamStepError::unfinalized(error.to_string(), false)
            })?;
            return Err(ProviderStreamStepError::finalized("Session aborted"));
        }

        let event = match event {
            Ok(event) => event,
            Err(error) => {
                // Retry a retryable error even AFTER tokens have streamed (a
                // true mid-response stop). The caller
                // (`run_provider_stream_step_with_retry`) wipes the partial
                // reply via `reset_live_message_for_retry` before re-streaming,
                // so we don't double the response. Only genuinely fatal errors
                // fall through to finalize below.
                if session_retry::retryable_error(&error) {
                    return Err(ProviderStreamStepError::retryable_provider_error(
                        &error,
                    ));
                }
                let message = error.to_string();
                finish_provider_stream_with_error(
                    ctx.state,
                    ctx.session_id,
                    ctx.session_id_text,
                    ctx.run_id,
                    ctx.recover_context_overflow,
                    ctx.text_part_id.as_str(),
                    ctx.live_message,
                    message.clone(),
                )
                .await
                .map_err(|error| {
                    ProviderStreamStepError::unfinalized(error.to_string(), false)
                })?;
                return Err(ProviderStreamStepError::finalized(message));
            }
        };

        if let ProviderStreamEvent::Error { message } = &event {
            // Retry mid-stream provider errors even after progress — the caller
            // resets the partial reply before re-streaming (see above).
            if session_retry::retryable_message(message) {
                return Err(ProviderStreamStepError::unfinalized(message.clone(), true));
            }
            finish_provider_stream_with_error(
                ctx.state,
                ctx.session_id,
                ctx.session_id_text,
                ctx.run_id,
                ctx.recover_context_overflow,
                ctx.text_part_id.as_str(),
                ctx.live_message,
                message.clone(),
            )
            .await
            .map_err(|error| {
                ProviderStreamStepError::unfinalized(error.to_string(), false)
            })?;
            return Err(ProviderStreamStepError::finalized(message.clone()));
        }

        if event_is_progress(&event) {
            saw_progress = true;
            progress_events += 1;
        }
        event_count += 1;
        delta_bytes += provider_event_delta_bytes(&event);
        if crate::perf::enabled() && event_count % 100 == 0 {
            tracing::info!(
                target: "neoism_agent::perf",
                session_id = %ctx.session_id,
                run_id = ctx.run_id,
                event_count,
                progress_events,
                delta_bytes,
                elapsed_ms = crate::perf::elapsed_ms(stream_started),
                "provider stream progress"
            );
        }
        let finishes_stream = provider_event_finishes_stream(&event);
        process_provider_stream_event(ctx, &mut stream_state, event)
            .await
            .map_err(|error| {
                ProviderStreamStepError::unfinalized(error.to_string(), false)
            })?;
        // `Finish` is the provider protocol's terminal edge. Some transports
        // keep the underlying SSE connection open after sending it; waiting
        // for EOF turns a completed answer into an idle-timeout retry and
        // visibly streams the same answer a second time.
        if finishes_stream {
            break;
        }
    }

    flush_pending_tool_calls(ctx, &mut stream_state)
        .await
        .map_err(|error| {
            ProviderStreamStepError::unfinalized(error.to_string(), false)
        })?;

    if cancellation.load(Ordering::SeqCst) {
        finish_provider_stream_with_error(
            ctx.state,
            ctx.session_id,
            ctx.session_id_text,
            ctx.run_id,
            ctx.recover_context_overflow,
            ctx.text_part_id.as_str(),
            ctx.live_message,
            "Session aborted".to_string(),
        )
        .await
        .map_err(|error| {
            ProviderStreamStepError::unfinalized(error.to_string(), false)
        })?;
        return Err(ProviderStreamStepError::finalized("Session aborted"));
    }

    let result = finish_provider_stream_success(
        ctx.state,
        ctx.session_id,
        ctx.session_id_text,
        ctx.assistant_id,
        ctx.text_part_id,
        ctx.live_message,
        ctx.model,
        stream_state.provider_response,
        stream_state.reasoning_parts,
        false,
    )
    .await
    .map_err(|error| ProviderStreamStepError::unfinalized(error.to_string(), false));
    tracing::info!(
        target: "neoism_agent::perf",
        session_id = %ctx.session_id,
        run_id = ctx.run_id,
        event_count,
        progress_events,
        delta_bytes,
        elapsed_ms = crate::perf::elapsed_ms(stream_started),
        ok = result.is_ok(),
        "provider stream completed"
    );
    result
}

fn event_is_progress(event: &ProviderStreamEvent) -> bool {
    match event {
        ProviderStreamEvent::TextDelta { delta, .. }
        | ProviderStreamEvent::ReasoningDelta { delta, .. }
        | ProviderStreamEvent::ToolInputDelta { delta, .. } => !delta.is_empty(),
        ProviderStreamEvent::Start | ProviderStreamEvent::StartStep => false,
        ProviderStreamEvent::Finish { .. } | ProviderStreamEvent::FinishStep { .. } => {
            false
        }
        ProviderStreamEvent::Error { .. } => false,
        ProviderStreamEvent::TextStart { .. }
        | ProviderStreamEvent::TextEnd { .. }
        | ProviderStreamEvent::ReasoningStart { .. }
        | ProviderStreamEvent::ReasoningMetadata { .. }
        | ProviderStreamEvent::ReplayItem { .. }
        | ProviderStreamEvent::ReasoningEnd { .. }
        | ProviderStreamEvent::ToolInputStart { .. }
        | ProviderStreamEvent::ToolInputEnd { .. }
        | ProviderStreamEvent::ToolCall { .. }
        | ProviderStreamEvent::ToolResult { .. }
        | ProviderStreamEvent::ToolError { .. } => true,
    }
}

fn provider_event_finishes_stream(event: &ProviderStreamEvent) -> bool {
    matches!(event, ProviderStreamEvent::Finish { .. })
}

fn provider_stream_timeout_is_retryable(stream: &ProviderStreamStepState) -> bool {
    stream.executed_tool_calls.is_empty()
}

fn provider_event_delta_bytes(event: &ProviderStreamEvent) -> usize {
    match event {
        ProviderStreamEvent::TextDelta { delta, .. }
        | ProviderStreamEvent::ReasoningDelta { delta, .. }
        | ProviderStreamEvent::ToolInputDelta { delta, .. } => delta.len(),
        _ => 0,
    }
}

pub(crate) async fn process_provider_stream_event(
    ctx: &ProviderStreamEventContext<'_>,
    stream: &mut ProviderStreamStepState,
    event: ProviderStreamEvent,
) -> Result<(), ApiError> {
    match event {
        ProviderStreamEvent::ReplayItem {
            format,
            index,
            item,
        } => {
            let mut message = ctx.live_message.lock().await;
            record_provider_replay_item(&mut message, format, index, item);
            // Persist item boundaries, rather than every streamed token. This
            // also keeps completed output available after an interrupted stream.
            ctx.state
                .inner
                .store
                .update_message(ctx.session_id_text, &message)
                .await?;
        }
        ProviderStreamEvent::TextDelta { delta, .. } => {
            if delta.is_empty() {
                return Ok(());
            }
            stream.provider_response.text.push_str(&delta);
            let mut message = ctx.live_message.lock().await;
            append_text_delta(&mut message.parts, ctx.text_part_id.as_str(), &delta);
            drop(message);
            ctx.state.publish_live(EventPayload::new(
                event_type::MESSAGE_PART_DELTA,
                json!({
                    "sessionID": ctx.session_id,
                    "messageID": ctx.assistant_id,
                    "partID": ctx.text_part_id,
                    "partType": "text",
                    "field": "text",
                    "delta": delta,
                }),
            ));
        }
        ProviderStreamEvent::ReasoningStart { id } => {
            if stream.reasoning_parts.contains_key(&id) {
                return Ok(());
            }
            let part_id = Id::ascending(IdKind::Part);
            let part = Part::Reasoning(ReasoningPart {
                id: part_id.clone(),
                session_id: ctx.session_id.clone(),
                message_id: ctx.assistant_id.clone(),
                text: String::new(),
                time: PartTime {
                    start: now_millis(),
                    end: None,
                },
                metadata: None,
            });
            stream.reasoning_parts.insert(id, part_id);
            {
                let mut message = ctx.live_message.lock().await;
                message.parts.push(part.clone());
                ctx.state
                    .inner
                    .store
                    .update_message(ctx.session_id_text, &message)
                    .await?;
            }
            ctx.state.publish(EventPayload::new(
                event_type::MESSAGE_PART_UPDATED,
                json!({ "sessionID": ctx.session_id, "part": part, "time": now_millis() }),
            ));
        }
        ProviderStreamEvent::ReasoningDelta { id, delta } => {
            let Some(part_id) = stream.reasoning_parts.get(&id).cloned() else {
                return Ok(());
            };
            if delta.is_empty() {
                return Ok(());
            }
            let mut message = ctx.live_message.lock().await;
            append_text_delta(&mut message.parts, part_id.as_str(), &delta);
            drop(message);
            ctx.state.publish_live(EventPayload::new(
                event_type::MESSAGE_PART_DELTA,
                json!({
                    "sessionID": ctx.session_id,
                    "messageID": ctx.assistant_id,
                    "partID": part_id,
                    "partType": "reasoning",
                    "field": "text",
                    "delta": delta,
                }),
            ));
        }
        ProviderStreamEvent::ReasoningEnd { id } => {
            let Some(part_id) = stream.reasoning_parts.remove(&id) else {
                return Ok(());
            };
            let part = {
                let mut message = ctx.live_message.lock().await;
                let part = finish_text_part(&mut message.parts, part_id.as_str(), None);
                ctx.state
                    .inner
                    .store
                    .update_message(ctx.session_id_text, &message)
                    .await?;
                part
            };
            if let Some(part) = part {
                ctx.state.publish(EventPayload::new(
                    event_type::MESSAGE_PART_UPDATED,
                    json!({ "sessionID": ctx.session_id, "part": part, "time": now_millis() }),
                ));
            }
        }
        ProviderStreamEvent::ReasoningMetadata { id, metadata } => {
            let Some(part_id) = stream.reasoning_parts.get(&id).cloned() else {
                return Ok(());
            };
            let part = {
                let mut message = ctx.live_message.lock().await;
                let part = message.parts.iter_mut().find_map(|part| match part {
                    Part::Reasoning(reasoning) if reasoning.id == part_id => {
                        reasoning.metadata = Some(metadata.clone());
                        Some(Part::Reasoning(reasoning.clone()))
                    }
                    _ => None,
                });
                ctx.state
                    .inner
                    .store
                    .update_message(ctx.session_id_text, &message)
                    .await?;
                part
            };
            if let Some(part) = part {
                ctx.state.publish(EventPayload::new(
                    event_type::MESSAGE_PART_UPDATED,
                    json!({ "sessionID": ctx.session_id, "part": part, "time": now_millis() }),
                ));
            }
        }
        ProviderStreamEvent::ToolInputStart { id, name } => {
            let part_id = stream
                .tool_parts
                .entry(id.clone())
                .or_insert_with(|| Id::ascending(IdKind::Part))
                .clone();
            let mut part = Part::Tool(ToolPart {
                id: part_id,
                session_id: ctx.session_id.clone(),
                message_id: ctx.assistant_id.clone(),
                tool: name,
                call_id: id,
                state: ToolState::Pending {
                    input: json!({}),
                    raw: String::new(),
                },
                metadata: None,
            });
            stream.stamp_tool_batch(&mut part);
            {
                let mut message = ctx.live_message.lock().await;
                upsert_part(&mut message.parts, part.clone());
                ctx.state
                    .inner
                    .store
                    .update_message(ctx.session_id_text, &message)
                    .await?;
            }
            ctx.state.publish(EventPayload::new(
                event_type::MESSAGE_PART_UPDATED,
                json!({ "sessionID": ctx.session_id, "part": part, "time": now_millis() }),
            ));
        }
        ProviderStreamEvent::ToolInputDelta { id, delta } => {
            let Some(part_id) = stream.tool_parts.get(&id).cloned() else {
                return Ok(());
            };
            let appended = {
                let mut message = ctx.live_message.lock().await;
                append_tool_input_delta_in_place(&mut message.parts, part_id.as_str(), &delta)
                    .is_some()
            };
            // Send each accepted fragment once, never a growing prefix clone.
            if appended {
                ctx.state.publish_live(tool_input_delta_event(
                    ctx.session_id, ctx.assistant_id, &part_id, &delta,
                ));
            }
        }
        ProviderStreamEvent::ToolInputEnd { id } => {
            let Some(part_id) = stream.tool_parts.get(&id) else {
                return Ok(());
            };
            let part = {
                let message = ctx.live_message.lock().await;
                message.parts.iter().find(|part| matches!(part,
                    Part::Tool(tool) if tool.id == *part_id
                        && matches!(&tool.state, ToolState::Pending { .. })
                )).cloned()
            };
            if let Some(part) = part {
                ctx.state
                    .publish_live(tool_input_update_event(ctx.session_id, part));
            }
        }
        ProviderStreamEvent::ToolCall { id, name, input } => {
            if !stream.executed_tool_calls.insert(id.clone()) {
                return Ok(());
            }
            let Some(normalized_name) =
                normalize_provider_tool_name(&name, &input, ctx.provider_tools)
            else {
                let part_id = stream
                    .tool_parts
                    .entry(id.clone())
                    .or_insert_with(|| Id::ascending(IdKind::Part))
                    .clone();
                let part = {
                    let mut message = ctx.live_message.lock().await;
                    let mut running = set_tool_running(
                        &mut message.parts,
                        part_id.clone(),
                        ctx.session_id,
                        ctx.assistant_id,
                        id.clone(),
                        name.clone(),
                        input.clone(),
                    );
                    stream.stamp_tool_batch(&mut running);
                    upsert_part(&mut message.parts, running);
                    let part = set_tool_error(
                        &mut message.parts,
                        part_id.as_str(),
                        format!(
                            "tool {name} is not available for model {}",
                            ctx.model_id
                        ),
                    );
                    ctx.state
                        .inner
                        .store
                        .update_message(ctx.session_id_text, &message)
                        .await?;
                    part
                };
                if let Some(part) = part {
                    ctx.state.publish(EventPayload::new(
                        event_type::MESSAGE_PART_UPDATED,
                        json!({ "sessionID": ctx.session_id, "part": part, "time": now_millis() }),
                    ));
                }
                return Ok(());
            };
            let definition = ctx
                .provider_tools
                .get(&normalized_name)
                .expect("normalized provider tool must have a captured definition");
            if let Err(error) =
                crate::tool::validate_schema(&definition.parameters, &input, "$input")
            {
                let part_id = stream
                    .tool_parts
                    .entry(id.clone())
                    .or_insert_with(|| Id::ascending(IdKind::Part))
                    .clone();
                let part = {
                    let mut message = ctx.live_message.lock().await;
                    let mut running = set_tool_running(
                        &mut message.parts,
                        part_id.clone(),
                        ctx.session_id,
                        ctx.assistant_id,
                        id,
                        normalized_name,
                        input,
                    );
                    stream.stamp_tool_batch(&mut running);
                    upsert_part(&mut message.parts, running);
                    let part = set_tool_error(
                        &mut message.parts,
                        part_id.as_str(),
                        format!("invalid tool input: {error}"),
                    );
                    ctx.state
                        .inner
                        .store
                        .update_message(ctx.session_id_text, &message)
                        .await?;
                    part
                };
                if let Some(part) = part {
                    ctx.state.publish(EventPayload::new(
                        event_type::MESSAGE_PART_UPDATED,
                        json!({ "sessionID": ctx.session_id, "part": part, "time": now_millis() }),
                    ));
                }
                return Ok(());
            }
            let part_id = stream
                .tool_parts
                .entry(id.clone())
                .or_insert_with(|| Id::ascending(IdKind::Part))
                .clone();
            let tool_name = normalized_name;

            let tool_input = input.clone();
            let part = {
                let mut message = ctx.live_message.lock().await;
                let mut part = set_tool_running(
                    &mut message.parts,
                    part_id.clone(),
                    ctx.session_id,
                    ctx.assistant_id,
                    id.clone(),
                    tool_name.clone(),
                    input,
                );
                stream.stamp_tool_batch(&mut part);
                upsert_part(&mut message.parts, part.clone());
                ctx.state
                    .inner
                    .store
                    .update_message(ctx.session_id_text, &message)
                    .await?;
                part
            };
            ctx.state.publish(EventPayload::new(
                event_type::MESSAGE_PART_UPDATED,
                json!({ "sessionID": ctx.session_id, "part": part, "time": now_millis() }),
            ));
            if ctx.max_steps_reached {
                let part = {
                    let mut message = ctx.live_message.lock().await;
                    let part = set_tool_error(
                        &mut message.parts,
                        part_id.as_str(),
                        "Maximum steps reached; tools are disabled until next user input"
                            .to_string(),
                    );
                    ctx.state
                        .inner
                        .store
                        .update_message(ctx.session_id_text, &message)
                        .await?;
                    part
                };
                if let Some(part) = part {
                    ctx.state.publish(EventPayload::new(
                        event_type::MESSAGE_PART_UPDATED,
                        json!({ "sessionID": ctx.session_id, "part": part, "time": now_millis() }),
                    ));
                }
                return Ok(());
            }
            let call = QueuedToolCall {
                id,
                part_id,
                name: tool_name,
                input: tool_input,
            };
            let task = spawn_tool_call(ctx, &call, stream.tool_semaphore.clone());
            stream.tool_tasks.push_back((call, task));
        }
        ProviderStreamEvent::ToolResult { id, output } => {
            let Some(part_id) = stream.tool_parts.get(&id).cloned() else {
                return Ok(());
            };
            let truncated = crate::tool::truncate::truncate_output(&output)
                .map_err(|error| ApiError::internal(error.to_string()))?;
            let mut metadata = json!({ "truncated": truncated.truncated });
            if let Some(path) = truncated.output_path {
                let path = path.to_string_lossy().to_string();
                let artifact = crate::tool::artifact::metadata(
                    Some(ctx.session_id_text),
                    "provider-result",
                    "Provider result",
                    &path,
                    &output,
                );
                metadata["outputPath"] = json!(path);
                metadata["artifact"] = artifact;
            }
            let part = {
                let mut message = ctx.live_message.lock().await;
                let part = set_tool_completed(
                    &mut message.parts,
                    part_id.as_str(),
                    truncated.output,
                    "provider result".to_string(),
                    metadata,
                );
                ctx.state
                    .inner
                    .store
                    .update_message(ctx.session_id_text, &message)
                    .await?;
                part
            };
            if let Some(part) = part {
                ctx.state.publish(EventPayload::new(
                    event_type::MESSAGE_PART_UPDATED,
                    json!({ "sessionID": ctx.session_id, "part": part, "time": now_millis() }),
                ));
            }
        }
        ProviderStreamEvent::ToolError { id, message } => {
            let Some(part_id) = stream.tool_parts.get(&id).cloned() else {
                return Ok(());
            };
            let part = {
                let mut assistant_message = ctx.live_message.lock().await;
                let part = set_tool_error(
                    &mut assistant_message.parts,
                    part_id.as_str(),
                    message,
                );
                ctx.state
                    .inner
                    .store
                    .update_message(ctx.session_id_text, &assistant_message)
                    .await?;
                part
            };
            if let Some(part) = part {
                ctx.state.publish(EventPayload::new(
                    event_type::MESSAGE_PART_UPDATED,
                    json!({ "sessionID": ctx.session_id, "part": part, "time": now_millis() }),
                ));
            }
        }
        ProviderStreamEvent::FinishStep {
            finish,
            total_tokens,
            input_tokens,
            output_tokens,
            reasoning_tokens,
            cache_read_tokens,
            cache_write_tokens,
        } => {
            flush_pending_tool_calls(ctx, stream).await?;
            if finish.is_some() || stream.provider_response.finish.is_none() {
                stream.provider_response.finish = finish;
            }
            stream.provider_response.total_tokens = total_tokens;
            stream.provider_response.input_tokens = input_tokens;
            stream.provider_response.output_tokens = output_tokens;
            stream.provider_response.reasoning_tokens = reasoning_tokens;
            stream.provider_response.cache_read_tokens = cache_read_tokens;
            stream.provider_response.cache_write_tokens = cache_write_tokens;
        }
        ProviderStreamEvent::Finish {
            finish,
            total_tokens,
            input_tokens,
            output_tokens,
            reasoning_tokens,
            cache_read_tokens,
            cache_write_tokens,
        } => {
            if finish.is_some() || stream.provider_response.finish.is_none() {
                stream.provider_response.finish = finish;
            }
            stream.provider_response.total_tokens = total_tokens;
            stream.provider_response.input_tokens = input_tokens;
            stream.provider_response.output_tokens = output_tokens;
            stream.provider_response.reasoning_tokens = reasoning_tokens;
            stream.provider_response.cache_read_tokens = cache_read_tokens;
            stream.provider_response.cache_write_tokens = cache_write_tokens;
        }
        ProviderStreamEvent::Error { message } => {
            flush_pending_tool_calls(ctx, stream).await?;
            finish_provider_stream_with_error(
                ctx.state,
                ctx.session_id,
                ctx.session_id_text,
                ctx.run_id,
                ctx.recover_context_overflow,
                ctx.text_part_id.as_str(),
                ctx.live_message,
                message.clone(),
            )
            .await?;
            return Err(ApiError::internal(message));
        }
        _ => {}
    }
    Ok(())
}

fn record_provider_replay_item(
    message: &mut MessageWithParts,
    format: String,
    index: u64,
    item: serde_json::Value,
) {
    let neoism_agent_core::MessageInfo::Assistant(assistant) = &mut message.info else {
        return;
    };
    let replay = assistant.provider_replay.get_or_insert_with(|| {
        neoism_agent_core::ProviderReplay {
            format: format.clone(),
            items: Vec::new(),
        }
    });
    if replay.format == format {
        replay.record(index, item);
    }
}

async fn flush_pending_tool_calls(
    ctx: &ProviderStreamEventContext<'_>,
    stream: &mut ProviderStreamStepState,
) -> Result<(), ApiError> {
    if stream.tool_tasks.is_empty() {
        return Ok(());
    }
    let tasks = stream.tool_tasks.drain(..).collect::<Vec<_>>();
    let mut pending = FuturesUnordered::new();
    for (call, task) in tasks {
        pending.push(async move {
            let result = task.await.unwrap_or_else(|error| {
                Err(format!("tool execution task failed: {error}"))
            });
            QueuedToolResult { call, result }
        });
    }
    while let Some(result) = pending.next().await {
        let parts = apply_queued_tool_result(ctx, result).await?;
        // A completed effect must not remain durably "running" while a sibling
        // waits for approval or remote IO. Save each result before announcing it.
        persist_queued_tool_results(ctx, parts).await?;
    }
    Ok(())
}

struct QueuedToolResult {
    call: QueuedToolCall,
    result: Result<crate::tool::ToolExecutionResult, String>,
}

fn spawn_tool_call(
    ctx: &ProviderStreamEventContext<'_>,
    call: &QueuedToolCall,
    semaphore: Arc<tokio::sync::Semaphore>,
) -> tokio::task::JoinHandle<Result<crate::tool::ToolExecutionResult, String>> {
    let state = ctx.state.clone();
    let session_id = ctx.session_id.clone();
    let assistant_id = ctx.assistant_id.clone();
    let directory = ctx.directory.to_string();
    let permissions = ctx.tool_permissions.to_vec();
    let call_id = call.id.clone();
    let name = call.name.clone();
    let input = call.input.clone();
    let plugin_snapshot = ctx.plugin_snapshot.clone();
    let interactive_run = (name == "compose").then(|| ctx.run_id.to_string());
    let interactive_model = (name == "compose").then(|| ctx.model.clone());
    let progress = (name == "compose").then(|| crate::tool_composition::ProgressSink {
        message: ctx.live_message.clone(),
        part_id: call.part_id.to_string(),
    });
    tokio::spawn(async move {
        let _permit = semaphore
            .acquire_owned()
            .await
            .map_err(|_| "tool execution concurrency gate closed".to_string())?;
        let execution = crate::tool_runtime::execute_tool_call_scoped(
            &state,
            &session_id,
            &assistant_id,
            &directory,
            permissions,
            &call_id,
            &name,
            input,
            plugin_snapshot,
            crate::tool_composition::CallScope {
                progress,
                interactive_run,
                interactive_model,
                ..Default::default()
            },
        );
        crate::background_job::model_call(&name, execution).await
    })
}

async fn apply_queued_tool_result(
    ctx: &ProviderStreamEventContext<'_>,
    result: QueuedToolResult,
) -> Result<Vec<Part>, ApiError> {
    let mut message = ctx.live_message.lock().await;
    let updated = match result.result {
        Ok(mut tool_result) => {
            if let Some(metadata) = tool_result
                .metadata
                .as_mut()
                .filter(|metadata| metadata.get("instructionContext").is_some())
            {
                // Completion application is serial in flush_pending_tool_calls.
                // Also hold the live-message lock across lookup/admission/update:
                // overlay any concurrent progress not yet in the stored message.
                let mut history = ctx
                    .state
                    .inner
                    .store
                    .list_context_messages(ctx.session_id_text)
                    .await?;
                overlay_live_instruction_history(&mut history, &message);
                if let Some(epoch) = ctx.state.inner.store
                    .get_context_epoch(ctx.session_id_text).await? {
                    let ambient_sources = epoch.snapshot.sources.get("instructionState")
                        .cloned()
                        .and_then(|value| serde_json::from_value::<crate::instruction::InstructionState>(value).ok())
                        .map(|state| state.source_names()).unwrap_or_default();
                    if let Some(items) = metadata.get_mut("instructionContext").and_then(serde_json::Value::as_array_mut) {
                        items.retain(|item| !item.get("filepath").and_then(serde_json::Value::as_str)
                            .is_some_and(|path| ambient_sources.iter().any(|source| source == path)));
                    }
                }
                crate::message_model::admit_instruction_context(
                    &history,
                    &result.call.name,
                    metadata,
                );
            }
            let generated_files = tool_result
                .metadata
                .as_ref()
                .and_then(|metadata| metadata.get("generatedFiles"))
                .and_then(serde_json::Value::as_array)
                .cloned()
                .unwrap_or_default();
            let mut updated = crate::message_part_mutation::set_tool_execution_result(
                &mut message.parts,
                result.call.part_id.as_str(),
                tool_result,
            )
            .into_iter()
            .collect::<Vec<_>>();
            for file in generated_files {
                let (Some(mime), Some(url)) = (
                    file.get("mime").and_then(serde_json::Value::as_str),
                    file.get("url").and_then(serde_json::Value::as_str),
                ) else {
                    continue;
                };
                let part = Part::File(neoism_agent_core::FilePart {
                    id: Id::ascending(IdKind::Part),
                    session_id: ctx.session_id.clone(),
                    message_id: ctx.assistant_id.clone(),
                    mime: mime.to_string(),
                    url: url.to_string(),
                    filename: file
                        .get("filename")
                        .and_then(serde_json::Value::as_str)
                        .map(str::to_string),
                });
                message.parts.push(part.clone());
                updated.push(part);
            }
            updated
        }
        Err(error) => {
            set_tool_error(&mut message.parts, result.call.part_id.as_str(), error)
                .into_iter()
                .collect()
        }
    };
    Ok(updated)
}

fn overlay_live_instruction_history(
    history: &mut Vec<MessageWithParts>,
    message: &MessageWithParts,
) {
    let id = crate::session_helpers::message_id_of(message);
    if let Some(stored) = history
        .iter_mut()
        .find(|stored| crate::session_helpers::message_id_of(stored) == id)
    {
        *stored = message.clone();
    } else {
        history.push(message.clone());
    }
}

async fn persist_queued_tool_results(
    ctx: &ProviderStreamEventContext<'_>,
    updated_parts: Vec<Part>,
) -> Result<(), ApiError> {
    if updated_parts.is_empty() {
        return Ok(());
    }
    {
        let message = ctx.live_message.lock().await;
        ctx.state
            .inner
            .store
            .update_message(ctx.session_id_text, &message)
            .await?;
    }
    for part in updated_parts {
        ctx.state.publish(EventPayload::new(
            event_type::MESSAGE_PART_UPDATED,
            json!({ "sessionID": ctx.session_id, "part": part, "time": now_millis() }),
        ));
    }
    Ok(())
}

fn tool_input_delta_event(session_id: &Id, message_id: &Id, part_id: &Id, delta: &str) -> EventPayload {
    EventPayload::new(event_type::MESSAGE_PART_DELTA, json!({
        "sessionID": session_id, "messageID": message_id, "partID": part_id,
        "partType": "tool", "field": "raw", "delta": delta,
    }))
}

fn tool_input_update_event(session_id: &Id, part: Part) -> EventPayload {
    EventPayload::new(
        event_type::MESSAGE_PART_UPDATED,
        json!({ "sessionID": session_id, "part": part, "time": now_millis() }),
    )
}

#[cfg(test)]
mod tests {
    use super::{
        provider_event_finishes_stream, provider_stream_timeout_is_retryable,
        ProviderStreamEvent, ProviderStreamStepState,
    };

    #[tokio::test]
    async fn completed_tool_is_durable_while_parallel_sibling_is_blocked() {
        use super::*;
        use neoism_agent_core::{AssistantMessage, AssistantPath, CompletedTime, MessageInfo, SessionInfo, TokenUsage};
        use axum::{body::{to_bytes, Body}, http::Request};
        use tower::ServiceExt;
        let root = std::env::temp_dir().join(format!("neoism-tool-checkpoint-{}", Id::ascending(IdKind::Event)));
        std::fs::create_dir_all(&root).unwrap();
        let state = AppState::open_database(root.join("agent.db")).await.unwrap();
        let response = crate::app(state.clone()).oneshot(Request::builder().method("POST")
            .uri(format!("/v2/sessions?directory={}", root.display()))
            .header("content-type", "application/json").body(Body::from("{}")).unwrap()).await.unwrap();
        let session: SessionInfo = serde_json::from_slice(&to_bytes(response.into_body(), 1024 * 1024).await.unwrap()).unwrap();
        let assistant = Id::ascending(IdKind::Message);
        let mut message = MessageWithParts {
            info: MessageInfo::Assistant(AssistantMessage {
                id: assistant.clone(), session_id: session.id.clone(), parent_id: Id::ascending(IdKind::Message),
                time: CompletedTime { created: now_millis(), streamed: None, completed: None },
                mode: "build".into(), agent: "build".into(),
                path: AssistantPath { cwd: root.display().to_string(), root: root.display().to_string() },
                cost: 0.0, tokens: TokenUsage::default(), model_id: "stub".into(), provider_id: "neoism".into(),
                finish: None, error: None, provider_replay: None,
            }), parts: Vec::new(),
        };
        let mut stream = ProviderStreamStepState::new("neoism".into(), "stub".into());
        let fast = Id::ascending(IdKind::Part);
        let slow = Id::ascending(IdKind::Part);
        for (call, part) in [("fast", &fast), ("slow", &slow)] {
            set_tool_running(&mut message.parts, part.clone(), &session.id, &assistant,
                call.into(), "read".into(), json!({}));
        }
        state.inner.store.append_message(session.id.as_str(), &message).await.unwrap();
        let live = Arc::new(tokio::sync::Mutex::new(message));
        let directory = root.display().to_string();
        let snapshot = state.plugin_snapshot(&directory).await;
        let model = UserModel { provider_id: "neoism".into(), model_id: "stub".into(), connection_id: None, variant: None };
        let tools = HashMap::new();
        let ctx = ProviderStreamEventContext {
            state: &state, session_id: &session.id, session_id_text: session.id.as_str(), run_id: "test-run",
            assistant_id: &assistant, text_part_id: &fast, live_message: &live, directory: &directory,
            model: &model, model_id: "stub", provider_tools: &tools, tool_permissions: &[], plugin_snapshot: &snapshot,
            max_steps_reached: false, recover_context_overflow: false,
        };
        let (release, wait) = tokio::sync::oneshot::channel::<()>();
        stream.tool_tasks.push_back((QueuedToolCall { id: "fast".into(), part_id: fast.clone(), name: "read".into(), input: json!({}) },
            tokio::spawn(async { Ok(crate::tool::ToolExecutionResult { title: "fast".into(), output: "saved effect".into(), metadata: None }) })));
        stream.tool_tasks.push_back((QueuedToolCall { id: "slow".into(), part_id: slow.clone(), name: "read".into(), input: json!({}) },
            tokio::spawn(async move {
                wait.await.map_err(|error| error.to_string())?;
                Ok(crate::tool::ToolExecutionResult { title: "slow".into(), output: "later".into(), metadata: None })
            })));
        let observe = async {
            tokio::time::timeout(std::time::Duration::from_secs(5), async {
                loop {
                    let saved = state.inner.store.list_messages(session.id.as_str()).await.unwrap();
                    if saved.iter().flat_map(|m| &m.parts).any(|p| matches!(p, Part::Tool(t) if t.id == fast && matches!(&t.state, ToolState::Completed { .. }))) {
                        assert!(saved.iter().flat_map(|m| &m.parts).any(|p| matches!(p, Part::Tool(t) if t.id == slow && matches!(&t.state, ToolState::Running { .. }))));
                        break;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
                }
            }).await.expect("fast completion must commit before the slow task is released");
            release.send(()).unwrap();
        };
        let (flushed, ()) = tokio::join!(flush_pending_tool_calls(&ctx, &mut stream), observe);
        flushed.unwrap();
        drop(snapshot);
        state.shutdown().await.unwrap();
        drop(state);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn tool_batch_is_shared_within_response_and_distinct_between_steps() {
        let first = ProviderStreamStepState::new("openai".into(), "model".into());
        let second = ProviderStreamStepState::new("openai".into(), "model".into());
        assert_ne!(first.tool_batch_id, second.tool_batch_id);
        let mut a = pending_part("a");
        let mut b = pending_part("b");
        first.stamp_tool_batch(&mut a);
        first.stamp_tool_batch(&mut b);
        let batch = serde_json::json!(first.tool_batch_id);
        assert_eq!(
            serde_json::to_value(a).unwrap()["metadata"]["toolBatchID"],
            batch
        );
        assert_eq!(
            serde_json::to_value(b).unwrap()["metadata"]["toolBatchID"],
            batch
        );
    }

    #[test]
    fn tool_batch_survives_pending_running_completed_and_error() {
        use super::{set_tool_completed, set_tool_error, set_tool_running};
        use serde_json::json;
        let stream = ProviderStreamStepState::new("openai".into(), "model".into());
        for with_start in [true, false] {
            for fails in [true, false] {
                let super::Part::Tool(mut tool) = pending_part("a") else {
                    unreachable!()
                };
                tool.metadata = Some(json!({"existing": true}));
                let mut pending = super::Part::Tool(tool.clone());
                stream.stamp_tool_batch(&mut pending);
                let mut parts = if with_start { vec![pending] } else { vec![] };
                if with_start {
                    let delta = super::append_tool_input_delta(
                        &mut parts,
                        tool.id.as_str(),
                        "{}",
                    )
                    .unwrap();
                    assert_eq!(
                        serde_json::to_value(delta).unwrap()["metadata"]["toolBatchID"],
                        json!(stream.tool_batch_id)
                    );
                }
                let mut running = set_tool_running(
                    &mut parts,
                    tool.id.clone(),
                    &tool.session_id,
                    &tool.message_id,
                    tool.call_id.clone(),
                    tool.tool.clone(),
                    json!({}),
                );
                stream.stamp_tool_batch(&mut running);
                super::upsert_part(&mut parts, running.clone());
                assert_eq!(
                    serde_json::to_value(running).unwrap()["metadata"]["toolBatchID"],
                    json!(stream.tool_batch_id)
                );
                let settled = if fails {
                    set_tool_error(&mut parts, tool.id.as_str(), "failed".into())
                } else {
                    set_tool_completed(
                        &mut parts,
                        tool.id.as_str(),
                        "ok".into(),
                        "done".into(),
                        json!({"result": true}),
                    )
                }
                .unwrap();
                let wire = serde_json::to_value(&settled).unwrap();
                assert_eq!(wire["metadata"]["toolBatchID"], json!(stream.tool_batch_id));
                if with_start {
                    assert_eq!(wire["metadata"]["existing"], true);
                }
                assert_eq!(serde_json::to_value(&parts[0]).unwrap(), wire);
            }
        }
    }

    fn pending_part(call: &str) -> super::Part {
        use neoism_agent_core::{Id, IdKind, Part, ToolPart, ToolState};
        Part::Tool(ToolPart {
            id: Id::ascending(IdKind::Part),
            session_id: Id::ascending(IdKind::Session),
            message_id: Id::ascending(IdKind::Message),
            call_id: call.into(),
            tool: "functions.apply_patch".into(),
            metadata: None,
            state: ToolState::Pending {
                input: serde_json::json!({}),
                raw: String::new(),
            },
        })
    }

    #[test]
    fn queued_instruction_admission_overlays_unpersisted_parallel_results() {
        use neoism_agent_core::{
            AssistantMessage, AssistantPath, CompletedTime, Id, IdKind, MessageInfo,
            MessageWithParts, Part, TokenUsage,
        };
        use serde_json::json;
        let session = Id::ascending(IdKind::Session);
        let message_id = Id::ascending(IdKind::Message);
        let mut live = MessageWithParts {
            info: MessageInfo::Assistant(AssistantMessage {
                id: message_id.clone(), session_id: session.clone(),
                parent_id: Id::ascending(IdKind::Message),
                time: CompletedTime { created: 1, streamed: None, completed: None },
                mode: "build".into(), agent: "build".into(),
                path: AssistantPath { cwd: "/project".into(), root: "/project".into() },
                cost: 0.0, tokens: TokenUsage::default(), model_id: "stub".into(),
                provider_id: "neoism".into(), finish: None, error: None,
                provider_replay: None,
            }),
            parts: vec![pending_part("first"), pending_part("second")],
        };
        let mut ids = Vec::new();
        for (index, part) in live.parts.iter_mut().enumerate() {
            let Part::Tool(tool) = part else { unreachable!() };
            tool.session_id = session.clone();
            tool.message_id = message_id.clone();
            tool.tool = if index == 0 { "compose" } else { "read" }.into();
            ids.push(tool.id.to_string());
        }
        // The first compose reads successfully, then fails. Its read effects
        // remain admitted even though the outer part is persisted as Error.
        let stored = live.clone();
        for index in 0..2 {
            let tool = if index == 0 { "compose" } else { "read" };
            let mut metadata = json!({"instructionContext":[{
                "filepath":"/project/src/AGENTS.md",
                "content":if index == 0 { "first discovery" } else { "changed on disk" }
            }], "isError":index == 0});
            // Both completions start from the same stale persisted transcript.
            let mut history = vec![stored.clone()];
            super::overlay_live_instruction_history(&mut history, &live);
            assert_eq!(history.len(), 1);
            crate::message_model::admit_instruction_context(&history, tool, &mut metadata);
            if index == 1 {
                assert!(metadata.get("instructionContext").is_none());
            }
            crate::message_part_mutation::set_tool_execution_result(
                &mut live.parts, &ids[index], crate::tool::ToolExecutionResult {
                    title: tool.into(), output: "ordinary tool output".into(),
                    metadata: Some(metadata),
                },
            ).unwrap();
        }
        let persisted: MessageWithParts =
            serde_json::from_value(serde_json::to_value(live).unwrap()).unwrap();
        let replay = crate::message_model::provider_messages(&[persisted]);
        let reminders = replay.iter()
            .filter(|message| message.content.starts_with("<system-reminder>"))
            .map(|message| message.content.as_str()).collect::<Vec<_>>();
        assert_eq!(reminders, ["<system-reminder>\nfirst discovery\n</system-reminder>"]);
        assert!(!replay.iter().any(|message| message.content.contains("changed on disk")));
        let mut missing_live = Vec::new();
        super::overlay_live_instruction_history(&mut missing_live, &stored);
        assert_eq!(missing_live.len(), 1);
    }

    #[test]
    fn tool_input_payload_bytes_are_linear_and_reconstruct_exactly() {
        use neoism_agent_core::{Id, IdKind, Part, ToolPart, ToolState};
        let session = Id::ascending(IdKind::Session);
        let message = Id::ascending(IdKind::Message);
        let id = Id::ascending(IdKind::Part);
        let start = Part::Tool(ToolPart {
            id: id.clone(), session_id: session.clone(), message_id: message.clone(),
            tool: "apply_patch".into(), call_id: "call".into(), metadata: None,
            state: ToolState::Pending { input: serde_json::json!({}), raw: String::new() },
        });
        let mut parts = vec![start.clone()];
        let fragment = "\n+patch 🦀\\\"";
        let measure = |count: usize, parts: &mut Vec<Part>| {
            let mut bytes = 0;
            let mut reconstructed = String::new();
            for _ in 0..count {
                // Includes fragments formerly published on successive throttle ticks.
                assert!(super::append_tool_input_delta_in_place(parts, id.as_str(), fragment).is_some());
                let event = super::tool_input_delta_event(&session, &message, &id, fragment);
                assert_eq!(event.kind, neoism_agent_core::event_type::MESSAGE_PART_DELTA);
                assert_eq!(event.properties["field"], "raw");
                assert!(event.properties.get("part").is_none());
                reconstructed.push_str(event.properties["delta"].as_str().unwrap());
                bytes += serde_json::to_vec(&event).unwrap().len();
            }
            let Part::Tool(tool) = &parts[0] else { unreachable!() };
            let ToolState::Pending { raw, .. } = &tool.state else { unreachable!() };
            assert_eq!(raw, &reconstructed);
            assert_eq!(raw, &fragment.repeat(count));
            bytes
        };
        let small = measure(1000, &mut parts);
        let large = measure(2000, &mut vec![start]);
        assert_eq!(large, 2 * small);
        assert!(super::append_tool_input_delta_in_place(&mut parts, "missing", "x").is_none());
        assert!(super::append_tool_input_delta_in_place(&mut parts, id.as_str(), "").is_none());
    }

    #[test]
    fn finish_event_terminates_without_waiting_for_transport_eof() {
        let finish = ProviderStreamEvent::Finish {
            finish: Some("stop".to_string()),
            total_tokens: None,
            input_tokens: 0,
            output_tokens: 0,
            reasoning_tokens: 0,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
        };
        let finish_step = ProviderStreamEvent::FinishStep {
            finish: Some("tool-calls".to_string()),
            total_tokens: None,
            input_tokens: 0,
            output_tokens: 0,
            reasoning_tokens: 0,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
        };

        assert!(provider_event_finishes_stream(&finish));
        assert!(!provider_event_finishes_stream(&finish_step));
    }

    #[test]
    fn idle_timeout_retries_partial_reasoning_before_any_tool_call() {
        let stream =
            ProviderStreamStepState::new("openai".to_string(), "model".to_string());

        assert!(provider_stream_timeout_is_retryable(&stream));
    }

    #[test]
    fn idle_timeout_does_not_replay_an_executed_tool_call() {
        let mut stream =
            ProviderStreamStepState::new("openai".to_string(), "model".to_string());
        stream.executed_tool_calls.insert("call-1".to_string());

        assert!(!provider_stream_timeout_is_retryable(&stream));
    }

    #[test]
    fn premature_eof_uses_the_same_tool_replay_guard() {
        let mut stream =
            ProviderStreamStepState::new("openai".to_string(), "model".to_string());
        assert!(provider_stream_timeout_is_retryable(&stream));

        stream.executed_tool_calls.insert("call-1".to_string());
        assert!(!provider_stream_timeout_is_retryable(&stream));
    }
}
