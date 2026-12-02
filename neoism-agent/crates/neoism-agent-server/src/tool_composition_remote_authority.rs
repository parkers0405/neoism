//! Preparation for a detached remote MCP binding, not a dispatch API. An
//! ordinary `tools/call` cannot condition execution on the tool definition that
//! was reviewed. A reqwest client also does not pin one physical connection.
//! Do not let this evidence claim a checkpoint or execute an MCP tool.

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
    mcp::{tool_runtime_id, CredentialFreeRemote},
    state::AppState,
    workspace_runtime::PluginGenerationLease,
};

const MODE: &str = "detached_no_auth_remote_candidate_v1";
const OPT_IN: &str = "no_auth_remote";
const TIMEOUT: Duration = Duration::from_secs(5);

/// Independent trusted review, not data from a script, saved checkpoint,
/// workspace config, or the remote server. The digest covers the entire raw
/// tools/list declaration, including full input/output schemas and extensions.
pub(super) struct Review<'a> {
    pub server: &'a str,
    pub tool: &'a str,
    pub endpoint: &'a str,
    pub definition_sha256: [u8; 32],
}

pub(super) struct Authority {
    owner: Owner,
    tenant: String,
    generation: PluginGenerationLease,
    turn: Value,
    stored: Value,
    config: McpConfig,
    server: String,
    tool: String,
    definition: [u8; 32],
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
                "server": review.server, "tool": review.tool, "definitionSha256": review.definition_sha256},
        });
        Ok(Self { owner, tenant, generation, turn, stored, config, server: review.server.into(),
            tool: review.tool.into(), definition: review.definition_sha256, metadata })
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

    /// Prepare against the saved authority before touching the configured
    /// endpoint. A future claimant must still atomically compare the session
    /// stamp and fresh prompt claim, and require provider-side conditional dispatch.
    pub(super) async fn prepare(
        self, state: &AppState, active: &str, expected: &Value,
    ) -> Result<Prepared> {
        ensure!(&self.metadata == expected, "remote composition checkpoint authority changed");
        tokio::time::timeout(TIMEOUT, async {
            self.check_local(state, active).await?;
            let mut remote = CredentialFreeRemote::connect(&self.config, TIMEOUT).await?;
            verify_definition(&mut remote, &self.tool, self.definition).await?;
            self.check_local(state, active).await?;
            Ok(Prepared { authority: self, remote, active: active.into() })
        }).await.context("remote composition preparation timed out")?
    }
}

/// Keeps the inspected MCP session private. Deliberately has no call method,
/// raw transport accessor, or conversion into an executable tool descriptor.
pub(super) struct Prepared {
    authority: Authority,
    remote: CredentialFreeRemote,
    active: String,
}

impl Prepared {
    pub(super) async fn recheck(mut self, state: &AppState, rules: &[PermissionRule], model: &UserModel) -> Result<Self> {
        ensure!(self.authority.turn == turn_authority(rules, model), "remote composition turn authority changed");
        tokio::time::timeout(TIMEOUT, async {
            self.authority.check_local(state, &self.active).await?;
            verify_definition(&mut self.remote, &self.authority.tool, self.authority.definition).await?;
            self.authority.check_local(state, &self.active).await?;
            Ok(self)
        }).await.context("remote composition recheck timed out")?
    }
}

async fn verify_definition(remote: &mut CredentialFreeRemote, tool: &str, expected: [u8; 32]) -> Result<()> {
    let raw = remote.reviewed_definition(tool).await?;
    let actual: [u8; 32] = Sha256::digest(raw.get().as_bytes()).into();
    ensure!(actual == expected, "reviewed MCP tool definition changed");
    Ok(())
}

#[cfg(test)]
#[path = "tool_composition_remote_authority_tests.rs"]
mod tests;