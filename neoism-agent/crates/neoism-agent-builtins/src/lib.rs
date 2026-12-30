//! First-party Agent plugins.
//!
//! These built-ins use the same public registration/runtime contracts as
//! third-party plugins. The crate deliberately does not depend on the server;
//! server-owned persistence or tool-kernel behavior is supplied through the
//! narrow host traits exposed by individual plugins.

use std::path::PathBuf;
use std::sync::Arc;

use tokio::sync::{oneshot, Mutex};

pub mod auth_store;
pub mod plugin;
pub mod provider;
mod provider_auth;
mod provider_auth_browser;
mod provider_catalog;
pub mod provider_error;
mod provider_responses;
mod provider_service;
mod provider_transform;
#[cfg(windows)]
pub mod windows_acl;

pub use provider_service::ProviderPlatform;

pub enum ProviderOAuthPending {
    OpenAiBrowser {
        issuer: String,
        redirect_uri: String,
        code_verifier: String,
        state: String,
        receiver: Arc<Mutex<Option<oneshot::Receiver<Result<String, String>>>>>,
    },
    OpenAiChatGpt {
        issuer: String,
        redirect_uri: String,
        code_verifier: String,
        nonce: String,
        /// The client an existing connection registered; a first sign-in learns it on the callback.
        client_id: Option<String>,
        receiver: Arc<Mutex<Option<oneshot::Receiver<Result<(String, Option<String>), String>>>>>,
    },
    OpenAiHeadless {
        issuer: String,
        device_auth_id: String,
        user_code: String,
        interval_ms: u64,
    },
    GithubCopilot {
        access_token_url: String,
        device_code: String,
        interval_ms: u64,
        enterprise_url: Option<String>,
    },
    XaiLoopback {
        redirect_uri: String,
        code_verifier: String,
    },
    XaiDevice {
        device_code: String,
        interval_ms: u64,
    },
}

fn now_millis() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .try_into()
        .unwrap_or(u64::MAX)
}

pub fn default_cache_dir() -> PathBuf {
    neoism_agent_service_api::server_registry::cache_directory()
}
