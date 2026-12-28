use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::Context;
use neoism_agent_core::{
    AuthInfo, ProviderAuthMode, ProviderGenerationRequest, ProviderStreamEvent,
};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::auth_store::AuthStore;
use crate::provider_error::ProviderError;
use crate::provider_responses::{
    gpt5_text_verbosity, responses_request_body_with_text_verbosity, ResponsesSseParser,
};

use super::provider_chat_completion::{
    chat_completion_messages, chat_completion_tools, reasoning_effort,
};
use super::provider_openai_stream::{
    estimate_tokens, finish_open_tool_calls, handle_tool_call_deltas, neoism_user_agent,
    openai_key_with_fallback, parse_stream_line,
};
use super::{ProviderEventStream, ProviderRuntime};

const CODEX_RESPONSES_ENDPOINT: &str = "https://chatgpt.com/backend-api/codex/responses";
const CODEX_MODELS_ENDPOINT: &str = "https://chatgpt.com/backend-api/codex/models";
// The backend requires a Codex CLI version and silently returns an empty list
// for older versions. Neoism applies its own compatibility intersection with
// models.dev, so catalog discovery must not use Neoism's unrelated semver.
const CODEX_MODELS_CLIENT_VERSION: &str = "999.0.0";
const CODEX_MODELS_CACHE_TTL: Duration = Duration::from_secs(5 * 60);
const CODEX_MODELS_FAILURE_TTL: Duration = Duration::from_secs(15);
// A failed optional refresh must not erase bounded, same-identity metadata.
const CODEX_MODELS_STALE_TTL: Duration = Duration::from_secs(30 * 60);
const CODEX_MODELS_RESPONSE_LIMIT: usize = 2 * 1024 * 1024;
const OPENAI_OAUTH_ISSUER: &str = "https://auth.openai.com";
const OPENAI_OAUTH_CLIENT_ID: &str = "app_EMoamEEZ73f0CkXaXp7hrann";
const OAUTH_REFRESH_MARGIN_MS: u64 = 60_000;
static REFRESH_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[derive(Clone)]
pub(super) struct OpenAiClient {
    client: reqwest::Client,
    base_url: String,
    codex_models: Arc<tokio::sync::RwLock<Option<CodexModelsCache>>>,
    codex_models_refresh: Arc<tokio::sync::Mutex<()>>,
}

struct CodexModelsCache {
    identity: String,
    fetched_at: Instant,
    ttl: Duration,
    retry_after: Option<Instant>,
    models: Option<BTreeMap<String, crate::provider_catalog::CodexModelMetadata>>,
}

#[derive(Clone)]
pub(super) struct OpenAiRuntime {
    pub(super) client: OpenAiClient,
    pub(super) auth: Option<AuthInfo>,
    pub(super) auth_store: AuthStore,
    pub(super) use_oauth_responses: bool,
    pub(super) allow_openai_env_fallback: bool,
    pub(super) auth_mode: ProviderAuthMode,
}

impl OpenAiClient {
    pub(super) fn from_env() -> Self {
        let base_url = std::env::var("NEOISM_AGENT_OPENAI_BASE_URL")
            .or_else(|_| std::env::var("OPENAI_BASE_URL"))
            .unwrap_or_else(|_| "https://api.openai.com/v1".to_string());
        Self {
            client: reqwest::Client::new(),
            base_url: base_url.trim_end_matches('/').to_string(),
            codex_models: Arc::new(tokio::sync::RwLock::new(None)),
            codex_models_refresh: Arc::new(tokio::sync::Mutex::new(())),
        }
    }

    pub(super) fn with_base_url(base_url: impl Into<String>) -> anyhow::Result<Self> {
        let base_url = base_url.into().trim_end_matches('/').to_string();
        let mut builder = reqwest::Client::builder();
        if std::env::var("NEOISM_AGENT_HOSTED_GATEWAY_URLS")
            .ok()
            .is_some_and(|urls| urls.split(',').any(|url| url == base_url))
        {
            let path = std::env::var("NEOISM_AGENT_HOSTED_GATEWAY_CA_PEM")
                .context("hosted gateway CA is required")?;
            let certificate = reqwest::Certificate::from_pem(&std::fs::read(path)?)?;
            builder = builder
                .tls_built_in_root_certs(false)
                .add_root_certificate(certificate)
                .redirect(reqwest::redirect::Policy::none());
        }
        Ok(Self {
            client: builder.build()?,
            base_url,
            codex_models: Arc::new(tokio::sync::RwLock::new(None)),
            codex_models_refresh: Arc::new(tokio::sync::Mutex::new(())),
        })
    }

    pub(super) async fn catalog_hydration(&self, identity: Option<&str>) -> (&'static str, u64) {
        let Some(identity) = identity else { return ("ready", 0); };
        let cache = self.codex_models.read().await;
        let Some(cached) = cache.as_ref().filter(|c| c.identity == identity) else {
            return ("loading", 500);
        };
        let now = Instant::now();
        if let Some(at) = cached.retry_after.filter(|at| *at > now) {
            return ("retryable-error", at.duration_since(now).as_millis() as u64);
        }
        if cached.models.is_none() && cached.fetched_at.elapsed() < cached.ttl {
            return ("retryable-error", cached.ttl.saturating_sub(cached.fetched_at.elapsed()).as_millis() as u64);
        }
        if cached.models.is_some() && cached.fetched_at.elapsed() < CODEX_MODELS_STALE_TTL {
            ("ready", 0)
        } else {
            ("loading", 500)
        }
    }

    pub(super) async fn codex_models(
        &self,
        auth_store: &AuthStore,
        auth: AuthInfo,
    ) -> anyhow::Result<Option<BTreeMap<String, crate::provider_catalog::CodexModelMetadata>>>
    {
        let endpoint = std::env::var("NEOISM_AGENT_OPENAI_CODEX_MODELS_URL")
            .unwrap_or_else(|_| CODEX_MODELS_ENDPOINT.to_string());
        let client_version = std::env::var("NEOISM_AGENT_OPENAI_CODEX_CLIENT_VERSION")
            .unwrap_or_else(|_| CODEX_MODELS_CLIENT_VERSION.to_string());
        let issuer = std::env::var("NEOISM_AGENT_OPENAI_OAUTH_ISSUER")
            .unwrap_or_else(|_| OPENAI_OAUTH_ISSUER.to_string());
        self.codex_models_with_credentials(auth_store.clone(), auth, endpoint, client_version, issuer).await
    }

    #[cfg(test)]
    async fn codex_models_at(
        &self,
        auth: AuthInfo,
        endpoint: String,
        client_version: String,
    ) -> anyhow::Result<Option<BTreeMap<String, crate::provider_catalog::CodexModelMetadata>>> {
        let path = std::env::temp_dir()
            .join(format!("neoism-discovery-{}.json", rand::random::<u64>()));
        let store = AuthStore::from_service(Arc::new(
            neoism_agent_service_api::LocalProviderCredentialStore::new(path),
        ));
        self.codex_models_with_credentials(store, auth, endpoint, client_version,
            "http://127.0.0.1:1".into()).await
    }

    async fn codex_models_with_credentials(
        &self,
        auth_store: AuthStore,
        auth: AuthInfo,
        endpoint: String,
        client_version: String,
        issuer: String,
    ) -> anyhow::Result<Option<BTreeMap<String, crate::provider_catalog::CodexModelMetadata>>> {
        // Catalog callers never wait for OAuth or optional discovery. The
        // background owner uses the same rotation gate/re-read/persistence path
        // as generation, so an expired account can recover without generation.
        let AuthInfo::OAuth {
            access,
            account_id,
            ..
        } = &auth
        else {
            anyhow::bail!("OpenAI OAuth credentials are required");
        };
        let identity = codex_cache_identity(
            &access,
            account_id.as_deref(),
            &endpoint,
            &client_version,
        );
        // Snapshot reads never contend with OAuth or network I/O. Previously
        // the refresh held the cache mutex and every warm reader became pending.
        let cache = self.codex_models.read().await;
        let cached = cache.as_ref().filter(|cached| cached.identity == identity);
        let previous = cached
            .filter(|cached| cached.fetched_at.elapsed() < CODEX_MODELS_STALE_TTL)
            .and_then(|cached| cached.models.clone());
        if cached.is_some_and(|cached| {
            cached.fetched_at.elapsed() < cached.ttl
                || cached.retry_after.is_some_and(|at| Instant::now() < at)
        }) {
            return Ok(previous);
        }
        drop(cache);
        let Ok(refresh) = self.codex_models_refresh.clone().try_lock_owned() else {
            return Ok(previous);
        };
        let cache = self.codex_models.clone();
        let client = self.client.clone();
        tokio::spawn(async move {
            let _refresh = refresh;
            let mut identity = identity;
            let fetched = async {
                let (access, account_id, _) = openai_oauth_credentials_at(
                    &client, &auth_store, auth, &REFRESH_LOCK, &issuer, Duration::from_secs(15),
                ).await?;
                // Refresh rotates the bearer token. Publish under the persisted
                // identity so subsequent ordinary catalog reads hit this cache.
                identity = codex_cache_identity(&access, account_id.as_deref(), &endpoint, &client_version);
                {
                    let snapshot = cache.read().await;
                    if let Some(cached) = snapshot.as_ref().filter(|cached| {
                        cached.identity == identity && cached.fetched_at.elapsed() < cached.ttl
                    }) {
                        return cached.models.clone().context("optional Codex discovery is unavailable");
                    }
                }
                let mut request = client
                    .get(endpoint)
                    .query(&[("client_version", client_version)])
                    .bearer_auth(access)
                    .header("accept", "application/json")
                    .header("originator", "neoism")
                    .header("user-agent", neoism_user_agent())
                    .timeout(Duration::from_secs(5));
                if let Some(account_id) = account_id {
                    request = request.header("ChatGPT-Account-Id", account_id);
                }
                let mut response = request
                    .send()
                    .await
                    .context("failed to load OpenAI Codex models")?;
                if !response.status().is_success() {
                    anyhow::bail!("OpenAI Codex models returned {}", response.status());
                }
                let mut body = Vec::new();
                while let Some(chunk) = response.chunk().await? {
                    if body.len().saturating_add(chunk.len())
                        > CODEX_MODELS_RESPONSE_LIMIT
                    {
                        anyhow::bail!("OpenAI Codex models response exceeded size limit");
                    }
                    body.extend_from_slice(&chunk);
                }
                listed_codex_models(&body)
            }
            .await;
            match fetched {
                Ok(model_ids) => {
                    *cache.write().await = Some(CodexModelsCache {
                        identity,
                        fetched_at: Instant::now(),
                        ttl: CODEX_MODELS_CACHE_TTL,
                        retry_after: None,
                        models: Some(model_ids),
                    });
                }
                Err(error) => {
                    let mut snapshot = cache.write().await;
                    if let Some(good) = snapshot.as_mut().filter(|cached| {
                        cached.identity == identity && cached.models.is_some()
                            && cached.fetched_at.elapsed() < CODEX_MODELS_STALE_TTL
                    }) {
                        // Do not renew fetched_at: failures cannot extend the
                        // bounded lifetime of a previously discovered catalog.
                        good.retry_after = Some(Instant::now() + CODEX_MODELS_FAILURE_TTL);
                    } else {
                        *snapshot = Some(CodexModelsCache {
                            identity,
                            fetched_at: Instant::now(),
                            ttl: CODEX_MODELS_FAILURE_TTL,
                            retry_after: None,
                            models: None,
                        });
                    }
                    tracing::debug!(%error, "optional Codex model discovery failed");
                }
            }
        });
        Ok(previous)
    }
}

pub(super) fn codex_discovery_identity(auth: &AuthInfo) -> Option<String> {
    let AuthInfo::OAuth { access, account_id, .. } = auth else { return None; };
    let endpoint = std::env::var("NEOISM_AGENT_OPENAI_CODEX_MODELS_URL")
        .unwrap_or_else(|_| CODEX_MODELS_ENDPOINT.to_string());
    let version = std::env::var("NEOISM_AGENT_OPENAI_CODEX_CLIENT_VERSION")
        .unwrap_or_else(|_| CODEX_MODELS_CLIENT_VERSION.to_string());
    Some(codex_cache_identity(access, account_id.as_deref(), &endpoint, &version))
}

// Never reuse authenticated discovery across credentials, accounts, or endpoints.
// Hash rather than retain the bearer token in the cache key.
fn codex_cache_identity(
    access: &str,
    account: Option<&str>,
    endpoint: &str,
    version: &str,
) -> String {
    use sha2::{Digest, Sha256};
    let mut hash = Sha256::new();
    for value in [access, account.unwrap_or(""), endpoint, version] {
        hash.update((value.len() as u64).to_le_bytes());
        hash.update(value.as_bytes());
    }
    format!("{:x}", hash.finalize())
}

#[derive(Deserialize)]
struct CodexModelsResponse {
    models: Vec<CodexModelEntry>,
}

#[derive(Deserialize)]
struct CodexModelEntry {
    slug: String,
    #[serde(default)]
    visibility: String,
    #[serde(flatten)]
    metadata: crate::provider_catalog::CodexModelMetadata,
}

fn listed_codex_models(
    body: &[u8],
) -> anyhow::Result<BTreeMap<String, crate::provider_catalog::CodexModelMetadata>> {
    let response: CodexModelsResponse = serde_json::from_slice(body)
        .context("failed to decode OpenAI Codex models response")?;
    Ok(response
        .models
        .into_iter()
        .filter(|model| model.visibility == "list")
        .map(|model| (model.slug, model.metadata))
        .collect())
}

impl ProviderRuntime for OpenAiRuntime {
    fn stream(&self, request: ProviderGenerationRequest) -> ProviderEventStream {
        let request = crate::provider_transform::normalize_request(request);
        let client = self.client.clone();
        let auth = self.auth.clone();
        let auth_store = self.auth_store.clone();
        let allow_openai_env_fallback = self.allow_openai_env_fallback;
        let auth_mode = self.auth_mode;
        if self.use_oauth_responses && matches!(auth, Some(AuthInfo::OAuth { .. })) {
            return openai_oauth_responses_stream(client, auth_store, auth, request);
        }
        // Keep GPT-5.6's existing route and use the catalog-recommended Responses
        // API for GPT-6.3 Astra, including aliases/Fast and native OpenAI adapters.
        if api_key_uses_responses(&request, self.use_oauth_responses) {
            if let Some(api_key) =
                openai_key_with_fallback(auth.as_ref(), allow_openai_env_fallback)
            {
                return openai_api_key_responses_stream(client, api_key, request);
            }
        }
        let provider_id = request.provider_id.clone();
        Box::pin(async_stream::try_stream! {
            if request.messages.iter().flat_map(|message| &message.attachments)
                .any(|attachment| attachment.mime == "application/pdf")
            {
                Err::<(), anyhow::Error>(anyhow::anyhow!(
                    "PDF attachments require an OpenAI Responses model or an Anthropic model; this model uses Chat Completions"
                ))?;
            }
            // Refresh an expiring OAuth token (e.g. xAI Grok) before use so a
            // long-lived session doesn't start failing an hour after sign-in.
            let auth = crate::provider_auth::refresh_oauth_if_needed(
                &provider_id,
                auth,
                &auth_store,
                &client.client,
            )
            .await?;
            let api_key = openai_key_with_fallback(auth.as_ref(), allow_openai_env_fallback);
            if auth_mode == ProviderAuthMode::Required && api_key.is_none() {
                Err::<(), anyhow::Error>(anyhow::anyhow!(
                    "OpenAI-compatible provider requested but no API key was found in stored auth or provider environment variables"
                ))?;
            }

            yield ProviderStreamEvent::Start;
            yield ProviderStreamEvent::StartStep;

            let xai = matches!(provider_id.as_str(), "xai" | "x-ai")
                || request.api.as_ref().is_some_and(|api| api.npm == "@ai-sdk/xai");
            let wire_model = request.api.as_ref().map_or(request.model_id.as_str(), |api| &api.id);
            let xai_responses = provider_id == "xai"
                && request.api.as_ref().is_some_and(|api| api.npm == "@ai-sdk/xai")
                && (matches!(auth, Some(AuthInfo::OAuth { .. })) || wire_model.starts_with("grok-4.20-multi-agent"));
            let (body, thinking) = if xai_responses {
                xai_responses_body(&request, wire_model)
            } else {
                let mut body = json!({
                    "model": wire_model,
                    "messages": chat_completion_messages(&request.messages),
                    "stream": true,
                });
                if request.api.as_ref().and_then(|api| api.stream_usage).unwrap_or(true) {
                    body["stream_options"] = json!({ "include_usage": true });
                }
                let tools = if request.api.as_ref().and_then(|api| api.tool_call) == Some(false) {
                    Vec::new()
                } else {
                    chat_completion_tools(&request.model_id, &request.tools)
                };
                if !tools.is_empty() {
                    body["tools"] = Value::Array(tools);
                    body["tool_choice"] = Value::String("auto".to_string());
                }
                if !xai && request.api.as_ref().and_then(|api| api.reasoning_effort) != Some(false)
                    && request
                    .api
                    .as_ref()
                    .is_none_or(|api| api.npm != "@openrouter/ai-sdk-provider")
                {
                    if let Some(effort) = reasoning_effort(request.variant.as_deref())
                        .and_then(|effort| super::provider_chat_completion::provider_reasoning_effort(&request.provider_id, &request.model_id, effort))
                    {
                        body["reasoning_effort"] = Value::String(effort.to_string());
                    }
                }
                if let Some(temperature) = crate::provider_transform::model_temperature(&request.model_id) {
                    body["temperature"] = json!(temperature);
                }
                if let Some(top_p) = crate::provider_transform::model_top_p(&request.model_id) {
                    body["top_p"] = json!(top_p);
                }
                apply_chat_text_verbosity(
                    &request.provider_id,
                    request.api.as_ref().map(|api| api.id.as_str()).unwrap_or(&request.model_id),
                    request.text_verbosity,
                    &mut body,
                );
                crate::provider_transform::apply_openai_compatible_request_quirks(&request, &mut body);
                merge_provider_options(&mut body, &request.options);
                let thinking = xai && configure_xai_chat(&request, &mut body);
                (body, thinking)
            };

            let route = if xai_responses { "responses" } else { "chat/completions" };
            let mut http = client.client.post(format!("{}/{route}", client.base_url));
            if xai {
                http = http.header("accept", "text/event-stream").header("user-agent", neoism_user_agent());
            }
            if let Some(api_key) = api_key.filter(|_| auth_mode != ProviderAuthMode::None) {
                http = http.bearer_auth(api_key);
            }
            for (name, value) in &request.headers {
                if xai && name.eq_ignore_ascii_case("authorization") && auth_mode == ProviderAuthMode::Required {
                    continue;
                }
                http = http.header(name, value);
            }
            let response = http
                .json(&body)
                .send()
                .await
                .context(if xai { "failed to send xAI streaming request" } else { "failed to send OpenAI-compatible streaming chat completion request" })?;

            let status = response.status();
            let mut response = if status.is_success() {
                response
            } else {
                let headers = response.headers().clone();
                let body = response.text().await.unwrap_or_default();
                let mut error = ProviderError::from_response(
                    if xai { "xAI" } else { "OpenAI-compatible" }, status, &headers, body);
                if xai {
                    let rejection = error.body.take();
                    error.message = match status.as_u16() {
                        _ if error.context_overflow => "Context length exceeded",
                        401 if matches!(auth, Some(AuthInfo::OAuth { .. })) => "OAuth token rejected; reconnect xAI or use an xAI API key",
                        401 => "Check the selected xAI API key",
                        402 | 403 => "Check xAI access, billing and model permissions for this connection",
                        404 => "Check the xAI model ID and access for this connection",
                        429 => "xAI rate limit or quota exceeded",
                        400 | 422 => xai_rejection_hint(rejection.as_deref().unwrap_or_default()),
                        _ => "xAI request failed",
                    }.into();
                }
                Err::<reqwest::Response, anyhow::Error>(error.into())?
            };

            let mut finish = None;
            let mut total_tokens = None;
            let mut input_tokens = None;
            let mut output_tokens = None;
            let mut reasoning_tokens = None;
            let mut cache_read_tokens = None;
            let mut cache_write_tokens = None;
            let mut line = Vec::new();
            let mut done = false;
            let mut text_started = false;
            let mut reasoning_started = thinking;
            if thinking {
                yield ProviderStreamEvent::ReasoningStart { id: "reasoning".into() };
            }
            let mut output_text = String::new();
            let mut tool_calls = BTreeMap::new();
            let mut responses = ResponsesSseParser::xai();
            let mut has_output = false;

            loop {
                let chunk = response.chunk().await?;
                let eof = chunk.is_none();
                // Flush a final unterminated SSE line through the same decoder.
                let bytes = chunk.as_deref().unwrap_or(b"\n");
                for &byte in bytes {
                    if byte == b'\n' {
                        if xai_responses {
                            let events = responses.push_line(std::str::from_utf8(&line)?)
                                .map_err(|_| anyhow::anyhow!("Malformed xAI Responses event"))?;
                            line.clear();
                            for mut event in events {
                                use ProviderStreamEvent::*;
                                match &mut event {
                                    ReasoningStart { .. } | ReasoningEnd { .. } | ReasoningDelta { .. }
                                    | ReasoningMetadata { .. } | ReplayItem { .. } => continue,
                                    Error { .. } => Err::<(), anyhow::Error>(anyhow::anyhow!("xAI reported an error during generation"))?,
                                    TextDelta { delta, .. } if !delta.trim().is_empty() => has_output = true,
                                    ToolCall { .. } => has_output = true,
                                    FinishStep { total_tokens, input_tokens, output_tokens, reasoning_tokens, .. }
                                    | Finish { total_tokens, input_tokens, output_tokens, reasoning_tokens, .. } => {
                                        if !has_output {
                                            Err::<(), anyhow::Error>(anyhow::anyhow!("xAI completed without text or tool calls"))?;
                                        }
                                        *output_tokens = xai_output_tokens(*total_tokens, *input_tokens, *output_tokens, *reasoning_tokens);
                                    }
                                    _ => {}
                                }
                                if reasoning_started && matches!(event, TextStart {..} | ToolInputStart {..} | ToolCall {..}) {
                                    yield ReasoningEnd { id: "reasoning".into() };
                                    reasoning_started = false;
                                }
                                let terminal = matches!(event, Finish {..});
                                yield event;
                                if terminal { return; }
                            }
                            continue;
                        }
                        let mut parsed = if xai {
                            super::provider_openai_stream::parse_chat_line(&line, true)?
                        } else {
                            parse_stream_line(&line)?
                        };
                        line.clear();
                        if parsed.done {
                            done = true;
                            break;
                        }
                        if xai {
                            if !parsed.reasoning_deltas.is_empty() && !reasoning_started && !text_started {
                                yield ProviderStreamEvent::ReasoningStart { id: "reasoning".into() };
                                reasoning_started = true;
                            }
                            parsed.reasoning_deltas.clear();
                            if reasoning_started && (!parsed.deltas.is_empty() || !parsed.tool_calls.is_empty()) {
                                yield ProviderStreamEvent::ReasoningEnd { id: "reasoning".into() };
                                reasoning_started = false;
                            }
                        }
                        for delta in parsed.deltas {
                            if !text_started {
                                yield ProviderStreamEvent::TextStart { id: "text".to_string() };
                                text_started = true;
                            }
                            output_text.push_str(&delta);
                            yield ProviderStreamEvent::TextDelta {
                                id: "text".to_string(),
                                delta,
                            };
                        }
                        for delta in parsed.reasoning_deltas {
                            if !reasoning_started {
                                yield ProviderStreamEvent::ReasoningStart { id: "reasoning".to_string() };
                                reasoning_started = true;
                            }
                            yield ProviderStreamEvent::ReasoningDelta {
                                id: "reasoning".to_string(),
                                delta,
                            };
                        }
                        for event in handle_tool_call_deltas(&mut tool_calls, parsed.tool_calls)? {
                            yield event;
                        }
                        if let Some(value) = parsed.finish {
                            finish = Some(value);
                        }
                        if let Some(value) = parsed.total_tokens {
                            total_tokens = Some(value);
                        }
                        if let Some(value) = parsed.input_tokens {
                            input_tokens = Some(value);
                        }
                        if let Some(value) = parsed.output_tokens {
                            output_tokens = Some(value);
                        }
                        if let Some(value) = parsed.reasoning_tokens {
                            reasoning_tokens = Some(value);
                        }
                        if let Some(value) = parsed.cache_read_tokens {
                            cache_read_tokens = Some(value);
                        }
                        if let Some(value) = parsed.cache_write_tokens {
                            cache_write_tokens = Some(value);
                        }
                    } else {
                        line.push(byte);
                    }
                }
                if done || eof {
                    break;
                }
            }

            if xai_responses {
                Err::<(), anyhow::Error>(anyhow::anyhow!("xAI Responses stream ended before completion"))?;
            }
            if xai && ((!done && finish.is_none()) || (output_text.trim().is_empty() && tool_calls.is_empty())) {
                Err::<(), anyhow::Error>(anyhow::anyhow!("Incomplete xAI stream: missing completion or output"))?;
            }
            if text_started {
                yield ProviderStreamEvent::TextEnd { id: "text".to_string() };
            }
            if reasoning_started {
                yield ProviderStreamEvent::ReasoningEnd { id: "reasoning".to_string() };
            }
            for event in finish_open_tool_calls(&mut tool_calls) {
                yield event;
            }
            let finish = finish.or_else(|| Some("stop".to_string()));
            let input_tokens = input_tokens.unwrap_or_else(|| {
                request
                    .messages
                    .iter()
                    .map(|message| estimate_tokens(&message.content))
                    .sum()
            });
            let reasoning_tokens = reasoning_tokens.unwrap_or(0);
            let mut output_tokens = output_tokens.unwrap_or_else(|| estimate_tokens(&output_text));
            // The server subtracts reasoning from inclusive output. xAI can
            // report it separately; reconcile with total without double counting.
            if xai {
                output_tokens = xai_output_tokens(total_tokens, input_tokens, output_tokens, reasoning_tokens);
            }
            let cache_read_tokens = cache_read_tokens.unwrap_or(0);
            let cache_write_tokens = cache_write_tokens.unwrap_or(0);
            yield ProviderStreamEvent::FinishStep {
                finish: finish.clone(),
                total_tokens,
                input_tokens,
                output_tokens,
                reasoning_tokens,
                cache_read_tokens,
                cache_write_tokens,
            };
            yield ProviderStreamEvent::Finish {
                finish,
                total_tokens,
                input_tokens,
                output_tokens,
                reasoning_tokens,
                cache_read_tokens,
                cache_write_tokens,
            };
        })
    }
}

fn xai_output_tokens(total: Option<u64>, input: u64, output: u64, reasoning: u64) -> u64 {
    if total == Some(input.saturating_add(output).saturating_add(reasoning)) {
        output.saturating_add(reasoning)
    } else {
        output
    }
}

// Even field paths and error codes can contain echoed user data. Emit only fixed hints.
fn xai_rejection_hint(body: &str) -> &'static str {
    let json = serde_json::from_str::<Value>(body).unwrap_or_default();
    let field = ["/error/param", "/error/field", "/param", "/field"]
        .iter()
        .find_map(|path| json.pointer(path)?.as_str());
    let message = json["error"]["message"].as_str()
        .or_else(|| json["error"].as_str())
        .or_else(|| json["message"].as_str())
        .unwrap_or(body);
    let lower = message.to_ascii_lowercase();
    if lower.contains("root") && lower.contains("anyof") && lower.contains("oneof") {
        return "xAI rejected tools: function parameters must have an object root, not anyOf or oneOf";
    }
    let path = field.unwrap_or_else(|| message.split(':').next().unwrap_or_default());
    match path.trim().trim_start_matches("$.").split(['.', '[']).next() {
        Some("tools") => "xAI rejected tools; check function names and parameter schemas",
        Some("tool_choice" | "parallel_tool_calls") => "xAI rejected tool settings; check tool_choice and parallel_tool_calls",
        Some("model") => "xAI rejected model; check the model ID and access for this connection",
        Some("reasoning" | "reasoning_effort") => "xAI rejected reasoning; check the model's supported effort levels",
        Some("input" | "messages" | "instructions") => "xAI rejected input; check message types and attachments",
        Some("max_output_tokens" | "max_completion_tokens" | "max_tokens") => "xAI rejected the output token limit; check model limits",
        Some("temperature" | "top_p") => "xAI rejected sampling settings; check temperature and top_p",
        _ => "xAI rejected the request; check model, tools and parameters",
    }
}

fn xai_responses_body(request: &ProviderGenerationRequest, model: &str) -> (Value, bool) {
    // Reuse Responses message/tool encoding, not Codex's authentication,
    // replay items, summaries or GPT-specific generation parameters.
    let mut messages = request.messages.clone();
    for message in &mut messages {
        message.provider_replay = None;
        message.reasoning.clear();
    }
    let tools = if request.api.as_ref().is_some_and(|a| a.tool_call == Some(false)) {
        &[][..]
    } else {
        request.tools.as_slice()
    };
    let mut body = responses_request_body_with_text_verbosity(model, None, &messages, tools, None);
    // xAI treats root unions as non-object tools even alongside type: object.
    // Keep the constraints as conjuncts without touching nested or local schemas.
    if let Some(tools) = body["tools"].as_array_mut() {
        for tool in tools {
            let Some(schema) = tool["parameters"].as_object_mut() else { continue };
            if schema.get("type").and_then(Value::as_str) != Some("object")
                || schema.get("allOf").is_some_and(|all| !all.is_array())
            {
                continue;
            }
            for key in ["oneOf", "anyOf"] {
                if let Some(branches) = schema.remove(key) {
                    if let Some(all) = schema.entry("allOf").or_insert_with(|| json!([])).as_array_mut() {
                        all.push(json!({(key): branches}));
                    }
                }
            }
        }
    }
    merge_provider_options(&mut body, &request.options);
    let thinking = configure_xai_chat(request, &mut body);
    let fields = body.as_object_mut().unwrap();
    fields.insert("store".into(), json!(false));
    if let Some(effort) = fields.remove("reasoning_effort") {
        fields.insert("reasoning".into(), json!({"effort": effort}));
    }
    // Consume both Chat aliases even when the higher-priority limit is present.
    let legacy_limit = fields.remove("max_tokens");
    if let Some(limit) = fields.remove("max_completion_tokens").or(legacy_limit) {
        fields.entry("max_output_tokens").or_insert(limit);
    }
    (body, thinking)
}

fn configure_xai_chat(request: &ProviderGenerationRequest, body: &mut Value) -> bool {
    use super::provider_chat_completion::provider_reasoning_effort;
    let api = request.api.as_ref();
    let model = api.map_or(request.model_id.as_str(), |api| api.id.as_str());
    let effort = reasoning_effort(request.variant.as_deref())
        .or_else(|| reasoning_effort(body["reasoning_effort"].as_str()))
        .or_else(|| reasoning_effort(body["reasoning"]["effort"].as_str()));
    let object = body.as_object_mut().unwrap();
    // Apply after merging provider/plugin options so inherited OpenAI fields
    // cannot bypass the model's wire capabilities.
    for key in ["reasoning", "reasoning_effort", "reasoningEffort", "thinking", "enable_thinking",
        "include", "store", "verbosity", "logit_bias", "frequency_penalty", "presence_penalty", "stop"] {
        object.remove(key);
    }
    if api.is_some_and(|a| a.reasoning == Some(false)) || model.contains("non-reasoning") {
        return false;
    }
    if api.is_none_or(|a| a.reasoning_effort != Some(false)) {
        if let Some(level) = effort.and_then(|e| provider_reasoning_effort("xai", model, e)) {
            object.insert("reasoning_effort".into(), json!(level));
            return level != "none";
        }
    }
    api.is_some_and(|a| a.reasoning == Some(true))
        || provider_reasoning_effort("xai", model, "low").is_some()
}

fn apply_chat_text_verbosity(
    provider_id: &str,
    model_id: &str,
    configured: Option<neoism_agent_core::TextVerbosity>,
    body: &mut Value,
) {
    // Azure rejects the field. GPT-5.x models reached through Neoism's
    // compatible chat path accept it as a top-level `verbosity` field.
    if provider_id.eq_ignore_ascii_case("azure") {
        return;
    }
    if let Some(verbosity) = gpt5_text_verbosity(model_id, configured) {
        body["verbosity"] = Value::String(verbosity.to_string());
    }
}

fn merge_provider_options(body: &mut Value, options: &BTreeMap<String, Value>) {
    let Some(object) = body.as_object_mut() else {
        return;
    };
    for (key, value) in options {
        if matches!(
            key.as_str(),
            "model"
                | "messages"
                | "input"
                | "instructions"
                | "stream"
                | "stream_options"
                | "store"
                | "tools"
                | "tool_choice"
        ) {
            continue;
        }
        if key == "reasoning" {
            if let (Some(defaults), Some(overrides)) = (
                object.get_mut(key).and_then(Value::as_object_mut),
                value.as_object(),
            ) {
                defaults.extend(overrides.clone());
                if overrides.get("effort").and_then(Value::as_str) == Some("none")
                    && !overrides.contains_key("summary")
                {
                    defaults.remove("summary");
                }
                continue;
            }
        }
        object.insert(key.clone(), value.clone());
    }
}

fn responses_body(request: &ProviderGenerationRequest) -> Value {
    let model = request
        .api
        .as_ref()
        .map(|api| api.id.as_str())
        .filter(|id| !id.is_empty())
        .unwrap_or(&request.model_id);
    let mut body = responses_request_body_with_text_verbosity(
        model,
        request.variant.as_deref(),
        &request.messages,
        &request.tools,
        request.text_verbosity,
    );
    let supported = request.api.as_ref().and_then(|api| api.reasoning) != Some(false);
    if !supported {
        body.as_object_mut().unwrap().remove("reasoning");
        body.as_object_mut().unwrap().remove("include");
    }
    if let Some(session_id) = request.session_id.as_deref().filter(|id| !id.is_empty()) {
        body["prompt_cache_key"] = Value::String(session_id.to_string());
    }
    merge_provider_options(&mut body, &request.options);
    // The request projects catalog/API support, not the full model metadata.
    // A positive capability can request the server's default reasoning summary
    // without inventing an effort that a future model might not support.
    if supported
        && request.api.as_ref().and_then(|api| api.reasoning) == Some(true)
        && body.get("reasoning").is_none()
        && !request.options.contains_key("reasoning")
    {
        body["reasoning"] = json!({"summary": "auto"});
    }
    if supported {
        if let Some(reasoning) = body.get_mut("reasoning").and_then(Value::as_object_mut)
        {
            if reasoning.get("effort").and_then(Value::as_str) == Some("none") {
                if !request
                    .options
                    .get("reasoning")
                    .and_then(Value::as_object)
                    .is_some_and(|options| options.contains_key("summary"))
                {
                    reasoning.remove("summary");
                }
            } else if reasoning.get("effort").and_then(Value::as_str).is_some()
                || request.api.as_ref().and_then(|api| api.reasoning) == Some(true)
            {
                reasoning.entry("summary").or_insert(json!("auto"));
            }
        }
    }
    // Effort compatibility does not veto readable summaries. Drop only our
    // generated effort; explicit provider options remain authoritative.
    if request.api.as_ref().and_then(|api| api.reasoning_effort) == Some(false)
        && !request
            .options
            .get("reasoning")
            .and_then(Value::as_object)
            .is_some_and(|options| options.contains_key("effort"))
    {
        if let Some(reasoning) = body.get_mut("reasoning").and_then(Value::as_object_mut)
        {
            reasoning.remove("effort");
            if reasoning.is_empty() {
                body.as_object_mut().unwrap().remove("reasoning");
            }
        }
    }
    if !request.options.contains_key("include") {
        if supported && body.get("reasoning").is_some_and(Value::is_object) {
            body["include"] = json!(["reasoning.encrypted_content"]);
        } else {
            body.as_object_mut().unwrap().remove("include");
        }
    }
    body
}

fn api_key_uses_responses(request: &ProviderGenerationRequest, native_openai: bool) -> bool {
    let wire = request.api.as_ref().map(|api| api.id.as_str()).unwrap_or(&request.model_id);
    (native_openai && request.model_id.contains("gpt-5.6"))
        || (wire == "gpt-6.3-astra"
            && (native_openai || request.api.as_ref().is_some_and(|api| api.npm == "@ai-sdk/openai")))
}

fn api_key_responses_endpoint(client: &OpenAiClient, request: &ProviderGenerationRequest) -> String {
    let wire = request.api.as_ref().map(|api| api.id.as_str()).unwrap_or(&request.model_id);
    if wire == "gpt-6.3-astra" {
        // Never send a different provider's key to the platform endpoint. The
        // native adapter's configured base URL remains authoritative.
        if request.provider_id == "openai" {
            if let Ok(endpoint) = std::env::var("NEOISM_AGENT_OPENAI_RESPONSES_URL") {
                return endpoint;
            }
        }
        return format!("{}/responses", client.base_url);
    }
    std::env::var("NEOISM_AGENT_OPENAI_RESPONSES_URL")
        .unwrap_or_else(|_| "https://api.openai.com/v1/responses".to_string())
}

#[cfg(test)]
#[path = "provider_xai_tests.rs"]
mod xai_tests;

#[cfg(test)]
mod tests {
    use super::*;

    fn discovery_auth(expires: u64) -> AuthInfo {
        AuthInfo::OAuth {
            access: "synthetic-access".into(),
            refresh: "do-not-refresh".into(),
            expires,
            account_id: Some("account-a".into()),
            enterprise_url: None,
            client_id: None,
        }
    }

    #[tokio::test]
    async fn optional_codex_discovery_never_waits_for_hung_http_or_refresh() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}/models", listener.local_addr().unwrap());
        let (accepted, receiver) = tokio::sync::oneshot::channel();
        let server = tokio::spawn(async move {
            let (_socket, _) = listener.accept().await.unwrap();
            let _ = accepted.send(());
            std::future::pending::<()>().await;
        });
        let client = OpenAiClient::with_base_url("http://127.0.0.1:1").unwrap();
        let first = tokio::time::timeout(
            Duration::from_millis(500),
            client.codex_models_at(
                discovery_auth(u64::MAX),
                endpoint.clone(),
                "test".into(),
            ),
        )
        .await
        .unwrap()
        .unwrap();
        assert!(first.is_none());
        tokio::time::timeout(Duration::from_secs(1), receiver)
            .await
            .unwrap()
            .unwrap();
        // Background discovery owns only the refresh gate. Cold lookups and
        // expired OAuth never wait for HTTP or initiate credential rotation.
        assert!(tokio::time::timeout(
            Duration::from_millis(500),
            client.codex_models_at(discovery_auth(1), endpoint, "test".into())
        )
        .await
        .unwrap()
        .unwrap()
        .is_none());
        server.abort();
    }

    fn seed_codex_snapshot(identity: String, age: Duration) -> CodexModelsCache {
        CodexModelsCache {
            identity,
            fetched_at: Instant::now() - age,
            ttl: CODEX_MODELS_CACHE_TTL,
            retry_after: None,
            models: Some(BTreeMap::from([("account-only-model".into(), Default::default())])),
        }
    }

    #[tokio::test]
    async fn warm_codex_readers_keep_discovered_metadata_during_refresh() {
        let client = OpenAiClient::with_base_url("http://127.0.0.1:1").unwrap();
        let endpoint = "http://127.0.0.1:1/models".to_string();
        *client.codex_models.write().await = Some(seed_codex_snapshot(
            codex_cache_identity("synthetic-access", Some("account-a"), &endpoint, "test"),
            CODEX_MODELS_CACHE_TTL + Duration::from_secs(1),
        ));
        let _refresh = client.codex_models_refresh.lock().await;
        let result = tokio::time::timeout(Duration::from_millis(500),
            client.codex_models_at(discovery_auth(u64::MAX), endpoint.clone(), "test".into()))
            .await.unwrap().unwrap().unwrap();
        assert!(result.contains_key("account-only-model"));
        // Same account label is not sufficient: a different bearer identity
        // must not borrow this snapshot while the refresh is busy.
        let mut other = discovery_auth(u64::MAX);
        if let AuthInfo::OAuth { access, .. } = &mut other { *access = "different-credential".into(); }
        assert!(client.codex_models_at(other, endpoint.clone(), "test".into()).await.unwrap().is_none());
        assert!(client.codex_models_at(discovery_auth(u64::MAX), format!("{endpoint}/other"), "test".into()).await.unwrap().is_none());
        client.codex_models.write().await.as_mut().unwrap().fetched_at = Instant::now() - CODEX_MODELS_STALE_TTL;
        assert!(client.codex_models_at(discovery_auth(u64::MAX), endpoint, "test".into()).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn failed_codex_refresh_retains_good_snapshot_without_renewing_age() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}/models", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = [0; 4096];
            socket.read(&mut request).await.unwrap();
            socket.write_all(b"HTTP/1.1 503 Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await.unwrap();
        });
        let client = OpenAiClient::with_base_url("http://127.0.0.1:1").unwrap();
        let snapshot = seed_codex_snapshot(
            codex_cache_identity("synthetic-access", Some("account-a"), &endpoint, "test"),
            CODEX_MODELS_CACHE_TTL + Duration::from_secs(1));
        let original = snapshot.fetched_at;
        *client.codex_models.write().await = Some(snapshot);
        assert!(client.codex_models_at(discovery_auth(u64::MAX), endpoint.clone(), "test".into()).await.unwrap().unwrap().contains_key("account-only-model"));
        let _finished = tokio::time::timeout(Duration::from_secs(2), client.codex_models_refresh.lock()).await.unwrap();
        let cache = client.codex_models.read().await;
        let good = cache.as_ref().unwrap();
        assert_eq!(good.fetched_at, original);
        assert!(good.retry_after.is_some());
        assert!(good.models.as_ref().unwrap().contains_key("account-only-model"));
        drop(cache);
        assert!(client.codex_models_at(discovery_auth(u64::MAX), endpoint, "test".into()).await.unwrap().unwrap().contains_key("account-only-model"));
        server.await.unwrap();
    }

    #[tokio::test]
    async fn successful_empty_codex_refresh_replaces_previous_good_models() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}/models", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = [0; 4096];
            socket.read(&mut request).await.unwrap();
            let body = r#"{"models":[]}"#;
            socket.write_all(format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).as_bytes()).await.unwrap();
        });
        let client = OpenAiClient::with_base_url("http://127.0.0.1:1").unwrap();
        *client.codex_models.write().await = Some(seed_codex_snapshot(
            codex_cache_identity("synthetic-access", Some("account-a"), &endpoint, "test"),
            CODEX_MODELS_CACHE_TTL + Duration::from_secs(1)));
        assert!(client.codex_models_at(discovery_auth(u64::MAX), endpoint.clone(), "test".into()).await.unwrap().unwrap().contains_key("account-only-model"));
        let _finished = tokio::time::timeout(Duration::from_secs(2), client.codex_models_refresh.lock()).await.unwrap();
        let resolved = client.codex_models_at(discovery_auth(u64::MAX), endpoint, "test".into()).await.unwrap();
        assert!(resolved.unwrap().is_empty());
        server.await.unwrap();
    }

    #[tokio::test]
    async fn codex_discovery_failure_is_not_a_successfully_empty_catalog() {
        let client = OpenAiClient::with_base_url("http://127.0.0.1:1").unwrap();
        let endpoint = "http://127.0.0.1:1/models".to_string();
        for models in [None, Some(BTreeMap::new())] {
            *client.codex_models.write().await = Some(CodexModelsCache {
                identity: codex_cache_identity("synthetic-access", Some("account-a"), &endpoint, "test"),
                fetched_at: Instant::now(),
                ttl: CODEX_MODELS_FAILURE_TTL,
                retry_after: None,
                models: models.clone(),
            });
            let result = client.codex_models_at(discovery_auth(u64::MAX), endpoint.clone(), "test".into()).await.unwrap();
            assert_eq!(result.is_some(), models.is_some());
            let identity = codex_cache_identity("synthetic-access", Some("account-a"), &endpoint, "test");
            let hydration = client.catalog_hydration(Some(&identity)).await;
            assert_eq!(hydration.0, if models.is_some() { "ready" } else { "retryable-error" });
            assert_eq!(client.catalog_hydration(Some("different-account")).await.0, "loading");
            assert_eq!(client.catalog_hydration(None).await, ("ready", 0));
        }
    }

    #[tokio::test]
    async fn cached_codex_metadata_precedes_expired_oauth_and_is_identity_scoped() {
        let client = OpenAiClient::with_base_url("http://127.0.0.1:1").unwrap();
        let endpoint = "http://127.0.0.1:1/models".to_string();
        *client.codex_models.write().await = Some(CodexModelsCache {
            identity: codex_cache_identity(
                "synthetic-access",
                Some("account-a"),
                &endpoint,
                "test",
            ),
            fetched_at: Instant::now(),
            ttl: CODEX_MODELS_CACHE_TTL,
            retry_after: None,
            models: Some(BTreeMap::from([("gpt-test".into(), Default::default())])),
        });
        assert!(client
            .codex_models_at(discovery_auth(1), endpoint.clone(), "test".into())
            .await
            .unwrap()
            .unwrap().contains_key("gpt-test"));
        let mut other = discovery_auth(1);
        if let AuthInfo::OAuth { account_id, .. } = &mut other {
            *account_id = Some("account-b".into());
        }
        assert!(client
            .codex_models_at(other, endpoint, "test".into())
            .await
            .unwrap()
            .is_none());
    }

    #[tokio::test]
    async fn expired_oauth_discovery_refreshes_and_converges_without_generation() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let issuer = format!("http://{}", listener.local_addr().unwrap());
        let endpoint = format!("{issuer}/models");
        let server = tokio::spawn(async move {
            for (route, body) in [
                ("/oauth/token", r#"{"access_token":"rotated-access","refresh_token":"rotated-refresh","expires_in":3600}"#),
                ("/models", r#"{"models":[{"slug":"gpt-5","visibility":"list"}]}"#),
            ] {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut request = [0; 8192];
                let size = socket.read(&mut request).await.unwrap();
                assert!(String::from_utf8_lossy(&request[..size]).contains(route));
                let response = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nContent-Type: application/json\r\nConnection: close\r\n\r\n{body}", body.len());
                socket.write_all(response.as_bytes()).await.unwrap();
            }
        });
        let path = std::env::temp_dir().join(format!("neoism-refresh-discovery-{}.json", rand::random::<u64>()));
        let store = AuthStore::from_service(Arc::new(
            neoism_agent_service_api::LocalProviderCredentialStore::new(path.clone()),
        ));
        let expired = discovery_auth(1);
        store.set("openai", expired.clone()).await.unwrap();
        let client = OpenAiClient::with_base_url("http://127.0.0.1:1").unwrap();
        let first = tokio::time::timeout(Duration::from_millis(500),
            client.codex_models_with_credentials(store.clone(), expired, endpoint.clone(), "test".into(), issuer.clone()))
            .await.unwrap().unwrap();
        assert!(first.is_none());
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            let persisted = store.get("openai").await.unwrap().unwrap();
            let models = client.codex_models_with_credentials(store.clone(), persisted,
                endpoint.clone(), "test".into(), issuer.clone()).await.unwrap();
            if models.is_some_and(|models| models.contains_key("gpt-5")) { break; }
            assert!(Instant::now() < deadline, "discovery never converged after refreshing OAuth");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let AuthInfo::OAuth { access, refresh, .. } = store.get("openai").await.unwrap().unwrap() else { panic!("OAuth disappeared") };
        assert_eq!(access, "rotated-access");
        assert_eq!(refresh, "rotated-refresh");
        tokio::time::timeout(Duration::from_secs(1), server).await.unwrap().unwrap();
        tokio::fs::remove_file(path).await.unwrap();
    }

    #[tokio::test]
    async fn oauth_refresh_deadline_includes_stalled_response_body() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let issuer = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = [0; 4096];
            let _ = socket.read(&mut request).await.unwrap();
            socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 1000\r\nContent-Type: application/json\r\n\r\n{").await.unwrap();
            std::future::pending::<()>().await;
        });
        let path = std::env::temp_dir()
            .join(format!("neoism-refresh-{}.json", rand::random::<u64>()));
        let store = AuthStore::from_service(Arc::new(
            neoism_agent_service_api::LocalProviderCredentialStore::new(path.clone()),
        ));
        store.set("openai", discovery_auth(1)).await.unwrap();
        let gate = tokio::sync::Mutex::new(());
        let result = tokio::time::timeout(
            Duration::from_secs(2),
            openai_oauth_credentials_at(
                &reqwest::Client::new(),
                &store,
                discovery_auth(1),
                &gate,
                &issuer,
                Duration::from_millis(100),
            ),
        )
        .await
        .unwrap();
        assert!(result
            .unwrap_err()
            .downcast_ref::<reqwest::Error>()
            .unwrap()
            .is_timeout());
        assert!(
            gate.try_lock().is_ok(),
            "failed HTTP must release serialization ownership"
        );
        let AuthInfo::OAuth {
            refresh, access, ..
        } = store.get("openai").await.unwrap().unwrap()
        else {
            panic!("OAuth auth changed")
        };
        assert_eq!(refresh, "do-not-refresh");
        assert_eq!(access, "synthetic-access");
        tokio::fs::remove_file(path).await.unwrap();
        server.abort();
    }

    #[test]
    fn gpt63_base_and_fast_requests_keep_wire_id_tier_and_all_advertised_efforts() {
        use crate::provider_catalog::{generation_metadata, parse_models};
        use neoism_agent_core::UserModel;
        let catalog = parse_models(include_str!("provider_gpt63_fixture.json")).unwrap();
        for id in ["gpt-6.3-astra", "gpt-6.3-astra-fast"] {
            let metadata = generation_metadata(&catalog, &UserModel {
                provider_id: "openai".into(), model_id: id.into(),
                connection_id: None, variant: None,
            });
            for effort in ["low", "medium", "high", "xhigh", "max"] {
                let mut request: ProviderGenerationRequest = serde_json::from_value(json!({
                    "providerId": "openai", "modelId": id, "variant": effort, "messages": [],
                })).unwrap();
                request.api = metadata.api.clone();
                request.options = metadata.options.clone();
                assert!(api_key_uses_responses(&request, true));
                let http = chatgpt_shared_request(&reqwest::Client::new(),
                    "https://api.openai.com/v1/responses", "synthetic-token", &request)
                    .unwrap().build().unwrap();
                assert_eq!(http.url().as_str(), "https://api.openai.com/v1/responses");
                assert_eq!(http.headers()["content-encoding"], "zstd");
                let bytes = zstd::decode_all(http.body().unwrap().as_bytes().unwrap()).unwrap();
                let body: Value = serde_json::from_slice(&bytes).unwrap();
                assert_eq!(body["model"], "gpt-6.3-astra");
                assert_eq!(body["reasoning"]["effort"], effort, "{id}/{effort}");
                assert_eq!(body["service_tier"], if id.ends_with("-fast") {
                    json!("priority")
                } else { Value::Null });
            }
        }
    }

    #[test]
    fn gpt63_api_key_routing_uses_wire_id_and_preserves_provider_host() {
        let catalog = crate::provider_catalog::parse_models(include_str!("provider_gpt63_fixture.json")).unwrap();
        let metadata = crate::provider_catalog::generation_metadata(&catalog, &neoism_agent_core::UserModel {
            provider_id: "opencode".into(), model_id: "gpt-6.3-astra".into(),
            connection_id: None, variant: None,
        });
        let mut request: ProviderGenerationRequest = serde_json::from_value(json!({
            "providerId": "opencode", "modelId": "saved-alias", "messages": [],
        })).unwrap();
        request.api = metadata.api;
        assert!(api_key_uses_responses(&request, false));
        let client = OpenAiClient::with_base_url(request.api.as_ref().unwrap().url.clone()).unwrap();
        assert_eq!(api_key_responses_endpoint(&client, &request),
            "https://opencode.ai/inference/openai/v1/responses");
        request.api.as_mut().unwrap().npm = "@ai-sdk/openai-compatible".into();
        assert!(!api_key_uses_responses(&request, false));
        request.api.as_mut().unwrap().id = "gpt-6.2-sol".into();
        assert!(!api_key_uses_responses(&request, true), "unrelated models keep their route");
    }

    #[tokio::test]
    async fn gpt63_runtime_sends_responses_not_chat_completions() {
        use futures::StreamExt;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}/v1", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut bytes = Vec::new();
            let (header_end, length) = loop {
                let mut chunk = [0; 4096];
                let count = socket.read(&mut chunk).await.unwrap();
                assert!(count > 0);
                bytes.extend_from_slice(&chunk[..count]);
                if let Some(end) = bytes.windows(4).position(|window| window == b"\r\n\r\n") {
                    let headers = std::str::from_utf8(&bytes[..end]).unwrap();
                    assert!(headers.starts_with("POST /v1/responses HTTP/1.1"));
                    let length: usize = headers.lines().find_map(|line| {
                        let (key, value) = line.split_once(':')?;
                        key.eq_ignore_ascii_case("content-length").then(|| value.trim().parse().unwrap())
                    }).unwrap();
                    break (end + 4, length);
                }
            };
            while bytes.len() < header_end + length {
                let mut chunk = [0; 4096];
                let count = socket.read(&mut chunk).await.unwrap();
                assert!(count > 0);
                bytes.extend_from_slice(&chunk[..count]);
            }
            let body: Value = serde_json::from_slice(&bytes[header_end..header_end + length]).unwrap();
            assert_eq!(body["model"], "gpt-6.3-astra");
            assert_eq!(body["reasoning"]["effort"], "max");
            assert_eq!(body["service_tier"], "priority");
            let response = "event: response.completed\ndata: {\"type\":\"response.completed\",\"response\":{\"status\":\"completed\",\"output\":[]}}\n\n";
            socket.write_all(format!("HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{response}", response.len()).as_bytes()).await.unwrap();
        });
        let auth_path = std::env::temp_dir().join(format!("neoism-gpt63-{}.json",
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        let runtime = OpenAiRuntime {
            client: OpenAiClient::with_base_url(&base).unwrap(),
            auth: Some(AuthInfo::Api { key: "synthetic-only".into(), metadata: None }),
            auth_store: AuthStore::new(auth_path),
            use_oauth_responses: false, allow_openai_env_fallback: false,
            auth_mode: ProviderAuthMode::Required,
        };
        let request: ProviderGenerationRequest = serde_json::from_value(json!({
            "providerId": "fixture-provider", "modelId": "gpt-6.3-astra-fast", "variant": "max",
            "api": {"id": "gpt-6.3-astra", "url": base, "npm": "@ai-sdk/openai", "reasoning": true},
            "options": {"service_tier": "priority"}, "messages": [],
        })).unwrap();
        let results = tokio::time::timeout(Duration::from_secs(3), runtime.stream(request).collect::<Vec<_>>())
            .await.unwrap();
        assert!(results.iter().all(Result::is_ok), "{results:?}");
        tokio::time::timeout(Duration::from_secs(1), server).await.unwrap().unwrap();
    }

    #[test]
    fn chatgpt_shared_request_targets_the_platform_api_with_session_headers_and_zstd() {
        let request: ProviderGenerationRequest = serde_json::from_value(json!({
            "providerId":"openai", "modelId":"gpt-test", "messages":[],
            "sessionId":"child", "cacheAffinity":"root",
            "headers": {"Session-Id": "caller-chosen", "x-extra": "kept"}
        }))
        .unwrap();
        let http = chatgpt_shared_request(
            &reqwest::Client::new(),
            "https://example.invalid/v1/responses",
            "shared-token",
            &request,
        )
        .unwrap()
        .build()
        .unwrap();
        let header = |name: &str| {
            let values = http.headers().get_all(name).iter().collect::<Vec<_>>();
            assert_eq!(values.len(), 1, "{name} is sent exactly once");
            values[0].to_str().unwrap().to_string()
        };
        assert_eq!(header("authorization"), "Bearer shared-token");
        assert_eq!(header("session-id"), "root");
        assert_eq!(header("thread-id"), "child");
        assert_eq!(header("x-client-request-id"), "child");
        assert_eq!(header("x-extra"), "kept");
        assert_eq!(header("content-encoding"), "zstd");
        assert!(http.headers().get("chatgpt-account-id").is_none());
        let body = zstd::decode_all(http.body().unwrap().as_bytes().unwrap()).unwrap();
        assert_eq!(serde_json::from_slice::<Value>(&body).unwrap(), responses_body(&request));
    }

    #[test]
    fn codex_prompt_cache_request_affinity() {
        let client = reqwest::Client::new();
        let mut request: ProviderGenerationRequest = serde_json::from_value(json!({
            "providerId":"openai", "modelId":"gpt-test", "messages":[],
            "sessionId":"child", "cacheAffinity":"root", "tenantId":"tenant-a",
            "workspaceId":"workspace-a", "connectionId":"connection-a"
        }))
        .unwrap();
        let wire = |request: &ProviderGenerationRequest,
                    token: &str,
                    account: Option<&str>| {
            let http = codex_request(
                &client,
                "https://example.invalid/responses",
                token,
                account,
                request,
            )
            .build()
            .unwrap();
            let body: Value =
                serde_json::from_slice(http.body().unwrap().as_bytes().unwrap()).unwrap();
            let header = http
                .headers()
                .get("session-id")
                .map(|v| v.to_str().unwrap().to_string());
            (body, header)
        };
        let (body, header) = wire(&request, "synthetic-token", Some("account-a"));
        let key = body["prompt_cache_key"].as_str().unwrap().to_string();
        assert_eq!(header.as_deref(), Some(key.as_str()));
        assert_eq!(wire(&request, "refreshed-token", Some("account-a")).0, body);
        request.session_id = Some("deep-child".into());
        assert_eq!(wire(&request, "synthetic-token", Some("account-a")).0, body);
        for field in ["tenantId", "workspaceId", "connectionId", "cacheAffinity"] {
            let mut changed = serde_json::to_value(&request).unwrap();
            changed[field] = json!("different");
            let changed = serde_json::from_value(changed).unwrap();
            assert_ne!(
                wire(&changed, "synthetic-token", Some("account-a")).0
                    ["prompt_cache_key"],
                key
            );
        }
        assert_ne!(
            wire(&request, "synthetic-token", Some("account-b")).0["prompt_cache_key"],
            key
        );
        assert_ne!(
            wire(&request, "token-a", None).0,
            wire(&request, "token-b", None).0
        );
        // Non-Codex body construction retains the prior session-key policy.
        assert_eq!(responses_body(&request)["prompt_cache_key"], "deep-child");
        assert!(!request.headers.contains_key("session-id"));
        request
            .headers
            .insert("Session-Id".into(), "conflicting".into());
        for explicit in [json!("caller-key"), Value::Null, json!("")] {
            request
                .options
                .insert("prompt_cache_key".into(), explicit.clone());
            let (body, header) = wire(&request, "synthetic-token", Some("account-a"));
            assert_eq!(body["prompt_cache_key"], explicit);
            assert_eq!(
                header.as_deref(),
                explicit.as_str().filter(|s| !s.is_empty())
            );
        }
    }

    #[test]
    fn summary_capability_is_independent_of_effort_compatibility() {
        let mut request: ProviderGenerationRequest = serde_json::from_value(json!({
            "providerId":"openai", "modelId":"future-reasoner", "variant":"high", "messages":[],
            "api":{"id":"future-reasoner","url":"","npm":"@ai-sdk/openai", "reasoning":true,"reasoningEffort":false}
        })).unwrap();
        assert_eq!(
            responses_body(&request)["reasoning"],
            json!({"summary":"auto"})
        );
        request.variant = None;
        assert_eq!(
            responses_body(&request)["reasoning"],
            json!({"summary":"auto"})
        );
        request.variant = Some("none".into());
        assert!(responses_body(&request).get("reasoning").is_none());
        request.variant = Some("high".into());
        request
            .options
            .insert("reasoning".into(), json!({"effort":"low","summary":null}));
        assert_eq!(
            responses_body(&request)["reasoning"],
            json!({"effort":"low","summary":null})
        );
        request.options.clear();
        request.api.as_mut().unwrap().reasoning = Some(false);
        assert!(responses_body(&request).get("reasoning").is_none());
    }

    #[test]
    fn effort_compatibility_is_not_a_model_reasoning_capability() {
        let mut request: ProviderGenerationRequest = serde_json::from_value(json!({
            "providerId":"openai", "modelId":"future-chat", "messages":[],
            "api":{"id":"future-chat","url":"","npm":"@ai-sdk/openai", "reasoningEffort":true}
        })).unwrap();
        assert!(responses_body(&request).get("reasoning").is_none());
        request.api.as_mut().unwrap().reasoning = Some(false);
        request.variant = Some("high".into());
        assert!(responses_body(&request).get("reasoning").is_none());
    }

    #[test]
    fn responses_options_preserve_summary_defaults_and_explicit_overrides() {
        let mut request: ProviderGenerationRequest = serde_json::from_value(json!({
            "providerId":"openai", "modelId":"future-reasoner", "variant":"high", "messages":[]
        })).unwrap();
        request
            .options
            .insert("reasoning".into(), json!({"effort":"low"}));
        assert_eq!(
            responses_body(&request)["reasoning"],
            json!({"effort":"low","summary":"auto"})
        );
        request.variant = None;
        assert_eq!(
            responses_body(&request)["reasoning"],
            json!({"effort":"low","summary":"auto"})
        );
        for summary in [json!("concise"), json!(null)] {
            request.options.insert(
                "reasoning".into(),
                json!({"effort":"high","summary":summary}),
            );
            assert_eq!(responses_body(&request)["reasoning"]["summary"], summary);
        }
        request.model_id = "gpt-5.5".into();
        request
            .options
            .insert("reasoning".into(), json!({"effort":"none"}));
        assert_eq!(
            responses_body(&request)["reasoning"],
            json!({"effort":"none"})
        );
        for disabled in [json!(null), json!(false)] {
            request.options.insert("reasoning".into(), disabled.clone());
            assert_eq!(responses_body(&request)["reasoning"], disabled);
        }
        request.options.clear();
        request.variant = Some("high".into());
        request.api = Some(neoism_agent_core::ProviderApiInfo {
            id: "openai/gpt-6.1-sol".into(),
            reasoning_effort: Some(false),
            reasoning: Some(false),
            ..Default::default()
        });
        assert!(responses_body(&request).get("reasoning").is_none());
        request.api.as_mut().unwrap().reasoning_effort = None;
        request.api.as_mut().unwrap().reasoning = Some(true);
        assert_eq!(responses_body(&request)["model"], "openai/gpt-6.1-sol");
        assert_eq!(responses_body(&request)["reasoning"]["summary"], "auto");
        request.variant = None;
        assert_eq!(
            responses_body(&request)["reasoning"],
            json!({"summary":"auto"})
        );
        assert_eq!(
            responses_body(&request)["include"],
            json!(["reasoning.encrypted_content"])
        );
        request.model_id = "arbitrary-next-reasoner".into();
        request.api.as_mut().unwrap().id = request.model_id.clone();
        assert_eq!(
            responses_body(&request)["reasoning"],
            json!({"summary":"auto"})
        );
        request
            .options
            .insert("reasoning".into(), json!({"summary":"detailed"}));
        assert_eq!(
            responses_body(&request)["reasoning"],
            json!({"summary":"detailed"})
        );
        request
            .options
            .insert("reasoning".into(), json!({"effort":"none"}));
        assert_eq!(
            responses_body(&request)["reasoning"],
            json!({"effort":"none"})
        );
    }

    #[test]
    fn codex_model_catalog_only_lists_visible_slugs() {
        let ids = listed_codex_models(
            br#"{"models":[
                {"slug":"gpt-codex","visibility":"list"},
                {"slug":"gpt-hidden","visibility":"hide"},
                {"slug":"gpt-internal"}
            ]}"#,
        )
        .unwrap();

        assert_eq!(
            ids.keys().map(String::as_str).collect::<Vec<_>>(),
            vec!["gpt-codex"]
        );
        assert!(ids["gpt-codex"].context_window.is_none());
    }

    #[test]
    fn codex_alias_sends_the_same_wire_id_used_for_account_limits() {
        let mut request: ProviderGenerationRequest = serde_json::from_value(json!({
            "providerId": "openai", "modelId": "sol-alias", "messages": []
        }))
        .unwrap();
        request.api = Some(neoism_agent_core::ProviderApiInfo {
            id: "gpt-6.1-sol".into(),
            ..Default::default()
        });
        assert_eq!(responses_body(&request)["model"], "gpt-6.1-sol");
        assert_eq!(request.model_id, "sol-alias");
    }

    #[test]
    fn codex_catalog_preserves_optional_account_limits() {
        let models = listed_codex_models(
            br#"{"models":[
            {"slug":"gpt-6.1-sol","visibility":"list","context_window":272000,
             "max_context_window":872000,"effective_context_window_percent":95},
            {"slug":"missing","visibility":"list"},
            {"slug":"null","visibility":"list","context_window":null}
        ]}"#,
        )
        .unwrap();
        let sol = &models["gpt-6.1-sol"];
        assert_eq!(sol.context_window, Some(272_000));
        assert_eq!(sol.max_context_window, Some(872_000));
        assert_eq!(sol.effective_context_window_percent, Some(95));
        assert!(models["missing"].max_context_window.is_none());
        assert!(models["null"].context_window.is_none());
    }

    #[test]
    fn codex_catalog_malformed_optional_numbers_do_not_drop_valid_models() {
        let models = listed_codex_models(br#"{"models":[
            {"slug":"valid","visibility":"list","context_window":272000,"max_context_window":872000,"effective_context_window_percent":95},
            {"slug":"bad-percent","visibility":"list","context_window":272000,"max_context_window":872000,"effective_context_window_percent":"95"},
            {"slug":"bad-window","visibility":"list","context_window":128000,"max_context_window":1.5,"effective_context_window_percent":false},
            {"slug":"overflow","visibility":"list","context_window":-1,"max_context_window":18446744073709551616,"effective_context_window_percent":[]}
        ]}"#).unwrap();
        assert_eq!(models.len(), 4);
        assert_eq!(models["valid"].effective_context_window_percent, Some(95));
        assert_eq!(models["bad-percent"].max_context_window, Some(872_000));
        assert_eq!(models["bad-percent"].effective_context_window_percent, None);
        assert_eq!(models["bad-window"].context_window, Some(128_000));
        assert_eq!(models["bad-window"].max_context_window, None);
        assert_eq!(models["overflow"].context_window, None);
        assert_eq!(models["overflow"].max_context_window, None);
    }

    #[test]
    fn codex_cache_identity_is_auth_account_and_source_specific() {
        let key = codex_cache_identity("synthetic-a", Some("account-a"), "url-a", "v1");
        for (token, account, url, version) in [
            ("synthetic-b", Some("account-a"), "url-a", "v1"),
            ("synthetic-a", Some("account-b"), "url-a", "v1"),
            ("synthetic-a", None, "url-a", "v1"),
            ("synthetic-a", Some("account-a"), "url-b", "v1"),
            ("synthetic-a", Some("account-a"), "url-a", "v2"),
        ] {
            assert_ne!(key, codex_cache_identity(token, account, url, version));
        }
        assert!(!key.contains("synthetic"));
    }

    #[test]
    fn provider_options_merge_without_overriding_structural_fields() {
        let mut body = json!({
            "model": "gpt-test",
            "messages": [],
            "stream": true,
            "temperature": 0.2
        });
        let options = BTreeMap::from([
            ("temperature".to_string(), json!(0.7)),
            ("reasoning_effort".to_string(), json!("high")),
            ("prompt_cache_key".to_string(), json!("session-1")),
            ("model".to_string(), json!("malicious")),
            ("stream".to_string(), json!(false)),
        ]);

        merge_provider_options(&mut body, &options);

        assert_eq!(body["model"], "gpt-test");
        assert_eq!(body["stream"], true);
        assert_eq!(body["temperature"], 0.7);
        assert_eq!(body["reasoning_effort"], "high");
        assert_eq!(body["prompt_cache_key"], "session-1");
    }

    #[test]
    fn chat_request_uses_gpt5_verbosity_rules() {
        let mut body = json!({});
        apply_chat_text_verbosity("openai", "gpt-5.5", None, &mut body);
        assert_eq!(body["verbosity"], "low");

        let mut configured = json!({});
        apply_chat_text_verbosity(
            "openai",
            "gpt-5.6-sol",
            Some(neoism_agent_core::TextVerbosity::High),
            &mut configured,
        );
        assert_eq!(configured["verbosity"], "high");

        for (provider, model) in [
            ("azure", "gpt-5.5"),
            ("openai", "gpt-5.3-codex"),
            ("openai", "gpt-5.2-chat-latest"),
        ] {
            let mut excluded = json!({});
            apply_chat_text_verbosity(provider, model, None, &mut excluded);
            assert!(excluded.get("verbosity").is_none(), "{provider}/{model}");
        }
    }
}

// Platform Responses API with a plain API key — the wire format the gpt-5.6
// family requires when combining function tools with reasoning effort.
fn openai_api_key_responses_stream(
    client: OpenAiClient,
    api_key: String,
    request: ProviderGenerationRequest,
) -> ProviderEventStream {
    Box::pin(async_stream::try_stream! {
        yield ProviderStreamEvent::Start;
        yield ProviderStreamEvent::StartStep;

        let endpoint = api_key_responses_endpoint(&client, &request);
        let body = responses_body(&request);
        let mut request_builder = client
            .client
            .post(&endpoint)
            .bearer_auth(api_key)
            .header("accept", "text/event-stream")
            .header("user-agent", neoism_user_agent())
            .json(&body);
        for (name, value) in &request.headers {
            request_builder = request_builder.header(name, value);
        }

        let response = request_builder
            .send()
            .await
            .context("failed to send OpenAI Responses streaming request")?;
        let status = response.status();
        let headers = response.headers().clone();
        let mut response = if status.is_success() {
            response
        } else {
            let body = response.text().await.unwrap_or_default();
            Err::<reqwest::Response, anyhow::Error>(
                ProviderError::from_response("OpenAI Responses", status, &headers, body).into(),
            )?
        };

        let mut parser = ResponsesSseParser::default();
        let mut line = Vec::new();
        while let Some(chunk) = response.chunk().await? {
            for byte in chunk {
                if byte == b'\n' {
                    let line_text = std::str::from_utf8(&line)?.to_string();
                    line.clear();
                    for event in parser.push_line(&line_text)? {
                        yield event;
                    }
                } else {
                    line.push(byte);
                }
            }
        }
        if !line.is_empty() {
            let line_text = std::str::from_utf8(&line)?.to_string();
            for event in parser.push_line(&line_text)? {
                yield event;
            }
        }
    })
}

// Only the ChatGPT OAuth backend routes prompt caches via `session-id`.
// Explicit options retain their existing override semantics, including null/empty.
fn codex_request(
    client: &reqwest::Client,
    endpoint: &str,
    access: &str,
    account_id: Option<&str>,
    request: &ProviderGenerationRequest,
) -> reqwest::RequestBuilder {
    let mut body = responses_body(request);
    if !request.options.contains_key("prompt_cache_key") {
        if let Some(affinity) = request
            .cache_affinity
            .as_deref()
            .or(request.session_id.as_deref())
            .filter(|id| !id.is_empty())
        {
            // Account IDs survive token refresh. Without one, isolate by credential
            // rather than accidentally sharing a cache across OAuth identities.
            let scope = serde_json::to_string(&(
                &request.tenant_id,
                &request.workspace_id,
                &request.connection_id,
                affinity,
            ))
            .expect("cache scope is serializable");
            body["prompt_cache_key"] = json!(codex_cache_identity(
                account_id.unwrap_or(access),
                account_id,
                endpoint,
                &scope,
            ));
        }
    }
    let mut http = client
        .post(endpoint)
        .bearer_auth(access)
        .header("accept", "text/event-stream")
        .header("originator", "neoism")
        .header("user-agent", neoism_user_agent())
        .json(&body);
    for (name, value) in &request.headers {
        // A caller cannot split the Codex header from the effective body key.
        if !name.eq_ignore_ascii_case("session-id") {
            http = http.header(name, value);
        }
    }
    if let Some(key) = body
        .get("prompt_cache_key")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        http = http.header("session-id", key);
    }
    if let Some(account_id) = account_id {
        http = http.header("ChatGPT-Account-Id", account_id);
    }
    http
}

/// Verified "Sign in with ChatGPT" wire IDs served through the platform API
/// (OpenCode's openai-chatgpt subscription catalog); Fast tiers are catalog modes.
pub(super) const CHATGPT_SHARED_MODELS: [&str; 12] = [
    "gpt-5.5",
    "gpt-5.6-luna",
    "gpt-5.6-sol",
    "gpt-5.6-terra",
    "gpt-6-astra",
    "gpt-6-luna",
    "gpt-6-sol",
    "gpt-6.1-sol",
    "gpt-6.1-terra",
    "gpt-6.2-astra",
    "gpt-6.2-sol",
    // Verified in models.opencode.ai's openai-chatgpt subscription catalog.
    // Its advertised Fast mode uses this same wire ID with priority service.
    "gpt-6.3-astra",
];

/// A "Sign in with ChatGPT" request: the platform Responses API with the shared-plan token.
/// It carries the Codex client's session headers, from which ChatGPT derives prompt-cache
/// affinity, and a zstd body: this sign-in rejects uncompressed bodies over about 1 MiB.
fn chatgpt_shared_request(
    client: &reqwest::Client,
    endpoint: &str,
    access: &str,
    request: &ProviderGenerationRequest,
) -> anyhow::Result<reqwest::RequestBuilder> {
    const SESSION_HEADERS: [&str; 3] = ["session-id", "thread-id", "x-client-request-id"];
    let body = serde_json::to_vec(&responses_body(request))?;
    let mut http = client
        .post(endpoint)
        .bearer_auth(access)
        .header("accept", "text/event-stream")
        .header("content-type", "application/json")
        .header("content-encoding", "zstd")
        .header("user-agent", neoism_user_agent());
    for (name, value) in &request.headers {
        if !SESSION_HEADERS.iter().any(|header| name.eq_ignore_ascii_case(header)) {
            http = http.header(name, value);
        }
    }
    if let Some(session) = request.session_id.as_deref().filter(|id| !id.is_empty()) {
        let affinity = request
            .cache_affinity
            .as_deref()
            .filter(|id| !id.is_empty())
            .unwrap_or(session);
        http = http
            .header("session-id", affinity)
            .header("thread-id", session)
            .header("x-client-request-id", session);
    }
    Ok(http.body(zstd::encode_all(body.as_slice(), 3)?))
}

fn openai_oauth_responses_stream(
    client: OpenAiClient,
    auth_store: AuthStore,
    auth: Option<AuthInfo>,
    request: ProviderGenerationRequest,
) -> ProviderEventStream {
    Box::pin(async_stream::try_stream! {
        let auth = auth.ok_or_else(|| anyhow::anyhow!(
            "OpenAI OAuth Responses stream requested without OAuth credentials"
        ))?;
        let (access, account_id, token_sharing) =
            openai_oauth_session(&client.client, &auth_store, auth).await?;

        yield ProviderStreamEvent::Start;
        yield ProviderStreamEvent::StartStep;

        let request_builder = if token_sharing {
            let endpoint = std::env::var("NEOISM_AGENT_OPENAI_RESPONSES_URL")
                .unwrap_or_else(|_| "https://api.openai.com/v1/responses".to_string());
            chatgpt_shared_request(&client.client, &endpoint, &access, &request)?
        } else {
            let endpoint = std::env::var("NEOISM_AGENT_OPENAI_CODEX_RESPONSES_URL")
                .unwrap_or_else(|_| CODEX_RESPONSES_ENDPOINT.to_string());
            codex_request(&client.client, &endpoint, &access, account_id.as_deref(), &request)
        };

        let response = request_builder
            .send()
            .await
            .context("failed to send OpenAI OAuth Responses streaming request")?;
        let status = response.status();
        let headers = response.headers().clone();
        let mut response = if status.is_success() {
            response
        } else {
            let body = response.text().await.unwrap_or_default();
            Err::<reqwest::Response, anyhow::Error>(
                ProviderError::from_response("OpenAI OAuth Responses", status, &headers, body)
                    .into(),
            )?
        };

        let mut parser = ResponsesSseParser::default();
        let mut line = Vec::new();
        while let Some(chunk) = response.chunk().await? {
            for byte in chunk {
                if byte == b'\n' {
                    let line_text = std::str::from_utf8(&line)?.to_string();
                    line.clear();
                    for event in parser.push_line(&line_text)? {
                        yield event;
                    }
                } else {
                    line.push(byte);
                }
            }
        }
        if !line.is_empty() {
            let line_text = std::str::from_utf8(&line)?.to_string();
            for event in parser.push_line(&line_text)? {
                yield event;
            }
        }
    })
}

/// The access token and account for the Codex ChatGPT service. A "Sign in with ChatGPT"
/// credential cannot call that service, so callers that need it are told to reconnect.
pub(super) async fn openai_oauth_credentials(
    client: &reqwest::Client,
    auth_store: &AuthStore,
    auth: AuthInfo,
) -> anyhow::Result<(String, Option<String>)> {
    let (access, account_id, token_sharing) =
        openai_oauth_session(client, auth_store, auth).await?;
    anyhow::ensure!(
        !token_sharing,
        "This is unavailable with Sign in with ChatGPT; connect OpenAI with a Codex sign-in or an API key"
    );
    Ok((access, account_id))
}

/// The current access token, its Codex account, and whether it is a token-sharing credential.
async fn openai_oauth_session(
    client: &reqwest::Client,
    auth_store: &AuthStore,
    auth: AuthInfo,
) -> anyhow::Result<(String, Option<String>, bool)> {
    // Refresh tokens rotate. Usage polling and generation can race with the
    // same expired snapshot; serialize refreshes and re-read the exact scoped
    // connection before exchanging a token. Never refresh a stale snapshot.
    let issuer = std::env::var("NEOISM_AGENT_OPENAI_OAUTH_ISSUER")
        .unwrap_or_else(|_| OPENAI_OAUTH_ISSUER.to_string());
    openai_oauth_credentials_at(
        client,
        auth_store,
        auth,
        &REFRESH_LOCK,
        &issuer,
        Duration::from_secs(15),
    )
    .await
}

async fn openai_oauth_credentials_at(
    client: &reqwest::Client,
    auth_store: &AuthStore,
    auth: AuthInfo,
    refresh_lock: &tokio::sync::Mutex<()>,
    issuer: &str,
    timeout: Duration,
) -> anyhow::Result<(String, Option<String>, bool)> {
    if let AuthInfo::OAuth {
        access,
        account_id,
        expires,
        client_id,
        ..
    } = &auth
    {
        if !should_refresh_oauth(*expires) {
            return Ok((access.clone(), account_id.clone(), client_id.is_some()));
        }
    } else {
        anyhow::bail!("OpenAI OAuth credentials are required")
    }
    let _refresh_guard = tokio::time::timeout(timeout, refresh_lock.lock())
        .await
        .context("timed out waiting for OpenAI OAuth refresh")?;
    let auth = auth_store
        .get("openai")
        .await?
        .ok_or_else(|| anyhow::anyhow!("OpenAI account is no longer connected"))?;
    let AuthInfo::OAuth {
        refresh,
        access,
        expires,
        account_id,
        enterprise_url,
        client_id,
    } = auth
    else {
        anyhow::bail!("OpenAI OAuth credentials are required")
    };
    if !should_refresh_oauth(expires) {
        return Ok((access, account_id, client_id.is_some()));
    }
    let refreshed = match &client_id {
        // A token-sharing credential refreshes against the client it registered.
        Some(client_id) => {
            crate::provider_auth::refresh_chatgpt(client, issuer, timeout, &refresh, client_id)
                .await?
        }
        None => {
            refresh_openai_oauth_at(client, issuer, timeout, &refresh, account_id, enterprise_url)
                .await?
        }
    };
    // Keep serialization through persistence of the rotated token. Do not
    // wrap exchange + credential mutation in one timeout/retry: cancellation
    // after a successful exchange must not blindly re-use the old token.
    auth_store.set("openai", refreshed.clone()).await?;
    let AuthInfo::OAuth {
        access,
        account_id,
        client_id,
        ..
    } = refreshed
    else {
        unreachable!("refresh returns OAuth auth")
    };
    Ok((access, account_id, client_id.is_some()))
}

#[derive(Debug, Deserialize)]
struct OpenAiOAuthRefreshResponse {
    access_token: String,
    refresh_token: Option<String>,
    expires_in: Option<u64>,
    id_token: Option<String>,
}

async fn refresh_openai_oauth_at(
    client: &reqwest::Client,
    issuer: &str,
    timeout: Duration,
    refresh_token: &str,
    previous_account_id: Option<String>,
    enterprise_url: Option<String>,
) -> anyhow::Result<AuthInfo> {
    // OpenAI's /oauth/token endpoint expects the refresh_token grant as JSON
    // (the authorization_code grant uses form-encoding, but refresh does not).
    // This mirrors codex's `request_chatgpt_token_refresh`; sending this body
    // form-encoded is rejected, which silently breaks auto-refresh.
    let mut response = client
        .post(format!("{issuer}/oauth/token"))
        // reqwest's total request deadline includes response body consumption.
        .timeout(timeout)
        .header("content-type", "application/json")
        .json(&json!({
            "client_id": OPENAI_OAUTH_CLIENT_ID,
            "grant_type": "refresh_token",
            "refresh_token": refresh_token,
        }))
        .send()
        .await?
        .error_for_status()?;
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        if body.len().saturating_add(chunk.len()) > 64 * 1024 {
            anyhow::bail!("OpenAI OAuth refresh response exceeded size limit");
        }
        body.extend_from_slice(&chunk);
    }
    let response: OpenAiOAuthRefreshResponse = serde_json::from_slice(&body)?;
    let account_id = response
        .id_token
        .as_deref()
        .and_then(extract_account_id_from_jwt)
        .or_else(|| extract_account_id_from_jwt(&response.access_token))
        .or(previous_account_id);
    Ok(AuthInfo::OAuth {
        refresh: response
            .refresh_token
            .filter(|token| !token.is_empty())
            .unwrap_or_else(|| refresh_token.to_string()),
        access: response.access_token,
        expires: now_millis()
            .saturating_add(response.expires_in.unwrap_or(3_600) * 1_000),
        account_id,
        enterprise_url,
        client_id: None,
    })
}

fn should_refresh_oauth(expires: u64) -> bool {
    expires != 0 && expires <= now_millis().saturating_add(OAUTH_REFRESH_MARGIN_MS)
}

fn now_millis() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .try_into()
        .unwrap_or(u64::MAX)
}

fn extract_account_id_from_jwt(token: &str) -> Option<String> {
    use base64::Engine;

    let payload = token.split('.').nth(1)?;
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(payload)
        .ok()?;
    let claims: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
    claims
        .get("chatgpt_account_id")
        .and_then(serde_json::Value::as_str)
        .or_else(|| {
            claims
                .get("https://api.openai.com/auth")
                .and_then(|value| value.get("chatgpt_account_id"))
                .and_then(serde_json::Value::as_str)
        })
        .or_else(|| {
            claims
                .get("organizations")
                .and_then(serde_json::Value::as_array)
                .and_then(|items| items.first())
                .and_then(|item| item.get("id"))
                .and_then(serde_json::Value::as_str)
        })
        .map(ToOwned::to_owned)
}
