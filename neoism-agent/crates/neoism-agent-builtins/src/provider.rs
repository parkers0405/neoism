use std::pin::Pin;

use futures_core::Stream;
use neoism_agent_core::{
    AuthInfo, ProviderApiInfo, ProviderGenerationRequest, ProviderInfo,
    ProviderStreamEvent,
};
use neoism_agent_service_api::CredentialScope;

use crate::auth_store::AuthStore;
use crate::provider_catalog::OpenAiModelAccess;

#[path = "provider_anthropic.rs"]
mod provider_anthropic;
#[path = "provider_chat_completion.rs"]
mod provider_chat_completion;
#[path = "provider_media.rs"]
mod provider_media;
#[path = "provider_openai.rs"]
mod provider_openai;
#[path = "provider_openai_usage.rs"]
mod provider_openai_usage;
pub(crate) use provider_openai_usage::openai_usage;
#[path = "provider_openai_stream.rs"]
mod provider_openai_stream;
#[path = "provider_stub.rs"]
mod provider_stub;
use provider_anthropic::{AnthropicClient, AnthropicRuntime};
pub(crate) use provider_chat_completion::reasoning_effort;
pub(crate) use provider_media::generate_media;
use provider_openai::{OpenAiClient, OpenAiRuntime};
pub use provider_openai_stream::estimate_tokens;
use provider_stub::StubRuntime;

pub type ProviderEventStream =
    Pin<Box<dyn Stream<Item = anyhow::Result<ProviderStreamEvent>> + Send>>;

pub(crate) trait ProviderRuntime: Send + Sync {
    fn stream(&self, request: ProviderGenerationRequest) -> ProviderEventStream;
}

pub struct ProviderStream {
    pub provider_id: String,
    pub model_id: String,
    pub events: ProviderEventStream,
}

#[derive(Clone)]
pub struct ProviderRegistry {
    default_provider: Option<String>,
    auth_store: AuthStore,
    openai: OpenAiClient,
}

impl ProviderRegistry {
    pub fn from_env(auth_store: AuthStore) -> Self {
        Self {
            default_provider: std::env::var("NEOISM_AGENT_PROVIDER").ok(),
            auth_store,
            openai: OpenAiClient::from_env(),
        }
    }

    pub async fn connected_ids(
        &self,
        providers: &[ProviderInfo],
        auth_store: &AuthStore,
    ) -> anyhow::Result<Vec<String>> {
        let mut connected = auth_store
            .all()
            .await?
            .keys()
            .cloned()
            .collect::<Vec<_>>();
        for provider in providers {
            if provider.models.values().any(|model| {
                model.api.auth != neoism_agent_core::ProviderAuthMode::Required
            }) {
                connected.push(provider.id.clone());
            }
            let env_connected = if provider.id == "xai" {
                xai_env_key(auth_store.scope(), auth_store.connection_id(), &provider.env, |key| {
                    std::env::var(key).ok()
                }).is_some()
            } else {
                provider.env.iter().any(|key| std::env::var(key).is_ok())
            };
            if env_connected {
                connected.push(provider.id.clone());
            }
        }
        if std::env::var("NEOISM_AGENT_OPENAI_API_KEY").is_ok()
            || std::env::var("OPENAI_API_KEY").is_ok()
        {
            connected.push("openai".to_string());
        }
        connected.sort();
        connected.dedup();
        Ok(connected)
    }

    pub(crate) async fn catalog_hydration(&self, identity: Option<&str>) -> (&'static str, u64) {
        self.openai.catalog_hydration(identity).await
    }

    pub async fn openai_model_access(
        &self,
        auth_store: &AuthStore,
    ) -> anyhow::Result<OpenAiModelAccess> {
        self.openai_model_access_with_identity(auth_store).await.map(|(access, _)| access)
    }

    pub async fn openai_model_access_with_identity(
        &self, auth_store: &AuthStore,
    ) -> anyhow::Result<(OpenAiModelAccess, Option<String>)> {
        let Some(auth @ AuthInfo::OAuth { .. }) = auth_store.get("openai").await? else {
            return Ok((OpenAiModelAccess::Api, None));
        };
        if let AuthInfo::OAuth { client_id: Some(client_id), .. } = &auth {
            // "Sign in with ChatGPT" has no account catalog to discover: offer the models the
            // shared plan serves, billed to the plan rather than per token. A distinct access
            // kind, not Codex with empty metadata: plan windows differ from Codex fallbacks.
            let models = provider_openai::CHATGPT_SHARED_MODELS.iter().map(|id| id.to_string()).collect();
            return Ok((OpenAiModelAccess::ChatGpt(models), Some(format!("chatgpt:{client_id}"))));
        }
        // Use the exact discovery auth snapshot; a second read can race rotation.
        let identity = provider_openai::codex_discovery_identity(&auth);
        let access = match self.openai.codex_models(auth_store, auth).await {
            Ok(Some(ids)) => OpenAiModelAccess::Codex(ids),
            Ok(None) => OpenAiModelAccess::CodexPending,
            Err(error) => {
                tracing::warn!(%error, "failed to load account-specific Codex model catalog");
                OpenAiModelAccess::CodexPending
            }
        };
        Ok((access, identity))
    }

    pub async fn stream(
        &self,
        mut request: ProviderGenerationRequest,
    ) -> anyhow::Result<ProviderStream> {
        let credential_scope = generation_credential_scope(
            request.tenant_id.as_deref(),
            request.workspace_id.as_deref(),
            self.auth_store.service().supports_hosted_scopes(),
        )?;
        let requested_provider = request.provider_id.clone();
        let provider_id = if request.provider_id == "neoism" && request.model_id != "stub"
        {
            self.default_provider
                .clone()
                .unwrap_or_else(|| request.provider_id.clone())
        } else {
            request.provider_id.clone()
        };
        if provider_id == "openai" {
            let scoped_auth = self
                .auth_store
                .scoped(credential_scope.clone(), request.connection_id.clone());
            let auth = scoped_auth.get("openai").await?;
            request.provider_id = "openai".to_string();
            if request.model_id == "stub" {
                request.model_id = std::env::var("NEOISM_AGENT_OPENAI_MODEL")
                    .or_else(|_| std::env::var("OPENAI_MODEL"))
                    .unwrap_or_else(|_| "gpt-4.1-mini".to_string());
            }
            let model_id = request.model_id.clone();
            let runtime = OpenAiRuntime {
                client: self.openai.clone(),
                auth,
                auth_store: scoped_auth,
                use_oauth_responses: true,
                allow_openai_env_fallback: true,
                auth_mode: neoism_agent_core::ProviderAuthMode::Required,
            };
            return Ok(ProviderStream {
                provider_id: "openai".to_string(),
                model_id,
                events: runtime.stream(request),
            });
        }

        if let Some(api) = request.api.clone() {
            if let Some(adapter) = ProviderAdapter::from_api(&api) {
                let scoped_auth = self
                    .auth_store
                    .scoped(credential_scope, request.connection_id.clone());
                let auth = if api.auth == neoism_agent_core::ProviderAuthMode::None {
                    None
                } else {
                    self.provider_auth(&scoped_auth, &provider_id, &request.auth_env)
                        .await?
                };
                let model_id = request.model_id.clone();
                request.provider_id = provider_id.clone();
                return match adapter.kind {
                    ProviderAdapterKind::OpenAiCompatible => {
                        let runtime = OpenAiRuntime {
                            client: OpenAiClient::with_base_url(adapter.base_url)?,
                            auth,
                            auth_store: scoped_auth,
                            use_oauth_responses: false,
                            allow_openai_env_fallback: false,
                            auth_mode: api.auth,
                        };
                        Ok(ProviderStream {
                            provider_id,
                            model_id,
                            events: runtime.stream(request),
                        })
                    }
                    ProviderAdapterKind::Anthropic => {
                        let runtime = AnthropicRuntime {
                            client: AnthropicClient::with_base_url(adapter.base_url),
                            auth,
                        };
                        Ok(ProviderStream {
                            provider_id,
                            model_id,
                            events: runtime.stream(request),
                        })
                    }
                };
            }
            anyhow::bail!(
                "provider {} uses unsupported adapter {} for model {}",
                provider_id,
                api.npm,
                request.model_id
            );
        }

        if requested_provider != "neoism" {
            anyhow::bail!("provider {requested_provider} is not configured")
        }

        let model_id = request.model_id.clone();
        Ok(ProviderStream {
            provider_id: "neoism".to_string(),
            model_id,
            events: StubRuntime.stream(request),
        })
    }

    async fn provider_auth(
        &self,
        auth_store: &AuthStore,
        provider_id: &str,
        env_keys: &[String],
    ) -> anyhow::Result<Option<AuthInfo>> {
        let stored = auth_store.get(provider_id).await?;
        if provider_id == "xai" {
            return resolve_xai_auth(stored, auth_store.scope(), auth_store.connection_id(), env_keys, |key| {
                std::env::var(key).ok()
            });
        }
        if let Some(auth) = stored {
            return Ok(Some(auth));
        }
        if auth_store.connection_id().is_some() {
            anyhow::bail!("provider connection not found")
        }
        for key in env_keys {
            if let Ok(value) = std::env::var(key) {
                if !value.trim().is_empty() {
                    return Ok(Some(AuthInfo::Api {
                        key: value,
                        metadata: None,
                    }));
                }
            }
        }
        Ok(None)
    }
}

fn xai_env_key(
    scope: &CredentialScope,
    connection_id: Option<&str>,
    env_keys: &[String],
    lookup: impl Fn(&str) -> Option<String>,
) -> Option<String> {
    // Process credentials are never substitutes for a tenant or named account.
    if scope.tenant_id != "local" || connection_id.is_some() {
        return None;
    }
    let read = |name: &str| {
        lookup(name).map(|value| value.trim().to_owned()).filter(|value| !value.is_empty())
    };
    if env_keys.is_empty() {
        read("XAI_API_KEY")
    } else {
        env_keys.iter().find_map(|name| read(name))
    }
}

fn resolve_xai_auth(
    stored: Option<AuthInfo>,
    scope: &CredentialScope,
    connection_id: Option<&str>,
    env_keys: &[String],
    lookup: impl Fn(&str) -> Option<String>,
) -> anyhow::Result<Option<AuthInfo>> {
    match stored {
        Some(AuthInfo::Api { key, metadata }) if !key.trim().is_empty() => {
            Ok(Some(AuthInfo::Api { key: key.trim().into(), metadata }))
        }
        Some(auth @ AuthInfo::OAuth { .. }) => Ok(Some(auth)),
        Some(_) => anyhow::bail!("invalid xAI credential; reconnect xAI"),
        None if connection_id.is_some() => anyhow::bail!("provider connection not found"),
        None => Ok(xai_env_key(scope, connection_id, env_keys, lookup)
            .map(|key| AuthInfo::Api { key, metadata: None })),
    }
}

#[cfg(test)]
mod xai_credentials {
    use super::*;

    #[test]
    fn xai_env_is_local_nonblank_and_respects_replacement_keys() {
        let local = CredentialScope::local();
        let lookup = |key: &str| match key {
            "XAI_API_KEY" => Some(" default ".into()),
            "CUSTOM" => Some(" replacement ".into()),
            _ => Some("  ".into()),
        };
        assert_eq!(xai_env_key(&local, None, &[], lookup).as_deref(), Some("default"));
        assert!(xai_env_key(&local, None, &["EMPTY".into()], lookup).is_none());
        let keys = ["EMPTY".into(), "CUSTOM".into()];
        let auth = resolve_xai_auth(None, &local, None, &keys, lookup).unwrap();
        assert!(matches!(auth, Some(AuthInfo::Api { key, .. }) if key == "replacement"));
        assert!(resolve_xai_auth(None, &local, Some("missing"), &keys, lookup).is_err());
        let hosted = CredentialScope { tenant_id: "tenant".into(), workspace_id: None };
        assert!(xai_env_key(&hosted, None, &[], |_| panic!("host lookup")).is_none());
    }

    #[test]
    fn xai_stored_api_and_oauth_win_without_environment_lookup() {
        let local = CredentialScope::local();
        let api = AuthInfo::Api { key: " stored ".into(), metadata: None };
        let oauth = AuthInfo::OAuth {
            access: "synthetic".into(), refresh: String::new(), expires: 0,
            account_id: None, enterprise_url: None, client_id: None,
        };
        let resolve = |auth| resolve_xai_auth(Some(auth), &local, None, &[], |_| panic!("env lookup")).unwrap();
        assert!(matches!(resolve(api), Some(AuthInfo::Api { key, .. }) if key == "stored"));
        assert!(matches!(resolve(oauth), Some(AuthInfo::OAuth { .. })));
    }
}

fn generation_credential_scope(
    tenant_id: Option<&str>,
    workspace_id: Option<&str>,
    supports_hosted_scopes: bool,
) -> anyhow::Result<CredentialScope> {
    let tenant_id = tenant_id.unwrap_or("local");
    if tenant_id == "local" || supports_hosted_scopes {
        return Ok(CredentialScope {
            tenant_id: tenant_id.to_string(),
            workspace_id: workspace_id.map(str::to_string),
        });
    }
    if tenant_id.strip_prefix("workspace:") == workspace_id && workspace_id.is_some() {
        return Ok(CredentialScope::local());
    }
    anyhow::bail!("hosted provider credentials require an injected tenant-isolated store")
}

struct ProviderAdapter {
    base_url: String,
    kind: ProviderAdapterKind,
}

enum ProviderAdapterKind {
    OpenAiCompatible,
    Anthropic,
}

impl ProviderAdapter {
    fn from_api(api: &ProviderApiInfo) -> Option<Self> {
        let base_url = api.url.trim_end_matches('/').to_string();
        if base_url.is_empty() {
            return None;
        }
        let kind = if is_openai_compatible_npm(&api.npm) {
            ProviderAdapterKind::OpenAiCompatible
        } else if is_anthropic_npm(&api.npm) {
            ProviderAdapterKind::Anthropic
        } else {
            return None;
        };
        Some(Self { base_url, kind })
    }
}

pub fn provider_api_supported(api: &ProviderApiInfo) -> bool {
    ProviderAdapter::from_api(api).is_some()
}

fn is_openai_compatible_npm(npm: &str) -> bool {
    matches!(
        npm,
        "@ai-sdk/openai-compatible"
            | "@openrouter/ai-sdk-provider"
            | "@llmgateway/ai-sdk-provider"
            | "@ai-sdk/openai"
            | "@ai-sdk/xai"
            | "@ai-sdk/azure"
            | "@ai-sdk/mistral"
            | "@ai-sdk/groq"
            | "@ai-sdk/deepinfra"
            | "@ai-sdk/cerebras"
            | "@ai-sdk/togetherai"
            | "@ai-sdk/perplexity"
            | "@ai-sdk/vercel"
            | "@ai-sdk/gateway"
            | "@ai-sdk/alibaba"
            | "venice-ai-sdk-provider"
    )
}

fn is_anthropic_npm(npm: &str) -> bool {
    matches!(npm, "@ai-sdk/anthropic")
}

#[cfg(test)]
#[path = "provider_tests.rs"]
mod tests;
