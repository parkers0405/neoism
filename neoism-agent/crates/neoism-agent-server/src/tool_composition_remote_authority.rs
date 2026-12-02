//! Authority for a reviewed remote MCP binding. Catalog inspection is not a
//! dispatch permit: the local adapter also needs a fresh, fenced store claim.

use std::{path::Path, sync::atomic::Ordering, time::Duration};

use anyhow::{ensure, Context, Result};
use neoism_agent_core::{
    AgentConfigDocument, McpConfig, McpOAuthSetting, PermissionAction, PermissionRule, SessionInfo,
    UserModel,
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use super::background::{self, Owner};
use crate::{
    mcp::{tool_runtime_id, DetachedBinding, DetachedRemote, ProviderPin},
    state::AppState,
    workspace_runtime::PluginGenerationLease,
};

const MODE: &str = "detached_no_auth_remote_candidate_v3";
const OPT_IN: &str = "no_auth_remote";
const TIMEOUT: Duration = Duration::from_secs(5);

/// Independent trusted review, not data from a script, saved checkpoint,
/// workspace config, or the remote server. The digest covers the entire raw
/// tools/list declaration, including full input/output schemas and extensions.
pub(super) struct Review<'a> {
    pub server: &'a str,
    pub tool: &'a str,
    pub endpoint: &'a str,
    pub provider: &'a ProviderPin,
    pub definition_sha256: [u8; 32],
}

pub(super) struct Authority {
    owner: Owner,
    tenant: String,
    generation: PluginGenerationLease,
    turn: Value,
    stored: Value,
    config: McpConfig,
    binding: DetachedBinding,
    metadata: Value,
}

fn safe_name(name: &str) -> bool {
    name.len() <= 64 && name.split('_').all(|part| {
        !part.is_empty() && part.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
    })
}

fn exact_allow(rules: &[PermissionRule], permission: &str, pattern: &str) -> bool {
    let rule = crate::permission::evaluate(permission, pattern, rules);
    rule.permission == permission && rule.pattern == pattern && rule.action == PermissionAction::Allow
}

fn check_rules(rules: &[PermissionRule], id: &str) -> Result<()> {
    ensure!(
        background::explicitly_allowed(rules)
            && exact_allow(rules, "compose_background", OPT_IN)
            && exact_allow(rules, "mcp", id)
            && crate::permission::evaluate("compose", "*", rules).action == PermissionAction::Allow
            && crate::permission::disabled(&["execute".into(), id.into()], rules).is_empty(),
        "remote composition requires explicit effective background and exact MCP grants"
    );
    Ok(())
}

fn selected_config<'a>(config: &'a AgentConfigDocument, review: &Review<'_>) -> Result<&'a McpConfig> {
    review.provider.validate()?;
    ensure!(safe_name(review.server) && safe_name(review.tool), "unsupported raw MCP names");
    ensure!(!matches!(review.server, "computer" | "browser_chrome" | "browser_firefox"), "built-in MCP is not eligible");
    let server_id = tool_runtime_id(review.server, "probe");
    ensure!(
        !config.mcp.keys().any(|name| name != review.server && tool_runtime_id(name, "probe").eq_ignore_ascii_case(&server_id)),
        "ambiguous configured MCP server name"
    );
    ensure!(config.mcp_enabled.get(review.server) != Some(&false), "reviewed MCP server is disabled");
    let entry = config.mcp.get(review.server).context("reviewed MCP server is no longer configured")?;
    let McpConfig::Remote { url, enabled: Some(true), oauth: Some(McpOAuthSetting::Disabled(false)), headers: None, .. } = entry else {
        anyhow::bail!("reviewed MCP requires explicitly enabled remote MCP with oauth: false and no headers");
    };
    let endpoint = reqwest::Url::parse(url).map_err(|_| anyhow::anyhow!("invalid reviewed MCP endpoint"))?;
    ensure!(
        url == review.endpoint && endpoint.as_str() == url && endpoint.scheme() == "https"
            && endpoint.host_str().is_some() && endpoint.username().is_empty()
            && endpoint.password().is_none() && endpoint.query().is_none() && endpoint.fragment().is_none(),
        "reviewed MCP endpoint is not the exact credential-free HTTPS endpoint"
    );
    Ok(entry)
}

fn stored_authority(session: &SessionInfo) -> Value {
    json!({"rules": session.permission.as_deref().unwrap_or_default(), "model": session.model, "agent": session.agent})
}

fn turn_authority(rules: &[PermissionRule], model: &UserModel) -> Value {
    // Arrays preserve last-match-wins rule order; model includes its actual
    // provider connection and variant, not just the displayed model name.
    json!({"rules": rules, "model": model})
}

impl Authority {
    /// `rules` are the effective ordered base rules of the selected model turn;
    /// never append approvals or one-off grants. `generation` is that turn's
    /// workspace lease. The persisted session must independently opt in.
    pub(super) fn capture(
        state: &AppState,
        session: &SessionInfo,
        directory: &str,
        rules: &[PermissionRule],
        model: &UserModel,
        generation: PluginGenerationLease,
        review: &Review<'_>,
    ) -> Result<Self> {
        let owner = Owner::new(state, session, directory).map_err(anyhow::Error::msg)?;
        owner.ensure_dispatch(state, session, directory, &generation).map_err(anyhow::Error::msg)?;
        ensure!(!state.is_retired() && !model.provider_id.is_empty() && !model.model_id.is_empty(), "remote composition requires a resolved active model");
        ensure!(
            !state.services().builtin_mcp_services().any(|(name, _)| name.eq_ignore_ascii_case(review.server)),
            "built-in MCP is not eligible"
        );
        let config = selected_config(generation.config(), review)?.clone();
        let id = tool_runtime_id(review.server, review.tool);
        check_rules(rules, &id)?;
        check_rules(session.permission.as_deref().unwrap_or_default(), &id)?;
        let turn = turn_authority(rules, model);
        let stored = stored_authority(session);
        let tenant = crate::caller::session_tenant(session).to_owned();
        let metadata = json!({
            "mode": MODE, "session": session.id, "tenant": tenant,
            "directory": directory, "project": session.project_id, "workspace": session.workspace_id,
            "turn": turn, "stored": stored,
            "remote": {"transport": "credential_free_streamable_https", "config": config,
                "server": review.server, "tool": review.tool, "provider": review.provider,
                "definitionSha256": review.definition_sha256},
        });
        let binding = DetachedBinding {
            provider: review.provider.clone(),
            raw_tool_name: review.tool.into(),
            definition_sha256: review.definition_sha256,
            // Only a digest crosses the wire, never session/model/rule data.
            authority_sha256: Sha256::digest(serde_json::to_vec(&metadata)?).into(),
        };
        Ok(Self { owner, tenant, generation, turn, stored, config, binding, metadata })
    }

    pub(super) fn metadata(&self) -> &Value {
        &self.metadata
    }

    async fn check_local(&self, state: &AppState, active: &str) -> Result<()> {
        let id = self.owner.session.as_str();
        let session = state.inner.store.get_session(id).await?.context("remote composition session no longer exists")?;
        self.owner.ensure_dispatch(state, &session, &self.owner.directory, &self.generation).map_err(anyhow::Error::msg)?;
        ensure!(
            !state.is_retired() && self.stored == stored_authority(&session)
                && crate::windows_process::canonicalize_path(Path::new(&session.directory)).ok().as_deref()
                    == Some(Path::new(&self.owner.directory)),
            "remote composition session authority changed"
        );
        let current = state.try_plugin_snapshot_for_tenant(&self.tenant, &self.owner.directory).await.map_err(anyhow::Error::msg)?;
        ensure!(self.generation.same_generation(&current) && !current.is_retiring(), "remote composition workspace generation changed");
        ensure!(
            state.inner.store.fresh_interactive_prompt_claim(id, active).await?
                && state.inner.session_coordinator.active_run(id).await.is_some_and(|run| {
                    run.id == active && !run.cancel.load(Ordering::SeqCst)
                })
                && !state.is_retired() && !current.is_retiring(),
            "remote composition requires a fresh interactive turn"
        );
        Ok(())
    }

    /// Local only: neither saving a new snapshot nor rejecting a mismatched
    /// checkpoint should disclose anything to the configured endpoint.
    pub(super) async fn prepare(
        self, state: &AppState, active: &str,
    ) -> Result<Prepared> {
        tokio::time::timeout(TIMEOUT, async {
            self.check_local(state, active).await?;
            Ok(Prepared { authority: self, active: active.into() })
        }).await.context("remote composition preparation timed out")?
    }
}

/// Local turn authority. No call method, raw transport accessor, or conversion
/// into an executable tool descriptor.
pub(crate) struct Prepared {
    authority: Authority,
    active: String,
}

impl Prepared {
    /// Validate the actual unhydrated row used for the SQL compare, not just a
    /// separate get_session read. This first storage mode excludes all hosted
    /// associations (including revoked ones) and non-local database tenants.
    pub(crate) fn check_store_stamp(&self, state: &AppState, stamp: &str) -> Result<()> {
        let (raw, tenant, hosted, revoked, directory): (String, String, Option<String>, Option<String>, Option<String>) = serde_json::from_str(stamp)?;
        ensure!(tenant == "local" && self.authority.tenant == tenant && hosted.is_none() && revoked.is_none() && directory.is_none(), "reviewed storage requires an unassociated local session");
        let session: SessionInfo = serde_json::from_str(&raw)?;
        self.authority.owner.ensure_dispatch(state, &session, &self.authority.owner.directory, &self.authority.generation).map_err(anyhow::Error::msg)?;
        ensure!(stored_authority(&session) == self.authority.stored, "reviewed store grants changed");
        Ok(())
    }

    /// Only captured/rechecked server state, never strings supplied by a claimant.
    /// The authority includes exact owner, ordered grants, model and HTTPS config;
    /// bind the full wire binding too, not just its human-readable tool name.
    pub(crate) fn store_scope(&self) -> (&Owner, &str, String) {
        (&self.authority.owner, &self.active, json!({
            "authority": &self.authority.metadata, "binding": &self.authority.binding,
        }).to_string())
    }

    pub(crate) async fn recheck(&self, state: &AppState, rules: &[PermissionRule], model: &UserModel) -> Result<()> {
        ensure!(self.authority.turn == turn_authority(rules, model), "remote composition turn authority changed");
        tokio::time::timeout(TIMEOUT, self.authority.check_local(state, &self.active)).await.context("remote composition recheck timed out")?
    }

    /// Called only once the pending row, snapshot and local authority match.
    /// No operation identity or arguments are sent during negotiation.
    pub(crate) async fn check_claim_provider(&self) -> Result<()> {
        tokio::time::timeout(TIMEOUT, async {
            let mut remote = DetachedRemote::connect(&self.authority.config, TIMEOUT, self.authority.binding.clone()).await?;
            remote.verify_lookup_protocol().await
        }).await.context("reviewed provider preclaim timed out")?
    }

    /// No identity can be supplied by a caller. A pending checkpoint is known
    /// unsent; a miss or failure after association never transitions it back.
    pub(super) async fn recover(&self, state: &AppState, rules: &[PermissionRule], model: &UserModel,
        id: &str, limits: &neoism_agent_composition::Limits) -> Result<Recovery> {
        let Some(key) = self.lookup_reviewed(state, rules, model, id, limits).await? else {
            return Ok(Recovery::Unsent);
        };
        let observed = tokio::time::timeout(TIMEOUT, async {
            let mut remote = DetachedRemote::connect(&self.authority.config, TIMEOUT, self.authority.binding.clone()).await?;
            remote.verify_lookup_protocol().await?;
            // Reauthorize after negotiation, before disclosing the key. Also
            // reauthorize after the response, before releasing provider data.
            ensure!(self.lookup_reviewed(state, rules, model, id, limits).await? == Some(key), "operation scope changed");
            let result = remote.lookup_result_once(key).await?;
            ensure!(self.lookup_reviewed(state, rules, model, id, limits).await? == Some(key), "operation scope changed");
            #[cfg(feature = "reviewed-local")]
            self.take_reviewed(state, rules, model, id, key).await?;
            Ok::<_, anyhow::Error>(result)
        }).await;
        Ok(match observed {
            Ok(Ok(result)) => Recovery::Observed(result),
            _ => Recovery::Uncertain,
        })
    }
}

pub(super) enum Recovery { Unsent, Uncertain, Observed(Value) }

// Private local-host boundary. Never deserialize this capability from an HTTP
// body, a tool argument, an MCP reply or a workspace configuration layer.
#[cfg(feature = "reviewed-local")]
#[path = "reviewed_local.rs"]
pub mod local;

#[cfg(feature = "reviewed-store-smoke")]
#[path = "reviewed_store_smoke.rs"]
pub(super) mod smoke;

#[cfg(test)]
#[path = "tool_composition_remote_authority_tests.rs"]
mod tests;