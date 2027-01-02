//! Short-lived credentials minted by an authenticated Neoism workspace daemon.
//!
//! The daemon and Agent server already share the daemon authentication key in
//! `NEOISM_DAEMON_TOKEN`; this format deliberately derives from that key rather
//! than introducing another persisted full-access secret.

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

pub const ISSUER: &str = "neoism-workspace-daemon";
pub const AUDIENCE: &str = "neoism-agent-server";
pub const PREFIX: &str = "neoism-daemon-v1";
pub const MAX_LIFETIME_SECS: i64 = 120;
pub const AGENT_SIGNING_KEY_ENV: &str = "NEOISM_AGENT_SIGNING_KEY";

/// One trust-root path for the desktop, temporary hosts, and Agent verifier.
/// Product config/data directories are deliberately not involved.
pub fn canonical_daemon_token_path() -> std::path::PathBuf {
    #[cfg(unix)]
    {
        if let Some(runtime) = std::env::var_os("XDG_RUNTIME_DIR").filter(|v| !v.is_empty()) {
            return std::path::PathBuf::from(runtime).join("neoism/daemon-token");
        }
        std::env::temp_dir()
            .join(format!("neoism-{}", unsafe { libc::geteuid() }))
            .join("daemon-token")
    }
    #[cfg(not(unix))]
    {
        windows_daemon_token_path(&std::env::temp_dir(), std::env::var("USERNAME").ok().as_deref())
    }
}

pub fn windows_daemon_token_path(temp: &std::path::Path, username: Option<&str>) -> std::path::PathBuf {
    let user = username.filter(|name| !name.is_empty()).map(|name| {
        name.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect::<String>()
    }).unwrap_or_else(|| "default".into());
    temp.join(format!("neoism-{user}")).join("daemon-token")
}

/// A hosted daemon's transport password is not an Agent signing authority.
/// Capture the parent's Agent authority before replacing that password.
pub fn agent_signing_key() -> Option<String> {
    signing_key_from_sources(
        &canonical_daemon_token_path(),
        std::env::var(AGENT_SIGNING_KEY_ENV).ok(),
        std::env::var("NEOISM_DAEMON_TOKEN").ok(),
        std::env::var("NEOISM_FAST_SERVER").as_deref() == Ok("1"),
    )
}

fn signing_key_from_sources(
    path: &std::path::Path,
    shared: Option<String>,
    transport: Option<String>,
    fast: bool,
) -> Option<String> {
    std::fs::read_to_string(path).ok()
        .filter(|key| !key.trim().is_empty())
        .or_else(|| shared.filter(|key| !key.trim().is_empty()))
        .or_else(|| if fast { None } else { transport.filter(|key| !key.trim().is_empty()) })
        .map(|key| key.trim().to_owned())
}

pub const SYSTEM_WORKFLOW_VERSION: u32 = 1;
pub const SYSTEM_WORKFLOW_SUBJECT: &str = "daemon:system-workflow";
pub const LOCAL_AGENT_SUBJECT: &str = "daemon:local-agent";
pub const CABINET_SUBJECT: &str = "daemon:cabinet";
pub const LOCAL_WORKFLOW_CATALOG_SUBJECT: &str = "daemon:local-workflow-catalog";
pub const LOCAL_WORKFLOW_CATALOG_PATH: &str = "/v2/plugins/dev.neoism.workflows/local-catalog";
pub const LOCAL_PROMPT_WORKFLOW_PATH: &str = "/v2/plugins/dev.neoism.workflows/local-prompt";
pub const LOCAL_PROMPT_WORKFLOW_SUBJECT: &str = "daemon:local-prompt-workflow";

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum DaemonCredentialKind {
    #[default]
    Workspace,
    SystemWorkflow,
    /// Existing unscoped local/paired Agent bridge, explicitly NOT root owner.
    LocalAgent,
    Cabinet,
    LocalWorkflowCatalog,
    LocalPromptWorkflow,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DaemonCredentialClaims {
    pub issuer: String,
    pub audience: String,
    pub subject: String,
    #[serde(default)]
    pub kind: DaemonCredentialKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_id: Option<String>,
    pub tenant_id: String,
    pub directory_prefixes: Vec<String>,
    pub hosted: bool,
    pub issued_at: i64,
    pub expires_at: i64,
}

impl DaemonCredentialClaims {
    pub fn cabinet(now: i64, lifetime_secs: i64) -> Result<Self, &'static str> {
        let mut claims = Self::system_workflow(now, lifetime_secs)?;
        claims.kind = DaemonCredentialKind::Cabinet;
        claims.subject = CABINET_SUBJECT.into();
        Ok(claims)
    }

    pub fn local_agent(now: i64, lifetime_secs: i64) -> Result<Self, &'static str> {
        let mut claims = Self::system_workflow(now, lifetime_secs)?;
        claims.kind = DaemonCredentialKind::LocalAgent;
        claims.subject = LOCAL_AGENT_SUBJECT.into();
        Ok(claims)
    }
    pub fn local_prompt_workflow(workspace_id: &str, root: String, now: i64, lifetime_secs: i64) -> Result<Self, &'static str> {
        let mut claims = Self::new(LOCAL_PROMPT_WORKFLOW_SUBJECT, workspace_id, "local", vec![root], false, now, lifetime_secs)?;
        claims.kind = DaemonCredentialKind::LocalPromptWorkflow;
        validate_shape(&claims)?;
        Ok(claims)
    }
    pub fn local_workflow_catalog(workspace_id: &str, root: String, now: i64, lifetime_secs: i64) -> Result<Self, &'static str> {
        let mut claims = Self::new(LOCAL_WORKFLOW_CATALOG_SUBJECT, workspace_id, "local", vec![root], false, now, lifetime_secs)?;
        claims.kind = DaemonCredentialKind::LocalWorkflowCatalog;
        validate_shape(&claims)?;
        Ok(claims)
    }

    /// Machine workflow access is intentionally not a workspace or hosted identity.
    pub fn system_workflow(now: i64, lifetime_secs: i64) -> Result<Self, &'static str> {
        let mut claims = Self::new(
            SYSTEM_WORKFLOW_SUBJECT,
            "unused",
            "local",
            vec![],
            false,
            now,
            lifetime_secs,
        )?;
        claims.kind = DaemonCredentialKind::SystemWorkflow;
        claims.workspace_id = None;
        Ok(claims)
    }

    pub fn new(
        subject: impl Into<String>,
        workspace_id: impl Into<String>,
        tenant_id: impl Into<String>,
        directory_prefixes: Vec<String>,
        hosted: bool,
        now: i64,
        lifetime_secs: i64,
    ) -> Result<Self, &'static str> {
        if !(1..=MAX_LIFETIME_SECS).contains(&lifetime_secs) {
            return Err("daemon credential lifetime is out of bounds");
        }
        Ok(Self {
            issuer: ISSUER.into(),
            audience: AUDIENCE.into(),
            subject: subject.into(),
            kind: DaemonCredentialKind::Workspace,
            workspace_id: Some(workspace_id.into()),
            tenant_id: tenant_id.into(),
            directory_prefixes,
            hosted,
            issued_at: now,
            expires_at: now.saturating_add(lifetime_secs),
        })
    }
}

pub fn issue(
    claims: &DaemonCredentialClaims,
    daemon_key: &[u8],
) -> Result<String, &'static str> {
    validate_shape(claims)?;
    if daemon_key.is_empty() {
        return Err("daemon credential signing key is empty");
    }
    let payload =
        serde_json::to_vec(claims).map_err(|_| "cannot encode daemon credential")?;
    let payload = URL_SAFE_NO_PAD.encode(payload);
    let signing_input = format!("{PREFIX}.{payload}");
    let signature = hmac_sha256(daemon_key, signing_input.as_bytes());
    Ok(format!(
        "{signing_input}.{}",
        URL_SAFE_NO_PAD.encode(signature)
    ))
}

pub fn verify(
    token: &str,
    daemon_key: &[u8],
    now: i64,
) -> Result<DaemonCredentialClaims, &'static str> {
    let mut parts = token.split('.');
    let prefix = parts.next().ok_or("malformed daemon credential")?;
    let payload = parts.next().ok_or("malformed daemon credential")?;
    let signature = parts.next().ok_or("malformed daemon credential")?;
    if parts.next().is_some() || prefix != PREFIX || daemon_key.is_empty() {
        return Err("malformed daemon credential");
    }
    let supplied = URL_SAFE_NO_PAD
        .decode(signature)
        .map_err(|_| "malformed daemon credential signature")?;
    let signing_input = format!("{PREFIX}.{payload}");
    let expected = hmac_sha256(daemon_key, signing_input.as_bytes());
    if supplied.len() != expected.len()
        || supplied.ct_eq(expected.as_slice()).unwrap_u8() != 1
    {
        return Err("invalid daemon credential signature");
    }
    let payload = URL_SAFE_NO_PAD
        .decode(payload)
        .map_err(|_| "malformed daemon credential payload")?;
    let claims: DaemonCredentialClaims = serde_json::from_slice(&payload)
        .map_err(|_| "malformed daemon credential claims")?;
    validate_shape(&claims)?;
    if claims.issued_at > now.saturating_add(5) {
        return Err("daemon credential is not yet valid");
    }
    if claims.expires_at <= now {
        return Err("daemon credential has expired");
    }
    if claims.expires_at.saturating_sub(claims.issued_at) > MAX_LIFETIME_SECS {
        return Err("daemon credential lifetime is out of bounds");
    }
    Ok(claims)
}

fn validate_shape(claims: &DaemonCredentialClaims) -> Result<(), &'static str> {
    if claims.issuer != ISSUER {
        return Err("invalid daemon credential issuer");
    }
    if claims.audience != AUDIENCE {
        return Err("invalid daemon credential audience");
    }
    if claims.subject.trim().is_empty() || claims.tenant_id.trim().is_empty() {
        return Err("daemon credential identity is empty");
    }
    match claims.kind {
        DaemonCredentialKind::Workspace => {
            if claims
                .workspace_id
                .as_deref()
                .is_none_or(|id| id.trim().is_empty())
                || matches!(claims.subject.as_str(), SYSTEM_WORKFLOW_SUBJECT | LOCAL_AGENT_SUBJECT | CABINET_SUBJECT | LOCAL_WORKFLOW_CATALOG_SUBJECT | LOCAL_PROMPT_WORKFLOW_SUBJECT)
            {
                return Err("invalid workspace credential scope");
            }
        }
        DaemonCredentialKind::SystemWorkflow | DaemonCredentialKind::LocalAgent | DaemonCredentialKind::Cabinet => {
            let subject = match claims.kind {
                DaemonCredentialKind::Cabinet => CABINET_SUBJECT,
                DaemonCredentialKind::LocalAgent => LOCAL_AGENT_SUBJECT,
                _ => SYSTEM_WORKFLOW_SUBJECT,
            };
            if claims.workspace_id.is_some()
                || claims.hosted
                || claims.tenant_id != "local"
                || !claims.directory_prefixes.is_empty()
                || claims.subject != subject
            {
                return Err("invalid system workflow credential scope");
            }
        }
        DaemonCredentialKind::LocalWorkflowCatalog | DaemonCredentialKind::LocalPromptWorkflow => {
            let subject = if claims.kind == DaemonCredentialKind::LocalWorkflowCatalog { LOCAL_WORKFLOW_CATALOG_SUBJECT } else { LOCAL_PROMPT_WORKFLOW_SUBJECT };
            if claims.workspace_id.as_deref().is_none_or(|id| id.trim().is_empty())
                || claims.hosted || claims.tenant_id != "local"
                || claims.subject != subject
                || claims.directory_prefixes.len() != 1
                || !std::path::Path::new(&claims.directory_prefixes[0]).is_absolute()
            {
                return Err("invalid local workflow catalog credential scope");
            }
        }
    }
    if claims.expires_at <= claims.issued_at {
        return Err("daemon credential expiry is invalid");
    }
    Ok(())
}

/// Fail-closed canonical v2 workflow surface, shared by proxy and verifier.
/// No prefix grants: new routes must be deliberately added here.
pub fn system_workflow_allows(method: &str, path: &str) -> bool {
    if !path.starts_with("/v2/") || path.contains('%') || path.contains('\\') {
        return false;
    }
    let parts: Vec<_> = path.split('/').skip(1).collect();
    if parts
        .iter()
        .any(|part| part.is_empty() || *part == "." || *part == "..")
    {
        return false;
    }
    match parts.as_slice() {
        ["v2", "neo", "session" | "resolve"] => method == "POST",
        ["v2", "office-sync" | "device-jobs"] => method == "POST",
        ["v2", "health" | "meta" | "capabilities" | "providers" | "agents"
        | "commands" | "skills" | "tools" | "session-projects" | "directories" | "events"] => {
            method == "GET"
        }
        ["v2", "config", "defaults"] => method == "GET",
        ["v2", "providers", "configured"] => method == "GET",
        ["v2", "session-catalog", "events"] => method == "GET",
        ["v2", "sessions"] => matches!(method, "GET" | "POST"),
        ["v2", "sessions", "status"] => method == "GET",
        ["v2", "sessions", id] if workflow_id(id) => {
            matches!(method, "GET" | "PATCH" | "DELETE")
        }
        ["v2", "sessions", id, action] if workflow_id(id) => match *action {
            "messages" | "children" | "runtime" | "participants"
            | "directory-options" | "todos" | "diff" | "undo-tree" | "context" => {
                method == "GET"
            }
            "control" => matches!(method, "GET" | "POST" | "DELETE"),
            "queue" => matches!(method, "GET" | "DELETE"),
            // GET negotiates direct execution before a client may submit POST.
            "shell" => matches!(method, "GET" | "POST"),
            "fork" | "prompt" | "mobile-prompt" | "prompt-async" | "abort" | "compact" | "wait"
            | "commands" | "revert" | "unrevert" | "undo" | "redo"
            | "summarize" | "pin" => method == "POST",
            _ => false,
        },
        ["v2", "sessions", id, "messages", message]
            if workflow_id(id) && workflow_id(message) =>
        {
            matches!(method, "GET" | "DELETE")
        }
        ["v2", "sessions", id, "queue", "pop"] if workflow_id(id) => method == "POST",
        ["v2", "sessions", id, "jobs", job] if workflow_id(id) && workflow_id(job) => {
            method == "DELETE"
        }
        ["v2", "interactions", "permissions" | "questions"] => method == "GET",
        ["v2", "interactions", "permissions" | "questions", id, "reply"]
            if workflow_id(id) =>
        {
            method == "POST"
        }
        ["v2", "interactions", "questions", id, "reject"] if workflow_id(id) => {
            method == "POST"
        }
        ["v2", "artifacts"] => matches!(method, "GET" | "POST"),
        ["v2", "artifacts", id] if workflow_id(id) => matches!(method, "GET" | "DELETE"),
        ["v2", "artifacts", id, "content"] if workflow_id(id) => method == "GET",
        // Desktop directory/session menus follow /cd and reopened conversations.
        // Keep these concrete operations, not a grant for arbitrary plugins.
        ["v2", "plugins", "dev.neoism.goals", id] if workflow_id(id) => {
            matches!(method, "GET" | "POST" | "DELETE")
        }
        ["v2", "plugins", "dev.neoism.subagents", "sessions", id, "tasks"]
            if workflow_id(id) => method == "GET",
        ["v2", "plugins", "dev.neoism.mcp", "catalog"] => method == "GET",
        ["v2", "plugins", "dev.neoism.mcp", _, action] => match *action {
            "tools" | "resources" | "prompts" => method == "GET",
            "connect" | "disconnect" | "auth" => method == "POST",
            "config" => method == "PATCH",
            _ => false,
        },
        _ => false,
    }
}

fn workflow_id(id: &str) -> bool {
    !id.is_empty()
        && id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-')
        && !matches!(id, "import" | "export" | "external" | "status")
}

fn hmac_sha256(key: &[u8], message: &[u8]) -> [u8; 32] {
    const BLOCK: usize = 64;
    let mut normalized = [0u8; BLOCK];
    if key.len() > BLOCK {
        normalized[..32].copy_from_slice(&Sha256::digest(key));
    } else {
        normalized[..key.len()].copy_from_slice(key);
    }
    let mut inner_pad = [0x36u8; BLOCK];
    let mut outer_pad = [0x5cu8; BLOCK];
    for index in 0..BLOCK {
        inner_pad[index] ^= normalized[index];
        outer_pad[index] ^= normalized[index];
    }
    let mut inner = Sha256::new();
    inner.update(inner_pad);
    inner.update(message);
    let inner = inner.finalize();
    let mut outer = Sha256::new();
    outer.update(outer_pad);
    outer.update(inner);
    outer.finalize().into()
}
