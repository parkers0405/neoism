use std::{
    collections::BTreeMap,
    time::{SystemTime, UNIX_EPOCH},
};

use anyhow::{anyhow, Context};
#[cfg(test)]
use neoism_agent_core::{Id, IdKind};
use neoism_agent_core::{
    McpAuthStartResponse, McpConfig, McpOAuthConfig, McpOAuthSetting,
    McpStatus,
};
use rand::{distributions::Alphanumeric, Rng};
use reqwest::header::{ACCEPT, CONTENT_TYPE};
use reqwest::StatusCode;
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::mcp_auth::{McpAuthClientInfo, McpAuthStore, McpAuthTokens};
use neoism_agent_service_api::{CredentialScope, McpConnectionRef, McpOAuthAttempt};

#[path = "mcp_oauth_discovery.rs"]
mod mcp_oauth_discovery;

#[cfg(test)]
pub(super) use mcp_oauth_discovery::origin;
use mcp_oauth_discovery::{oauth_endpoints, OAuthEndpoints};

pub(super) async fn remote_auth_status_async(
    name: &str,
    url: &str,
    oauth: &Option<McpOAuthSetting>,
    auth_store: &McpAuthStore,
) -> McpStatus {
    let Some(oauth) = usable_oauth_config(oauth) else {
        return McpStatus::Connected;
    };
    match refresh_oauth_tokens(name, url, oauth, auth_store, None).await {
        Ok(true) => McpStatus::Connected,
        Ok(false) => McpStatus::NeedsAuth,
        Err(error) => McpStatus::Failed {
            error: error.to_string(),
        },
    }
}

#[cfg(test)]
pub(crate) async fn auth_start(
    services: &neoism_agent_service_api::AgentServices,
    directory: &str,
    name: &str,
    auth_store: &McpAuthStore,
) -> anyhow::Result<McpAuthStartResponse> {
    let config = neoism_agent_builtins::plugin::config::load(services, directory)?
        .0
        .mcp;
    auth_start_with_config(&config, directory, name, auth_store, None).await
}

pub(crate) async fn auth_start_with_config(
    config: &BTreeMap<String, McpConfig>,
    directory: &str,
    name: &str,
    auth_store: &McpAuthStore,
    peer_redirect_uri: Option<&str>,
) -> anyhow::Result<McpAuthStartResponse> {
    let remote = config
        .get(name)
        .ok_or_else(|| anyhow!("MCP server {name} is not configured"))?;
    let McpConfig::Remote { url, oauth, .. } = remote else {
        return Err(anyhow!("MCP server {name} does not support OAuth"));
    };
    let oauth = usable_oauth_config(oauth)
        .ok_or_else(|| anyhow!("MCP server {name} does not support OAuth"))?;
    let default_redirect_uri = redirect_uri(name, oauth);
    let redirect_uri = if oauth.redirect_uri.is_some() {
        default_redirect_uri.clone()
    } else if let Some(uri) = peer_redirect_uri {
        let parsed =
            reqwest::Url::parse(uri).context("invalid peer MCP OAuth redirect URI")?;
        if !is_peer_callback_uri(&parsed, name) {
            return Err(anyhow!("invalid peer MCP OAuth callback route"));
        }
        uri.to_string()
    } else {
        public_redirect_uri(name)?.unwrap_or_else(|| default_redirect_uri.clone())
    };
    let existing = stored_client_info(name, url, auth_store).await?;
    // Registrations are bound to their redirect URI. Legacy registrations did
    // not persist that URI, so their allowlist cannot be assumed to match the
    // current callback (whose route has changed before).
    let needs_registration = configured_client_id(oauth).is_none()
        && !registration_matches_redirect(existing.as_ref(), &redirect_uri);
    let endpoints = oauth_endpoints(url, oauth, true, false, needs_registration).await;
    if needs_registration {
        let registration_url = endpoints.registration_url.as_deref()
            .ok_or_else(|| anyhow!("MCP OAuth redirect requires dynamic client registration or a configured client ID"))?;
        register_oauth_client(
            name,
            url,
            oauth,
            registration_url,
            auth_store,
            &redirect_uri,
        )
        .await?;
    }
    let client =
        oauth_client_credentials(name, url, oauth, &endpoints, auth_store, true).await?;
    let authorization_url = endpoints.authorization_url;
    // This nonce is also the admission capability for the browser-only
    // callback. Do not use timestamp-ordered resource identifiers here.
    let state = random_oauth_string(64);
    let code_verifier = random_oauth_string(64);
    let code_challenge = pkce_challenge(&code_verifier);
    let mut params = vec![
        ("response_type", "code".to_string()),
        ("client_id", client.client_id.clone()),
        ("redirect_uri", redirect_uri.clone()),
        ("state", state.clone()),
        ("code_challenge", code_challenge),
        ("code_challenge_method", "S256".to_string()),
    ];
    if let Some(scope) = oauth.scope.as_ref().filter(|scope| !scope.is_empty()) {
        params.push(("scope", scope.clone()));
    }

    let _guard = auth_store.token_guard(name, url).await;
    let mut entry = auth_store.get_for_url(name, url).await?.unwrap_or_default();
    entry.tokens = None;
    entry.client_registration = client.client_info;
    auth_store.set_for_url(name, url, entry).await?;
    auth_store
        .put_attempt(McpOAuthAttempt {
            scope: auth_store.scope().clone(),
            connection: McpAuthStore::connection(name, url),
            state: state.clone(),
            code_verifier,
            redirect_uri: redirect_uri.clone(),
            directory: directory.to_string(),
            expires_at: unix_timestamp().saturating_add(600),
        })
        .await?;

    Ok(McpAuthStartResponse {
        authorization_url: append_query(&authorization_url, &params),
        oauth_state: state,
    })
}

pub(crate) async fn auth_callback_with_config(
    config: &BTreeMap<String, McpConfig>,
    _directory: &str,
    name: &str,
    code: &str,
    state: Option<&str>,
    auth_store: &McpAuthStore,
) -> anyhow::Result<McpStatus> {
    let remote = config
        .get(name)
        .ok_or_else(|| anyhow!("MCP server {name} is not configured"))?;
    let McpConfig::Remote { url, oauth, .. } = remote else {
        return Err(anyhow!("MCP server {name} does not support OAuth"));
    };
    usable_oauth_config(oauth)
        .ok_or_else(|| anyhow!("MCP server {name} does not support OAuth"))?;
    let attempt = match state {
        Some(state) => auth_store.consume_attempt(state, true).await?,
        None => auth_store.consume_connection_attempt(name, url).await?,
    }
    .ok_or_else(|| {
        anyhow!("MCP OAuth flow for {name} was not started, expired, or was already used")
    })?;
    auth_callback_with_attempt(config, name, code, attempt, auth_store).await
}

pub(crate) async fn auth_callback_with_attempt(
    config: &BTreeMap<String, McpConfig>,
    name: &str,
    code: &str,
    attempt: McpOAuthAttempt,
    auth_store: &McpAuthStore,
) -> anyhow::Result<McpStatus> {
    let remote = config
        .get(name)
        .ok_or_else(|| anyhow!("MCP server {name} is not configured"))?;
    let McpConfig::Remote { url, oauth, .. } = remote else {
        return Err(anyhow!("MCP server {name} does not support OAuth"));
    };
    let oauth = usable_oauth_config(oauth)
        .ok_or_else(|| anyhow!("MCP server {name} does not support OAuth"))?;
    if attempt.scope != *auth_store.scope()
        || attempt.connection != McpAuthStore::connection(name, url)
    {
        return Err(anyhow!("MCP OAuth callback scope or connection mismatch"));
    }
    let code_verifier = attempt.code_verifier;
    let endpoints = oauth_endpoints(url, oauth, false, true, false).await;
    let client =
        oauth_client_credentials(name, url, oauth, &endpoints, auth_store, false).await?;
    let token_url = endpoints.token_url;
    let redirect_uri = attempt.redirect_uri;
    let mut params = vec![
        ("grant_type", "authorization_code".to_string()),
        ("code", code.to_string()),
        ("client_id", client.client_id),
        ("redirect_uri", redirect_uri),
        ("code_verifier", code_verifier),
    ];
    if let Some(secret) = client.client_secret.filter(|secret| !secret.is_empty()) {
        params.push(("client_secret", secret));
    }

    let response = reqwest::Client::new()
        .post(&token_url)
        .header("accept", "application/json")
        .form(&params)
        .send()
        .await
        .with_context(|| format!("failed to exchange MCP OAuth code at {token_url}"))?;
    let status = response.status();
    let body = response.text().await.unwrap_or_default();
    if !status.is_success() {
        return Err(anyhow!("MCP OAuth token exchange failed with {status}"));
    }
    let tokens: OAuthTokenResponse = serde_json::from_str(&body)
        .context("failed to parse MCP OAuth token response")?;
    let _guard = auth_store.token_guard(name, url).await;
    let mut entry = auth_store.get_for_url(name, url).await?.unwrap_or_default();
    entry.tokens = Some(McpAuthTokens {
        access_token: tokens.access_token,
        refresh_token: tokens.refresh_token,
        expires_at: tokens.expires_at.or_else(|| {
            tokens
                .expires_in
                .map(|expires_in| unix_timestamp() + expires_in)
        }),
    });
    if let Some(scope) = tokens.scope {
        entry.scopes = scope.split_whitespace().map(str::to_owned).collect();
    }
    auth_store.set_for_url(name, url, entry).await?;

    Ok(super::status_for_entry(name, remote, auth_store).await)
}

pub(crate) async fn authenticate_status_with_config(
    config: &BTreeMap<String, McpConfig>,
    name: &str,
    auth_store: &McpAuthStore,
) -> anyhow::Result<McpStatus> {
    let remote = config
        .get(name)
        .ok_or_else(|| anyhow!("MCP server {name} is not configured"))?;
    Ok(super::status_for_entry(name, remote, auth_store).await)
}
pub(super) fn usable_oauth_config(
    oauth: &Option<McpOAuthSetting>,
) -> Option<&McpOAuthConfig> {
    match oauth {
        Some(McpOAuthSetting::Config(config)) => Some(config),
        Some(McpOAuthSetting::Disabled(_)) | None => None,
    }
}

fn configured_client_id(oauth: &McpOAuthConfig) -> Option<&str> {
    oauth.client_id.as_deref().filter(|value| !value.is_empty())
}

pub(super) async fn usable_tokens_for_url(
    name: &str,
    url: &str,
    auth_store: &McpAuthStore,
) -> anyhow::Result<Option<bool>> {
    let Some(entry) = auth_store.get_for_url(name, url).await? else {
        return Ok(None);
    };
    let Some(tokens) = entry.tokens else {
        return Ok(None);
    };
    Ok(Some(!tokens_expired(&tokens)
        || tokens.refresh_token.as_ref().is_some_and(|token| !token.is_empty())))
}

pub(super) async fn refresh_oauth_tokens(
    name: &str,
    url: &str,
    oauth: &McpOAuthConfig,
    auth_store: &McpAuthStore,
    rejected_access_token: Option<&str>,
) -> anyhow::Result<bool> {
    let _guard = auth_store.token_guard(name, url).await;
    type RetryTimes = BTreeMap<(CredentialScope, McpConnectionRef), std::time::Instant>;
    static RETRY_AFTER: std::sync::OnceLock<std::sync::Mutex<RetryTimes>> = std::sync::OnceLock::new();
    let Some(entry) = auth_store.get_for_url(name, url).await? else {
        return Ok(false);
    };
    let Some(existing_tokens) = entry.tokens else {
        return Ok(false);
    };
    // Re-read under the lock: another request may already have rotated this grant.
    let refresh_due = existing_tokens.expires_at.is_some_and(|expiry| {
        expiry <= unix_timestamp().saturating_add(30)
    });
    if match rejected_access_token {
        Some(rejected) => existing_tokens.access_token != rejected && !tokens_expired(&existing_tokens),
        None => !refresh_due,
    } {
        return Ok(true);
    }
    let retry_key = (auth_store.scope().clone(), McpAuthStore::connection(name, url));
    {
        let mut retries = RETRY_AFTER.get_or_init(Default::default).lock().expect("MCP refresh retries poisoned");
        retries.retain(|_, deadline| *deadline > std::time::Instant::now());
        if rejected_access_token.is_none() && !tokens_expired(&existing_tokens) && retries.contains_key(&retry_key) {
            return Ok(true);
        }
    }
    let Some(refresh_token) = existing_tokens.refresh_token.clone().filter(|token| !token.is_empty()) else {
        if rejected_access_token.is_none() && !tokens_expired(&existing_tokens) {
            return Ok(true);
        }
        if rejected_access_token.is_some() {
            auth_store.clear_tokens(name, url).await?;
        }
        return Ok(false);
    };
    let (name, url, oauth, auth_store) = (name.to_owned(), url.to_owned(), oauth.clone(), auth_store.clone());
    let proactive = rejected_access_token.is_none();
    // A cancelled tool call or SSE listener must not abandon a rotating grant
    // after the provider accepts it but before its replacement is persisted.
    tokio::spawn(async move {
        let _guard = _guard;
        let result = exchange_refresh_token(&name, &url, &oauth, &auth_store, refresh_token).await;
        if result.is_err() && proactive && !tokens_expired(&existing_tokens) {
            RETRY_AFTER.get().unwrap().lock().expect("MCP refresh retries poisoned")
                .insert(retry_key, std::time::Instant::now() + std::time::Duration::from_secs(5));
            tracing::warn!(mcp = name, "MCP OAuth proactive refresh failed; retaining the still-valid access token");
            return Ok(true);
        }
        RETRY_AFTER.get().unwrap().lock().expect("MCP refresh retries poisoned").remove(&retry_key);
        result
    }).await.context("MCP OAuth refresh task failed")?
}

async fn exchange_refresh_token(
    name: &str,
    url: &str,
    oauth: &McpOAuthConfig,
    auth_store: &McpAuthStore,
    refresh_token: String,
) -> anyhow::Result<bool> {
    let endpoints = oauth_endpoints(url, oauth, false, true, false).await;
    let client =
        oauth_client_credentials(name, url, oauth, &endpoints, auth_store, false).await?;
    let mut params = vec![
        ("grant_type", "refresh_token".to_string()),
        ("refresh_token", refresh_token.clone()),
        ("client_id", client.client_id),
    ];
    if let Some(secret) = client.client_secret.filter(|secret| !secret.is_empty()) {
        params.push(("client_secret", secret));
    }
    let response = reqwest::Client::new()
        .post(&endpoints.token_url)
        .timeout(std::time::Duration::from_secs(30))
        .header("accept", "application/json")
        .form(&params)
        .send()
        .await
        .with_context(|| {
            format!(
                "failed to refresh MCP OAuth token at {}",
                endpoints.token_url
            )
        })?;
    let status = response.status();
    let body = response.text().await.unwrap_or_default();
    if !status.is_success() {
        let invalid_grant = matches!(status, StatusCode::BAD_REQUEST | StatusCode::UNAUTHORIZED)
            && serde_json::from_str::<Value>(&body).ok()
                .and_then(|body| body.get("error").and_then(Value::as_str).map(str::to_owned))
                .as_deref() == Some("invalid_grant");
        if invalid_grant {
            let cleared = auth_store.clear_tokens(name, url).await?;
            tracing::warn!(
                mcp = name,
                url,
                status = %status,
                cleared,
                "MCP OAuth refresh was rejected; invalidated stored access token"
            );
            return Ok(false);
        }
        return Err(anyhow!("MCP OAuth token refresh failed with {status}"));
    }
    let tokens: OAuthTokenResponse = serde_json::from_str(&body)
        .context("failed to parse MCP OAuth refresh response")?;
    if tokens.access_token.is_empty() {
        return Err(anyhow!("MCP OAuth refresh response contains an empty access token"));
    }
    let mut entry = auth_store.get_for_url(name, url).await?.unwrap_or_default();
    entry.tokens = Some(McpAuthTokens {
        access_token: tokens.access_token,
        refresh_token: tokens.refresh_token.filter(|token| !token.is_empty()).or(Some(refresh_token)),
        expires_at: tokens.expires_at.or_else(|| {
            tokens
                .expires_in
                .map(|expires_in| unix_timestamp().saturating_add(expires_in))
        }),
    });
    if let Some(scope) = tokens.scope {
        entry.scopes = scope.split_whitespace().map(str::to_owned).collect();
    }
    auth_store.set_for_url(name, url, entry).await?;
    Ok(true)
}

fn tokens_expired(tokens: &McpAuthTokens) -> bool {
    tokens
        .expires_at
        .map(|expires_at| expires_at <= unix_timestamp())
        .unwrap_or(false)
}

async fn stored_client_info(
    name: &str,
    url: &str,
    auth_store: &McpAuthStore,
) -> anyhow::Result<Option<McpAuthClientInfo>> {
    let Some(entry) = auth_store.get_for_url(name, url).await? else {
        return Ok(None);
    };
    let Some(client_info) = entry.client_registration else {
        return Ok(None);
    };
    if client_secret_expired(&client_info) {
        return Ok(None);
    }
    Ok(Some(client_info))
}

fn client_secret_expired(client_info: &McpAuthClientInfo) -> bool {
    client_info
        .client_secret_expires_at
        .map(|expires_at| expires_at != 0 && expires_at < unix_timestamp())
        .unwrap_or(false)
}

fn registration_matches_redirect(
    client_info: Option<&McpAuthClientInfo>,
    redirect_uri: &str,
) -> bool {
    client_info.and_then(|client| client.redirect_uri.as_deref()) == Some(redirect_uri)
}

#[derive(Clone)]
struct OAuthClientCredentials {
    client_id: String,
    client_secret: Option<String>,
    client_info: Option<McpAuthClientInfo>,
}

async fn oauth_client_credentials(
    name: &str,
    url: &str,
    oauth: &McpOAuthConfig,
    endpoints: &OAuthEndpoints,
    auth_store: &McpAuthStore,
    allow_registration: bool,
) -> anyhow::Result<OAuthClientCredentials> {
    if let Some(client_id) = configured_client_id(oauth) {
        return Ok(OAuthClientCredentials {
            client_id: client_id.to_string(),
            client_secret: oauth
                .client_secret
                .as_ref()
                .filter(|secret| !secret.is_empty())
                .cloned(),
            client_info: None,
        });
    }

    if let Some(client_info) = stored_client_info(name, url, auth_store).await? {
        return Ok(OAuthClientCredentials {
            client_id: client_info.client_id.clone(),
            client_secret: client_info.client_secret.clone(),
            client_info: Some(client_info),
        });
    }

    if allow_registration {
        if let Some(registration_url) = endpoints.registration_url.as_deref() {
            let client_info = register_oauth_client(
                name,
                url,
                oauth,
                registration_url,
                auth_store,
                &redirect_uri(name, oauth),
            )
            .await?;
            return Ok(OAuthClientCredentials {
                client_id: client_info.client_id.clone(),
                client_secret: client_info.client_secret.clone(),
                client_info: Some(client_info),
            });
        }
    }

    Err(anyhow!(
        "MCP OAuth client_id is required and no dynamic client registration endpoint was discovered"
    ))
}

async fn register_oauth_client(
    name: &str,
    url: &str,
    oauth: &McpOAuthConfig,
    registration_url: &str,
    auth_store: &McpAuthStore,
    redirect_uri: &str,
) -> anyhow::Result<McpAuthClientInfo> {
    let mut body = json!({
        "redirect_uris": [redirect_uri],
        "client_name": "neoism-agent",
        "grant_types": ["authorization_code", "refresh_token"],
        "response_types": ["code"],
        "token_endpoint_auth_method": "none",
    });
    if let Some(scope) = oauth.scope.as_ref().filter(|scope| !scope.is_empty()) {
        body["scope"] = Value::String(scope.clone());
    }

    let response = reqwest::Client::new()
        .post(registration_url)
        .header(ACCEPT, "application/json")
        .header(CONTENT_TYPE, "application/json")
        .json(&body)
        .send()
        .await
        .with_context(|| {
            format!(
                "failed to dynamically register MCP OAuth client at {registration_url}"
            )
        })?;
    let status = response.status();
    let body = response.text().await.unwrap_or_default();
    if !status.is_success() {
        return Err(anyhow!(
            "MCP OAuth client registration failed with {status}"
        ));
    }
    let registered: OAuthClientRegistrationResponse = serde_json::from_str(&body)
        .context("failed to parse MCP OAuth client registration response")?;
    let client_info = McpAuthClientInfo {
        client_id: registered.client_id,
        client_secret: registered.client_secret,
        redirect_uri: Some(redirect_uri.to_string()),
        client_id_issued_at: registered.client_id_issued_at,
        client_secret_expires_at: registered.client_secret_expires_at,
    };
    let mut entry = auth_store.get_for_url(name, url).await?.unwrap_or_default();
    entry.client_registration = Some(client_info.clone());
    auth_store.set_for_url(name, url, entry).await?;
    Ok(client_info)
}

pub(super) async fn bearer_token_for_url(
    name: &str,
    url: &str,
    auth_store: &McpAuthStore,
) -> anyhow::Result<Option<String>> {
    Ok(auth_store
        .get_for_url(name, url)
        .await?
        .and_then(|entry| entry.tokens)
        .filter(|tokens| !tokens_expired(tokens))
        .map(|tokens| tokens.access_token))
}

fn redirect_uri(name: &str, oauth: &McpOAuthConfig) -> String {
    oauth.redirect_uri.clone().unwrap_or_else(|| {
        let server = std::env::var("NEOISM_SERVER")
            .unwrap_or_else(|_| "http://127.0.0.1:4096".to_string());
        format!(
            "{}/v2/plugins/dev.neoism.mcp/{}/auth/callback",
            server.trim_end_matches('/'), form_escape(name).replace('+', "%20")
        )
    })
}

// Trusted worker/controller configuration only. Never infer this from Host or
// X-Forwarded-* headers supplied by a browser/client. Includes a gateway's
// workspace/generation prefix when needed; contains no worker credentials.
fn public_redirect_uri(name: &str) -> anyhow::Result<Option<String>> {
    std::env::var("NEOISM_AGENT_MCP_OAUTH_PUBLIC_BASE_URL").ok()
        .map(|base| public_callback_uri(&base, name)).transpose()
}

fn public_callback_uri(base: &str, name: &str) -> anyhow::Result<String> {
    let mut uri = reqwest::Url::parse(base).context("invalid MCP OAuth public base URL")?;
    let loopback = matches!(uri.host_str(), Some("localhost" | "127.0.0.1" | "[::1]" | "::1"));
    if !(uri.scheme() == "https" || (uri.scheme() == "http" && loopback))
        || uri.host_str().is_none() || !uri.username().is_empty() || uri.password().is_some()
        || uri.query().is_some() || uri.fragment().is_some()
    {
        return Err(anyhow!("MCP OAuth public base URL requires HTTPS (HTTP only on loopback), without credentials, query or fragment"));
    }
    uri.path_segments_mut().map_err(|_| anyhow!("invalid MCP OAuth public base path"))?
        .pop_if_empty().extend(["v2", "plugins", "dev.neoism.mcp", name, "auth", "callback"]);
    Ok(uri.to_string())
}

#[cfg(test)]
pub(super) fn redirect_uri_for_test(name: &str, oauth: &McpOAuthConfig) -> String {
    redirect_uri(name, oauth)
}

fn is_peer_callback_uri(uri: &reqwest::Url, name: &str) -> bool {
    // Match the same encoded path segment sent by HTTP clients; query-form
    // escaping uses '+' for spaces, while callback paths require '%20'.
    let name = form_escape(name).replace('+', "%20");
    matches!(uri.scheme(), "http" | "https")
        && uri.query().is_none()
        && uri.fragment().is_none()
        && uri.path().ends_with(&format!("/v2/plugins/dev.neoism.mcp/{name}/auth/callback"))
}

#[cfg(test)]
mod callback_uri_tests {
    use super::*;

    #[test]
    fn hosted_public_callback_preserves_gateway_scope_and_encodes_name() {
        assert_eq!(
            public_callback_uri("https://gateway.example/workspaces/w/generations/3/", "team + one/two").unwrap(),
            "https://gateway.example/workspaces/w/generations/3/v2/plugins/dev.neoism.mcp/team%20+%20one%2Ftwo/auth/callback"
        );
        assert!(public_callback_uri("http://127.0.0.1:4096", "test").is_ok());
        assert_eq!(public_callback_uri("https://gateway.example/workspaces/w", "a&b").unwrap(),
            "https://gateway.example/workspaces/w/v2/plugins/dev.neoism.mcp/a&b/auth/callback");
        for base in ["http://gateway.example", "https://user:secret@gateway.example", "https://gateway.example/?token=secret", "https://gateway.example/#fragment", "file:///workspace"] {
            assert!(public_callback_uri(base, "test").is_err(), "{base}");
        }
    }

    #[test]
    fn peer_callback_matches_encoded_server_names_without_losing_scope() {
        for (name, encoded) in [
            ("webflow", "webflow"),
            ("my server", "my%20server"),
            ("café + team/one", "caf%C3%A9%20%2B%20team%2Fone"),
            ("percent%name", "percent%25name"),
        ] {
            let uri = reqwest::Url::parse(&format!(
                "http://127.0.0.1:58732/agent/workspaces/debug/v2/plugins/dev.neoism.mcp/{encoded}/auth/callback",
            )).unwrap();
            assert!(is_peer_callback_uri(&uri, name));
            assert!(!is_peer_callback_uri(&uri, "another server"));
        }
        let uri = reqwest::Url::parse("http://localhost/v2/plugins/dev.neoism.mcp/webflow/auth/callback?state=unexpected").unwrap();
        assert!(!is_peer_callback_uri(&uri, "webflow"));
    }
}

fn append_query(base: &str, params: &[(&str, String)]) -> String {
    let separator = if base.contains('?') { '&' } else { '?' };
    let query = params
        .iter()
        .map(|(key, value)| format!("{key}={}", form_escape(value)))
        .collect::<Vec<_>>()
        .join("&");
    format!("{base}{separator}{query}")
}

fn form_escape(value: &str) -> String {
    value
        .bytes()
        .flat_map(|byte| match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                vec![byte as char]
            }
            b' ' => vec!['+'],
            other => format!("%{other:02X}").chars().collect(),
        })
        .collect()
}

fn random_oauth_string(length: usize) -> String {
    rand::thread_rng()
        .sample_iter(&Alphanumeric)
        .take(length)
        .map(char::from)
        .collect()
}

fn pkce_challenge(verifier: &str) -> String {
    use base64::Engine;

    let digest = Sha256::digest(verifier.as_bytes());
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(digest)
}

fn unix_timestamp() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

#[derive(Debug, Deserialize)]
struct OAuthClientRegistrationResponse {
    client_id: String,
    #[serde(default)]
    client_secret: Option<String>,
    #[serde(default)]
    client_id_issued_at: Option<u64>,
    #[serde(default)]
    client_secret_expires_at: Option<u64>,
}

#[derive(Debug, Deserialize)]
struct OAuthTokenResponse {
    access_token: String,
    #[serde(default)]
    refresh_token: Option<String>,
    #[serde(default)]
    expires_in: Option<u64>,
    #[serde(default)]
    expires_at: Option<u64>,
    #[serde(default)]
    scope: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_registration_without_redirect_uri_must_be_replaced() {
        let legacy = McpAuthClientInfo {
            client_id: "legacy-client".to_string(),
            client_secret: None,
            redirect_uri: None,
            client_id_issued_at: None,
            client_secret_expires_at: None,
        };

        assert!(!registration_matches_redirect(
            Some(&legacy),
            "http://127.0.0.1:4096/v2/plugins/dev.neoism.mcp/supabase/auth/callback"
        ));
    }

    #[test]
    fn registration_with_current_redirect_uri_is_reused() {
        let redirect_uri =
            "http://127.0.0.1:4096/v2/plugins/dev.neoism.mcp/supabase/auth/callback";
        let current = McpAuthClientInfo {
            client_id: "current-client".to_string(),
            client_secret: None,
            redirect_uri: Some(redirect_uri.to_string()),
            client_id_issued_at: None,
            client_secret_expires_at: None,
        };

        assert!(registration_matches_redirect(Some(&current), redirect_uri));
    }

    #[tokio::test]
    async fn bearer_token_for_url_ignores_expired_tokens() {
        let path = std::env::temp_dir().join(format!(
            "neoism-agent-mcp-oauth-{}.json",
            Id::ascending(IdKind::Event)
        ));
        let _ = std::fs::remove_file(&path);
        let store = McpAuthStore::new(path.clone());
        store
            .update_tokens(
                "remote",
                "https://mcp.example.com",
                McpAuthTokens {
                    access_token: "old-token".to_string(),
                    refresh_token: Some("refresh-token".to_string()),
                    expires_at: Some(unix_timestamp().saturating_sub(1)),
                },
            )
            .await
            .unwrap();
        assert_eq!(
            bearer_token_for_url("remote", "https://mcp.example.com", &store)
                .await
                .unwrap(),
            None
        );
        let _ = std::fs::remove_file(path);
    }
}
