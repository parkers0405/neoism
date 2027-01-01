use std::collections::{hash_map::DefaultHasher, BTreeMap, BTreeSet};
use std::hash::{Hash, Hasher};
use std::path::PathBuf;
use std::sync::{Arc, atomic::{AtomicU64, Ordering}};
use std::time::{Duration, SystemTime};

use anyhow::Context;
use neoism_agent_core::{
    ModelCacheCost, ModelCost, ModelInfo, ModelLimit, ModelStatus, ProviderApiInfo,
    ProviderAuthMode, ProviderCapabilities, ProviderConfig, ProviderInfo,
    ProviderInterleaved, ProviderModalities, ProviderModelConfig, ProviderSource,
    UserModel,
};
use serde::Deserialize;
use serde_json::Value;
use tokio::sync::{Mutex, RwLock};

use crate::provider::provider_api_supported;

const DEFAULT_SOURCE: &str = "https://models.dev";
const CACHE_TTL: Duration = Duration::from_secs(5 * 60);
// Conservative fallback from Codex's bundled models-manager/models.json.
// Only account-scoped /models metadata can authorize a larger window;
// platform API and Copilot catalogs are not subscription-limit authorities.
const CODEX_OPENAI_CONTEXT_LIMIT: u64 = 272_000;
// Conservative upstream allowance when the optional percentage is missing or
// invalid. Account metadata currently advertises 95; never assume 100 instead.
const CODEX_EFFECTIVE_CONTEXT_PERCENT: u64 = 95;

#[derive(Clone, Debug, Default, Deserialize)]
pub struct CodexModelMetadata {
    #[serde(default, deserialize_with = "optional_metadata_u64")]
    pub context_window: Option<u64>,
    #[serde(default, deserialize_with = "optional_metadata_u64")]
    pub max_context_window: Option<u64>,
    #[serde(default, deserialize_with = "optional_metadata_u64")]
    pub effective_context_window_percent: Option<u64>,
}

#[derive(Clone, Debug, Default)]
pub struct GenerationMetadata {
    pub api: Option<ProviderApiInfo>,
    pub auth_env: Vec<String>,
    pub limit: Option<ModelLimit>,
    pub cost: Option<ModelCost>,
    pub options: BTreeMap<String, Value>,
    pub headers: BTreeMap<String, String>,
}

// A malformed optional limit must not discard the whole authenticated catalog
// (or the other valid fields). Strings, negatives, floats and overflow are absent.
fn optional_metadata_u64<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<u64>, D::Error> {
    Ok(Value::deserialize(deserializer)?.as_u64())
}

#[derive(Clone, Debug, Default)]
pub enum OpenAiModelAccess {
    #[default]
    Api,
    Codex(BTreeMap<String, CodexModelMetadata>),
    /// "Sign in with ChatGPT" (shared-plan token): a fixed model list with no
    /// account metadata. Limits follow the plan's per-model input windows, not
    /// Codex's fallback context and effective-percent allowance.
    ChatGpt(BTreeSet<String>),
    /// Optional discovery is pending or failed, not a successful empty catalog.
    CodexPending,
}

#[derive(Clone)]
struct Hydration {
    source: &'static str,
    state: &'static str,
    next: std::time::Instant,
    failures: u32,
    revision: u64,
}

impl Default for Hydration {
    fn default() -> Self {
        Self { source: "bundled", state: "loading", next: std::time::Instant::now(), failures: 0, revision: 0 }
    }
}

#[derive(Clone)]
pub struct ProviderCatalog {
    source: String,
    path_override: Option<PathBuf>,
    cache_path: PathBuf,
    client: reqwest::Client,
    cached: Arc<RwLock<Option<Vec<ProviderInfo>>>>,
    cold_load_gate: Arc<Mutex<()>>,
    refresh_gate: Arc<Mutex<()>>,
    configured: Arc<BTreeMap<String, ProviderConfig>>,
    discovered: Arc<RwLock<BTreeMap<String, (std::time::Instant, Vec<String>)>>>,
    discovery_gate: Arc<Mutex<()>>,
    hydration: Arc<RwLock<Hydration>>,
    discovery_failed: Arc<RwLock<BTreeMap<String, bool>>>,
    revisions: Arc<Mutex<BTreeMap<String, (String, u64)>>>,
    revision: Arc<AtomicU64>,
}

impl ProviderCatalog {
    #[cfg(test)]
    pub(crate) fn with_test_source(source: String, cache_path: PathBuf) -> Self {
        let mut catalog = Self::from_env_with_config(BTreeMap::new());
        catalog.source = source;
        catalog.path_override = None;
        catalog.cache_path = cache_path;
        catalog
    }
    pub fn from_env_with_config(configured: BTreeMap<String, ProviderConfig>) -> Self {
        let source = std::env::var("NEOISM_AGENT_MODELS_URL")
            .unwrap_or_else(|_| DEFAULT_SOURCE.to_string());
        let cache_path = crate::default_cache_dir().join(if source == DEFAULT_SOURCE {
            "models.json".to_string()
        } else {
            format!("models-{}.json", stable_hash(&source))
        });
        Self {
            source,
            path_override: std::env::var("NEOISM_AGENT_MODELS_PATH")
                .ok()
                .map(PathBuf::from),
            cache_path,
            client: reqwest::Client::new(),
            cached: Arc::new(RwLock::new(None)),
            cold_load_gate: Arc::new(Mutex::new(())),
            refresh_gate: Arc::new(Mutex::new(())),
            configured: Arc::new(configured),
            discovered: Arc::new(RwLock::new(BTreeMap::new())),
            discovery_gate: Arc::new(Mutex::new(())),
            hydration: Arc::new(RwLock::new(Hydration::default())),
            discovery_failed: Arc::new(RwLock::new(BTreeMap::new())),
            revisions: Arc::new(Mutex::new(BTreeMap::new())),
            revision: Arc::new(AtomicU64::new(0)),
        }
    }

    pub async fn providers_for_access(
        &self,
        access: &OpenAiModelAccess,
        restrict_to_listed: bool,
    ) -> anyhow::Result<Vec<ProviderInfo>> {
        let raw = self.providers().await?;
        Ok(effective_catalog_with_config(
            &raw,
            access,
            &self.configured,
            restrict_to_listed,
        ))
    }

    pub async fn providers(&self) -> anyhow::Result<Vec<ProviderInfo>> {
        if let Some(providers) = self.cached.read().await.as_ref().cloned() {
            self.schedule_refresh();
            return self.apply_configured(providers).await;
        }

        // Only the first cache miss performs disk/network work. Other callers
        // wait for that result instead of launching duplicate catalog fetches.
        let _load = self.cold_load_gate.lock().await;
        if let Some(providers) = self.cached.read().await.as_ref().cloned() {
            self.schedule_refresh();
            return self.apply_configured(providers).await;
        }
        let (providers, refresh_stale) = self.load().await?;
        *self.cached.write().await = Some(providers.clone());
        if refresh_stale {
            self.schedule_refresh();
        }
        self.apply_configured(providers).await
    }

    async fn apply_configured(
        &self,
        mut providers: Vec<ProviderInfo>,
    ) -> anyhow::Result<Vec<ProviderInfo>> {
        self.schedule_discovery();
        for (provider_id, config) in self.configured.iter() {
            let existing = providers
                .iter()
                .position(|provider| provider.id == *provider_id);
            let xai = provider_id == "xai";
            let auth = configured_auth(provider_id, config, existing.is_some());
            let configured_url = config
                .options
                .base_url
                .as_deref()
                .map(|url| if xai { url.trim() } else { url })
                .filter(|url| !xai || !url.is_empty());
            let base_url = configured_url
                .map(str::to_owned)
                .or_else(|| {
                    existing.and_then(|index| {
                        providers[index]
                            .models
                            .values()
                            .find(|model| !xai || model.api.id != GROK_5)
                            .map(|model| model.api.url.clone())
                    })
                })
                .or_else(|| xai.then(xai_base_url))
                .unwrap_or_default()
                .trim_end_matches('/')
                .to_string();
            let default_npm = if xai { "@ai-sdk/xai" } else { "@ai-sdk/openai-compatible" };
            let npm = config.npm.clone().unwrap_or_else(|| default_npm.into());
            let mut provider = existing
                .map(|index| providers.remove(index))
                .unwrap_or_else(|| ProviderInfo {
                    id: provider_id.clone(),
                    name: config.name.clone().unwrap_or_else(|| provider_id.clone()),
                    source: ProviderSource::Config,
                    env: Vec::new(),
                    key: None,
                    options: BTreeMap::new(),
                    models: BTreeMap::new(),
                });
            if let Some(name) = &config.name {
                provider.name = name.clone();
            }
            if !config.env.is_empty() {
                provider.env = config.env.clone();
            } else if xai && provider.env.is_empty() {
                provider.env.push("XAI_API_KEY".into());
            }

            if config.discover_models && !base_url.is_empty() {
                let discovered = self
                    .discovered
                    .read()
                    .await
                    .get(&base_url)
                    .map(|(_, ids)| ids.clone())
                    .unwrap_or_default();
                for model_id in discovered {
                    provider.models.entry(model_id.clone()).or_insert_with(|| {
                        local_model(
                            provider_id,
                            &model_id,
                            &model_id,
                            &base_url,
                            &npm,
                            auth,
                            config.compatibility.stream_usage,
                            config.compatibility.reasoning_effort,
                            None,
                        )
                    });
                }
            }
            for (model_id, model_config) in &config.models {
                let wire_id = model_config.id.as_deref().unwrap_or(model_id);
                let model =
                    provider.models.entry(model_id.clone()).or_insert_with(|| {
                        local_model(
                            provider_id,
                            model_id,
                            wire_id,
                            &base_url,
                            &npm,
                            auth,
                            config.compatibility.stream_usage,
                            config.compatibility.reasoning_effort,
                            Some(model_config),
                        )
                    });
                // A limit/name override must not change an existing xAI model's route.
                let model_url = if xai && configured_url.is_none() && wire_id == GROK_5 && model_id != GROK_5 {
                    grok_5_base_url()
                } else if xai && configured_url.is_none() && (model.api.id != GROK_5 || wire_id == GROK_5) {
                    model.api.url.clone()
                } else {
                    base_url.clone()
                };
                let model_npm = if xai && config.npm.is_none() {
                    model.api.npm.clone()
                } else {
                    npm.clone()
                };
                apply_model_config(
                    model,
                    provider_id,
                    model_id,
                    &model_url,
                    &model_npm,
                    auth,
                    config.compatibility.stream_usage,
                    config.compatibility.reasoning_effort,
                    model_config,
                );
            }
            for model in provider.models.values_mut() {
                if !base_url.is_empty() && (!xai || configured_url.is_some()) {
                    model.api.url = base_url.clone();
                }
                if config.npm.is_some() {
                    model.api.npm = npm.clone();
                }
                model.api.auth = auth;
                model.api.stream_usage = Some(config.compatibility.stream_usage);
                // Grok 5 uses Responses effort, not the opt-in Chat compatibility field.
                model.api.reasoning_effort = Some((xai && model.api.id == GROK_5)
                    || config.compatibility.reasoning_effort);
            }
            providers.push(provider);
        }
        Ok(providers)
    }

    // Catalog reads never wait on optional configured endpoints. One background
    // pass owns discovery; explicit configured models remain available meanwhile.
    fn schedule_discovery(&self) {
        let Ok(gate) = self.discovery_gate.clone().try_lock_owned() else {
            return;
        };
        let catalog = self.clone();
        tokio::spawn(async move {
            let _gate = gate;
            let providers = catalog.cached.read().await.clone().unwrap_or_default();
            for (id, config) in catalog.configured.iter() {
                if !config.discover_models {
                    continue;
                }
                let existing = providers.iter().find(|provider| provider.id == *id);
                let auth = configured_auth(id, config, existing.is_some());
                let url = config.options.base_url.clone().or_else(|| {
                    existing
                        .and_then(|provider| provider.models.values().next())
                        .map(|model| model.api.url.clone())
                });
                if let Some(url) = url.filter(|url| !url.is_empty()) {
                    catalog
                        .discover_model_ids(url.trim_end_matches('/'), auth)
                        .await;
                }
            }
        });
    }

    async fn discover_model_ids(
        &self,
        base_url: &str,
        auth: ProviderAuthMode,
    ) -> Vec<String> {
        const TTL: Duration = Duration::from_secs(60);
        if let Some((loaded, models)) = self.discovered.read().await.get(base_url) {
            if loaded.elapsed() < TTL {
                return models.clone();
            }
        }
        // Stored credentials are intentionally unavailable to catalog discovery.
        // Authenticated endpoints should declare models manually.
        if auth == ProviderAuthMode::Required {
            return Vec::new();
        }
        let discovered = async {
            let response = self
                .client
                .get(format!("{base_url}/models"))
                .timeout(Duration::from_secs(3))
                .send()
                .await?
                .error_for_status()?;
            if response
                .content_length()
                .is_some_and(|length| length > 1_048_576)
            {
                anyhow::bail!("local model catalog is too large");
            }
            let bytes = response.bytes().await?;
            if bytes.len() > 1_048_576 {
                anyhow::bail!("local model catalog is too large");
            }
            let payload: OpenAiModelsResponse = serde_json::from_slice(&bytes)?;
            let mut ids = payload
                .data
                .into_iter()
                .map(|model| model.id)
                .filter(|id| !id.trim().is_empty() && id.len() <= 512)
                .take(512)
                .collect::<Vec<_>>();
            ids.sort();
            ids.dedup();
            Ok::<_, anyhow::Error>(ids)
        }
        .await;
        match discovered {
            Ok(ids) => {
                self.discovered.write().await.insert(
                    base_url.to_string(),
                    (std::time::Instant::now(), ids.clone()),
                );
                self.discovery_failed.write().await.insert(base_url.to_string(), false);
                ids
            }
            Err(_) => {
                tracing::debug!("local model discovery unavailable");
                let mut cache = self.discovered.write().await;
                let ids = cache
                    .get(base_url)
                    .map(|(_, ids)| ids.clone())
                    .unwrap_or_default();
                cache.insert(
                    base_url.to_string(),
                    (std::time::Instant::now(), ids.clone()),
                );
                drop(cache);
                self.discovery_failed.write().await.insert(base_url.to_string(), true);
                ids
            }
        }
    }

    async fn refresh_owned(&self) -> anyhow::Result<()> {
        {
            let mut status = self.hydration.write().await;
            status.state = "loading";
            status.revision += 1;
        }
        let fetched = async {
            let raw = self.fetch_api().await?;
            let providers = parse_models_async(raw.clone()).await?;
            // Memory is authoritative for this runtime. Persistence is best effort;
            // a read-only cache must not discard successfully hydrated metadata.
            *self.cached.write().await = Some(providers);
            {
                let mut status = self.hydration.write().await;
                status.source = "network";
                status.state = "ready";
                status.failures = 0;
                status.next = std::time::Instant::now() + CACHE_TTL;
                status.revision += 1;
            }
            if write_cache_async(self.cache_path.clone(), raw).await.is_err() {
                tracing::debug!("model catalog persistence unavailable");
            }
            Ok::<_, anyhow::Error>(())
        }.await;
        if fetched.is_err() {
            let mut status = self.hydration.write().await;
            status.failures = status.failures.saturating_add(1);
            status.state = "retryable-error";
            status.next = std::time::Instant::now()
                + Duration::from_secs((1u64 << status.failures.min(6)).min(60));
            status.revision += 1;
        }
        fetched
    }

    #[cfg(test)]
    pub async fn refresh(&self, force: bool) -> anyhow::Result<()> {
        let _refresh = self.refresh_gate.lock().await;
        if !force && self.hydration.read().await.next > std::time::Instant::now() {
            return Ok(());
        }
        self.refresh_owned().await
    }

    async fn load(&self) -> anyhow::Result<(Vec<ProviderInfo>, bool)> {
        if let Some(path) = &self.path_override {
            if let Some(raw) = read_to_string_async(path.clone()).await {
                if let Ok(providers) = parse_models_async(raw).await {
                    let mut status = self.hydration.write().await;
                    status.source = "override";
                    status.state = "ready";
                    status.next = std::time::Instant::now() + CACHE_TTL;
                    status.revision += 1;
                    return Ok((providers, false));
                }
            }
        }

        if let Some(raw) = read_to_string_async(self.cache_path.clone()).await {
            if let Ok(providers) = parse_models_async(raw).await {
                let refresh_stale = !self.cache_fresh().await && !fetch_disabled();
                let mut status = self.hydration.write().await;
                status.source = "disk";
                status.state = "ready";
                status.next = std::time::Instant::now() + if refresh_stale { Duration::ZERO } else { CACHE_TTL };
                status.revision += 1;
                return Ok((providers, refresh_stale));
            }
        }

        // First run/offline/corrupt cache: auth metadata must not depend on
        // models.dev. Fetch richer metadata in the background, never on /connect.
        Ok((
            parse_models_async(include_str!("provider_catalog_fallback.json").to_string()).await?,
            !fetch_disabled(),
        ))
    }

    async fn fetch_api(&self) -> anyhow::Result<String> {
        let mut response = self
            .client
            .get(format!("{}/api.json", self.source.trim_end_matches('/')))
            .header(
                reqwest::header::USER_AGENT,
                format!("neoism-agent/{}", env!("CARGO_PKG_VERSION")),
            )
            .timeout(Duration::from_secs(10))
            .send()
            .await?
            .error_for_status()?;
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await? {
            if bytes.len().saturating_add(chunk.len()) > 32 * 1024 * 1024 {
                anyhow::bail!("model catalog exceeds size limit");
            }
            bytes.extend_from_slice(&chunk);
        }
        Ok(String::from_utf8(bytes)?)
    }

    async fn cache_fresh(&self) -> bool {
        tokio::fs::metadata(&self.cache_path)
            .await
            .ok()
            .and_then(|metadata| metadata.modified().ok())
            .and_then(|modified| SystemTime::now().duration_since(modified).ok())
            .map(|age| age < CACHE_TTL)
            .unwrap_or(false)
    }

    fn schedule_refresh(&self) {
        if fetch_disabled() { return; }
        // Acquire before spawning: warm reads must not queue refresh tasks.
        let Ok(gate) = self.refresh_gate.clone().try_lock_owned() else { return; };
        let catalog = self.clone();
        tokio::spawn(async move {
            let _gate = gate;
            let status = catalog.hydration.read().await.clone();
            if status.source == "override" || status.next > std::time::Instant::now() { return; }
            if catalog.refresh_owned().await.is_err() {
                tracing::debug!("background model catalog refresh unavailable");
            }
        });
    }

    /// Only opaque scope fingerprints are retained. Account models never enter
    /// the global raw catalog; the public contract contains no identity or URL.
    pub(crate) async fn catalog_status(
        &self,
        scope: &str,
        access: &OpenAiModelAccess,
        oauth: (&str, u64),
    ) -> Value {
        let base = self.hydration.read().await.clone();
        let mut state = base.state;
        let mut retry = if state == "retryable-error" {
            base.next.saturating_duration_since(std::time::Instant::now()).as_millis() as u64
        } else { 0 };
        if base.source == "bundled" && fetch_disabled() {
            state = "retryable-error";
            retry = 60_000;
        }
        let discovery = self.discovery_failed.read().await;
        let raw = self.cached.read().await;
        for (id, config) in self.configured.iter().filter(|(_, c)| c.discover_models) {
            let existing = raw.as_ref().and_then(|p| p.iter().find(|p| p.id == *id));
            let auth = configured_auth(id, config, existing.is_some());
            // Authenticated discovery is deliberately unsupported, not pending.
            if auth == ProviderAuthMode::Required { continue; }
            let url = config.options.base_url.as_deref().or_else(|| existing.and_then(|p| p.models.values().next()).map(|m| m.api.url.as_str()));
            if let Some(url) = url.filter(|u| !u.is_empty()) {
                match discovery.get(url.trim_end_matches('/')) {
                    Some(true) => { state = "retryable-error"; retry = retry.max(60_000); }
                    None if state == "ready" => state = "loading",
                    _ => {}
                }
            }
        }
        let discovery_fingerprint = stable_hash(&format!("{discovery:?}"));
        drop(raw);
        drop(discovery);
        if oauth.0 == "retryable-error" {
            state = "retryable-error";
            retry = retry.max(oauth.1);
        }
        if (oauth.0 == "loading" || matches!(access, OpenAiModelAccess::CodexPending)) && state == "ready" {
            state = "loading";
        }
        // Include data as well as state: newly discovered IDs/limits must advance
        // revision even if a polling client misses the intermediate loading state.
        let local = self.discovered.read().await;
        let local_ids = local.iter().map(|(k, (_, ids))| (k, ids)).collect::<BTreeMap<_, _>>();
        let fingerprint = stable_hash(&format!("{}:{state}:{}:{}:{discovery_fingerprint}:{access:?}:{local_ids:?}", base.source, base.revision, oauth.0));
        drop(local);
        let key = stable_hash(scope);
        let mut revisions = self.revisions.lock().await;
        let revision = match revisions.get(&key) {
            Some((old, revision)) if old == &fingerprint => *revision,
            _ => {
                let revision = self.revision.fetch_add(1, Ordering::Relaxed) + 1;
                if revisions.len() >= 1024 { revisions.clear(); }
                revisions.insert(key, (fingerprint, revision));
                revision
            }
        };
        let mut value = serde_json::json!({
            "source": base.source, "state": state, "revision": revision,
            "retryAfterMs": if state == "loading" { 500 } else { retry },
        });
        if state == "retryable-error" {
            value["message"] = Value::String("Model metadata unavailable; retrying".into());
        }
        value
    }
}

async fn parse_models_async(raw: String) -> anyhow::Result<Vec<ProviderInfo>> {
    tokio::task::spawn_blocking(move || parse_models(&raw))
        .await
        .context("model catalog parser task failed")?
}

pub(crate) fn parse_models(raw: &str) -> anyhow::Result<Vec<ProviderInfo>> {
    let mut providers: BTreeMap<String, ModelsDevProvider> =
        serde_json::from_str(raw).context("failed to parse models.dev catalog")?;
    // All snapshots (including the embedded fallback) pass here before user overrides.
    // This is catalog metadata, not a claim about the connected team's entitlement.
    if let Some(xai) = providers.values_mut().find(|provider| provider.id == "xai") {
        let mut found = xai.models.contains_key(GROK_5);
        xai.models.retain(|key, model| {
            if key == GROK_5 || model.id != GROK_5 {
                return true;
            }
            // Some snapshots key the same wire ID under an alias.
            let keep = !found;
            found = true;
            keep
        });
        if !found {
            // https://docs.x.ai/developers/grok-5-beta. Base promotional rates only:
            // the catalog's 200k tier cannot express the 256k prompt threshold.
            xai.models.insert(GROK_5.into(), serde_json::from_value(serde_json::json!({
                "id": GROK_5, "name": "Grok 5 Beta",
                "family": "grok-5", "release_date": "",
                "attachment": true, "reasoning": true, "tool_call": true,
                "modalities": {"input": ["text", "image"], "output": ["text"]},
                "limit": {"context": 576000, "output": 128000},
                "cost": {"input": 1.0, "cache_read": 0.1, "output": 3.0},
                "provider": {"npm": "@ai-sdk/xai"}
            }))?);
        }
    }
    let mut providers = providers
        .into_values()
        .map(from_models_dev_provider)
        .collect::<Vec<_>>();
    providers.push(claude_code_provider());
    Ok(providers)
}

fn claude_code_provider() -> ProviderInfo {
    let base_url = std::env::var("CLAUDE_CODE_PROXY_URL")
        .unwrap_or_else(|_| "http://127.0.0.1:3456/v1".to_string());
    let mut models = BTreeMap::new();
    for (id, name, context, output, reasoning) in [
        (
            "claude-sonnet-5",
            "Claude Sonnet 5 (Claude Code)",
            200_000,
            64_000,
            true,
        ),
        (
            "claude-sonnet-4-6",
            "Claude Sonnet 4.6 (Claude Code)",
            200_000,
            64_000,
            true,
        ),
        (
            "claude-opus-4-6",
            "Claude Opus 4.6 (Claude Code)",
            200_000,
            32_000,
            true,
        ),
        (
            "claude-opus-4-7",
            "Claude Opus 4.7 (Claude Code)",
            200_000,
            32_000,
            true,
        ),
        (
            "claude-opus-4-8",
            "Claude Opus 4.8 (Claude Code)",
            200_000,
            32_000,
            true,
        ),
        (
            "claude-fable-5",
            "Claude Fable 5 (Claude Code)",
            200_000,
            32_000,
            true,
        ),
        (
            "claude-haiku-4-5",
            "Claude Haiku 4.5 (Claude Code)",
            200_000,
            32_000,
            false,
        ),
    ] {
        models.insert(
            id.to_string(),
            ModelInfo {
                id: id.to_string(),
                provider_id: "claude-code".to_string(),
                name: name.to_string(),
                api: ProviderApiInfo {
                    id: id.to_string(),
                    url: base_url.clone(),
                    npm: "@ai-sdk/anthropic".to_string(),
                    auth: ProviderAuthMode::Required,
                    tool_call: Some(true),
                    stream_usage: None,
                    reasoning_effort: None,
                    reasoning: None,
                },
                family: Some("claude".to_string()),
                capabilities: ProviderCapabilities {
                    temperature: true,
                    reasoning,
                    attachment: true,
                    tool_call: true,
                    input: modalities(None),
                    output: modalities(None),
                    interleaved: ProviderInterleaved::default(),
                },
                cost: ModelCost::default(),
                limit: ModelLimit {
                    context,
                    input: Some(context),
                    output,
                },
                status: ModelStatus::Active,
                options: BTreeMap::new(),
                headers: BTreeMap::new(),
                release_date: "2025-01-01".to_string(),
                variants: None,
            },
        );
    }
    ProviderInfo {
        id: "claude-code".to_string(),
        name: "Claude Code".to_string(),
        source: ProviderSource::Custom,
        env: Vec::new(),
        key: None,
        options: BTreeMap::new(),
        models,
    }
}

fn configured_auth(id: &str, config: &ProviderConfig, in_catalog: bool) -> ProviderAuthMode {
    config.auth.unwrap_or(if in_catalog || id == "xai" {
        ProviderAuthMode::Required
    } else {
        ProviderAuthMode::None
    })
}

fn from_models_dev_provider(provider: ModelsDevProvider) -> ProviderInfo {
    let override_url = std::env::var(provider_base_url_env_key(&provider.id)).ok();
    catalog_provider(provider, override_url.as_deref())
}

fn catalog_provider(mut provider: ModelsDevProvider, override_url: Option<&str>) -> ProviderInfo {
    if provider.id == "xai" {
        provider.npm.get_or_insert_with(|| "@ai-sdk/xai".into());
        if provider.env.is_empty() {
            provider.env.push("XAI_API_KEY".into());
        }
    }
    let models = provider
        .models
        .iter()
        .flat_map(|(key, model)| {
            let mut entries =
                vec![(key.clone(), from_models_dev_model(&provider, model, None, override_url))];
            if let Some(modes) = model
                .experimental
                .as_ref()
                .and_then(|experimental| experimental.modes.as_ref())
            {
                entries.extend(modes.iter().map(|(mode, options)| {
                    let id = format!("{}-{mode}", model.id);
                    let mut variant = from_models_dev_model(&provider, model, Some(mode), override_url);
                    variant.id = id.clone();
                    variant.name = format!("{} {}", model.name, title_case(mode));
                    if let Some(cost) = &options.cost {
                        variant.cost = model_cost(Some(cost));
                    }
                    if let Some(provider_options) = &options.provider {
                        variant.options =
                            provider_options.body.clone().unwrap_or_default();
                        variant.headers =
                            provider_options.headers.clone().unwrap_or_default();
                    }
                    (id, variant)
                }));
            }
            entries
        })
        .collect();

    ProviderInfo {
        id: provider.id,
        name: provider.name,
        source: ProviderSource::Custom,
        env: provider.env,
        key: None,
        options: BTreeMap::new(),
        models,
    }
}

/// Well-known API base URL for a native AI-SDK adapter, used when the catalog
/// leaves the URL blank (the SDK would otherwise supply it). Only the adapters
/// neoism can actually stream through are listed; generic
/// `@ai-sdk/openai-compatible` providers always carry an explicit URL from the
/// catalog, so they aren't defaulted here.
/// Env var name that overrides a provider's base URL, e.g. provider `openrouter`
/// → `NEOISM_AGENT_BASE_URL_OPENROUTER`, `claude-code` → `..._CLAUDE_CODE`.
fn provider_base_url_env_key(provider_id: &str) -> String {
    let suffix = provider_id
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() {
                ch.to_ascii_uppercase()
            } else {
                '_'
            }
        })
        .collect::<String>();
    format!("NEOISM_AGENT_BASE_URL_{suffix}")
}

pub(crate) const XAI_BASE_URL: &str = "https://api.x.ai/v1";
pub(crate) const GROK_5: &str = "grok-5-beta";
pub(crate) const GROK_5_BASE_URL: &str = "https://api.grok.com/v1";

fn grok_5_base_url() -> String {
    std::env::var(provider_base_url_env_key("xai"))
        .ok().map(|url| url.trim().to_owned()).filter(|url| !url.is_empty())
        .unwrap_or_else(|| GROK_5_BASE_URL.into())
}

fn xai_base_url() -> String {
    std::env::var(provider_base_url_env_key("xai"))
        .ok()
        .filter(|url| !url.trim().is_empty())
        .map(|url| url.trim().to_owned())
        .unwrap_or_else(|| XAI_BASE_URL.into())
}

fn default_base_url_for_npm(npm: &str) -> Option<&'static str> {
    Some(match npm {
        "@ai-sdk/openai" => "https://api.openai.com/v1",
        "@ai-sdk/anthropic" => "https://api.anthropic.com/v1",
        "@ai-sdk/xai" => XAI_BASE_URL,
        "@ai-sdk/groq" => "https://api.groq.com/openai/v1",
        "@ai-sdk/mistral" => "https://api.mistral.ai/v1",
        "@ai-sdk/cerebras" => "https://api.cerebras.ai/v1",
        "@ai-sdk/perplexity" => "https://api.perplexity.ai",
        "@ai-sdk/deepinfra" => "https://api.deepinfra.com/v1/openai",
        "@ai-sdk/togetherai" => "https://api.together.xyz/v1",
        _ => return None,
    })
}

fn from_models_dev_model(
    provider: &ModelsDevProvider,
    model: &ModelsDevModel,
    mode: Option<&str>,
    override_url: Option<&str>,
) -> ModelInfo {
    let npm = model
        .provider
        .as_ref()
        .and_then(|provider| provider.npm.clone())
        .or(provider.npm.clone())
        .unwrap_or_else(|| "@ai-sdk/openai-compatible".to_string());
    let mut api = model
        .provider
        .as_ref()
        .and_then(|provider| provider.api.clone())
        .filter(|url| provider.id != "xai" || model.id != GROK_5 || !url.trim().is_empty())
        .or_else(|| (provider.id == "xai" && model.id == GROK_5).then(|| GROK_5_BASE_URL.into()))
        .or(provider.api.clone())
        .unwrap_or_default();
    // models.dev omits a base URL for native-SDK providers (e.g. xAI, Groq,
    // Mistral) that rely on the AI SDK's built-in endpoint. neoism's
    // OpenAI-compatible adapter needs an explicit URL, so fall back to the
    // provider's well-known endpoint — otherwise the whole provider is dropped
    // from `/connect` and `/model` for having an "unsupported" (empty-URL) API.
    if api.trim().is_empty() {
        if provider.id == "xai" {
            api = XAI_BASE_URL.into();
        } else if let Some(default_url) = default_base_url_for_npm(&npm) {
            api = default_url.to_string();
        }
    }
    // Per-provider base-URL override, e.g. `NEOISM_AGENT_BASE_URL_OPENROUTER`
    // or `NEOISM_AGENT_BASE_URL_CLAUDE_CODE`. Lets a user route a provider
    // through a gateway/proxy (LiteLLM, Cloudflare AI Gateway) or a self-hosted
    // OpenAI-compatible server without editing the catalog. Wins over both the
    // catalog URL and the built-in default.
    if let Some(override_url) = override_url {
        let override_url = override_url.trim();
        if !override_url.is_empty() {
            api = override_url.to_string();
        }
    }
    let provider_options = model.provider.as_ref();
    ModelInfo {
        id: mode
            .map(|mode| format!("{}-{mode}", model.id))
            .unwrap_or_else(|| model.id.clone()),
        provider_id: provider.id.clone(),
        name: mode
            .map(|mode| format!("{} {}", model.name, title_case(mode)))
            .unwrap_or_else(|| model.name.clone()),
        api: ProviderApiInfo {
            id: model.id.clone(),
            url: api,
            npm,
            auth: ProviderAuthMode::Required,
            tool_call: Some(model.tool_call),
            stream_usage: None,
            reasoning_effort: None,
            reasoning: None,
        },
        family: model.family.clone(),
        capabilities: ProviderCapabilities {
            temperature: model.temperature,
            reasoning: model.reasoning,
            attachment: model.attachment,
            tool_call: model.tool_call,
            input: modalities(
                model
                    .modalities
                    .as_ref()
                    .map(|modalities| &modalities.input),
            ),
            output: modalities(
                model
                    .modalities
                    .as_ref()
                    .map(|modalities| &modalities.output),
            ),
            interleaved: model.interleaved.clone().unwrap_or_default(),
        },
        cost: model_cost(model.cost.as_ref()),
        limit: ModelLimit {
            context: model.limit.context,
            input: model.limit.input,
            output: model.limit.output,
        },
        status: model.status.clone().unwrap_or(ModelStatus::Active),
        options: provider_options
            .and_then(|provider| provider.body.clone())
            .unwrap_or_default(),
        headers: provider_options
            .and_then(|provider| provider.headers.clone())
            .unwrap_or_default(),
        release_date: model.release_date.clone(),
        variants: None,
    }
}

#[derive(Deserialize)]
struct OpenAiModelsResponse {
    data: Vec<OpenAiModelEntry>,
}

#[derive(Deserialize)]
struct OpenAiModelEntry {
    id: String,
}

fn local_model(
    provider_id: &str,
    picker_id: &str,
    wire_id: &str,
    base_url: &str,
    npm: &str,
    auth: ProviderAuthMode,
    stream_usage: bool,
    reasoning_effort: bool,
    config: Option<&ProviderModelConfig>,
) -> ModelInfo {
    let config = config.cloned().unwrap_or_default();
    ModelInfo {
        id: picker_id.to_string(),
        provider_id: provider_id.to_string(),
        name: config.name.unwrap_or_else(|| picker_id.to_string()),
        api: ProviderApiInfo {
            id: wire_id.to_string(),
            url: base_url.to_string(),
            npm: npm.to_string(),
            auth,
            tool_call: Some(config.tool_call.unwrap_or(false)),
            stream_usage: Some(stream_usage),
            reasoning_effort: Some(reasoning_effort),
            reasoning: None,
        },
        family: config.family,
        capabilities: ProviderCapabilities {
            attachment: config.attachment.unwrap_or(false),
            reasoning: config.reasoning.unwrap_or(false),
            temperature: config.temperature.unwrap_or(false),
            tool_call: config.tool_call.unwrap_or(false),
            input: ProviderModalities {
                text: true,
                ..ProviderModalities::default()
            },
            output: ProviderModalities {
                text: true,
                ..ProviderModalities::default()
            },
            interleaved: ProviderInterleaved::default(),
        },
        cost: ModelCost::default(),
        limit: config.limit.unwrap_or_default(),
        status: ModelStatus::Active,
        options: config.options,
        headers: config.headers,
        release_date: String::new(),
        variants: None,
    }
}

fn apply_model_config(
    model: &mut ModelInfo,
    provider_id: &str,
    picker_id: &str,
    base_url: &str,
    npm: &str,
    auth: ProviderAuthMode,
    stream_usage: bool,
    reasoning_effort: bool,
    config: &ProviderModelConfig,
) {
    model.id = picker_id.to_string();
    model.provider_id = provider_id.to_string();
    model.api.id = config.id.clone().unwrap_or_else(|| picker_id.to_string());
    if !base_url.is_empty() {
        model.api.url = base_url.to_string();
    }
    model.api.npm = npm.to_string();
    model.api.auth = auth;
    model.api.tool_call = config.tool_call.or(model.api.tool_call);
    model.api.stream_usage = Some(stream_usage);
    model.api.reasoning_effort = Some(reasoning_effort);
    if let Some(name) = &config.name {
        model.name = name.clone();
    }
    if let Some(family) = &config.family {
        model.family = Some(family.clone());
    }
    if let Some(value) = config.attachment {
        model.capabilities.attachment = value;
    }
    if let Some(value) = config.reasoning {
        model.capabilities.reasoning = value;
    }
    if let Some(value) = config.temperature {
        model.capabilities.temperature = value;
    }
    if let Some(value) = config.tool_call {
        model.capabilities.tool_call = value;
    }
    if let Some(limit) = &config.limit {
        model.limit = limit.clone();
    }
    model.options.extend(config.options.clone());
    model.headers.extend(config.headers.clone());
}

fn model_cost(cost: Option<&ModelsDevCost>) -> ModelCost {
    ModelCost {
        input: cost.map(|cost| cost.input).unwrap_or(0.0),
        output: cost.map(|cost| cost.output).unwrap_or(0.0),
        cache: ModelCacheCost {
            read: cost.and_then(|cost| cost.cache_read).unwrap_or(0.0),
            write: cost.and_then(|cost| cost.cache_write).unwrap_or(0.0),
        },
        experimental_over_200k: cost
            .and_then(|cost| cost.context_over_200k.as_ref())
            .map(|cost| Box::new(model_cost(Some(cost)))),
    }
}

fn modalities(values: Option<&Vec<Modality>>) -> ProviderModalities {
    let contains = |modality| {
        values
            .map(|values| values.contains(&modality))
            .unwrap_or(false)
    };
    ProviderModalities {
        text: contains(Modality::Text),
        audio: contains(Modality::Audio),
        image: contains(Modality::Image),
        video: contains(Modality::Video),
        pdf: contains(Modality::Pdf),
    }
}

pub fn default_model_ids(providers: &[ProviderInfo]) -> BTreeMap<String, String> {
    providers
        .iter()
        .filter_map(|provider| {
            sorted_models(provider)
                .first()
                .map(|model| (provider.id.clone(), model.id.clone()))
        })
        .collect()
}

pub fn effective_provider_catalog(
    providers: &[ProviderInfo],
    openai_access: &OpenAiModelAccess,
) -> Vec<ProviderInfo> {
    effective_catalog_with_config(providers, openai_access, &BTreeMap::new(), true)
}

fn effective_catalog_with_config(
    providers: &[ProviderInfo],
    access: &OpenAiModelAccess,
    configured: &BTreeMap<String, ProviderConfig>,
    restrict_to_listed: bool,
) -> Vec<ProviderInfo> {
    let mut output = providers.to_vec();
    if matches!(access, OpenAiModelAccess::Codex(_) | OpenAiModelAccess::ChatGpt(_))
        && !output.iter().any(|p| p.id == "openai")
    {
        output.push(ProviderInfo {
            id: "openai".into(), name: "OpenAI".into(), source: ProviderSource::Custom,
            env: vec!["OPENAI_API_KEY".into()], key: None,
            options: BTreeMap::new(), models: BTreeMap::new(),
        });
    }
    for provider in &mut output {
        if provider.id != "openai" {
            continue;
        }
        let unavailable = BTreeMap::new();
        // `codex` is None only for ChatGPT shared-plan access, whose limits are
        // resolved by model family instead of (absent) account metadata.
        let (listed, codex): (BTreeSet<&String>, _) = match access {
            OpenAiModelAccess::Api => continue,
            OpenAiModelAccess::Codex(models) => (models.keys().collect(), Some(models)),
            OpenAiModelAccess::ChatGpt(ids) => (ids.iter().collect(), None),
            OpenAiModelAccess::CodexPending => (BTreeSet::new(), Some(&unavailable)),
        };
        {
            // Discovery authorizes wire IDs, not just the intersection with a
            // possibly old models.dev snapshot. Never clone another model's
            // capabilities, pricing or API limits to fill missing account IDs.
            for id in listed.iter().copied() {
                if !provider.models.values().any(|model| model.api.id == *id) {
                    let config = configured.get("openai");
                    let model_config = config.and_then(|c| c.models.get(id));
                    let mut model = local_model(
                        "openai", id, id,
                        config.and_then(|c| c.options.base_url.as_deref()).unwrap_or("https://api.openai.com/v1"),
                        "@ai-sdk/openai", ProviderAuthMode::Required,
                        false, false, model_config,
                    );
                    // /models does not advertise an output maximum. Zero means
                    // unknown; context/input are resolved below from this account.
                    model.api.id = id.clone();
                    provider.models.insert(id.clone(), model);
                }
            }
            if restrict_to_listed {
                // Match the actual wire ID, not a picker alias or variant label.
                // Pending/failed OAuth discovery cannot authorize API catalog
                // entries. Keep them only for resolving an existing selection's
                // generation metadata (restrict_to_listed = false).
                provider
                    .models
                    .retain(|_, model| listed.contains(&model.api.id));
            }
            for (key, model) in &mut provider.models {
                let explicit = configured
                    .get("openai")
                    .and_then(|config| {
                        config.models.get(key).or_else(|| {
                            // Catalog mode entries use <wire-id>-<mode>. They
                            // must not bypass a lower limit on their base model.
                            // Do not spread limits across unrelated aliases.
                            key.strip_prefix(model.api.id.as_str())
                                .filter(|suffix| suffix.starts_with('-'))
                                .and_then(|_| config.models.get(&model.api.id))
                        })
                    })
                    .and_then(|config| config.limit.as_ref());
                // Output first: the ChatGPT window derives context from it.
                if let Some(explicit) = explicit {
                    model.limit.output = model.limit.output.min(explicit.output);
                }
                match codex {
                    Some(models) => {
                        apply_codex_limit(&mut model.limit, models.get(&model.api.id), explicit)
                    }
                    None => apply_chatgpt_limit(&mut model.limit, &model.api.id, explicit),
                }
                model.cost = ModelCost::default();
            }
        }
    }
    output
}

pub fn usable_provider_catalog(
    providers: &[ProviderInfo],
    connected_ids: &[String],
    openai_access: &OpenAiModelAccess,
) -> Vec<ProviderInfo> {
    let connected = connected_ids
        .iter()
        .map(String::as_str)
        .collect::<BTreeSet<_>>();
    let mut output = effective_provider_catalog(providers, openai_access);
    for provider in &mut output {
        let provider_connected = connected.contains(provider.id.as_str());
        let provider_id = provider.id.clone();
        provider.models.retain(|_, model| {
            model_available_in_picker(model)
                && model_supported_in_picker(&provider_id, model)
                && provider_connected
        });
    }
    output.retain(|provider| !provider.models.is_empty());
    output
}

pub fn connect_provider_catalog(
    providers: &[ProviderInfo],
    connected_ids: &[String],
    openai_access: &OpenAiModelAccess,
) -> Vec<ProviderInfo> {
    let connectable = providers
        .iter()
        .filter(|provider| provider_connectable(provider))
        .map(|provider| provider.id.as_str())
        .collect::<BTreeSet<_>>();
    let connected = connected_ids
        .iter()
        .map(String::as_str)
        .collect::<BTreeSet<_>>();
    let mut output = effective_provider_catalog(providers, openai_access);
    output.retain(|provider| connectable.contains(provider.id.as_str()));
    for provider in &mut output {
        // This catalog also feeds conversation selectors and their defaults.
        // Keep media/embedding models in the raw catalog for dedicated tools.
        provider.models.retain(|_, model| model_available_in_picker(model));
        if provider.id == "opencode" && !connected.contains(provider.id.as_str()) {
            provider.models.clear();
        }
    }
    output
}

fn model_available_in_picker(model: &ModelInfo) -> bool {
    !matches!(&model.status, ModelStatus::Alpha | ModelStatus::Deprecated)
        && model_supports_conversation(model)
}

fn model_supports_conversation(model: &ModelInfo) -> bool {
    // Embeddings can advertise text -> text modalities in models.dev. Check
    // their purpose using the family and wire ID, never a user-facing alias.
    let wire_id = model.api.id.to_ascii_lowercase();
    let family = model.family.as_deref().unwrap_or_default().to_ascii_lowercase();
    let dedicated_task = |value: &str| {
        value.split(|c: char| !c.is_ascii_alphanumeric()).any(|part| {
            matches!(part, "embed" | "embedding" | "embeddings" | "rerank" | "reranker" | "moderation")
        })
    };
    if dedicated_task(&wire_id) || dedicated_task(&family) {
        return false;
    }
    // These OpenAI model families require image, audio, video, or Realtime
    // endpoints that the conversation stream does not implement. Some also
    // advertise text output, so modalities alone cannot identify them.
    let id = wire_id.rsplit('/').next().unwrap_or(&wire_id);
    if model.provider_id == "xai" && ["grok-imagine", "grok-voice", "grok-2-image"]
        .iter().any(|prefix| id == *prefix || id.strip_prefix(prefix).is_some_and(|s| s.starts_with('-')))
    {
        return false;
    }
    if ["gpt-image", "chatgpt-image", "dall-e", "tts", "whisper", "sora", "gpt-realtime", "gpt-audio"]
        .iter().any(|prefix| id.strip_prefix(prefix).is_some_and(|suffix| suffix.is_empty() || suffix.starts_with('-')))
        || id.split('-').any(|part| matches!(part, "realtime" | "transcribe" | "transcription"))
        || family == "gpt-image"
    {
        return false;
    }
    let output = &model.capabilities.output;
    // Missing metadata is common for local and newly discovered Codex IDs.
    // Preserve those; reject explicitly non-text output modalities.
    output.text || !(output.audio || output.image || output.video || output.pdf)
}

fn model_supported_in_picker(provider_id: &str, model: &ModelInfo) -> bool {
    provider_id == "openai" || provider_api_supported(&model.api)
}

/// Whether a provider could ever appear in the `/model` picker — i.e. it has at
/// least one model neoism can actually stream through (a supported adapter).
/// Used to gate the `/connect` list: there's no point offering to connect a
/// provider we can't use (e.g. `google`/Gemini, `amazon-bedrock`).
pub fn provider_connectable(provider: &ProviderInfo) -> bool {
    provider
        .models
        .values()
        .any(|model| model_supported_in_picker(&provider.id, model))
}

/// Read generation metadata from an already auth-resolved provider catalog.
/// Auth/account limit resolution belongs to providers_for_access, not a second
/// clamp here: picker and generation must consume the same resolved capacity.
pub fn generation_metadata(
    providers: &[ProviderInfo],
    model: &UserModel,
) -> GenerationMetadata {
    let Some(provider) = providers
        .iter()
        .find(|provider| provider.id == model.provider_id)
    else {
        return GenerationMetadata::default();
    };
    let mut candidates = Vec::new();
    if let Some(variant) = model.variant.as_deref().filter(|value| !value.is_empty()) {
        candidates.push(format!("{}-{variant}", model.model_id));
    }
    candidates.push(model.model_id.clone());
    let model_info = candidates.iter().find_map(|candidate| {
        provider.models.get(candidate).or_else(|| {
            provider
                .models
                .values()
                .find(|info| info.id == *candidate || info.api.id == *candidate)
        })
    });
    let Some(model_info) = model_info else {
        return GenerationMetadata {
            auth_env: provider.env.clone(),
            ..GenerationMetadata::default()
        };
    };
    let mut headers = model_info.headers.clone();
    apply_default_headers(&model_info.api, &mut headers);
    let mut api = model_info.api.clone();
    api.reasoning = Some(model_info.capabilities.reasoning);
    GenerationMetadata {
        api: Some(api),
        auth_env: provider.env.clone(),
        limit: Some(model_info.limit.clone()),
        cost: Some(model_info.cost.clone()),
        options: model_info.options.clone(),
        headers,
    }
}

/// Whether OpenAI requests will use the Codex ChatGPT-subscription service:
/// `OpenAiRuntime::stream` sends every request over the OAuth Responses path
/// whenever the stored auth is OAuth, regardless of any API key. Codex account
/// metadata and platform API windows differ, so limit resolution must follow
/// the same dispatch rule the runtime uses.
#[cfg(test)]
pub async fn openai_codex_oauth(auth_store: &crate::auth_store::AuthStore) -> bool {
    matches!(
        auth_store.get("openai").await,
        Ok(Some(neoism_agent_core::AuthInfo::OAuth { .. }))
    )
}

fn apply_codex_limit(
    limit: &mut ModelLimit,
    metadata: Option<&CodexModelMetadata>,
    explicit: Option<&ModelLimit>,
) {
    // Codex is authoritative: use this account model's maximum automatically,
    // then its advertised context, then the conservative bundled fallback.
    // Never inherit the platform API catalog's context or input capacity.
    let ceiling = metadata
        .and_then(|m| {
            m.max_context_window
                .filter(|n| *n > 0)
                .or(m.context_window.filter(|n| *n > 0))
        })
        .unwrap_or(CODEX_OPENAI_CONTEXT_LIMIT);
    limit.context = explicit
        .map(|configured| configured.context.min(ceiling))
        .unwrap_or(ceiling);
    let percent = metadata
        .and_then(|m| m.effective_context_window_percent)
        .filter(|n| (1..=100).contains(n))
        .unwrap_or(CODEX_EFFECTIVE_CONTEXT_PERCENT);
    // Multiply in u128 before flooring: saturating u64 multiplication would
    // incorrectly shrink a large valid context, and unchecked multiplication
    // would wrap. With percent <= 100 the result always fits u64.
    let effective_input = ((limit.context as u128 * percent as u128) / 100) as u64;
    limit.input = Some(
        explicit
            .and_then(|configured| configured.input)
            .unwrap_or(effective_input)
            .min(effective_input),
    );
    // This percentage is the upstream allowance, not Neoism's server reserve.
    // session_prompt retains its existing additional conservative reserve. No
    // provenance field exists to prove these policies overlap; do not remove it.
    // /models advertises no output maximum. Preserve the real catalog/config
    // value (including unknown=0); never invent an output cap to fake headroom.
}

/// Default input window "Sign in with ChatGPT" plans serve per model, matching
/// OpenCode V2's openai-context-caps: 272k for any Astra or GPT below 6.1,
/// 500k from GPT-6.1 on (later and non-`gpt-N` IDs are assumed to keep 500k).
fn chatgpt_input_cap(api_id: &str) -> u64 {
    const LEGACY: u64 = 272_000;
    const CURRENT: u64 = 500_000;
    // Leading decimal digits (like JS Number on /\d+/; overflow saturates).
    fn leading(s: &str) -> Option<(u64, &str)> {
        let end = s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len());
        (end > 0).then(|| (s[..end].parse::<u64>().unwrap_or(u64::MAX), &s[end..]))
    }
    let Some((major, rest)) = api_id.strip_prefix("gpt-").and_then(leading) else {
        return CURRENT;
    };
    if api_id.contains("-astra") {
        return LEGACY;
    }
    let minor = rest.strip_prefix('.').and_then(leading).map_or(0, |(minor, _)| minor);
    if major > 6 || (major == 6 && minor >= 1) { CURRENT } else { LEGACY }
}

/// ChatGPT shared-plan limits only ever lower a model's known capacity. The
/// plan window is an input window used as-is: no Codex effective-percent
/// haircut (the server applies its own compaction reserve on top).
fn apply_chatgpt_limit(limit: &mut ModelLimit, api_id: &str, explicit: Option<&ModelLimit>) {
    let cap = chatgpt_input_cap(api_id);
    let known = limit.input.filter(|n| *n > 0).unwrap_or(limit.context);
    // Unknown capacity (0) is bounded by the plan window rather than left open.
    if known == 0 || known > cap {
        limit.input = Some(cap);
        limit.context = cap.saturating_add(limit.output);
    }
    // A mode entry (<wire-id>-<mode>) must not bypass its base model's lower override.
    if let Some(explicit) = explicit {
        limit.context = limit.context.min(explicit.context);
        if let Some(input) = explicit.input {
            limit.input = Some(limit.input.map_or(input, |current| current.min(input)));
        }
    }
}

fn apply_default_headers(api: &ProviderApiInfo, headers: &mut BTreeMap<String, String>) {
    if matches!(
        api.npm.as_str(),
        "@openrouter/ai-sdk-provider" | "@llmgateway/ai-sdk-provider"
    ) {
        headers
            .entry("HTTP-Referer".to_string())
            .or_insert_with(|| "https://neoism.ai/".to_string());
        headers
            .entry("X-Title".to_string())
            .or_insert_with(|| "neoism".to_string());
    }
}

fn sorted_models(provider: &ProviderInfo) -> Vec<&ModelInfo> {
    let mut models = provider.models.values().collect::<Vec<_>>();
    if provider.id == "xai" {
        models.retain(|model| model_available_in_picker(model) && provider_api_supported(&model.api));
    }
    models.sort_by(|left, right| {
        model_rank(right)
            .cmp(&model_rank(left))
            .then_with(|| right.id.cmp(&left.id))
    });
    models
}

fn model_rank(model: &ModelInfo) -> i32 {
    if model.provider_id == "xai" && model.api.id == GROK_5 {
        return -1;
    }
    // Prefer xAI's recommended chat/code model only when the catalog offers it.
    if model.provider_id == "xai" && model.api.id == "grok-4.7" {
        return if model.id == model.api.id { 102 } else { 101 };
    }
    const PRIORITY: &[&str] = &["gpt-5", "claude-sonnet-4", "big-pickle", "gemini-3-pro"];
    PRIORITY
        .iter()
        .position(|needle| model.id.contains(needle))
        .map(|index| 100 - index as i32)
        .unwrap_or_else(|| if model.id.contains("latest") { 1 } else { 0 })
}

async fn read_to_string_async(path: PathBuf) -> Option<String> {
    tokio::fs::read_to_string(path).await.ok()
}

async fn write_cache_async(path: PathBuf, raw: String) -> anyhow::Result<()> {
    tokio::task::spawn_blocking(move || {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let tmp = path.with_extension("tmp");
        std::fs::write(&tmp, raw)?;
        std::fs::rename(tmp, path)?;
        anyhow::Ok(())
    })
    .await
    .context("model catalog cache writer task failed")?
}

fn fetch_disabled() -> bool {
    std::env::var("NEOISM_AGENT_DISABLE_MODELS_FETCH")
        .map(|value| matches!(value.as_str(), "1" | "true" | "TRUE" | "yes" | "YES"))
        .unwrap_or(false)
}

fn stable_hash(value: &str) -> String {
    let mut hasher = DefaultHasher::new();
    value.hash(&mut hasher);
    format!("{:x}", hasher.finish())
}

fn title_case(value: &str) -> String {
    let mut chars = value.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
        None => String::new(),
    }
}

#[derive(Clone, Debug, Deserialize)]
struct ModelsDevProvider {
    api: Option<String>,
    name: String,
    #[serde(default)]
    env: Vec<String>,
    id: String,
    npm: Option<String>,
    #[serde(default)]
    models: BTreeMap<String, ModelsDevModel>,
}

#[derive(Clone, Debug, Deserialize)]
struct ModelsDevModel {
    id: String,
    name: String,
    family: Option<String>,
    release_date: String,
    #[serde(default)]
    attachment: bool,
    #[serde(default)]
    reasoning: bool,
    #[serde(default)]
    temperature: bool,
    #[serde(default)]
    tool_call: bool,
    interleaved: Option<ProviderInterleaved>,
    cost: Option<ModelsDevCost>,
    limit: ModelsDevLimit,
    modalities: Option<ModelsDevModalities>,
    experimental: Option<ModelsDevExperimental>,
    status: Option<ModelStatus>,
    provider: Option<ModelsDevModelProvider>,
}

#[derive(Clone, Debug, Deserialize)]
struct ModelsDevCost {
    input: f64,
    output: f64,
    cache_read: Option<f64>,
    cache_write: Option<f64>,
    context_over_200k: Option<Box<ModelsDevCost>>,
}

#[derive(Clone, Debug, Deserialize)]
struct ModelsDevLimit {
    context: u64,
    input: Option<u64>,
    output: u64,
}

#[derive(Clone, Debug, Deserialize)]
struct ModelsDevModalities {
    #[serde(default)]
    input: Vec<Modality>,
    #[serde(default)]
    output: Vec<Modality>,
}

#[derive(Clone, Debug, Eq, PartialEq, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Modality {
    Text,
    Audio,
    Image,
    Video,
    Pdf,
}

#[derive(Clone, Debug, Deserialize)]
struct ModelsDevExperimental {
    modes: Option<BTreeMap<String, ModelsDevMode>>,
}

#[derive(Clone, Debug, Deserialize)]
struct ModelsDevMode {
    cost: Option<ModelsDevCost>,
    provider: Option<ModelsDevModeProvider>,
}

#[derive(Clone, Debug, Deserialize)]
struct ModelsDevModeProvider {
    body: Option<BTreeMap<String, Value>>,
    headers: Option<BTreeMap<String, String>>,
}

#[derive(Clone, Debug, Deserialize)]
struct ModelsDevModelProvider {
    npm: Option<String>,
    api: Option<String>,
    body: Option<BTreeMap<String, Value>>,
    headers: Option<BTreeMap<String, String>>,
}

#[cfg(test)]
#[path = "provider_catalog_hydration_tests.rs"]
mod hydration_tests;

#[cfg(test)]
mod tests {

    use super::*;

    #[tokio::test]
    async fn basic_catalog_survives_hung_optional_discovery_and_corrupt_cache() {
        let models_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let local_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let source = format!("http://{}", models_listener.local_addr().unwrap());
        let local_url = format!("http://{}", local_listener.local_addr().unwrap());
        let models_task = tokio::spawn(async move {
            let (_socket, _) = models_listener.accept().await.unwrap();
            std::future::pending::<()>().await;
        });
        let local_task = tokio::spawn(async move {
            let (_socket, _) = local_listener.accept().await.unwrap();
            std::future::pending::<()>().await;
        });
        let mut configured = BTreeMap::new();
        configured.insert(
            "local".into(),
            ProviderConfig {
                discover_models: true,
                options: neoism_agent_core::ProviderConfigOptions {
                    base_url: Some(local_url),
                },
                ..ProviderConfig::default()
            },
        );
        let mut catalog = ProviderCatalog::from_env_with_config(configured);
        catalog.source = source;
        catalog.path_override = None;
        catalog.cache_path = std::env::temp_dir()
            .join(format!("neoism-catalog-{}.json", rand::random::<u64>()));
        tokio::fs::write(&catalog.cache_path, "broken cache")
            .await
            .unwrap();
        let providers =
            tokio::time::timeout(Duration::from_millis(500), catalog.providers())
                .await
                .unwrap()
                .unwrap();
        let connect = connect_provider_catalog(&providers, &[], &OpenAiModelAccess::Api);
        assert!(connect.iter().any(|provider| provider.id == "openai"));
        assert!(crate::provider_auth::methods(&providers).contains_key("openai"));
        assert!(providers.iter().any(|provider| provider.id == "local"));
        // Repeat while both optional servers are still unresponsive.
        tokio::time::timeout(Duration::from_millis(500), catalog.providers())
            .await
            .unwrap()
            .unwrap();
        tokio::fs::remove_file(&catalog.cache_path).await.unwrap();
        models_task.abort();
        local_task.abort();
    }
}
