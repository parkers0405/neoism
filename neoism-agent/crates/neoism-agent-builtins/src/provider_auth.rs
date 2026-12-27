use std::collections::BTreeMap;

use neoism_agent_core::{
    AuthInfo, ProviderAuthAuthorization, ProviderAuthAuthorizationMethod,
    ProviderAuthMethod, ProviderAuthMethodKind, ProviderInfo,
};
use serde_json::Value;
use tokio::sync::RwLock;

use crate::auth_store::AuthStore;
use crate::ProviderOAuthPending;

#[path = "provider_auth_chatgpt.rs"]
mod provider_auth_chatgpt;
#[path = "provider_auth_copilot.rs"]
mod provider_auth_copilot;
#[path = "provider_auth_methods.rs"]
mod provider_auth_methods;
#[path = "provider_auth_openai.rs"]
mod provider_auth_openai;
#[path = "provider_auth_util.rs"]
mod provider_auth_util;
#[path = "provider_auth_xai.rs"]
mod provider_auth_xai;

#[cfg(test)]
use crate::provider_auth_browser::openai_browser_callback_outcome;
pub(crate) use provider_auth_chatgpt::refresh_chatgpt;
use provider_auth_copilot::{authorize_github_copilot, poll_github_copilot};
use provider_auth_methods::{provider_metadata, provider_methods, select_method};
use provider_auth_openai::{
    authorize_openai_browser, authorize_openai_headless, exchange_openai_browser,
    poll_openai_headless,
};

pub fn methods(providers: &[ProviderInfo]) -> BTreeMap<String, Vec<ProviderAuthMethod>> {
    providers
        .iter()
        .map(|provider| (provider.id.clone(), provider_methods(provider)))
        .collect()
}

pub async fn authorize(
    provider_id: &str,
    pending_key: &str,
    method: &Value,
    inputs: &BTreeMap<String, String>,
    providers: &[ProviderInfo],
    auth_store: &AuthStore,
    pending: &RwLock<std::collections::HashMap<String, ProviderOAuthPending>>,
) -> anyhow::Result<Option<ProviderAuthAuthorization>> {
    let method = select_method(provider_id, method, providers)?;
    if provider_id == "xai" && matches!(method.kind, ProviderAuthMethodKind::OAuth) {
        if provider_auth_xai::is_headless_method(&method.label)
            || inputs.get("headless").is_some_and(|value| value == "true")
        {
            return provider_auth_xai::authorize_xai_device(pending_key, pending)
                .await
                .map(Some);
        }
        return provider_auth_xai::authorize_xai_loopback(pending_key, pending)
            .await
            .map(Some);
    }
    match method.kind {
        ProviderAuthMethodKind::Api => {
            if let Some(key) = inputs.get("key").filter(|key| !key.trim().is_empty()) {
                auth_store
                    .set(
                        provider_id,
                        AuthInfo::Api {
                            key: key.clone(),
                            metadata: provider_metadata(inputs),
                        },
                    )
                    .await?;
            }
            Ok(None)
        }
        ProviderAuthMethodKind::OAuth => {
            if provider_id == "openai" && method.label == provider_auth_chatgpt::METHOD_LABEL {
                return provider_auth_chatgpt::authorize_chatgpt(
                    provider_id,
                    pending_key,
                    auth_store,
                    pending,
                )
                .await
                .map(Some);
            }
            if provider_id == "openai" && method.label.contains("browser") {
                if inputs.get("headless").is_some_and(|value| value == "true") {
                    return authorize_openai_headless(pending_key, pending).await.map(Some);
                }
                return authorize_openai_browser(pending_key, pending)
                    .await
                    .map(Some);
            }
            if provider_id == "openai" && method.label.contains("headless") {
                return authorize_openai_headless(pending_key, pending)
                    .await
                    .map(Some);
            }
            if provider_id.starts_with("github-copilot") {
                return authorize_github_copilot(pending_key, inputs, pending)
                    .await
                    .map(Some);
            }
            Ok(Some(ProviderAuthAuthorization {
                url: format!("neoism://provider/{provider_id}/oauth/manual"),
                method: ProviderAuthAuthorizationMethod::Code,
                instructions: format!(
                    "Paste an OAuth access token for {provider_id}. Neoism will store it as both access and refresh token unless a provider-specific OAuth flow is added."
                ),
                attempt_id: None,
                expires_at: None,
            }))
        }
    }
}

pub async fn callback(
    provider_id: &str,
    pending_key: &str,
    method: &Value,
    code: Option<&str>,
    providers: &[ProviderInfo],
    pending: &RwLock<std::collections::HashMap<String, ProviderOAuthPending>>,
) -> anyhow::Result<AuthInfo> {
    let method = select_method(provider_id, method, providers)?;
    if provider_id == "xai" && matches!(method.kind, ProviderAuthMethodKind::OAuth) {
        let device_flow = matches!(
            pending.read().await.get(pending_key),
            Some(ProviderOAuthPending::XaiDevice { .. })
        );
        let auth = if provider_auth_xai::is_headless_method(&method.label) || device_flow {
            provider_auth_xai::poll_xai_device(pending_key, pending).await?
        } else {
            let code = code
                .map(str::trim)
                .filter(|code| !code.is_empty())
                .ok_or_else(|| {
                    anyhow::anyhow!("paste the authorization code xAI showed you")
                })?;
            provider_auth_xai::exchange_xai_loopback(pending_key, pending, code).await?
        };
        return Ok(auth);
    }
    match method.kind {
        ProviderAuthMethodKind::Api => {
            let Some(key) = code.filter(|code| !code.trim().is_empty()) else {
                anyhow::bail!("API key is required for provider {provider_id}")
            };
            Ok(AuthInfo::Api {
                key: key.to_string(),
                metadata: None,
            })
        }
        ProviderAuthMethodKind::OAuth => {
            if provider_id == "openai" && method.label == provider_auth_chatgpt::METHOD_LABEL {
                return provider_auth_chatgpt::exchange_chatgpt(pending_key, pending).await;
            }
            if provider_id == "openai" && method.label.contains("browser") {
                let device_fallback = matches!(
                    pending.read().await.get(pending_key),
                    Some(ProviderOAuthPending::OpenAiHeadless { .. })
                );
                let auth = if device_fallback {
                    poll_openai_headless(pending_key, pending).await?
                } else {
                    exchange_openai_browser(pending_key, pending).await?
                };
                return Ok(auth);
            }
            if provider_id == "openai" && method.label.contains("headless") {
                let auth = poll_openai_headless(pending_key, pending).await?;
                return Ok(auth);
            }
            if provider_id.starts_with("github-copilot") {
                let auth = poll_github_copilot(pending_key, pending).await?;
                return Ok(auth);
            }
            if let Some(code) = code.filter(|code| !code.trim().is_empty()) {
                return Ok(AuthInfo::OAuth {
                    refresh: code.to_string(),
                    access: code.to_string(),
                    expires: 0,
                    account_id: None,
                    enterprise_url: None,
                    client_id: None,
                });
            }
            anyhow::bail!("OAuth token is required for provider {provider_id}")
        }
    }
}

/// Refresh an about-to-expire OAuth access token for providers that need it in
/// the OpenAI-compatible streaming path (currently xAI Grok). Returns the auth
/// unchanged for everything else. Never send a known-expired token or silently
/// switch an OAuth account to an environment API key.
pub async fn refresh_oauth_if_needed(
    provider_id: &str,
    auth: Option<AuthInfo>,
    auth_store: &AuthStore,
    client: &reqwest::Client,
) -> anyhow::Result<Option<AuthInfo>> {
    if provider_id != "xai" {
        return Ok(auth);
    }
    let Some(AuthInfo::OAuth {
        access, refresh, expires, ..
    }) = &auth
    else {
        return Ok(auth);
    };
    if !xai_needs_refresh(access, refresh, *expires, crate::now_millis())? {
        return Ok(auth);
    }
    // Pin the connection before network I/O. The default may change mid-refresh.
    let Some((connection, neoism_agent_service_api::ProviderCredential::OAuth {
        refresh: current, ..
    })) = auth_store.service().resolve("xai", auth_store.connection_id(), auth_store.scope())
        .await.map_err(|_| anyhow::anyhow!("could not resolve xAI connection"))?
    else {
        anyhow::bail!("xAI connection changed; retry the request")
    };
    if current != *refresh {
        anyhow::bail!("xAI credential changed; retry the request")
    }
    let pinned = auth_store.scoped(auth_store.scope().clone(), Some(connection.connection_id));
    let refreshed = match provider_auth_xai::refresh_xai_oauth(client, refresh).await {
        Ok(value) => value,
        Err(_) if !access.trim().is_empty() && *expires > crate::now_millis() => return Ok(auth),
        Err(_) => anyhow::bail!("xAI OAuth refresh failed; reconnect xAI"),
    };
    if !matches!(pinned.get("xai").await?, Some(AuthInfo::OAuth { refresh: saved, .. }) if saved == current) {
        anyhow::bail!("xAI credential changed; retry the request")
    }
    pinned.set("xai", refreshed.clone()).await?;
    Ok(Some(refreshed))
}

fn xai_needs_refresh(access: &str, refresh: &str, expires: u64, now: u64) -> anyhow::Result<bool> {
    // Zero is an unknown expiry (e.g. a pasted access token).
    let usable = !access.trim().is_empty() && (expires == 0 || expires > now);
    if refresh.trim().is_empty() {
        if !usable {
            anyhow::bail!("xAI OAuth token is missing or expired; reconnect xAI")
        }
        return Ok(false);
    }
    Ok(!usable || (expires != 0 && expires <= now.saturating_add(60_000)))
}

#[test]
fn xai_refresh_respects_unknown_expiry_and_nonrenewable_tokens() {
    assert!(!xai_needs_refresh("a", "", 0, 100).unwrap());
    assert!(!xai_needs_refresh("a", "", 101, 100).unwrap());
    assert!(xai_needs_refresh("a", "", 100, 100).is_err());
    assert!(xai_needs_refresh("", "", 0, 100).is_err());
    assert!(xai_needs_refresh("a", "r", 60_100, 100).unwrap());
    assert!(!xai_needs_refresh("a", "r", 60_101, 100).unwrap());
}

#[cfg(test)]
#[path = "provider_auth_tests.rs"]
mod tests;
