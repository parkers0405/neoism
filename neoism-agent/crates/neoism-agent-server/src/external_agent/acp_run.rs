use super::*;
use crate::external_acp::ACP_PROTOCOL_VERSION;

pub(crate) struct ExternalRunResult {
    pub(crate) provider_response: ProviderGenerationResponse,
}

fn prompt_outcome(runtime: ExternalRuntime, response: &Value) -> Result<(), (&'static str, String)> {
    let adapter = runtime.display_name();
    let message = match response.get("stopReason").and_then(Value::as_str) {
        Some("end_turn") => return Ok(()),
        Some("cancelled") => {
            return Err(("interrupted", format!("{adapter} ACP adapter cancelled the turn")));
        }
        Some("refusal") if runtime == ExternalRuntime::Antigravity => {
            "Antigravity refused the turn; check your provider quota and account status.".into()
        }
        Some("refusal") => format!("{adapter} ACP adapter refused the turn"),
        Some("max_tokens") => format!("{adapter} ACP turn reached its token limit (max_tokens)"),
        Some("max_turn_requests") => format!("{adapter} ACP turn reached its request limit (max_turn_requests)"),
        Some(reason) => {
            format!("{adapter} ACP session/prompt returned an unknown stopReason: {reason:?}")
        }
        None => format!("{adapter} ACP session/prompt did not return a valid stopReason"),
    };
    Err(("error", message))
}

#[derive(Default)]
pub(crate) struct AcpRunCollector {
    pub(crate) text: String,
    pub(crate) usage: AcpUsage,
    pub(crate) usage_seen: bool,
    pub(crate) tool_parts: HashMap<String, Id>,
    pub(crate) tool_outputs: HashMap<String, String>,
    pub(crate) nested_sessions: HashMap<String, String>,
    pub(crate) config_error: Option<String>,
    pub(crate) user_chunks: HashMap<String, String>,
    pub(crate) antigravity_active_commands: std::collections::HashSet<String>,
    pub(crate) antigravity_command_settled: Arc<tokio::sync::Notify>,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct AcpUsage {
    total_tokens: Option<u64>,
    context_limit: Option<u64>,
    input_tokens: u64,
    output_tokens: u64,
    reasoning_tokens: u64,
    cache_read_tokens: u64,
    cache_write_tokens: u64,
}

impl AcpUsage {
    pub(crate) fn tokens(&self) -> TokenUsage {
        TokenUsage {
            total: self.total_tokens,
            context_limit: self.context_limit,
            input: self.input_tokens.saturating_sub(
                self.cache_read_tokens
                    .saturating_add(self.cache_write_tokens),
            ),
            output: self.output_tokens.saturating_sub(self.reasoning_tokens),
            reasoning: self.reasoning_tokens,
            cache: neoism_agent_core::CacheUsage {
                read: self.cache_read_tokens,
                write: self.cache_write_tokens,
            },
        }
    }

    pub(crate) fn observed(&self) -> bool {
        self.total_tokens.is_some()
            || self.context_limit.is_some()
            || self.input_tokens != 0
            || self.output_tokens != 0
            || self.reasoning_tokens != 0
            || self.cache_read_tokens != 0
            || self.cache_write_tokens != 0
    }

    fn merge_prompt_response(&mut self, value: &Value) {
        let Some(usage) = value.get("usage") else {
            return;
        };
        self.merge_usage(usage);
    }

    pub(super) fn merge_usage(&mut self, usage: &Value) {
        self.context_limit = [
            "contextLimit",
            "context_limit",
            "contextWindow",
            "context_window",
            "size",
        ]
        .into_iter()
        .find_map(|key| usage.get(key).and_then(Value::as_u64))
        .filter(|limit| *limit > 0)
        .or(self.context_limit);
        self.total_tokens = usage
            .get("totalTokens")
            .or_else(|| usage.get("total_tokens"))
            .and_then(Value::as_u64)
            .or(self.total_tokens);
        self.input_tokens = usage
            .get("inputTokens")
            .or_else(|| usage.get("input_tokens"))
            .and_then(Value::as_u64)
            .unwrap_or(self.input_tokens);
        self.output_tokens = usage
            .get("outputTokens")
            .or_else(|| usage.get("output_tokens"))
            .and_then(Value::as_u64)
            .unwrap_or(self.output_tokens);
        self.reasoning_tokens = usage
            .get("thoughtTokens")
            .or_else(|| usage.get("reasoningTokens"))
            .or_else(|| usage.get("reasoning_tokens"))
            .and_then(Value::as_u64)
            .unwrap_or(self.reasoning_tokens);
        self.cache_read_tokens = usage
            .get("cachedReadTokens")
            .or_else(|| usage.get("cacheReadTokens"))
            .or_else(|| usage.get("cache_read_tokens"))
            .and_then(Value::as_u64)
            .unwrap_or(self.cache_read_tokens);
        self.cache_write_tokens = usage
            .get("cachedWriteTokens")
            .or_else(|| usage.get("cacheWriteTokens"))
            .or_else(|| usage.get("cache_write_tokens"))
            .and_then(Value::as_u64)
            .unwrap_or(self.cache_write_tokens);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merges_acp_usage_update_payload() {
        let mut usage = AcpUsage::default();
        usage.merge_usage(&json!({
            "totalTokens": 42,
            "contextWindow": 200000,
            "inputTokens": 30,
            "outputTokens": 7,
            "thoughtTokens": 3,
            "cachedReadTokens": 2,
            "cachedWriteTokens": 0
        }));

        assert_eq!(usage.total_tokens, Some(42));
        assert_eq!(usage.context_limit, Some(200_000));
        assert_eq!(usage.input_tokens, 30);
        assert_eq!(usage.output_tokens, 7);
        assert_eq!(usage.reasoning_tokens, 3);
        assert_eq!(usage.cache_read_tokens, 2);
        assert_eq!(usage.cache_write_tokens, 0);
        let mut total_only = AcpUsage::default();
        total_only.merge_usage(&json!({"totalTokens": 19}));
        assert_eq!(total_only.tokens().total, Some(19));
        assert_eq!(total_only.tokens().context_limit, None);
        assert_eq!(total_only.tokens().input, 0);
        assert_eq!(total_only.tokens().output, 0);
        assert!(total_only.observed());
    }

    #[test]
    fn acp_prompt_requires_an_explicit_successful_stop_reason() {
        let runtime = ExternalRuntime::Codex;
        assert!(prompt_outcome(runtime, &json!({"stopReason":"end_turn", "_meta":{}})).is_ok());
        for (reason, status) in [
            ("cancelled", "interrupted"),
            ("refusal", "error"),
            ("max_tokens", "error"),
            ("max_turn_requests", "error"),
            ("unknown", "error"),
        ] {
            let (actual, message) = prompt_outcome(runtime, &json!({"stopReason": reason})).unwrap_err();
            assert_eq!(actual, status, "{message}");
        }
        for response in [Value::Null, json!({}), json!({"stopReason": 1})] {
            let (status, message) = prompt_outcome(runtime, &response).unwrap_err();
            assert_eq!(status, "error");
            assert!(message.contains("valid stopReason"));
        }
    }
}

pub(super) async fn initialize_acp_client(
    client: &AcpClient,
    runtime: ExternalRuntime,
    cancellation: Arc<AtomicBool>,
) -> Result<Value, String> {
    let initialize = tokio::select! {
        result = client.initialize(runtime != ExternalRuntime::Antigravity) => result
            .map_err(|error| session_setup_error(runtime, "initialize", &error, &Value::Null))?,
        _ = wait_for_cancel(cancellation) => return Err("Session aborted".into()),
    };
    if initialize.get("protocolVersion").and_then(Value::as_u64)
        != Some(ACP_PROTOCOL_VERSION.into())
    {
        return Err(format!(
            "{} ACP adapter negotiated unsupported protocol version {}; expected {}",
            runtime.display_name(),
            initialize.get("protocolVersion").unwrap_or(&Value::Null),
            ACP_PROTOCOL_VERSION
        ));
    }
    Ok(initialize)
}

/// `loadSession` must be explicitly true (omitted means unsupported in ACP
/// v1). `sessionCapabilities.resume` is a separate negotiated capability.
fn session_setup_method(
    initialize: &Value,
    existing_id: Option<&str>,
    runtime: ExternalRuntime,
) -> Result<&'static str, String> {
    if existing_id.is_none() {
        return Ok("session/new");
    }
    let caps = &initialize["agentCapabilities"];
    if runtime == ExternalRuntime::Antigravity && caps["sessionCapabilities"]["resume"].is_object() {
        return Ok("session/resume");
    }
    if caps["loadSession"] == true {
        return Ok("session/load");
    }
    if caps["sessionCapabilities"]["resume"].is_object() {
        return Ok("session/resume");
    }
    Err(format!("{} ACP adapter advertises neither loadSession nor sessionCapabilities.resume; cannot continue persisted chat", runtime.display_name()))
}

fn is_auth_error(runtime: ExternalRuntime, error: &AcpRpcError) -> bool {
    // Some adapters report authentication required as a bare Unauthorized error.
    runtime.is_sign_in_error(&error.message)
        || (error.code == -32000 && error.message.trim().eq_ignore_ascii_case("unauthorized"))
}

/// Retry without MCP only on clear evidence that the adapter rejected the
/// advertised `mcpServers` themselves: JSON-RPC invalid params (-32602) whose
/// message names MCP. Anything else (internal errors, timeouts, a dead adapter,
/// auth, generic invalid params) may mean the session was created or the
/// outcome is unknown, so it is reported as-is and never retried.
fn retry_without_mcp(runtime: ExternalRuntime, error: &AcpRpcError) -> bool {
    error.code == -32602
        && error.message.to_ascii_lowercase().contains("mcp")
        && !is_auth_error(runtime, error)
}

pub(super) fn session_setup_error(
    runtime: ExternalRuntime,
    method: &str,
    error: &AcpRpcError,
    initialize: &Value,
) -> String {
    if is_auth_error(runtime, error) {
        let methods = initialize["authMethods"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|method| {
                let id = method.get("id")?.as_str()?;
                let kind = method
                    .get("type")
                    .and_then(Value::as_str)
                    .unwrap_or("agent");
                Some(format!("{id} ({kind})"))
            })
            .collect::<Vec<_>>();
        // An advertised method is not evidence that login is required. On an
        // explicit auth error, give actionable methods; never automatically
        // select OAuth, send Neoism credentials, or run terminal login.
        let hint = if methods.is_empty() {
            "Sign in with the provider's CLI, then retry.".to_string()
        } else {
            format!("Advertised login methods: {}. Sign in with the provider's CLI, then retry.", methods.join(", "))
        };
        return format!(
            "{} ACP authentication required for {method}: {}. {hint}",
            runtime.display_name(),
            error.message
        );
    }
    format!(
        "{} ACP {method} failed (code {}): {}",
        runtime.display_name(),
        error.code,
        error.message
    )
}

pub(super) async fn setup_acp_session(
    client: &AcpClient,
    initialize: &Value,
    cwd: &str,
    existing_external_id: Option<String>,
    runtime: ExternalRuntime,
    cancellation: Arc<AtomicBool>,
) -> Result<Value, String> {
    setup_acp_session_with_mcp(
        client,
        initialize,
        cwd,
        existing_external_id,
        runtime,
        cancellation,
        Vec::new(),
    )
    .await
    .map(|(response, _)| response)
}

/// Like [`setup_acp_session`], advertising `mcp_servers` on session/new, load or
/// resume. Only if the adapter explicitly rejects the MCP servers (see
/// [`retry_without_mcp`]) is setup retried once without them, so providers
/// lacking support keep working; every other failure is returned unchanged. The
/// returned flag reports whether the MCP servers were accepted. Never log the
/// params: they carry the per-run bridge credential.
pub(super) async fn setup_acp_session_with_mcp(
    client: &AcpClient,
    initialize: &Value,
    cwd: &str,
    existing_external_id: Option<String>,
    runtime: ExternalRuntime,
    cancellation: Arc<AtomicBool>,
    mcp_servers: Vec<Value>,
) -> Result<(Value, bool), String> {
    let method =
        session_setup_method(&initialize, existing_external_id.as_deref(), runtime)?;
    let params = |servers: Vec<Value>| match existing_external_id.as_deref() {
        Some(session_id) => json!({ "sessionId": session_id, "cwd": cwd, "mcpServers": servers }),
        None => json!({ "cwd": cwd, "mcpServers": servers }),
    };
    let mut attached = !mcp_servers.is_empty();
    let mut result = tokio::select! {
        result = client.request(method, params(mcp_servers), Duration::from_secs(45)) => result,
        _ = wait_for_cancel(cancellation.clone()) => return Err("Session aborted".into()),
    };
    if attached && result.as_ref().is_err_and(|error| retry_without_mcp(runtime, error)) {
        tracing::warn!(
            target: "neoism_agent::external",
            provider = runtime.provider_id(),
            method,
            "ACP adapter rejected Neoism MCP servers; retrying without session_message"
        );
        attached = false;
        result = tokio::select! {
            result = client.request(method, params(Vec::new()), Duration::from_secs(45)) => result,
            _ = wait_for_cancel(cancellation.clone()) => return Err("Session aborted".into()),
        };
    }
    let session_response =
        result.map_err(|error| session_setup_error(runtime, method, &error, &initialize))?;
    // load/resume return {} by the ACP specification. An explicit mismatched
    // ID is an error; never create a new conversation behind a persisted ID.
    if let Some(existing) = existing_external_id.as_deref() {
        if session_response
            .get("sessionId")
            .and_then(Value::as_str)
            .is_some_and(|id| id != existing)
        {
            return Err(format!("{} ACP {method} returned a different session ID; refusing to replace persisted conversation", runtime.display_name()));
        }
    }
    let session_response = if let Some(existing) = existing_external_id {
        let mut response = session_response;
        response["sessionId"] = json!(existing);
        response
    } else {
        session_response
    };

    session_response
        .get("sessionId")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            format!(
                "{} ACP session response did not include sessionId",
                runtime.display_name()
            )
        })?;
    Ok((session_response, attached))
}

async fn settle_acp_run(
    state: &AppState,
    runtime: ExternalRuntime,
    child_id: &str,
    step: &StartedAssistantStep,
    collector: &Arc<tokio::sync::Mutex<AcpRunCollector>>,
    status: &str,
) {
    if let Err(error) =
        super::events::finish_acp_text_parts(state, child_id, &step.live_message).await
    {
        tracing::warn!(%error, "failed to persist ACP transcript boundary");
    }
    let snapshot = collector.lock().await;
    if snapshot.usage_seen || snapshot.usage.observed() {
        if let Err(error) = super::events::project_acp_usage(
            state,
            child_id,
            runtime,
            &step.live_message,
            snapshot.usage.tokens(),
        )
        .await
        {
            tracing::warn!(%error, "failed to persist ACP usage snapshot");
        }
    }
    for nested_id in snapshot.nested_sessions.values() {
        // A successful parent turn is not evidence that an individual task completed.
        let status = if status == "completed" { "error" } else { status };
        if let Err(error) = super::events::finish_nested_external_session(
            state,
            runtime,
            nested_id,
            status,
            "ACP task ended without a terminal tool update",
        )
        .await
        {
            tracing::warn!(%error, "failed to settle unfinished ACP task");
        }
    }
}

pub(crate) async fn run_acp_prompt(
    state: &AppState,
    child: &SessionInfo,
    prompt: &str,
    runtime: ExternalRuntime,
    step: &StartedAssistantStep,
    model: &UserModel,
    cancellation: Arc<AtomicBool>,
) -> Result<ExternalRunResult, String> {
    if !runtime.is_legacy_session(child) {
        return Err("ACP runner requires an explicitly persisted ACP conversation".into());
    }
    let session_lock = super::options::session_lock(state, child.id.as_str()).await;
    let _session_guard = session_lock.lock().await;
    // The queued run may have captured the root before an options GET created
    // the provider session. Refresh under the same gate: never session/new twice.
    let child = state
        .inner
        .store
        .get_session(child.id.as_str())
        .await
        .map_err(|error| error.to_string())?
        .ok_or_else(|| "ACP root disappeared".to_string())?;
    let cwd = child.directory.clone();
    let (client, mut events) =
        AcpClient::spawn(runtime.acp_config(&cwd, state.services())?)
            .map_err(|error| error.to_string())?;
    let collector = Arc::new(tokio::sync::Mutex::new(AcpRunCollector::default()));

    let initialize =
        initialize_acp_client(&client, runtime, cancellation.clone()).await?;
    let capabilities = initialize
        .get("agentCapabilities")
        .cloned()
        .unwrap_or(Value::Null);
    tracing::info!(
        target: "neoism_agent::external",
        provider = runtime.provider_id(),
        server = client.server_id(),
        capabilities = %capabilities,
        "external ACP runtime initialized"
    );

    // Scoped session_message access lives exactly as long as this owned run:
    // `messaging` is dropped (server shut down) on every return path below.
    let (mut messaging, mcp_servers) = super::messaging::attach(
        state,
        &child,
        runtime,
        &step.assistant_id,
        &initialize,
        cancellation.clone(),
    )
    .await;
    let (setup, mcp_attached) = setup_acp_session_with_mcp(
        &client,
        &initialize,
        &cwd,
        external_session_id(&child, runtime),
        runtime,
        cancellation.clone(),
        mcp_servers,
    )
    .await?;
    if !mcp_attached {
        messaging = None;
    }
    let _messaging = messaging;
    let acp_session_id = setup["sessionId"]
        .as_str()
        .ok_or("ACP session has no ID")?
        .to_string();
    update_external_session_metadata(
        state,
        child.id.as_str(),
        runtime,
        &acp_session_id,
        "running",
    )
    .await
    .map_err(|error| error.to_string())?;

    if let Err(error) = super::options::setup_and_reapply(
        state,
        &child,
        runtime,
        &client,
        &initialize,
        &setup,
        None,
    )
    .await
    {
        if let Err(invalid) =
            super::options::invalidate_replay(state, child.id.as_str()).await
        {
            tracing::warn!(session_id = %child.id, error = %invalid, "failed to mark ACP options replay invalid");
        }
        return Err(error);
    }
    drain_pre_prompt_acp_events(state, child.id.as_str(), runtime, &client, &mut events)
        .await?;

    let terminal_manager =
        AcpTerminalManager::new(PathBuf::from(&cwd), state.services().clone());
    let event_task = tokio::spawn(handle_acp_events(AcpEventContext {
        state: state.clone(),
        child_id: child.id.to_string(),
        external_session_id: acp_session_id.clone(),
        assistant_id: step.assistant_id.clone(),
        text_part_id: step.text_part_id.clone(),
        live_message: step.live_message.clone(),
        cwd: PathBuf::from(&cwd),
        runtime,
        client: client.clone(),
        terminal_manager,
        collector: collector.clone(),
        events,
        cancellation: cancellation.clone(),
    }));

    let prompt_request = client.request(
        "session/prompt",
        json!({
            "sessionId": acp_session_id,
            "prompt": [
                {
                    "type": "text",
                    "text": prompt,
                }
            ],
        }),
        PROMPT_TIMEOUT,
    );
    tokio::pin!(prompt_request);
    let prompt_response = tokio::select! {
        result = &mut prompt_request => match result {
            Ok(response) => response,
            Err(error) => {
                // Flush updates preceding the failure response before recording
                // the Neoism assistant error.
                let _ = tokio::time::timeout(Duration::from_secs(1), client.drain_events()).await;
                event_task.abort();
                settle_acp_run(state, runtime, child.id.as_str(), step, &collector,
                    if cancellation.load(Ordering::SeqCst) { "interrupted" } else { "error" }).await;
                return Err(session_setup_error(runtime, "session/prompt", &error, &initialize));
            }
        },
        _ = wait_for_cancel(cancellation.clone()) => {
            let _ = client.notify("session/cancel", json!({ "sessionId": acp_session_id }));
            if runtime == ExternalRuntime::Antigravity {
                // agy acknowledges cancellation by settling the prompt, not the notification.
                let _ = tokio::time::timeout(Duration::from_secs(2), &mut prompt_request).await;
            }
            let _ = tokio::time::timeout(Duration::from_millis(250), client.drain_events()).await;
            event_task.abort();
            settle_acp_run(state, runtime, child.id.as_str(), step, &collector, "interrupted").await;
            return Err("Session aborted".to_string());
        }
    };

    {
        let mut collector = collector.lock().await;
        collector.usage.merge_prompt_response(&prompt_response);
        collector.usage_seen |=
            prompt_response.get("usage").is_some_and(Value::is_object);
    }
    if !matches!(
        tokio::time::timeout(Duration::from_secs(5), client.drain_events()).await,
        Ok(Ok(()))
    ) {
        event_task.abort();
        settle_acp_run(state, runtime, child.id.as_str(), step, &collector, "error")
            .await;
        return Err(format!(
            "{} ACP final events could not be drained; response may be incomplete",
            runtime.display_name()
        ));
    }
    let outcome = prompt_outcome(runtime, &prompt_response);
    if runtime == ExternalRuntime::Antigravity && outcome.is_ok() {
        // agy can return from session/prompt before an awaited command finishes.
        // Leave the event stream alive, but never hold the session for a daemon.
        let settled = collector.lock().await.antigravity_command_settled.clone();
        let wait = async {
            loop {
                let changed = settled.notified();
                if collector.lock().await.antigravity_active_commands.is_empty() {
                    break;
                }
                changed.await;
            }
        };
        let tail_result = tokio::select! {
            biased;
            _ = wait_for_cancel(cancellation.clone()) => Err(("interrupted", "Session aborted")),
            result = tokio::time::timeout(Duration::from_secs(30), wait) => result
                .map_err(|_| ("error", "Antigravity did not finish its pending command after the turn ended")),
        };
        if let Err((status, message)) = tail_result {
            let _ = client.notify("session/cancel", json!({ "sessionId": acp_session_id }));
            event_task.abort();
            settle_acp_run(state, runtime, child.id.as_str(), step, &collector, status).await;
            return Err(message.into());
        }
        if !matches!(
            tokio::time::timeout(Duration::from_secs(5), client.drain_events()).await,
            Ok(Ok(()))
        ) {
            event_task.abort();
            settle_acp_run(state, runtime, child.id.as_str(), step, &collector, "error").await;
            return Err("Antigravity's final command events could not be drained".into());
        }
    }
    event_task.abort();
    let outcome = match (outcome, collector.lock().await.config_error.as_ref()) {
        (Ok(()), Some(error)) => {
            Err(("error", format!("ACP config_option_update was invalid: {error}")))
        }
        (outcome, _) => outcome,
    };
    let status = match &outcome {
        Ok(()) => "completed",
        Err((status, _)) => *status,
    };
    settle_acp_run(
        state,
        runtime,
        child.id.as_str(),
        step,
        &collector,
        status,
    )
    .await;
    outcome.map_err(|(_, error)| error)?;
    update_external_session_metadata(
        state,
        child.id.as_str(),
        runtime,
        &acp_session_id,
        "completed",
    )
    .await
    .map_err(|error| error.to_string())?;

    let confirmed_model = state
        .inner
        .store
        .get_session(child.id.as_str())
        .await
        .map_err(|error| error.to_string())?
        .and_then(|session| {
            session.extra["externalAgent"]["configOptions"]
                .as_array()
                .and_then(|options| {
                    options
                        .iter()
                        .find(|option| {
                            option["category"] == "model" && option["type"] == "select"
                        })
                        .and_then(|option| option["currentValue"].as_str())
                        .map(str::to_owned)
                })
        })
        .unwrap_or_default();
    let collector = collector.lock().await;
    let text = collector.text.clone();
    let usage = collector.usage.clone();
    Ok(ExternalRunResult {
        provider_response: ProviderGenerationResponse {
            provider_id: model.provider_id.clone(),
            model_id: confirmed_model,
            text,
            finish: Some("end_turn".into()),
            total_tokens: usage.total_tokens,
            input_tokens: usage.input_tokens,
            output_tokens: usage.output_tokens,
            reasoning_tokens: usage.reasoning_tokens,
            cache_read_tokens: usage.cache_read_tokens,
            cache_write_tokens: usage.cache_write_tokens,
        },
    })
}

async fn drain_pre_prompt_acp_events(
    state: &AppState,
    child_id: &str,
    runtime: ExternalRuntime,
    client: &AcpClient,
    events: &mut tokio::sync::mpsc::UnboundedReceiver<AcpEvent>,
) -> Result<(), String> {
    let quiet_for = Duration::from_millis(25);
    let deadline = tokio::time::Instant::now() + Duration::from_millis(250);
    loop {
        let event = tokio::select! {
            event = events.recv() => event,
            _ = tokio::time::sleep(quiet_for) => break,
        };
        let Some(event) = event else {
            break;
        };
        handle_pre_prompt_acp_event(state, child_id, runtime, client, event).await?;
        if tokio::time::Instant::now() >= deadline {
            while let Ok(event) = events.try_recv() {
                handle_pre_prompt_acp_event(state, child_id, runtime, client, event)
                    .await?;
            }
            break;
        }
    }
    Ok(())
}

async fn handle_pre_prompt_acp_event(
    state: &AppState,
    child_id: &str,
    runtime: ExternalRuntime,
    client: &AcpClient,
    event: AcpEvent,
) -> Result<(), String> {
    match event {
        AcpEvent::Barrier(tx) => {
            let _ = tx.send(());
        }
        AcpEvent::Started { .. } => {}
        AcpEvent::SessionUpdate {
            server_id,
            session_id: from,
            update,
            ..
        } => {
            let current = state
                .inner
                .store
                .get_session(child_id)
                .await
                .map_err(|error| error.to_string())?
                .and_then(|info| external_session_id(&info, runtime));
            if current.as_deref() != Some(from.as_str()) {
                return Ok(());
            }
            if update["sessionUpdate"] == "available_commands_update" {
                super::options::apply_commands(state, child_id, &from, &update)
                    .await
                    .map_err(|error| error.to_string())?;
            }
            if update["sessionUpdate"] == "config_option_update" {
                super::options::apply_notification(state, child_id, &update)
                    .await
                    .map_err(|error| error.to_string())?;
            }
            tracing::debug!(
                target: "neoism_agent::external",
                provider = runtime.provider_id(),
                server_id,
                kind = update["sessionUpdate"].as_str().unwrap_or("unknown"),
                "processed external ACP pre-prompt update"
            );
        }
        AcpEvent::Request {
            server_id,
            id,
            method,
            ..
        } => {
            tracing::warn!(
                target: "neoism_agent::external",
                provider = runtime.provider_id(),
                server_id,
                method = %method,
                "external ACP server sent client request before prompt"
            );
            let _ = client.respond(
                id,
                Err(AcpRpcError {
                    code: -32000,
                    message: format!(
                        "ACP client request `{method}` arrived before prompt"
                    ),
                }),
            );
        }
        AcpEvent::Stderr { server_id, line } => {
            tracing::debug!(
                target: "neoism_agent::external",
                provider = runtime.provider_id(),
                server_id,
                stderr = %line,
                "external ACP pre-prompt stderr"
            );
        }
        AcpEvent::Exited { server_id, status } => {
            tracing::warn!(
                target: "neoism_agent::external",
                provider = runtime.provider_id(),
                server_id,
                status,
                "external ACP process exited before prompt"
            );
        }
        AcpEvent::Error { server_id, message } => {
            tracing::warn!(
                target: "neoism_agent::external",
                provider = runtime.provider_id(),
                server_id,
                message = %message,
                "external ACP pre-prompt error"
            );
        }
    }
    Ok(())
}

#[cfg(test)]
mod negotiation_tests {
    use super::*;

    #[test]
    fn resume_requires_explicitly_advertised_capability() {
        let runtime = ExternalRuntime::Codex;
        for caps in [
            json!({}),
            json!({"loadSession": false}),
            json!({"loadSession": null}),
        ] {
            assert!(session_setup_method(
                &json!({"agentCapabilities": caps}),
                Some("old"),
                runtime
            )
            .unwrap_err()
            .contains("cannot continue persisted chat"));
        }
        assert_eq!(
            session_setup_method(&json!({"agentCapabilities": {}}), None, runtime)
                .unwrap(),
            "session/new"
        );
        assert_eq!(
            session_setup_method(
                &json!({"agentCapabilities": {"loadSession": true}}),
                Some("old"),
                runtime
            )
            .unwrap(),
            "session/load"
        );
        assert_eq!(
            session_setup_method(
                &json!({"agentCapabilities": {
                    "sessionCapabilities": {"resume": {}}
                }}),
                Some("old"),
                runtime
            )
            .unwrap(),
            "session/resume"
        );
        assert!(session_setup_method(
            &json!({"agentCapabilities": {
                "sessionCapabilities": {"resume": null}
            }}),
            Some("old"),
            runtime
        )
        .is_err());
    }

    #[test]
    fn only_explicit_mcp_rejection_falls_back_without_mcp() {
        let runtime = ExternalRuntime::Kiro;
        let error = |code: i64, message: &str| AcpRpcError { code, message: message.into() };
        assert!(retry_without_mcp(runtime, &error(-32602, "unsupported mcpServers entry")));
        assert!(retry_without_mcp(runtime, &error(-32602, "MCP server transport not supported")));
        for unrelated in [
            error(-32603, "Internal error: mcp server crashed"),
            error(-32000, "session/new failed after creating session"),
            error(-32602, "Invalid params: cwd must be absolute"),
            error(-32000, "ACP session/new timed out"),
            error(-32000, "ACP session/new response channel closed"),
            error(-32000, "auth_required"),
            error(-32000, "Unauthorized"),
            error(-32602, "auth_required: mcp login"),
            error(-32601, "Method not found: mcp"),
        ] {
            assert!(!retry_without_mcp(runtime, &unrelated), "{}", unrelated.message);
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn internal_setup_error_with_mcp_is_reported_without_retry() {
        let init = json!({"jsonrpc":"2.0","id":1,"result":{
            "protocolVersion":1,"agentCapabilities":{}
        }})
        .to_string();
        let failed = r#"{"jsonrpc":"2.0","id":2,"error":{"code":-32603,"message":"internal failure"}}"#;
        // A retry would be answered by exit 3, surfacing a different error.
        let script = format!(
            "read line; printf '%s\\n' '{init}'; read line; printf '%s\\n' '{failed}'; read line; exit 3"
        );
        let (client, _events) = AcpClient::spawn(
            AcpServerConfig::new("mock", "Mock", "/bin/sh", std::env::temp_dir())
                .args(["-c", &script]),
        )
        .unwrap();
        let cancel = Arc::new(AtomicBool::new(false));
        let init = initialize_acp_client(&client, ExternalRuntime::Cursor, cancel.clone())
            .await
            .unwrap();
        let error = setup_acp_session_with_mcp(
            &client,
            &init,
            "/tmp",
            None,
            ExternalRuntime::Cursor,
            cancel,
            vec![json!({"name":"neoism","command":"node","args":[],"env":[]})],
        )
        .await
        .unwrap_err();
        assert!(error.contains("code -32603") && error.contains("internal failure"), "{error}");
    }

    #[test]
    fn auth_required_reports_advertised_methods_without_automatic_login() {
        let init = json!({"authMethods": [
            {"id":"oauth", "name":"OAuth"},
            {"id":"interactive", "type":"terminal", "args":["login"]}
        ]});
        let denied = AcpRpcError {
            code: -32000,
            message: "auth_required".into(),
        };
        let message =
            session_setup_error(ExternalRuntime::Claude, "session/new", &denied, &init);
        assert!(message.contains("authentication required"));
        assert!(message.contains("oauth (agent)"));
        assert!(message.contains("interactive (terminal)"));
        assert!(!session_setup_error(
            ExternalRuntime::Claude,
            "session/load",
            &AcpRpcError {
                code: -32000,
                message: "Unknown session".into(),
            },
            &init
        )
        .contains("authentication required"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn mock_adapter_auth_denial_and_resume_failure_do_not_create_new_session() {
        for (existing, response, expected) in [
            (
                None,
                r#"{"jsonrpc":"2.0","id":2,"error":{"code":-32000,"message":"auth_required"}}"#,
                "authentication required",
            ),
            (
                Some("persisted"),
                r#"{"jsonrpc":"2.0","id":2,"error":{"code":-32004,"message":"Unknown session"}}"#,
                "session/load failed",
            ),
            (
                Some("persisted"),
                r#"{"jsonrpc":"2.0","id":2,"result":{"sessionId":"different"}}"#,
                "returned a different session ID",
            ),
        ] {
            let init_reply = json!({"jsonrpc":"2.0","id":1,"result":{
                "protocolVersion":1,"agentCapabilities":{"loadSession":true},
                "authMethods":[{"id":"oauth"}]
            }})
            .to_string();
            let script = format!("read line; printf '%s\\n' '{init_reply}'; read line; printf '%s\\n' '{response}'; read line");
            let config =
                AcpServerConfig::new("mock", "Mock", "/bin/sh", std::env::temp_dir())
                    .args(["-c", &script]);
            let (client, _events) = AcpClient::spawn(config).unwrap();
            let cancel = Arc::new(AtomicBool::new(false));
            let init =
                initialize_acp_client(&client, ExternalRuntime::Codex, cancel.clone())
                    .await
                    .unwrap();
            let result = setup_acp_session(
                &client,
                &init,
                "/tmp",
                existing.map(str::to_owned),
                ExternalRuntime::Codex,
                cancel,
            )
            .await;
            let error = result.unwrap_err();
            assert!(error.contains(expected), "{error}");
            // The setup returns immediately on failure, without a fallback new session.
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn cancellation_interrupts_unresponsive_session_load() {
        let init = json!({"jsonrpc":"2.0","id":1,"result":{
            "protocolVersion":1,"agentCapabilities":{"loadSession":true}
        }})
        .to_string();
        let script = format!("read line; printf '%s\\n' '{init}'; read line; sleep 30");
        let (client, _events) = AcpClient::spawn(
            AcpServerConfig::new("mock", "Mock", "/bin/sh", std::env::temp_dir())
                .args(["-c", &script]),
        )
        .unwrap();
        let cancelled = Arc::new(AtomicBool::new(false));
        let init =
            initialize_acp_client(&client, ExternalRuntime::OpenCode, cancelled.clone())
                .await
                .unwrap();
        let flag = cancelled.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(30)).await;
            flag.store(true, Ordering::SeqCst);
        });
        let result = tokio::time::timeout(
            Duration::from_secs(2),
            setup_acp_session(
                &client,
                &init,
                "/tmp",
                Some("persisted".into()),
                ExternalRuntime::OpenCode,
                cancelled,
            ),
        )
        .await
        .unwrap();
        assert_eq!(result.unwrap_err(), "Session aborted");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn cancellation_interrupts_unresponsive_initialize() {
        let config =
            AcpServerConfig::new("test", "Test", "/bin/sh", std::env::temp_dir())
                .args(["-c", "read line; sleep 30"]);
        let (client, _events) = AcpClient::spawn(config).unwrap();
        let cancelled = Arc::new(AtomicBool::new(false));
        let flag = cancelled.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(30)).await;
            flag.store(true, Ordering::SeqCst);
        });
        let result = tokio::time::timeout(
            Duration::from_secs(2),
            initialize_acp_client(&client, ExternalRuntime::OpenCode, cancelled),
        )
        .await
        .unwrap();
        assert_eq!(result.unwrap_err(), "Session aborted");
    }
}
