//! Explicit chat capability list. Never calls the general WS agent dispatcher.

use super::{events, handlers::*, http::{http_get_json, split_model_ref}, AgentInner, AgentReplySender, AgentSession};
use neoism_protocol::agent::{
    AgentClientMessage as Request, AgentServerMessage as Reply, Attachment,
    MOBILE_PHOTO_MAX_BYTES, MOBILE_PHOTO_MAX_COUNT, mobile_photo_filename, mobile_photo_mime,
};
use serde_json::{json, Value};
use std::time::Duration;
use tokio::task::JoinSet;

const DENIED: &str = "Not allowed on mobile chat";
const BUSY: &str = "Mobile chat is busy; retry shortly";

pub(crate) fn local_endpoint(input: &str) -> bool {
    url::Url::parse(input).is_ok_and(|url| {
        matches!(url.scheme(), "http" | "https")
            && match url.host() {
                Some(url::Host::Ipv4(ip)) => ip == std::net::Ipv4Addr::LOCALHOST,
                Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
                _ => false,
            }
            && url.username().is_empty() && url.password().is_none() && url.path() == "/"
            && url.query().is_none() && url.fragment().is_none()
    })
}

// These identifiers go into URL path segments in the shared chat handlers.
fn safe_segment(id: &str) -> bool {
    !id.is_empty() && id.len() <= 128 && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn safe_prompt(text: &str) -> bool {
    let text = text.trim_start();
    !text.is_empty() && !text.starts_with(['/', '!'])
}

fn validate_prompt(session: &str, id: &str, text: &str, attachments: &[Attachment]) -> Result<(), &'static str> {
    if !safe_segment(session) || !safe_segment(id)
        || !(safe_prompt(text) || (!attachments.is_empty() && text.trim().is_empty())) {
        return Err(DENIED);
    }
    validate_photos(attachments)
}

enum PromptFailure {
    Terminal(&'static str),
    Retry(&'static str),
}

fn receipt(session_id: String, message_id: String, result: Result<(), PromptFailure>) -> Reply {
    Reply::MobilePromptReceipt {
        session_id, message_id,
        accepted: result.is_ok(),
        retryable: matches!(result, Err(PromptFailure::Retry(_))),
        error: result.err().map(|failure| match failure {
            PromptFailure::Terminal(reason) | PromptFailure::Retry(reason) => reason.into(),
        }),
    }
}

async fn post_mobile_prompt(inner: &AgentInner, session: &str, id: &str, body: Value) -> Result<(), PromptFailure> {
    use PromptFailure::{Retry, Terminal};
    let path = format!("/v2/sessions/{session}/mobile-prompt");
    let response = super::http::post_json_response(inner, &path, &body).await
        .map_err(|_| Retry("Could not reach the host agent"))?;
    match response.status().as_u16() {
        200..=299 => {
            let ack = response.json::<Value>().await.ok();
            if ack.as_ref().and_then(|v| v["acceptedMessageId"].as_str()) == Some(id) {
                Ok(())
            } else {
                Err(Retry("Host did not confirm this message"))
            }
        }
        404 | 405 | 501 => Err(Terminal("Chat not found or host agent needs an update for reliable mobile prompts")),
        408 | 425 | 429 | 500..=599 => Err(Retry("Host temporarily unavailable")),
        _ => Err(Terminal("Host rejected this message")),
    }
}

pub(super) async fn known_project(inner: &AgentInner, directory: &str) -> bool {
    http_get_json(inner, "/v2/session-projects").await.ok().is_some_and(|value| {
        value["items"].as_array().is_some_and(|items| items.iter().any(|item| item["directory"].as_str() == Some(directory)))
    })
}

fn validate_photos(attachments: &[Attachment]) -> Result<(), &'static str> {
    if attachments.len() > MOBILE_PHOTO_MAX_COUNT
        || attachments.iter().map(|a| a.bytes.len()).sum::<usize>() > MOBILE_PHOTO_MAX_BYTES
    {
        return Err("Mobile prompts allow up to four photos and 4 MiB total");
    }
    for attachment in attachments {
        if !mobile_photo_mime(&attachment.kind)
            || attachment.path.as_deref().is_some_and(|name| !mobile_photo_filename(name))
        {
            return Err("Mobile attachments must be inline photos with no file paths or URLs");
        }
        // Match the declared MIME to the actual format and read the image header
        // without decoding or allocating a pixel buffer in the socket task.
        let valid_image = image_rs::guess_format(&attachment.bytes).is_ok_and(|format| {
            format.to_mime_type() == attachment.kind
                && image_rs::ImageReader::with_format(std::io::Cursor::new(&attachment.bytes), format)
                    .into_dimensions().is_ok_and(|(width, height)| width > 0 && height > 0)
        });
        if !valid_image { return Err("Mobile attachment data does not match its image type"); }
    }
    Ok(())
}

pub(crate) struct MobileAgent {
    agent: AgentSession,
    personal_grant: Option<String>,
    jobs: JoinSet<()>,
    prompts: JoinSet<(u64, Reply)>,
    label: String,
}

impl MobileAgent {
    pub(crate) fn new(endpoint: String, label: String, tx: AgentReplySender) -> Self {
        let agent = AgentSession::with_endpoint(None, String::new(), tx, endpoint);
        *agent.inner.host.authority.lock() = super::AgentAuthority::MobileChat;
        Self { agent, jobs: JoinSet::new(), prompts: JoinSet::new(), label, personal_grant: None }
    }

    pub(crate) fn allow_personal_handoff(&mut self, grant: String) {
        self.personal_grant = Some(grant);
    }

    fn busy(&self) -> bool { self.jobs.len() + self.prompts.len() >= 16 }

    pub(crate) fn has_jobs(&self) -> bool { !self.jobs.is_empty() || !self.prompts.is_empty() }

    pub(crate) async fn reap(&mut self) -> Option<(u64, Reply)> {
        tokio::select! {
            _ = self.jobs.join_next(), if !self.jobs.is_empty() => None,
            reply = self.prompts.join_next(), if !self.prompts.is_empty() => reply?.ok(),
            else => None,
        }
    }

    // Keep correlated completions separate from unsolicited agent events (request_id 0).
    pub(crate) fn mobile_prompt(&mut self, request_id: u64, message: Request) -> Option<Reply> {
        use PromptFailure::{Retry, Terminal};
        let Request::SubmitPrompt { session_id, message_id, text, sender, attachments, delivery, model, connection_id, thinking, .. } = message else {
            return Some(Reply::Error { message: DENIED.into() });
        };
        let inner = self.agent.inner.clone();
        if !local_endpoint(&inner.agent_server) {
            return Some(receipt(session_id, message_id, Err(Terminal(DENIED))));
        }
        if let Err(reason) = validate_prompt(&session_id, &message_id, &text, &attachments) {
            return Some(receipt(session_id, message_id, Err(Terminal(reason))));
        }
        if self.busy() { return Some(receipt(session_id, message_id, Err(Retry(BUSY)))); }
        let author = self.label.clone();
        self.prompts.spawn(async move {
            let result = tokio::time::timeout(Duration::from_secs(30), async {
                let choice = validate_selection(&inner, model, connection_id, thinking, Some(&session_id), false).await?;
                let body = prompt_body(&message_id, text, Some(author), sender, attachments, None, choice.model, choice.connection_id, choice.thinking, delivery);
                post_mobile_prompt(&inner, &session_id, &message_id, body).await
            }).await.unwrap_or(Err(Retry("Mobile prompt timed out")));
            (request_id, receipt(session_id, message_id, result))
        });
        None
    }

    pub(crate) fn admit(&mut self, message: Request) -> Result<(), &'static str> {
        let inner = self.agent.inner.clone();
        match message {
            Request::ResumeStream { session_id } if self.personal_grant.is_some() && safe_segment(&session_id) => {
                let handles = inner.stream_handles.lock();
                if handles.len() >= 17 && !handles.contains_key(&session_id) { return Err(BUSY); }
                drop(handles);
                events::start_event_stream(&inner, &session_id);
                return Ok(());
            }
            Request::StopStream { session_id } if safe_segment(&session_id) => {
                events::stop_event_stream(&inner, &session_id);
                return Ok(());
            }
            Request::Ping => {
                let _ = inner.tx.send(Reply::Pong);
                return Ok(());
            }
            _ => (),
        }
        if let Request::NeoHandoff { request_id, session_id, op, source } = message {
            if let Some(grant) = self.personal_grant.clone().filter(|_| !self.busy() && local_endpoint(&inner.agent_server)) {
                self.jobs.spawn(super::shared_neo::handoff(inner, request_id, session_id, op, source, grant));
            } else {
                let _ = inner.tx.send(super::shared_neo::pending(request_id));
            }
            return Ok(());
        }
        if let Request::ResolveNeo { request_id, expected } = message {
            if self.busy() || !local_endpoint(&inner.agent_server) {
                let _ = inner.tx.send(super::shared_neo::pending(request_id));
            } else {
                self.jobs.spawn(super::shared_neo::resolve(inner, request_id, expected));
            }
            return Ok(());
        }
        if let Request::OpenNeo { request_id } = message {
            if self.busy() || !local_endpoint(&inner.agent_server) {
                let _ = inner.tx.send(Reply::NeoOpened { request_id, session_id: None });
                return Ok(());
            }
            self.jobs.spawn(async move {
                let session_id = tokio::time::timeout(Duration::from_secs(30),
                    super::http::post_no_body(&inner, "/v2/neo/session")).await.ok().and_then(Result::ok)
                    .filter(|s| s["sessionRole"] == "neo" && s["sessionScope"] == "root" && s["agent"] == "neo")
                    .and_then(|s| s["id"].as_str().filter(|id| safe_segment(id)).map(str::to_owned));
                let _ = inner.tx.send(Reply::NeoOpened { request_id, session_id });
            });
            return Ok(());
        }
        if self.busy() { return Err(BUSY); }
        if let Request::McpOauthCallback { name, code, state } = message {
            self.jobs.spawn(handle_mcp_callback(inner, name, code, state));
            return Ok(());
        }
        // Keep OAuth redirects host-controlled. A paired client may select an
        // existing project, but cannot point the config loader at arbitrary paths.
        let mcp = match &message {
            Request::ShowMcp { directory } => Some((None, directory)),
            Request::McpConnect { name, directory, redirect_uri: None }
            | Request::McpOauthAuthorize { name, directory, redirect_uri: None }
            | Request::McpDisconnect { name, directory }
            | Request::McpSetEnabled { name, directory, .. }
            | Request::McpRemoveAuth { name, directory } => Some((Some(name.clone()), directory)),
            _ => None,
        };
        if let Some((name, directory)) = mcp {
            let directory = directory.clone().filter(|d| !d.is_empty() && d != "/");
            self.jobs.spawn(async move {
                let tx = inner.tx.clone();
                let result = tokio::time::timeout(Duration::from_secs(30), async {
                    if name.as_deref().is_some_and(|n| n.is_empty() || n.len() > 256 || matches!(n, "." | "..") || n.contains(['/', '\\'])) {
                        return Err("Invalid MCP server name");
                    }
                    if let Some(dir) = &directory {
                        if !known_project(&inner, dir).await { return Err("Choose an existing chat project"); }
                    }
                    match message {
                        Request::ShowMcp { .. } => handle_list_mcp(inner, directory).await,
                        Request::McpConnect { name, .. } => handle_mcp_simple_action(inner, name, directory, "connect", None).await,
                        Request::McpDisconnect { name, .. } => handle_mcp_simple_action(inner, name, directory, "disconnect", None).await,
                        Request::McpOauthAuthorize { name, .. } => handle_mcp_oauth_authorize(inner, name, directory, None).await,
                        Request::McpSetEnabled { name, enabled, .. } => handle_mcp_set_enabled(inner, name, enabled, directory).await,
                        Request::McpRemoveAuth { name, .. } => handle_mcp_remove_auth(inner, name, directory).await,
                        _ => unreachable!("checked MCP capability"),
                    }
                    Ok(())
                }).await.unwrap_or(Err("MCP request timed out"));
                if let Err(error) = result {
                    let _ = tx.send(Reply::McpFailed { name, error: error.into() });
                }
            });
            return Ok(());
        }
        let author = self.label.clone();
        // Reject unknown capabilities before spawning anything.
        match &message {
            Request::GetComputeCapabilities { directory, .. }
                if self.personal_grant.is_some() && directory.len() <= 4096 => (),
            Request::ProjectSync { directory, git_repo_key, enabled: None }
                if directory.len() <= 4096 && git_repo_key.len() <= 80 => (),
            Request::ListSessionProjects { .. } | Request::ListProjectSessions { .. }
            | Request::ListThreads { .. } | Request::SearchThreads { .. }
            | Request::ListProviders | Request::ListModelCatalog { .. } | Request::GetConfigDefaults { .. }
            | Request::ConnectListProviders { .. } => (),
            Request::ConnectListConnections { provider_id } if safe_segment(provider_id) => (),
            Request::GetNeoTaskActivity { session_id }
            | Request::GetHistory { session_id, .. } | Request::SwitchThread { session_id }
            | Request::ResumeStream { session_id }
            | Request::SetPinned { session_id, .. }
            | Request::CancelInflight { session_id }
                if safe_segment(session_id) => (),
            Request::GetChatImage { session_id, source, .. }
                if safe_segment(session_id) && source.len() <= 4096 => (),
            Request::CreateThread { directory, .. }
                if directory.as_deref().is_none_or(|path| std::path::Path::new(path).is_absolute()) => (),
            Request::SubmitPrompt { session_id, message_id, text, attachments, .. } =>
                validate_prompt(session_id, message_id, text, attachments)?,
            _ => return Err(DENIED),
        }
        match &message {
            Request::ListSessionProjects { .. } => events::start_catalog_event_stream(&inner, None),
            Request::ListThreads { directory, cursor: None, .. } => {
                events::start_catalog_event_stream(&inner, directory.as_deref().filter(|d| !d.is_empty()));
            }
            Request::SwitchThread { session_id } => {
                let handles = inner.stream_handles.lock();
                if handles.len() >= 17 && !handles.contains_key(session_id) { return Err(BUSY); }
                drop(handles);
                if self.personal_grant.is_some() { events::start_event_stream(&inner, session_id); }
            }
            _ => (),
        }
        let personal = self.personal_grant.is_some();
        self.jobs.spawn(async move {
            let tx = inner.tx.clone();
            if tokio::time::timeout(Duration::from_secs(30), async move {
                if !personal {
                    if let Request::GetHistory { session_id, .. } | Request::SwitchThread { session_id } | Request::ResumeStream { session_id } = &message {
                        let info = super::http::http_get_json(&inner, &format!("/v2/sessions/{session_id}")).await;
                        if !info.is_ok_and(|s| s["id"] == *session_id && s["sessionRole"] != "neo") {
                            let _ = inner.tx.send(Reply::Error { message: DENIED.into() });
                            return;
                        }
                        if !matches!(message, Request::GetHistory { .. }) {
                            let handles = inner.stream_handles.lock();
                            if handles.len() >= 17 && !handles.contains_key(session_id) { return; }
                            drop(handles);
                            events::start_event_stream(&inner, session_id);
                            if matches!(message, Request::ResumeStream { .. }) { return; }
                        }
                    }
                }
                match message {
                    Request::GetComputeCapabilities { request_id, directory } =>
                        handle_compute_capabilities(inner, request_id, directory).await,
                    Request::ProjectSync { directory, git_repo_key, enabled: None } => {
                        // The coordinator only reports exact catalog observations.
                        let reply = crate::project_sync::request(directory, git_repo_key, None).await;
                        let _ = inner.tx.send(reply);
                    }
                    Request::GetNeoTaskActivity { session_id } => handle_neo_task_activity(inner, session_id).await,
                    Request::GetChatImage { session_id, source, accept_base64, preview_first } =>
                        super::chat_image::handle(inner, session_id, source, accept_base64, preview_first).await,
                    Request::ListSessionProjects { catalog_identity, generation } =>
                        handle_session_projects(inner, catalog_identity, generation).await,
                    Request::ListProjectSessions { catalog_identity, directory, cursor, generation } =>
                        handle_project_sessions(inner, catalog_identity, directory, cursor, generation).await,
                    Request::ListThreads { directory, limit, cursor } =>
                        fetch_thread_page(inner, directory, limit, cursor).await,
                    Request::SearchThreads { query, generation, directory } =>
                        handle_search_threads(inner, query, generation, directory).await,
                    Request::GetHistory { session_id, cursor, limit } =>
                        handle_get_history(inner, session_id, cursor, limit).await,
                    Request::SwitchThread { session_id } => handle_switch_thread(inner, session_id, None).await,
                    Request::SetPinned { session_id, pinned } => handle_set_pinned(inner, session_id, pinned).await,
                    Request::CancelInflight { session_id } => {
                        // Stop the active reply, not the event subscription or queued prompts.
                        cancel_inflight(&inner, &session_id);
                        if super::http::post_no_body(&inner, &format!("/v2/sessions/{session_id}/abort")).await.is_err() {
                            let _ = inner.tx.send(Reply::Error { message: "Could not stop the response".into() });
                        }
                    }
                    Request::SubmitPrompt { session_id, message_id, text, sender, attachments, delivery, model, connection_id, thinking, .. } => {
                        // Agent has no MobilePrompt receipt. Reserve time for a correlated
                        // failure before the outer deadline; never replay a possible write.
                        let check = validate_selection(&inner, model, connection_id, thinking, Some(&session_id), true);
                        let choice = match tokio::time::timeout(Duration::from_secs(25), check).await {
                            Ok(Ok(choice)) => choice,
                            failure => {
                                let reason = match failure {
                                    Ok(Err(PromptFailure::Terminal(reason) | PromptFailure::Retry(reason))) => reason,
                                    _ => SETTINGS_ERROR,
                                };
                                let _ = inner.tx.send(Reply::SessionEvent {
                                    session_id, kind: "prompt.rejected".into(),
                                    properties: json!({"messageId": message_id, "message": reason}),
                                });
                                let _ = inner.tx.send(Reply::Error { message: reason.into() });
                                return;
                            }
                        };
                        handle_submit_prompt(inner, session_id, message_id, text, Some(author), sender, attachments, None, choice.model, choice.connection_id, choice.thinking, delivery).await;
                    }
                    Request::CreateThread { title, directory, model, connection_id, thinking, .. } => {
                        // Only the default is resolved by the host; explicit paths must be known projects.
                        let directory = match directory {
                            None => dirs::home_dir().filter(|path| path.is_absolute() && path.parent().is_some()).and_then(|path| path.into_os_string().into_string().ok()),
                            Some(directory) => known_project(&inner, &directory).await.then_some(directory),
                        };
                        if let Some(directory) = directory {
                            if let Some(choice) = validated_selection(&inner, model, connection_id, thinking, None).await {
                                handle_create_thread(inner, title, Some(directory), None, choice.model, choice.connection_id, choice.thinking, None, false).await;
                            }
                        } else {
                            let _ = inner.tx.send(Reply::Error { message: "Choose an existing chat project".into() });
                        }
                    }
                    Request::ListProviders => handle_list_providers(inner).await,
                    Request::ListModelCatalog { request_id, .. } => handle_model_catalog(inner, Some(request_id), None).await,
                    // Use the host-wide default; do not resolve a client-supplied config directory.
                    Request::GetConfigDefaults { .. } => handle_get_config_defaults(inner, None).await,
                    Request::ConnectListConnections { provider_id } => handle_connect_list_connections(inner, provider_id).await,
                    Request::ConnectListProviders { request_id, .. } => {
                        let reply = match http_get_json(&inner, "/v2/providers").await {
                            Ok(value) => Reply::ConnectProviderCatalog { providers: provider_status(&value), auth: json!({}), request_id },
                            Err(_) => match request_id {
                                Some(request_id) => Reply::ConnectProviderCatalogFailed { request_id, error: "Provider status unavailable".into() },
                                None => Reply::Error { message: "Provider status unavailable".into() },
                            },
                        };
                        let _ = inner.tx.send(reply);
                    }
                    _ => unreachable!("checked mobile capability"),
                }
            }).await.is_err() {
                let _ = tx.send(Reply::Error { message: "Agent request timed out".into() });
            }
        });
        Ok(())
    }
}

#[derive(Default)]
struct Selection {
    model: Option<String>,
    connection_id: Option<String>,
    thinking: Option<String>,
}

const MODEL_ERROR: &str = "Model, reasoning level, or connection is not available on this host";
const SETTINGS_ERROR: &str = "Could not check host model settings";

async fn validated_selection(inner: &AgentInner, model: Option<String>, connection_id: Option<String>, thinking: Option<String>, session_id: Option<&str>) -> Option<Selection> {
    let selection = validate_selection(inner, model, connection_id, thinking, session_id, false).await.ok();
    if selection.is_none() {
        let _ = inner.tx.send(Reply::Error { message: MODEL_ERROR.into() });
    }
    selection
}

async fn selection_read(inner: &AgentInner, path: &str, refresh: &mut bool) -> Result<Value, PromptFailure> {
    // One extra read across the whole validation, after HTTP's quiet retries.
    // Keep any already resolved session model pinned during account lookup.
    match http_get_json(inner, path).await {
        Ok(value) => Ok(value),
        Err(_) if std::mem::take(refresh) => {
            tokio::time::sleep(Duration::from_millis(200)).await;
            http_get_json(inner, path).await.map_err(|_| PromptFailure::Retry(SETTINGS_ERROR))
        }
        Err(_) => Err(PromptFailure::Retry(SETTINGS_ERROR)),
    }
}

async fn validate_selection(inner: &AgentInner, model: Option<String>, connection_id: Option<String>, thinking: Option<String>, session_id: Option<&str>, mut refresh: bool) -> Result<Selection, PromptFailure> {
    const INVALID: PromptFailure = PromptFailure::Terminal(MODEL_ERROR);
    let mut model = model.filter(|m| !m.is_empty());
    let connection_id = connection_id.filter(|id| !id.is_empty());
    let thinking = thinking.filter(|t| !t.is_empty());
    if model.is_none() && connection_id.is_none() && thinking.is_none() {
        return Ok(Selection::default());
    }
    if model.is_none() {
        // The caller can override reasoning/account for an existing session
        // without restating its model. New chats must name one explicitly.
        let session = selection_read(inner, &format!("/v2/sessions/{}", session_id.ok_or(INVALID)?), &mut refresh).await?;
        let current = &session["model"];
        model = Some(format!("{}/{}", current["providerId"].as_str().ok_or(INVALID)?, current["id"].as_str().or_else(|| current["modelId"].as_str()).ok_or(INVALID)?));
    }
    let (provider, id) = split_model_ref(model.as_deref().ok_or(INVALID)?).ok_or(INVALID)?;
    if !safe_segment(&provider) || id.len() > 256 || id.chars().any(char::is_control) {
        return Err(INVALID);
    }
    let catalog = selection_read(inner, "/v2/providers/configured", &mut refresh).await?;
    let models = catalog["providers"].as_array().ok_or(INVALID)?.iter()
        .find(|p| p["id"].as_str() == Some(provider.as_str())).ok_or(INVALID)?["models"].as_object().ok_or(INVALID)?;
    let model_info = models.iter().find_map(|(key, entry)| (entry["id"].as_str().unwrap_or(key) == id).then_some(entry)).ok_or(INVALID)?;
    if thinking.as_deref().is_some_and(|value| !supports_reasoning(model_info, value)) {
        return Err(INVALID);
    }
    if let Some(connection_id) = connection_id.as_deref() {
        if !safe_segment(connection_id) { return Err(INVALID); }
        let accounts = selection_read(inner, &format!("/v2/providers/{provider}/connections"), &mut refresh).await?;
        if !accounts.as_array().ok_or(INVALID)?.iter().any(|account| account["providerId"].as_str() == Some(provider.as_str())
            && account["connectionId"].as_str() == Some(connection_id)) { return Err(INVALID); }
    }
    Ok(Selection { model, connection_id, thinking })
}

fn supports_reasoning(model: &Value, value: &str) -> bool {
    if !safe_segment(value) { return false; }
    if let Some(variants) = model["variants"].as_object().filter(|variants| !variants.is_empty()) {
        return variants.contains_key(value);
    }
    // Some catalog sources publish capability without named levels. Accept
    // only Rune's standard levels there; the provider still resolves them.
    model["reasoning"].as_bool().or_else(|| model["capabilities"]["reasoning"].as_bool()) == Some(true)
        && matches!(value, "minimal" | "low" | "medium" | "high" | "xhigh" | "max")
}

impl Drop for MobileAgent {
    fn drop(&mut self) {
        self.jobs.abort_all();
        for (_, handle) in self.agent.inner.stream_handles.lock().drain() { handle.abort(); }
    }
}

fn provider_status(value: &Value) -> Value {
    let all: Vec<_> = value["all"].as_array().into_iter().flatten().filter_map(|p| {
        Some(json!({ "id": p["id"].as_str()?, "name": p["name"].as_str()? }))
    }).collect();
    let connected: Vec<_> = value["connected"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
    json!({"all": all, "connected": connected, "default": {}})
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{routing::{get, post}, Json, Router};
    use tokio::{net::TcpListener, sync::mpsc, time::timeout};

    mod sender_tests;

    #[tokio::test]
    async fn desktop_selection_recovery_never_replays_a_post() {
        use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
        let reads = std::sync::Arc::new(AtomicUsize::new(0));
        let counter = reads.clone();
        let (posts, mut recorded) = mpsc::unbounded_channel();
        let app = Router::new()
            .route("/v2/health", get(|| async { Json(json!({"healthy":true,"version":"test","providerCredentialStore":"test"})) }))
            .route("/v2/providers/configured", get(move || {
                let n = counter.fetch_add(1, SeqCst);
                async move {
                    if matches!(n, 0 | 2 | 3) { return Err(axum::http::StatusCode::INTERNAL_SERVER_ERROR); }
                    Ok(Json(json!({"providers":[{"id":"fixture","models":{"current":{"variants":{"high":{}}}}}]})))
                }
            }))
            .route("/v2/sessions/personal/prompt", post(move |Json(body): Json<Value>| async move {
                let failed = body["messageId"] == "uncertain";
                posts.send(body).unwrap();
                if failed { Err(axum::http::StatusCode::SERVICE_UNAVAILABLE) } else { Ok(Json(json!({}))) }
            }));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let (tx, mut rx) = super::super::reply_queue::channel();
        let mut agent = MobileAgent::new(format!("http://{}", listener.local_addr().unwrap()), "Desktop".into(), tx);
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap(); });
        for (id, expected_reads) in [("recover", 2), ("offline", 4), ("stale", 5), ("uncertain", 6), ("next", 7)] {
            let model = if id == "stale" { "fixture/old" } else { "fixture/current" };
            agent.admit(serde_json::from_value(json!({"SubmitPrompt":{
                "session_id":"personal", "message_id":id, "text":"fixture", "mode":"neo", "delivery":"steer",
                "model":model, "thinking":"high"
            }})).unwrap()).unwrap();
            timeout(Duration::from_secs(5), agent.reap()).await.unwrap();
            assert_eq!(reads.load(SeqCst), expected_reads, "{id}");
            if matches!(id, "offline" | "stale" | "uncertain") {
                let Some(Reply::SessionEvent { session_id, kind, properties }) = timeout(Duration::from_secs(1), rx.recv()).await.unwrap() else { panic!("missing rejection") };
                assert_eq!((session_id.as_str(), kind.as_str()), ("personal", "prompt.rejected"));
                assert_eq!(properties["messageId"], id);
                assert_eq!(properties["message"] == MODEL_ERROR, id == "stale");
                if id == "offline" { assert_eq!(properties["message"], "Could not check host model settings"); }
                assert!(matches!(rx.recv().await, Some(Reply::Error { message }) if message == properties["message"]));
            }
            if !matches!(id, "offline" | "stale") {
                let body = recorded.try_recv().unwrap();
                assert_eq!(body["messageId"], id);
                assert_eq!(body["model"], json!({"providerId":"fixture","modelId":"current","variant":"high","connectionId":null}));
            }
            assert!(recorded.try_recv().is_err());
        }
        server.abort();
    }

    #[tokio::test]
    async fn neo_task_hydrates_exact_build_outside_loaded_pages() {
        let id = "ses_d7042a2a6ffeXYRhHQpZx9QfOX";
        let rows = history_messages_from_response(&[json!({
            "info":{"id":"msg_assistant","role":"assistant","sessionID":"ses_neo","time":{"created":1}},
            "parts":[{"type":"tool","id":"prt_call","callID":"call_1","tool":"neo_task","state":{
                "status":"completed","input":{"description":"Investigate sync","task_id":id},"title":"Investigate sync",
                "metadata":{"sessionId":id,"status":"queued"},"output":format!("task_id: {id}\nstatus: queued\nqueue: 1\n\nThe subagent is currently running.")
            }}]
        })]);
        let task = rows.iter().find(|r| r.tool == "neo_task").unwrap();
        assert!(task.detail.lines().any(|s| s == format!("task_id: {id}")), "{task:?}");
        let app = Router::new()
            .route("/v2/health", get(|| async { Json(json!({"healthy":true,"version":"test","providerCredentialStore":"test"})) }))
            .route(&format!("/v2/sessions/{id}"), get(move || async move { Json(json!({"id":id,"agent":"build","neoSessionId":"ses_neo","directory":"/elsewhere","catalogActivity":"running"})) }));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap(); });
        let (tx, mut rx) = super::super::reply_queue::channel();
        let mut agent = MobileAgent::new(endpoint, "Phone".into(), tx);
        assert_eq!(agent.admit(Request::GetNeoTaskActivity { session_id: "../chat".into() }), Err(DENIED));
        agent.admit(Request::GetNeoTaskActivity { session_id: id.into() }).unwrap();
        let reply = timeout(Duration::from_secs(5), rx.recv()).await.unwrap();
        assert!(matches!(reply, Some(Reply::CatalogActivity { session_id, activity, .. }) if session_id == id && activity == "running"));
        let inner = &agent.agent.inner;
        let old = inner.activity_evidence.begin_list();
        inner.activity_evidence.forward(&inner.tx, json!({"type":"session.catalog.activity","properties":{"sessionID":id,"activity":"permission"}}));
        inner.activity_evidence.publish_link(&inner.tx, old, thread_summary_from_session(&json!({"id":id,"catalogActivity":"running"})).unwrap());
        assert!(matches!(rx.recv().await, Some(Reply::CatalogActivity { activity, .. }) if activity == "permission"));
        assert!(rx.try_recv().is_err());
        server.abort();
    }

    #[tokio::test]
    async fn paired_cabinet_is_read_only_and_workspace_peers_get_no_roster() {
        let app = Router::new()
            .route("/v2/health", get(|| async { Json(json!({"healthy":true,"version":"test","providerCredentialStore":"test"})) }))
            .route("/cabinet", get(|| async { Json(json!({"enabled":true,"items":[{
                "session_id":"chat", "directory":"/project",
                "minister":{"name":"Piper","responsibility":"Review","avatar":5}
            }]})) }));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap(); });
        let (tx, mut rx) = super::super::reply_queue::channel();
        let mut agent = MobileAgent::new(endpoint, "Phone".into(), tx);
        assert_eq!(agent.admit(Request::SetCabinetEnabled { enabled: true }), Err(DENIED));
        assert_eq!(agent.admit(Request::SetMinister { session_id: "chat".into(), directory: "/project".into(), minister: None }), Err(DENIED));
        assert_eq!(agent.admit(Request::SetGovernor { session_id: "chat".into(), directory: "/project".into(), governor: None }), Err(DENIED));
        super::super::handlers::handle_cabinet(agent.agent.inner.clone(), None).await;
        assert!(matches!(rx.recv().await, Some(Reply::Cabinet(snapshot)) if snapshot.enabled && snapshot.items[0].minister.name == "Piper"));
        agent.agent.authorize_as_peer(false, Some(("tenant".into(), "/project".into())));
        super::super::handlers::handle_cabinet(agent.agent.inner.clone(), None).await;
        assert!(matches!(rx.recv().await, Some(Reply::Cabinet(snapshot)) if !snapshot.enabled && snapshot.items.is_empty() && snapshot.governors.is_empty()));
        server.abort();
    }

    #[tokio::test]
    async fn paired_chat_can_pin_and_unpin_on_the_host() {
        let app = Router::new()
            .route("/v2/health", get(|| async { Json(json!({"healthy":true,"version":"test","providerCredentialStore":"test"})) }))
            .route("/v2/sessions/chat/pin", post(|Json(body): Json<Value>| async move {
                Json(json!({"pinned": body["pinned"].as_bool().unwrap()}))
            }));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap(); });
        let (tx, mut rx) = super::super::reply_queue::channel();
        let mut agent = MobileAgent::new(endpoint, "Phone".into(), tx);
        assert_eq!(agent.admit(Request::SetPinned { session_id: "../chat".into(), pinned: true }), Err(DENIED));
        for pinned in [true, false] {
            agent.admit(Request::SetPinned { session_id: "chat".into(), pinned }).unwrap();
            let reply = timeout(Duration::from_secs(5), rx.recv()).await.unwrap();
            assert!(matches!(reply, Some(Reply::ThreadUpdated { session_id, pinned: Some(value), .. })
                if session_id == "chat" && value == pinned));
        }
        server.abort();
    }

    #[tokio::test]
    async fn mobile_stop_aborts_only_the_requested_chat_and_keeps_the_queue() {
        let (stopped, mut calls) = mpsc::unbounded_channel();
        let app = Router::new()
            .route("/v2/health", get(|| async { Json(json!({"healthy":true,"version":"test","providerCredentialStore":"test"})) }))
            .route("/v2/sessions/turn-123/abort", post(move || async move {
                stopped.send(()).unwrap();
                Json(true)
            }));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap(); });
        let (tx, _rx) = super::super::reply_queue::channel();
        let mut agent = MobileAgent::new(endpoint, "Phone".into(), tx);
        assert_eq!(agent.admit(Request::CancelInflight { session_id: "../other".into() }), Err(DENIED));
        assert_eq!(agent.admit(Request::ClearQueue { session_id: "turn-123".into() }), Err(DENIED));
        agent.admit(Request::CancelInflight { session_id: "turn-123".into() }).unwrap();
        timeout(Duration::from_secs(5), calls.recv()).await.unwrap().unwrap();
        server.abort();
    }

    #[tokio::test]
    async fn paired_mcp_uses_host_projects_and_host_oauth() {
        let app = Router::new()
            .route("/v2/health", get(|| async { Json(json!({"healthy":true,"version":"test","providerCredentialStore":"test"})) }))
            .route("/v2/session-projects", get(|| async { Json(json!({"items":[{"directory":"/work"}]})) }))
            .route("/v2/plugins/dev.neoism.mcp/catalog", get(|axum::extract::Query(q): axum::extract::Query<Value>| async move {
                assert_eq!(q["directory"], "/work");
                Json(json!({"test.server":{"enabled":true}}))
            }))
            .route("/v2/plugins/dev.neoism.mcp/test.server/connect", post(|| async { Json(false) }))
            .route("/v2/plugins/dev.neoism.mcp/test.server/auth", post(|| async { Json(json!({"authorizationUrl":"https://example.org/auth"})) }))
            .route("/v2/plugins/dev.neoism.mcp/test.server/auth/callback", get(|axum::extract::Query(q): axum::extract::Query<Value>| async move {
                assert_eq!(q, json!({"code":"a&b","state":"s+1"}));
                "Connected"
            }));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap(); });
        let (tx, mut rx) = super::super::reply_queue::channel();
        let mut agent = MobileAgent::new(endpoint, "Phone".into(), tx);
        let directory = Some("/work".to_owned());
        let name = "test.server".to_owned();
        agent.admit(Request::ShowMcp { directory: directory.clone() }).unwrap();
        assert!(matches!(rx.recv().await, Some(Reply::McpCatalog {status, directory: d}) if d == directory && status[&name]["enabled"] == true));
        agent.admit(Request::ShowMcp { directory: Some("/other".into()) }).unwrap();
        assert!(matches!(rx.recv().await, Some(Reply::McpFailed {name: None, ..})));
        assert!(agent.admit(Request::McpConnect { name: name.clone(), directory: None, redirect_uri: Some("https://example.org".into()) }).is_err());
        agent.admit(Request::McpConnect { name: name.clone(), directory, redirect_uri: None }).unwrap();
        assert!(matches!(rx.recv().await, Some(Reply::McpOauthUrl {..})));
        agent.admit(Request::McpOauthCallback { name, code: "a&b".into(), state: "s+1".into() }).unwrap();
        assert!(matches!(rx.recv().await, Some(Reply::McpChanged {..})));
        server.abort();
    }

    #[tokio::test]
    async fn mobile_model_and_connection_are_validated_and_forwarded_without_secrets() {
        let project = if cfg!(windows) { r"C:\project" } else { "/project" };
        let (requests, mut recorded) = mpsc::unbounded_channel();
        let prompt_requests = requests.clone();
        let app = Router::new()
            .route("/v2/health", get(|| async { Json(json!({"healthy":true,"version":"test","providerCredentialStore":"test"})) }))
            .route("/v2/session-projects", get(move || async move { Json(json!({"items":[{"directory":project,"updatedMs":1}]})) }))
            .route("/v2/providers/configured", get(|| async { Json(json!({"providers":[{"id":"openai","models":{"gpt-test":{"variants":{"high":{}}}}}]})) }))
            .route("/v2/providers/openai/connections", get(|| async { Json(json!([{
                "providerId":"openai","connectionId":"acct-1","label":"Host account","authType":"api","isDefault":true,
                "key":"never-serialize-this","refreshToken":"nor-this"
            }])) }))
            .route("/v2/sessions", post(move |axum::extract::Query(query): axum::extract::Query<std::collections::HashMap<String, String>>, Json(body): Json<Value>| async move {
                requests.send(json!({"directory": query.get("directory"), "body": body})).unwrap();
                Json(json!({"id":"test-session"}))
            }))
            .route("/v2/sessions/test-session/prompt", post(move |Json(body): Json<Value>| async move {
                prompt_requests.send(body).unwrap();
                Json(json!({}))
            }));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap(); });
        let (tx, mut rx) = super::super::reply_queue::channel();
        let mut agent = MobileAgent::new(endpoint, "My phone".into(), tx);
        let admit = |agent: &mut MobileAgent, wire| agent.admit(serde_json::from_value(wire).unwrap());
        assert!(admit(&mut agent, json!({"ConnectListConnections":{"provider_id":"openai/../../settings"}})).is_err());
        admit(&mut agent, json!({"ConnectListConnections":{"provider_id":"openai"}})).unwrap();
        let status = timeout(Duration::from_secs(5), rx.recv()).await.unwrap().unwrap();
        let status = serde_json::to_value(status).unwrap();
        assert_eq!(status["ConnectConnections"]["connections"][0], json!({
            "providerId":"openai","connectionId":"acct-1","label":"Host account","authType":"api","isDefault":true
        }));
        admit(&mut agent, json!({"CreateThread":{"directory":project,"model":"openai/gpt-test","connection_id":"acct-1","thinking":"high"}})).unwrap();
        let created = timeout(Duration::from_secs(5), recorded.recv()).await.unwrap().unwrap();
        assert_eq!(created["directory"], project);
        assert_eq!(created["body"]["model"], json!({"providerId":"openai","id":"gpt-test","connectionId":"acct-1","variant":"high"}));
        let _ = rx.recv().await; // ThreadCreated and ProviderState
        let _ = rx.recv().await;
        let home = dirs::home_dir().unwrap();
        admit(&mut agent, json!({"CreateThread":{"directory":null,"model":"openai/gpt-test"}})).unwrap();
        let created = timeout(Duration::from_secs(5), recorded.recv()).await.unwrap().unwrap();
        assert_eq!(created["directory"].as_str(), home.to_str());
        let _ = rx.recv().await;
        let _ = rx.recv().await;
        let prompt = |connection: &str, variant: &str| json!({"SubmitPrompt":{
            "session_id":"test-session","message_id":"msg-1","text":"Hello","author":"spoofed", "mode":"override", "delivery":"queue",
            "model":"openai/gpt-test","connection_id":connection,"thinking":variant
        }});
        for invalid in [prompt("missing", "high"), prompt("acct-1", "unsupported")] {
            admit(&mut agent, invalid).unwrap();
            assert!(matches!(timeout(Duration::from_secs(5), rx.recv()).await.unwrap(),
                Some(Reply::SessionEvent { session_id, kind, properties }) if session_id == "test-session"
                    && kind == "prompt.rejected" && properties["messageId"] == "msg-1" && properties["message"] == MODEL_ERROR));
            assert!(matches!(timeout(Duration::from_secs(5), rx.recv()).await.unwrap(), Some(Reply::Error { .. })));
            assert!(recorded.try_recv().is_err());
        }
        admit(&mut agent, prompt("acct-1", "high")).unwrap();
        let submitted = timeout(Duration::from_secs(5), recorded.recv()).await.unwrap().unwrap();
        assert_eq!(submitted["model"], json!({"providerId":"openai","modelId":"gpt-test","connectionId":"acct-1","variant":"high"}));
        assert_eq!(submitted["author"], "My phone");
        assert!(submitted.get("agent").is_none());
        server.abort();
    }
}