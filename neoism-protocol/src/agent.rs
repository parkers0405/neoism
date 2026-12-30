//! Agent (Claude API proxy + local agent-server) wire messages.
//!
//! Two layers sit behind this module:
//!
//! 1. The **direct Claude proxy** in `neoism-workspace-daemon::agent`,
//!    which POSTs to `https://api.anthropic.com/v1/messages` and pipes
//!    SSE deltas back. The original `SendMessage` / `Cancel` /
//!    `NewThread` / `ReplyPermission` envelope set drove this layer
//!    end-to-end and is preserved verbatim.
//!
//! 2. The **embedded `neoism-agent-server`** that the desktop binary
//!    spawns on `127.0.0.1:4096`. That server is a full Claude-Code-
//!    style runtime — sessions, tool use, edit proposals, providers,
//!    models, permissions, MCP, todos, subagents, compaction. The
//!    desktop frontend talks to it over an HTTP API + SSE event
//!    stream (`frontends/neoism/src/neoism/agent/api.rs` +
//!    `updates.rs`). The web frontend has no host-side agent process
//!    of its own, so the workspace daemon needs to proxy the same
//!    vocabulary across the WebSocket. Every new variant in this
//!    module is a 1:1 mirror of an in-process call or SSE event
//!    surfaced by the agent server / desktop pane.
//!
//! Wire convention: both enums are externally-tagged (serde default).
//! The shape matches `files.rs` / `editor.rs` / `git.rs`. The daemon
//! spawns one `AgentSession` per WebSocket on upgrade; if
//! `NEOISM_AGENT_API_KEY` is unset it immediately emits
//! [`AgentServerMessage::Disabled`] so the chrome pane can paint a
//! "no key" banner instead of looking frozen.
//!
//! Compatibility: all original variants are preserved. New variants
//! are additive; their JSON tag is the variant name. No variants are
//! renamed or repurposed.

use serde::{Deserialize, Serialize};

/// Inbound client messages — chrome / web UI -> daemon agent session.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub enum AgentClientMessage {
    SetCabinetEnabled { enabled: bool },
    SetMinister { session_id: String, directory: String, minister: Option<Minister> },
    SetGovernor { session_id: String, directory: String, governor: Option<Minister> },
    /// Resolve the paired host's persistent Neo chat. No client-selected scope or path.
    OpenNeo { request_id: u64 },
    /// Refresh a linked top-level Build without opening it or changing the sidebar scope.
    GetNeoTaskActivity { session_id: String },
    /// Read a raster image inside this conversation's host-side workspace.
    GetChatImage { session_id: String, source: String, #[serde(default)] accept_base64: bool, #[serde(default)] preview_first: bool },
    // -- Original direct-proxy surface (preserve verbatim) -------------
    /// Submit a user prompt to the running session.
    SendMessage {
        text: String,
        #[serde(default)]
        attachments: Vec<Attachment>,
    },
    /// Cancel the in-flight Claude API request (if any).
    Cancel,
    /// Reset the conversation. The daemon clears its accumulated
    /// turn list and starts the next [`AgentClientMessage::SendMessage`]
    /// with a fresh context window.
    NewThread,
    /// User decision on a pending [`AgentServerMessage::PermissionRequest`].
    ReplyPermission {
        request_id: u64,
        decision: PermissionDecision,
    },

    // -- Session lifecycle (maps to /session HTTP routes) --------------
    /// Spin up a brand-new agent-server session and have subsequent
    /// envelopes target it. The daemon replies with
    /// [`AgentServerMessage::ThreadCreated`] once the agent-server
    /// returns the new session id.
    CreateThread {
        #[serde(default)]
        title: Option<String>,
        /// Workspace root the session anchors to (used by the
        /// agent-server for `/session?roots=true`). `None` = inherit
        /// the daemon's working directory.
        #[serde(default)]
        directory: Option<String>,
        /// Optional agent (e.g. `"build"`, `"plan"`).
        #[serde(default)]
        agent: Option<String>,
        /// Optional `<provider>/<model>` ref. Empty/None = server
        /// default.
        #[serde(default)]
        model: Option<String>,
        /// Opaque provider connection selected for this model.
        #[serde(default)]
        connection_id: Option<String>,
        /// Reasoning effort variant selected with the model.
        #[serde(default)]
        thinking: Option<String>,
        /// ACP-backed root conversation provider (opencode, claude, codex).
        #[serde(default)]
        external_provider: Option<String>,
    },
    /// Resume / focus an existing session by id. The daemon swaps the
    /// active session for this client and starts streaming its event
    /// feed back over [`AgentServerMessage::SessionEvent`] / friends.
    SwitchThread {
        session_id: String,
    },
    /// Delete a session entirely (drops both the timeline and the
    /// agent-server's persisted record).
    DeleteThread {
        session_id: String,
    },
    /// Copy a session up to and including `message_id` (the whole session when `None`) into
    /// a new one. The reply is [`AgentServerMessage::ThreadForked`].
    ForkThread {
        session_id: String,
        #[serde(default)]
        message_id: Option<String>,
    },
    /// List sessions known to the agent-server. The reply is
    /// [`AgentServerMessage::ThreadList`].
    ListThreads {
        /// Optional workspace filter — matches the `roots=true` /
        /// `directory=` query on `/session`.
        #[serde(default)]
        directory: Option<String>,
        /// Cap on returned entries. `None` lets the daemon pick a
        /// reasonable default (~24).
        #[serde(default)]
        limit: Option<u32>,
        /// Opaque keyset cursor returned by the preceding page.
        #[serde(default)]
        cursor: Option<String>,
    },
    /// Discover authorized project directories, independently of session pages.
    ListSessionProjects {
        catalog_identity: String,
        generation: u64,
    },
    /// Fetch exactly five root chats in one project. Generation is project-local.
    ListProjectSessions {
        catalog_identity: String,
        directory: String,
        cursor: Option<String>,
        generation: u64,
    },
    /// Title/message search on this connection's authorized agent endpoint.
    SearchThreads {
        query: String,
        generation: u64,
        /// Sidebar catalog scope; absent means all authorized conversations.
        #[serde(default)]
        directory: Option<String>,
    },
    /// Fetch the session goal without modifying it.
    GetGoal {
        session_id: String,
        request_id: String,
    },
    /// Replay the persisted message timeline for a session. Useful
    /// for restoring chrome state on reload. The reply is one or
    /// more [`AgentServerMessage::HistoryChunk`] messages.
    GetHistory {
        session_id: String,
        /// Pagination cursor — opaque, echoed from a prior
        /// `HistoryChunk::next_cursor`.
        #[serde(default)]
        cursor: Option<String>,
        #[serde(default)]
        limit: Option<u32>,
    },
    /// Re-attach to a session's live SSE event stream (e.g. after a
    /// reconnect). Idempotent. The daemon will start forwarding the
    /// usual `SessionEvent` / `ContentDelta` / etc. messages.
    ResumeStream {
        session_id: String,
    },
    /// Detach from a session's event stream without deleting it.
    StopStream {
        session_id: String,
    },

    // -- Prompt / submission ------------------------------------------
    /// Submit a prompt against a specific session. Same intent as
    /// [`AgentClientMessage::SendMessage`] but routes to the agent-
    /// server's session-prompt path rather than the direct Claude
    /// proxy.
    SubmitPrompt {
        session_id: String,
        message_id: String,
        text: String,
        /// Display name of the peer that submitted this prompt.
        #[serde(default)]
        author: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        sender: Option<SenderProfile>,
        #[serde(default)]
        attachments: Vec<Attachment>,
        /// Override the session's mode for this turn (e.g.
        /// `"build"` / `"plan"`).
        #[serde(default)]
        mode: Option<String>,
        /// Override the session's model for this turn. `None` keeps
        /// the session default.
        #[serde(default)]
        model: Option<String>,
        #[serde(default)]
        connection_id: Option<String>,
        /// Override the session's reasoning effort variant
        /// (`"low"|"medium"|"high"|"xhigh"`).
        #[serde(default)]
        thinking: Option<String>,
        delivery: PromptDelivery,
    },
    /// Cancel the current prompt for a specific session (the original
    /// [`AgentClientMessage::Cancel`] cancels the whole-connection
    /// proxy turn instead).
    CancelInflight {
        session_id: String,
    },
    /// Clear the pending queue without running any of its entries.
    ClearQueue {
        session_id: String,
    },
    /// Stop one running background shell task and its process tree.
    StopBackgroundTask {
        session_id: String,
        job_id: String,
    },
    /// Re-run the most recent user turn. Equivalent to clicking
    /// "retry" on the assistant's last reply.
    RetryLast {
        session_id: String,
    },
    /// Revert the active session to the previous undoable user turn and
    /// restore file snapshots captured by edit tools.
    UndoSession {
        session_id: String,
    },
    /// Ordered optimistic history edit, acknowledged with an authoritative head page.
    EditSessionHistory {
        session_id: String,
        redo: bool,
    },
    /// Restore the next reverted user turn and its file snapshots.
    RedoSession {
        session_id: String,
    },

    // -- Tool / permission gating -------------------------------------
    /// Approve a pending permission request. `decision` mirrors
    /// [`PermissionDecision`]; `Always` adds the matched pattern to
    /// the agent-server's persistent allow-list. `request_id` is the
    /// agent-server's permission id (string-shaped).
    ApproveTool {
        request_id: String,
        session_id: String,
        decision: PermissionDecision,
    },
    /// Reject a pending permission request. Equivalent to
    /// `ApproveTool { decision: No }` but kept as a separate variant
    /// so the bridge can wire dedicated "reject" buttons without
    /// constructing an enum value.
    DenyTool {
        request_id: String,
        session_id: String,
    },

    // -- Edit proposals (Edit / Write / Patch tools) -------------------
    /// Apply a pending edit the agent proposed. `edit_id` is the
    /// `tool_use_id` from [`AgentServerMessage::EditProposed`].
    ApplyEdit {
        session_id: String,
        edit_id: String,
    },
    /// Reject a proposed edit without applying it.
    RejectEdit {
        session_id: String,
        edit_id: String,
    },

    // -- Provider / model / agent configuration ------------------------
    /// Set the active provider for a session (e.g.
    /// `"anthropic"`). The reply is [`AgentServerMessage::ProviderState`].
    SetProvider {
        session_id: String,
        provider_id: String,
    },
    /// Set the active model for a session — accepts the
    /// `<provider>/<model_id>` form the picker emits.
    SetModel {
        session_id: String,
        model: String,
        #[serde(default)]
        connection_id: Option<String>,
        /// Optional reasoning-effort variant.
        #[serde(default)]
        thinking: Option<String>,
    },
    /// Switch the active agent (`"build"`, `"plan"`, etc.) for a
    /// session.
    SetAgent {
        session_id: String,
        agent: String,
    },
    /// Switch the session's reasoning-effort variant without
    /// touching the model.
    SetThinkingMode {
        session_id: String,
        thinking: String,
    },
    /// Request the current provider catalog (providers + models +
    /// context limits). Reply is
    /// [`AgentServerMessage::ProviderCatalog`].
    ListProviders,
    /// Correlated model-picker hydration read; legacy ListProviders stays valid.
    ListModelCatalog { request_id: String, directory: Option<String> },
    GetSubagentModels { request_id: String, provider: String },
    GetSubagentDefault { request_id: String },
    SetSubagentDefault {
        request_id: String,
        provider: String,
        model: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reasoning: Option<String>,
    },
    /// Request the resolved per-directory config defaults. Reply is
    /// [`AgentServerMessage::ConfigDefaults`].
    GetConfigDefaults {
        #[serde(default)]
        directory: Option<String>,
    },
    /// Persist first-run model/thinking defaults without replacing values the
    /// user already configured.
    PersistConfigChoice {
        #[serde(default)]
        directory: Option<String>,
        #[serde(default)]
        model: Option<String>,
        #[serde(default)]
        thinking: Option<String>,
    },
    /// Persist the agent composer's helper-strip preference in the host's
    /// unified JSON config.
    SetInputHelpVisible {
        visible: bool,
    },
    /// Persist whether new Agent panes show their conversation sidebar.
    SetSidebarVisible {
        visible: bool,
    },

    // -- Local context (skills / agents / sub-agents) ------------------
    /// Request the agent catalog for a workspace. Reply:
    /// [`AgentServerMessage::AgentCatalog`].
    ListAgents {
        #[serde(default)]
        directory: Option<String>,
    },
    /// Request the skill catalog (SKILL.md files known to the
    /// workspace). Reply: [`AgentServerMessage::SkillCatalog`].
    ListSkills {
        #[serde(default)]
        directory: Option<String>,
    },
    /// Request MCP server status for the inline picker.
    ShowMcp {
        #[serde(default)]
        directory: Option<String>,
    },
    /// Start an MCP server's OAuth flow.
    McpOauthAuthorize {
        name: String,
        #[serde(default)]
        directory: Option<String>,
        #[serde(default)]
        redirect_uri: Option<String>,
    },
    McpSetEnabled {
        name: String,
        enabled: bool,
        #[serde(default)]
        directory: Option<String>,
    },
    McpConnect {
        name: String,
        #[serde(default)]
        directory: Option<String>,
        #[serde(default)]
        redirect_uri: Option<String>,
    },
    McpDisconnect {
        name: String,
        #[serde(default)]
        directory: Option<String>,
    },
    /// Relay a browser loopback callback to the host that started OAuth.
    McpOauthCallback { name: String, code: String, state: String },
    McpRemoveAuth {
        name: String,
        #[serde(default)]
        directory: Option<String>,
    },
    /// List pending permission requests, optionally filtered by session.
    ShowPermissions {
        session_id: String,
    },
    /// List pending structured questions, optionally filtered by session.
    ShowQuestions {
        session_id: String,
    },
    /// Spawn a subagent under the current session.
    StartSubagent {
        session_id: String,
        agent: String,
        #[serde(default)]
        prompt: Option<String>,
    },

    // -- Maintenance ---------------------------------------------------
    /// Trigger a context-window compaction pass.
    Compact {
        session_id: String,
        /// Client-local admission identity, echoed only on admission failure.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        request_id: Option<String>,
    },
    /// Run an agent-server slash command for a session.
    SlashCommand {
        session_id: String,
        text: String,
    },
    /// Show or mutate the session prompt queue. `None` means show.
    HandleQueue {
        session_id: String,
        #[serde(default)]
        action: Option<String>,
    },
    /// Reply to a permission request. If `request_id` is omitted, the
    /// daemon resolves the first pending permission for the session.
    HandlePermit {
        session_id: String,
        reply: String,
        #[serde(default)]
        request_id: Option<String>,
    },
    /// Answer the first pending question for a session.
    HandleAnswer {
        session_id: String,
        answer: String,
    },
    /// Answer a specific pending structured question (the `question`
    /// tool). Mirrors the desktop pane's HTTP
    /// `POST /question/{id}/reply` with one answer list per question
    /// in the request. `session_id` scopes the daemon's
    /// [`AgentServerMessage::QuestionRemoved`] acknowledgement.
    AnswerQuestion {
        request_id: String,
        session_id: String,
        answers: Vec<Vec<String>>,
    },
    /// Reject a specific pending structured question (Esc on the
    /// prompt picker) so the parked run resumes with a "rejected"
    /// error instead of waiting forever. Mirrors the desktop pane's
    /// `POST /question/{id}/reject`.
    RejectQuestion {
        request_id: String,
        session_id: String,
    },
    /// Reject either a specific pending question/permission or the
    /// first pending interaction for a session.
    HandleReject {
        session_id: String,
        #[serde(default)]
        request_id: Option<String>,
    },
    /// Update the session's stored title.
    SetTitle {
        session_id: String,
        title: String,
    },
    /// Toggle a session's pinned flag. Mirrors the desktop pane's
    /// `POST /session/{id}/pin` with `{ "pinned": <bool> }` — the
    /// flag persists server-side and floats the session into the
    /// "Pinned" section of the `/sessions` picker.
    SetPinned {
        session_id: String,
        pinned: bool,
    },

    // -- Provider connect / auth flow (`/connect` picker) --------------
    //
    // These mirror the desktop pane's synchronous HTTP calls into the
    // agent-server's provider-auth surface: `GET /provider` +
    // `GET /provider/auth`, `PUT`/`DELETE /auth/:id`, and
    // `POST /provider/:id/oauth/{authorize,callback}`. The web frontend
    // has no host-side agent process, so the daemon proxies them.
    /// Fetch the provider catalog (`GET /provider`) + per-provider auth
    /// methods (`GET /provider/auth`) for the connect picker. Reply is
    /// [`AgentServerMessage::ConnectProviderCatalog`].
    ConnectListProviders {
        #[serde(default)]
        directory: Option<String>,
        /// Echoed on success and failure. Absent for legacy passive refreshes.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        request_id: Option<String>,
    },
    /// Fetch secret-free account summaries for one provider.
    ConnectListConnections {
        provider_id: String,
    },
    /// Store an API key (or the Meridian one-click marker) for a
    /// provider: `PUT /auth/{provider_id}` with
    /// `{ "type": "api", "key": <key> }`. Reply is
    /// [`AgentServerMessage::ConnectFinished`] / `ConnectFailed`.
    ConnectStoreApiKey {
        provider_id: String,
        key: String,
        #[serde(default)]
        label: Option<String>,
        #[serde(default)]
        connection_id: Option<String>,
    },
    /// Remove a provider's stored auth: `DELETE /auth/{provider_id}`.
    /// Reply is [`AgentServerMessage::ConnectFinished`] / `ConnectFailed`.
    ConnectDisconnect {
        provider_id: String,
        #[serde(default)]
        connection_id: Option<String>,
    },
    ConnectRename {
        provider_id: String,
        connection_id: String,
        label: String,
    },
    ConnectSetDefault {
        provider_id: String,
        connection_id: String,
    },
    /// Begin an OAuth method — request the authorization URL via
    /// `POST /provider/{provider_id}/oauth/authorize` with
    /// `{ "method": <index>, "inputs": {} }`. Reply is
    /// [`AgentServerMessage::ConnectOauthUrl`].
    ConnectOauthAuthorize {
        provider_id: String,
        method_index: usize,
        #[serde(default)]
        label: Option<String>,
        #[serde(default)]
        connection_id: Option<String>,
    },
    /// Complete an OAuth method via
    /// `POST /provider/{provider_id}/oauth/callback`. `code` is `None`
    /// for "auto" flows (the POST blocks daemon-side until the browser
    /// redirect is captured) and `Some(token)` for a pasted token.
    /// Reply is [`AgentServerMessage::ConnectFinished`] / `ConnectFailed`.
    ConnectOauthCallback {
        provider_id: String,
        method_index: usize,
        #[serde(default)]
        code: Option<String>,
        #[serde(default)]
        attempt_id: Option<String>,
    },

    /// Lightweight ping — daemon replies with
    /// [`AgentServerMessage::Pong`]. Useful for keep-alives and
    /// connection-health probes.
    Ping,
}

#[path = "neo_profile.rs"]
mod neo_profile;
#[path = "minister_avatar.rs"]
mod minister_avatar;
pub use neo_profile::*;

/// Public presentation settings only, never the rest of the host configuration.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct NeoAvatar {
    pub name: String,
    #[serde(flatten)]
    pub look: NeoLook,
}

impl Default for NeoAvatar {
    fn default() -> Self {
        Self { name: "Neo".into(), look: NeoLook::default() }
    }
}

#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq, Serialize)]
pub struct NeoLook {
    pub shape: usize, pub face: usize, pub color: usize, pub speed: usize,
    pub follow: bool, pub blink: bool,
    /// None selects the original shapes; named characters retain the shape settings.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub clay: Option<usize>,
    pub dough_color: usize,
    pub dough_rgb: Option<[u8;3]>,
    /// Kept for older clients and profile comparisons. Dough is always sculpted.
    pub dough_plain: bool,
    /// One bit per shape. Missing means all textured; explicit zero means all smooth.
    pub clay_shapes: u8,
    /// Optional override of the shared original-shape palette selection.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shape_rgb: Option<[u8;3]>,
}

impl NeoLook {
    pub fn clay_style(&self) -> bool {
        match self.clay {
            None => self.clay_shapes & (1 << self.shape) != 0,
            Some(_) => true,
        }
    }

    pub fn set_clay_style(&mut self, clay: bool) {
        match self.clay {
            None if clay => self.clay_shapes |= 1 << self.shape,
            None => self.clay_shapes &= !(1 << self.shape),
            Some(_) => (),
        }
    }

    pub const DOUGH_COLOR_COUNT: usize = 8;

    fn deserialize_dough_color<'de, D: serde::Deserializer<'de>>(de: D) -> Result<usize, D::Error> {
        let color = usize::deserialize(de)?;
        if color >= Self::DOUGH_COLOR_COUNT { return Err(serde::de::Error::custom("Unsupported Dough color")); }
        Ok(color)
    }

    pub const SHAPE_COUNT: usize = 8;

    /// Atlas size, including hidden entries, not an exclusive ID bound.
    pub const CLAY_COUNT: usize = 48;
    // Atlas order is dense, but retired IDs 19 and 28..=30 must not be reused.
    pub const CLAY_IDS: [usize; Self::CLAY_COUNT] = [
        0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,
        20,21,22,23,24,25,26,27,31,32,33,34,35,36,37,38,
        39,40,41,42,43,44,45,46,47,48,49,50,51,
    ];

    pub fn valid_clay(id: usize) -> bool {
        Self::CLAY_IDS.contains(&id)
    }

    /// Hidden characters remain valid in saved profiles but not in the picker or starter pool.
    pub fn clay_group(id: usize) -> Option<&'static str> {
        match id {
            0 | 39..=50 => Some("Curios"),
            1..=18 => Some("Objects"),
            20..=27 | 31..=38 => Some("People"),
            _ => None,
        }
    }
}

impl Default for NeoLook {
    fn default() -> Self {
        Self { shape: 0, face: 0, color: 0, speed: 1, follow: true, blink: true, clay: None,
            dough_color: 0, dough_rgb: None, dough_plain: false, clay_shapes: u8::MAX, shape_rgb: Some([255; 3]) }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Minister {
    pub name: String,
    pub responsibility: String,
    pub avatar: u32,
}

impl Minister {
    pub fn governor_title(directory: &str) -> String {
        let basename = directory.trim_end_matches(['/', '\\']).rsplit(['/', '\\']).next()
            .unwrap_or_default().trim().replace(char::is_control, " ");
        let name = if basename.is_empty() { "Root" } else { &basename };
        format!("Governor of {name}").chars().take(48).collect::<String>().trim_end().to_owned()
    }

    /// Use an explicit office heading, never turn an arbitrary chat prompt into a title.
    pub fn suggested_title(hint: &str) -> String {
        let hint = hint.trim();
        let portfolio = hint.strip_prefix("Minister of ").or_else(|| hint.strip_prefix("Portfolio:"));
        if let Some(portfolio) = portfolio {
            let portfolio = portfolio.split(':').next().unwrap_or_default().trim();
            if !portfolio.is_empty() && portfolio.chars().count() <= 36 && portfolio.split_whitespace().count() <= 4
                && !portfolio.starts_with("Minister of ")
                && portfolio.chars().all(|c| c.is_alphanumeric() || matches!(c, ' ' | '-' | '&' | '\'')) {
                return format!("Minister of {portfolio}");
            }
        }
        "Minister of General Affairs".into()
    }

    pub fn valid(&self) -> bool {
        !self.name.trim().is_empty() && self.name.chars().count() <= 48
            && self.responsibility.chars().count() <= 240
            && !self.name.chars().chain(self.responsibility.chars()).any(char::is_control)
            && NeoLook::from_minister_avatar(self.avatar).is_some()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CabinetEntry {
    pub session_id: String,
    pub directory: String,
    pub minister: Minister,
}

#[derive(Debug, Default, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CabinetCatalog {
    pub enabled: bool,
    pub items: Vec<CabinetEntry>,
    #[serde(default)]
    pub governors: Vec<CabinetEntry>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum CabinetFailure {
    LocalOnly,
    Unauthorized,
    Ineligible,
    InvalidChange,
    Incompatible,
    Server,
    Unavailable,
}

/// Only these host-confirmed reasons may be displayed for a particular save.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum CabinetRejection {
    Scope, Owner, Child, Neo, External, Archived, Agent, Unresolved, Directory, Profile, Conflict,
}

impl CabinetRejection {
    pub fn guidance(self) -> &'static str {
        match self {
            Self::Scope => "This chat is scoped to a workspace or tenant. Choose an unscoped local chat.",
            Self::Owner => "The host could not verify local ownership. Check which host owns this chat.",
            Self::Child => "This is a task chat. Open its parent chat instead.",
            Self::Neo => "Neo cannot hold a Cabinet office. Choose a project chat.",
            Self::External => "External agents cannot hold office. Choose a native chat.",
            Self::Archived => "Restore this archived chat before appointing it.",
            Self::Agent => "This chat uses a non-Build agent. Check its agent settings.",
            Self::Unresolved => "The host could not resolve this chat's agent. Check the project's agent configuration.",
            Self::Directory => "The host could not match this chat and directory. Refresh the project list.",
            Self::Profile => "Check the profile name, description length and portrait.",
            Self::Conflict => "The host declined this change. Refresh Cabinet and review the current appointment.",
        }
    }
}

/// Outbound server messages — daemon agent session -> chrome.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub enum AgentServerMessage {
    Cabinet(CabinetCatalog),
    CabinetUpdateFailed,
    CabinetError(CabinetFailure),
    CabinetRejected { session_id: String, directory: String, reason: CabinetRejection },
    /// Negotiated on the authenticated mobile socket. Never infer support from HelloAck.
    MobilePromptReady,
    MobilePromptReceipt { session_id: String, message_id: String, accepted: bool, retryable: bool, error: Option<String> },
    NeoAppearance(NeoAvatar),
    /// Socket-bound snapshot (request 0) or the authoritative result of an edit.
    NeoProfile { session: String, avatar: NeoAvatar, request_id: u64, error: Option<String> },
    /// Only the chat identifier crosses the paired connection, never operator metadata.
    NeoOpened { request_id: u64, session_id: Option<String> },
    /// Bounded image data; an empty payload means unavailable or unauthorized.
    ChatImage { session_id: String, source: String, bytes: Vec<u8>, #[serde(default)] preview: bool },
    /// Only for clients that opted in; avoids a JSON number per byte.
    ChatImageBase64 { session_id: String, source: String, data: String, #[serde(default)] preview: bool },
    // -- Original direct-proxy surface (preserve verbatim) -------------
    /// Emitted exactly once after `spawn` when the daemon couldn't
    /// initialise (typically missing `NEOISM_AGENT_API_KEY`). The
    /// chrome pane paints this verbatim as an inline error banner.
    Disabled {
        reason: String,
    },
    /// SSE `message_start`: a new role-typed message is about to
    /// stream. Followed by zero-or-more [`AgentServerMessage::ContentDelta`]
    /// and a terminating [`AgentServerMessage::MessageEnd`].
    MessageStart {
        session_id: String,
        role: Role,
        message_id: String,
    },
    /// Incremental content token. `kind` discriminates plain text,
    /// reasoning ("thinking"), and tool-use blocks.
    ContentDelta {
        session_id: String,
        message_id: String,
        /// Assistant identity when message_id identifies a part instead.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        parent_message_id: Option<String>,
        kind: ContentKind,
        text: String,
    },
    /// SSE `message_stop` with a reason ("end_turn", "max_tokens", …).
    MessageEnd {
        session_id: String,
        message_id: String,
        stop_reason: String,
    },
    /// Tool wants to run with side effects — the chrome must surface a
    /// modal and reply with [`AgentClientMessage::ReplyPermission`].
    PermissionRequest {
        request_id: u64,
        tool: String,
        args: serde_json::Value,
    },
    /// Out-of-band failure (HTTP non-200, parse error, network).
    Error {
        message: String,
    },

    // -- Session lifecycle --------------------------------------------
    /// Reply to [`AgentClientMessage::ForkThread`]: the new session and the one it came from.
    ThreadForked {
        session_id: String,
        source_session_id: String,
    },
    /// Acknowledge a [`AgentClientMessage::CreateThread`] with the
    /// agent-server-assigned id and the session metadata it picked.
    ThreadCreated {
        session_id: String,
        #[serde(default)]
        title: Option<String>,
        #[serde(default)]
        directory: Option<String>,
        #[serde(default)]
        agent: Option<String>,
        #[serde(default)]
        model: Option<String>,
    },
    /// Acknowledge a [`AgentClientMessage::SwitchThread`]. Following
    /// this message the daemon's event stream is bound to the new
    /// session.
    ThreadSwitched {
        session_id: String,
    },
    /// Acknowledge a [`AgentClientMessage::DeleteThread`].
    ThreadDeleted {
        session_id: String,
    },
    /// Correlated global search, preserving the endpoint's full result metadata.
    ThreadSearchResult {
        generation: u64,
        query: String,
        sessions: serde_json::Value,
        semantic: serde_json::Value,
        error: Option<String>,
    },
    /// Catalog stream reconnected: client must re-discover summaries with its current identity.
    SessionProjectsChanged,
    SessionProjects {
        catalog_identity: String,
        generation: u64,
        items: Vec<SessionProjectSummary>,
        #[serde(default, rename = "pinnedSessions")]
        pinned_sessions: Vec<SessionListInfo>,
    },
    SessionProjectsFailed {
        catalog_identity: String,
        generation: u64,
        message: String,
    },
    ProjectSessionPage {
        catalog_identity: String,
        directory: String,
        requested_cursor: Option<String>,
        generation: u64,
        threads: Vec<ThreadSummary>,
        next_cursor: Option<String>,
    },
    ProjectSessionPageFailed {
        catalog_identity: String,
        directory: String,
        requested_cursor: Option<String>,
        generation: u64,
        message: String,
    },
    /// Reply to [`AgentClientMessage::ListThreads`]. `threads` is
    /// sorted newest-first.
    ThreadList {
        threads: Vec<ThreadSummary>,
        #[serde(default)]
        requested_cursor: Option<String>,
        #[serde(default)]
        next_cursor: Option<String>,
    },
    /// A session catalog request failed. This is distinct from a successful
    /// empty page so clients never present transport failures as no history.
    ThreadListFailed {
        message: String,
    },
    /// Correlated goal response, including failures, to `GetGoal`.
    GoalSnapshot {
        session_id: String,
        request_id: String,
        goal: Option<serde_json::Value>,
        error: Option<String>,
    },
    /// Streaming history page. Emitted in response to
    /// [`AgentClientMessage::GetHistory`]; `next_cursor` is the
    /// opaque token to feed back for the following page (`None`
    /// when the page is final).
    HistoryChunk {
        session_id: String,
        messages: Vec<HistoryMessage>,
        #[serde(default)]
        next_cursor: Option<String>,
    },
    /// `error` rejects the mutation; a missing page alone means the follow-up read failed.
    SessionHistoryEdited {
        session_id: String,
        error: Option<String>,
        messages: Option<Vec<HistoryMessage>>,
        next_cursor: Option<String>,
    },
    /// Raw passthrough of an agent-server SSE event whose kind isn't
    /// covered by a typed variant. The chrome can fall back to the
    /// JSON shape the desktop pane already knows how to parse.
    /// Mirrors the agent-server's `EventPayload<Value>` envelope.
    SessionEvent {
        session_id: String,
        kind: String,
        properties: serde_json::Value,
    },
    /// Whole-message update (the agent-server's
    /// `message.updated` event after a part finishes). The chrome
    /// uses this to replace any pending streamed copy with the
    /// canonical post-stream version.
    MessageUpdated {
        session_id: String,
        message: HistoryMessage,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        parent_message_id: Option<String>,
    },
    /// One part of a message was removed (e.g. a streamed tool block
    /// the model interrupted). Maps to `message.part.removed`.
    PartRemoved {
        session_id: String,
        part_id: String,
    },
    /// Session has gone idle — no in-flight turn. The chrome flips
    /// the streaming-state indicator back to `Idle`.
    SessionIdle {
        session_id: String,
    },
    /// Authoritative reconnect/hydration state for one conversation family.
    /// Branch lifecycle is independent from each child's transient run status.
    RuntimeSnapshot {
        session_id: String,
        snapshot: AgentRuntimeSnapshot,
    },
    BackgroundTasksUpdated {
        session_id: String,
        epoch: String,
        revision: u64,
        tasks: Vec<BackgroundJobRuntime>,
    },
    /// Session emitted a non-fatal status line (badges like
    /// "Pondering", "Compacting", subagent counts).
    StreamingState {
        session_id: String,
        state: StreamingState,
        #[serde(default)]
        label: Option<String>,
    },
    /// Free-form notice ("Subagent finished.", "Background compaction
    /// completed") — the chrome surfaces these as toast / inline
    /// system rows.
    Notice {
        session_id: String,
        title: String,
        body: String,
        level: NoticeLevel,
    },
    /// Human-readable command output generated by the daemon-backed
    /// agent-server bridge for desktop-parity slash helpers.
    CommandOutput {
        #[serde(default)]
        session_id: Option<String>,
        title: String,
        body: String,
        level: NoticeLevel,
    },

    // -- Tool / permission gating -------------------------------------
    /// A tool wants to run but needs operator approval. Richer
    /// alternative to [`AgentServerMessage::PermissionRequest`] —
    /// includes the session id, the tool name, the originating
    /// agent, and structured patterns so the chrome can render an
    /// "always allow ..." chip.
    ToolUseRequest {
        session_id: String,
        request_id: String,
        tool: String,
        title: String,
        #[serde(default)]
        patterns: Vec<String>,
        #[serde(default)]
        args: serde_json::Value,
        #[serde(default)]
        source_agent: Option<String>,
    },
    /// A permission was answered (locally or from another client).
    PermissionRemoved {
        session_id: String,
        request_id: String,
    },
    /// Authoritative pending permissions for one session, including an empty list.
    /// Requests have the agent server's permission.asked payload shape.
    PermissionsUpdated {
        session_id: String,
        requests: Vec<serde_json::Value>,
    },
    /// A permission reply POST failed. The picker becomes interactive again.
    PermissionReplyFailed {
        request_id: String,
        error: String,
    },
    /// Result of a finished tool invocation. Emitted regardless of
    /// whether the tool needed permission gating.
    ToolUseResult {
        session_id: String,
        tool_use_id: String,
        tool: String,
        status: ToolStatus,
        #[serde(default)]
        output: Option<String>,
        #[serde(default)]
        error: Option<String>,
    },

    // -- Structured questions (the `question` tool) --------------------
    /// The model called the `question` tool — the run is parked until
    /// the user answers (or rejects). `request` is the raw
    /// `question.asked` SSE payload (`QuestionRequestInfo`: `id`,
    /// `sessionID`, `questions: [{question, options}]`) — the exact
    /// JSON the desktop SSE path feeds
    /// `question_policy::question_request_from_event`, so both
    /// frontends parse questions through one code path.
    QuestionAsked {
        session_id: String,
        request: serde_json::Value,
    },
    /// Snapshot of every pending question request for a session.
    /// Emitted on stream (re-)attach so a reloaded client recovers a
    /// question that was asked while it was away, and as the typed
    /// reply to [`AgentClientMessage::ShowQuestions`]. Elements share
    /// the [`AgentServerMessage::QuestionAsked`] `request` shape.
    QuestionsUpdated {
        session_id: String,
        requests: Vec<serde_json::Value>,
    },
    /// A question was answered or rejected (possibly from another
    /// device) — the chrome drops it from its pending queue. Emitted
    /// both as the ack for [`AgentClientMessage::AnswerQuestion`] /
    /// `RejectQuestion` and from the agent-server's
    /// `question.replied` / `question.rejected` SSE events.
    QuestionRemoved {
        session_id: String,
        request_id: String,
    },
    /// An [`AgentClientMessage::AnswerQuestion`] / `RejectQuestion`
    /// POST failed — the chrome re-enables the prompt picker so the
    /// user can retry instead of staying wedged on "responding".
    QuestionReplyFailed {
        request_id: String,
        error: String,
    },

    /// A session's stored metadata changed (rename / pin). Ack for
    /// [`AgentClientMessage::SetTitle`] / `SetPinned`; clients use it
    /// to re-request the thread list so pickers and side panels stay
    /// fresh without racing the mutation.
    ThreadUpdated {
        session_id: String,
        #[serde(default)]
        title: Option<String>,
        #[serde(default)]
        pinned: Option<bool>,
    },

    /// Start a fresh catalog connection before its authoritative family baseline.
    CatalogReset { directory: Option<String> },

    /// Authoritative server-owned branch projection for a root catalog row.
    /// Kept opaque here so the transport does not depend on agent-core.
    CatalogFamily {
        session_id: String,
        snapshot: serde_json::Value,
    },

    /// Authoritative whole-family activity for a root catalog row, including
    /// roots other than the conversation currently open in the client.
    CatalogActivity {
        session_id: String,
        activity: String,
        /// Idle root whose latest turn was a Neo wake or a successful Neo task.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        neo_completed: bool,
    },

    // -- Edit proposals -----------------------------------------------
    /// The agent proposed a file edit. The chrome shows a diff card
    /// and waits for [`AgentClientMessage::ApplyEdit`] /
    /// `RejectEdit`. `patch` is in unified-diff form.
    EditProposed {
        session_id: String,
        edit_id: String,
        path: String,
        patch: String,
        #[serde(default)]
        tool: Option<String>,
    },
    /// Edit accepted + applied to disk. `bytes_written` is the post-
    /// write file size so the chrome can refresh its file-tree row.
    EditApplied {
        session_id: String,
        edit_id: String,
        path: String,
        bytes_written: u64,
    },
    /// Edit rejected (either by the user or because the patch no
    /// longer applies cleanly).
    EditRejected {
        session_id: String,
        edit_id: String,
        path: String,
        #[serde(default)]
        reason: Option<String>,
    },

    // -- Provider / model / agent state -------------------------------
    /// Current provider + model + thinking state for a session,
    /// emitted after [`AgentClientMessage::SetProvider`] /
    /// `SetModel` / `SetAgent` / `SetThinkingMode`.
    ProviderState {
        session_id: String,
        /// `true` when this is a complete snapshot read from the persisted
        /// session. Clients may then clear fields (notably connection and
        /// thinking) that are absent from the snapshot. Mutation acks that
        /// only contain changed fields leave this `false`.
        #[serde(default)]
        authoritative: bool,
        #[serde(default)]
        provider_id: Option<String>,
        #[serde(default)]
        model: Option<String>,
        #[serde(default)]
        connection_id: Option<String>,
        #[serde(default)]
        agent: Option<String>,
        #[serde(default)]
        thinking: Option<String>,
        /// Optional context-window limit (tokens) for the active
        /// model.
        #[serde(default)]
        context_limit: Option<u64>,
    },
    /// Reply to [`AgentClientMessage::ListProviders`].
    ProviderCatalog {
        providers: Vec<ProviderInfo>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        catalog_status: Option<serde_json::Value>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        request_id: Option<String>,
    },
    SubagentModels {
        request_id: String,
        provider: String,
        models: Vec<SubagentModel>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        reasoning: Vec<SubagentModel>,
        error: Option<String>,
    },
    SubagentDefault {
        request_id: String,
        provider: String,
        model: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reasoning: Option<String>,
        error: Option<String>,
    },
    /// Reply to [`AgentClientMessage::GetConfigDefaults`].
    ConfigDefaults {
        #[serde(default)]
        agent: Option<String>,
        #[serde(default)]
        model: Option<String>,
        #[serde(default)]
        thinking: Option<String>,
        #[serde(default)]
        input_help_visible: Option<bool>,
        #[serde(default)]
        sidebar_visible: Option<bool>,
    },
    /// Terminal failure for [`AgentClientMessage::GetConfigDefaults`].
    ConfigDefaultsFailed {
        error: String,
    },
    /// Reply to [`AgentClientMessage::ListAgents`].
    AgentCatalog {
        agents: Vec<AgentInfo>,
    },
    /// Reply to [`AgentClientMessage::ListSkills`].
    SkillCatalog {
        skills: Vec<SkillInfo>,
    },
    /// Running token-usage stats for the session (input/output/cache
    /// counts + cost). Emitted on every `step-finish` from the agent
    /// server.
    UsageUpdate {
        session_id: String,
        usage: Usage,
    },
    /// Todo list snapshot for the session.
    TodoUpdate {
        session_id: String,
        todos: Vec<TodoItem>,
    },
    /// Queue snapshot for the session.
    QueueUpdate {
        session_id: String,
        count: u32,
        #[serde(default)]
        preview: Option<String>,
        #[serde(default)]
        started_at: Option<u64>,
    },
    /// Subagent status / activity update. Maps to the desktop's
    /// `SubagentStatus` / `SubagentActivity` events. `session_id` is the
    /// SUBAGENT's own session id; `parent_session_id` (when known)
    /// carries the parent link from the server's `session.created`
    /// announcement so the client can family-scope a child it has never
    /// seen before — without it, a brand-new child spawned while a
    /// sibling transcript is on screen fails the roster's membership
    /// check (its id isn't tracked yet) and the update is dropped.
    SubagentUpdate {
        session_id: String,
        status: SubagentStatus,
        #[serde(default)]
        title: Option<String>,
        #[serde(default)]
        agent: Option<String>,
        #[serde(default)]
        current_tool: Option<String>,
        #[serde(default)]
        started_at: Option<u64>,
        #[serde(default)]
        parent_session_id: Option<String>,
        #[serde(default)]
        root_session_id: Option<String>,
        #[serde(default)]
        execution_id: Option<String>,
        #[serde(default)]
        family_revision: Option<u64>,
    },
    /// Child-session metadata with no lifecycle authority. This may rename an
    /// already-known roster row, but must never create or reactivate one.
    SubagentMetadata {
        session_id: String,
        #[serde(default)]
        title: Option<String>,
        #[serde(default)]
        agent: Option<String>,
        #[serde(default)]
        parent_session_id: Option<String>,
    },
    /// Context-window compaction lifecycle. `phase` tells the
    /// chrome whether this is a `Started` / `Delta` / `Ended` event.
    Compaction {
        session_id: String,
        phase: CompactionPhase,
        /// True only when the existing run resumes after this compaction.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        run_continues: Option<bool>,
        #[serde(default)]
        text: Option<String>,
        #[serde(default)]
        reason: Option<String>,
    },

    // -- Provider connect / auth flow (`/connect` picker) --------------
    /// Reply to [`AgentClientMessage::ConnectListProviders`]. Carries the
    /// raw `GET /provider` (`{ all, connected }`) and `GET /provider/auth`
    /// JSON so the shared pane's `apply_connect_catalog` parses them in
    /// one place (matching the desktop pane's `fetch_connect_flow`).
    ConnectProviderCatalog {
        providers: serde_json::Value,
        auth: serde_json::Value,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        request_id: Option<String>,
    },
    /// Terminal failure for an explicitly correlated catalog request.
    ConnectProviderCatalogFailed {
        request_id: String,
        error: String,
    },
    /// Secret-free summaries from `/v2/providers/:id/connections`.
    ConnectConnections {
        provider: String,
        connections: Vec<ProviderConnectionInfo>,
    },
    /// Reply to [`AgentClientMessage::ConnectOauthAuthorize`]. `auto`
    /// flags a flow that finishes on a local browser callback (nothing
    /// to paste); otherwise the chrome opens the paste-a-token field.
    ConnectOauthUrl {
        url: String,
        #[serde(default)]
        auto: bool,
        #[serde(default)]
        instructions: String,
        #[serde(default)]
        attempt_id: Option<String>,
    },
    /// A `/connect` mutation (store key / disconnect / OAuth callback)
    /// succeeded. `provider` is the provider id it targeted.
    ConnectFinished {
        provider: String,
        #[serde(default)]
        connection_id: Option<String>,
    },
    /// A `/connect` mutation failed. `provider` is the provider id it
    /// targeted; `error` is the human-readable reason.
    ConnectFailed {
        provider: String,
        error: String,
    },

    /// Workspace MCP status object returned by `GET /mcp`.
    McpCatalog {
        status: serde_json::Value,
        /// Echoed request scope so late catalog reads cannot replace another workspace.
        #[serde(default)]
        directory: Option<String>,
    },
    /// Authorization URL returned by `POST /mcp/:name/auth`.
    McpOauthUrl {
        name: String,
        url: String,
    },
    /// MCP catalog/auth operation failed.
    McpFailed {
        name: Option<String>,
        error: String,
    },
    McpChanged {
        name: String,
    },

    // -- Maintenance --------------------------------------------------
    /// Reply to [`AgentClientMessage::Ping`].
    Pong,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum Role {
    User,
    Assistant,
    System,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub enum ContentKind {
    Text,
    Reasoning,
    Compaction,
    Tool { name: String },
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum PermissionDecision {
    Yes,
    Always,
    No,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum PromptDelivery {
    Steer,
    Queue,
}

/// Paired mobile chat bounds for inline photos. The current JSON wire format
/// uses up to four bytes of JSON per raw byte; leave room for prompt metadata.
pub const MOBILE_PHOTO_MAX_BYTES: usize = 4 * 1024 * 1024;
pub const MOBILE_PHOTO_MAX_COUNT: usize = 4;
pub const MOBILE_CHAT_MAX_MESSAGE_BYTES: usize = 4 * MOBILE_PHOTO_MAX_BYTES + 1024 * 1024;

pub fn mobile_photo_mime(mime: &str) -> bool {
    matches!(mime, "image/png" | "image/jpeg" | "image/webp" | "image/gif" | "image/bmp")
}

/// For inline photos `path` is only a display filename, never a path or URL.
pub fn mobile_photo_filename(name: &str) -> bool {
    !name.trim().is_empty() && name.len() <= 255 && !matches!(name, "." | "..")
        && !name.contains(['/', '\\', ':']) && !name.chars().any(char::is_control)
}

/// Wire-side attachment. Inline bytes use `kind` for the MIME type and may
/// carry a display filename in `path`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Attachment {
    pub kind: String,
    pub path: Option<String>,
    #[serde(default)]
    pub bytes: Vec<u8>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SessionProjectSummary {
    pub directory: String,
    pub updated_ms: u64,
}

/// Raw root-session list metadata. Kept lossless so catalog discovery preserves
/// source identity and future additive server fields without fetching histories.
pub type SessionListInfo = serde_json::Value;

/// Lightweight session descriptor returned by
/// [`AgentServerMessage::ThreadList`].
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ThreadSummary {
    pub session_id: String,
    pub title: String,
    /// Workspace root the session anchors to.
    #[serde(default)]
    pub directory: Option<String>,
    /// `<provider>/<model_id>` or empty for "server default".
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub agent: Option<String>,
    /// Immutable ACP root provider. Absent for Neoism sessions and task children.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_provider: Option<String>,
    /// Unix-ms timestamp of the last activity. `0` if untracked.
    #[serde(default)]
    pub updated_at: u64,
    /// Number of stored messages — handy for "empty session" hints.
    #[serde(default)]
    pub message_count: u32,
    /// Whole-family catalog activity: idle, running, background, or permission.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub catalog_activity: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub neo_completed: bool,
    /// Legacy running flag; `catalog_activity` is authoritative when present.
    #[serde(default)]
    pub busy: bool,
    /// Whether the session is pinned to the top of the session list.
    #[serde(default)]
    pub pinned: bool,
}

/// Untrusted, render-only snapshot. Never a principal or a device credential.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Hash)]
pub struct SenderProfile {
    pub v: u8,
    pub name: String,
    pub seed: String,
    pub gold: bool,
}

impl SenderProfile {
    pub fn reserved_name(name: &str) -> bool {
        ["Neo", "System", "neoism:runtime:neo-task"].iter().any(|s| name.eq_ignore_ascii_case(s))
    }

    pub fn valid(&self) -> bool {
        self.v == 1 && self.seed.len() == 32
            && self.seed.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
            && self.name.trim() == self.name && !self.name.is_empty() && !Self::reserved_name(&self.name)
            && self.name.chars().count() <= 32 && !self.name.chars().any(char::is_control)
    }
}

/// One message from a session's persisted timeline. Shape is
/// deliberately a small superset of the desktop's
/// `NeoismAgentMessage` so the chrome can render either source with
/// the same code path.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct HistoryMessage {
    pub id: String,
    pub role: Role,
    pub kind: HistoryMessageKind,
    /// Display name of the peer that authored a shared user message.
    #[serde(default)]
    pub author: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sender: Option<SenderProfile>,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub status: String,
    /// Tool name (for `Tool` / `Subtask` kinds).
    #[serde(default)]
    pub tool: String,
    /// Canonical task agent identity, independent of display titles and models.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_kind: Option<String>,
    /// Server-issued identity of one model response's tool-call batch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_batch_id: Option<String>,
    /// Optional bounded MCP service presentation, independent of display titles.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mcp: Option<serde_json::Value>,
    /// Nested tool calls projected from a composition's authoritative audit record.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub composition_children: Vec<HistoryMessage>,
    /// Explicit output projection, including an authoritative empty checklist.
    /// Absent on older peers; receivers then infer it from todos/lang.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_kind: Option<HistoryOutputKind>,
    #[serde(default)]
    pub lang: String,
    #[serde(default)]
    pub line_offset: Option<u32>,
    #[serde(default)]
    pub detail: String,
    #[serde(default)]
    pub todos: Vec<TodoItem>,
    #[serde(default)]
    pub usage: Option<Usage>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<HistoryAttachment>,
    /// Unix-ms timestamp when the message landed.
    #[serde(default)]
    pub created_at: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct HistoryAttachment {
    pub filename: String,
    pub url: String,
    pub mime: String,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum HistoryOutputKind {
    Text,
    Code,
    Todos,
}

/// Discriminator for [`HistoryMessage`]. Mirrors the desktop pane's
/// `NeoismAgentMessageKind`.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum HistoryMessageKind {
    User,
    Assistant,
    Reasoning,
    Tool,
    System,
    Subtask,
    Compaction,
}

/// Streaming-state indicator (mirrors desktop's
/// `NeoismAgentStreamingState`).
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum StreamingState {
    Idle,
    Thinking,
    Working,
    Generating,
    Compacting,
    WaitingSubagents,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum NoticeLevel {
    Info,
    Warn,
    Error,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum ToolStatus {
    Pending,
    Running,
    Completed,
    Failed,
    Cancelled,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum SubagentStatus {
    Running,
    Blocked,
    Completed,
    Failed,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AgentRuntimeSnapshot {
    pub root_session_id: String,
    #[serde(default, alias = "revision")]
    pub family_revision: u64,
    #[serde(default)]
    pub branches_authoritative: bool,
    #[serde(default)]
    pub branches: Vec<SubtaskLifecycle>,
    #[serde(default)]
    pub execution: Option<ExecutionActivity>,
    #[serde(default)]
    pub running_background_tasks: Option<Vec<BackgroundJobRuntime>>,
    #[serde(default)]
    pub background_jobs_epoch: Option<String>,
    #[serde(default)]
    pub background_jobs_revision: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct BackgroundJobRuntime {
    pub job_id: String,
    pub session_id: String,
    pub started_at: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SubtaskLifecycle {
    pub session_id: String,
    pub parent_session_id: String,
    pub status: String,
    #[serde(default)]
    pub started_at: Option<u64>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ExecutionActivity {
    pub execution_id: String,
    pub root_session_id: String,
    pub root_message_id: String,
    pub completed_ms: u64,
    #[serde(default)]
    pub active_segments: std::collections::BTreeMap<String, u64>,
    #[serde(default)]
    pub session_activities: std::collections::BTreeMap<String, ProviderActivity>,
    pub revision: u64,
    #[serde(default)]
    pub finished: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ProviderActivity {
    pub completed_ms: u64,
    #[serde(default)]
    pub active_segments: std::collections::BTreeMap<String, u64>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum CompactionPhase {
    Started,
    Delta,
    Ended,
}

/// One row of a session's `/config/providers` reply.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ProviderInfo {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub models: Vec<ModelInfo>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SubagentModel {
    pub id: String,
    pub label: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ModelInfo {
    pub id: String,
    pub name: String,
    /// Context-window size in tokens. `None` if the provider didn't
    /// publish one.
    #[serde(default)]
    pub context_limit: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ProviderConnectionInfo {
    pub provider_id: String,
    pub connection_id: String,
    pub label: String,
    pub auth_type: String,
    #[serde(default)]
    pub is_default: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AgentInfo {
    pub name: String,
    pub description: String,
    #[serde(default)]
    pub mode: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SkillInfo {
    pub name: String,
    pub description: String,
    #[serde(default)]
    pub path: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TodoItem {
    pub status: String,
    pub content: String,
}

/// Token-usage / cost snapshot for a session, mirroring the
/// desktop's `NeoismAgentUsage`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Usage {
    pub input: u64,
    pub output: u64,
    #[serde(default)]
    pub reasoning: u64,
    #[serde(default)]
    pub cache_read: u64,
    #[serde(default)]
    pub cache_write: u64,
    #[serde(default)]
    pub total: u64,
    /// Cost in micro-dollars (×1e-6 USD).
    #[serde(default)]
    pub cost_micros: u64,
    #[serde(default)]
    pub context_limit: Option<u64>,
}

#[cfg(test)]
mod connect_catalog_tests {
    use super::*;

    #[test]
    fn model_hydration_status_preserves_legacy_provider_catalog_wire() {
        let legacy = serde_json::json!({"ProviderCatalog":{"providers":[]}});
        let reply: AgentServerMessage = serde_json::from_value(legacy.clone()).unwrap();
        assert!(matches!(&reply, AgentServerMessage::ProviderCatalog { catalog_status: None, request_id: None, .. }));
        assert_eq!(serde_json::to_value(reply).unwrap(), legacy);
        let status = serde_json::json!({"source":"disk","state":"loading","revision":42,"retryAfterMs":250});
        let reply = AgentServerMessage::ProviderCatalog { providers: vec![], catalog_status: Some(status), request_id: Some("model-1".into()) };
        assert_eq!(serde_json::from_str::<AgentServerMessage>(&serde_json::to_string(&reply).unwrap()).unwrap(), reply);
    }

    #[test]
    fn connect_catalog_optional_correlation_preserves_legacy_wire_forms() {
        let legacy = serde_json::json!({"ConnectListProviders": {"directory": null}});
        let request: AgentClientMessage = serde_json::from_value(legacy.clone()).unwrap();
        assert!(matches!(&request, AgentClientMessage::ConnectListProviders { request_id: None, .. }));
        assert_eq!(serde_json::to_value(request).unwrap(), legacy);
        let legacy = serde_json::json!({"ConnectProviderCatalog": {"providers": {}, "auth": {}}});
        let reply: AgentServerMessage = serde_json::from_value(legacy.clone()).unwrap();
        assert!(matches!(&reply, AgentServerMessage::ConnectProviderCatalog { request_id: None, .. }));
        assert_eq!(serde_json::to_value(reply).unwrap(), legacy);
        for message in [
            AgentServerMessage::ConnectProviderCatalog { request_id: Some("catalog-7".into()), providers: serde_json::json!({}), auth: serde_json::json!({}) },
            AgentServerMessage::ConnectProviderCatalogFailed { request_id: "catalog-7".into(), error: "HTTP 500".into() },
        ] {
            let wire = serde_json::to_string(&message).unwrap();
            assert_eq!(serde_json::from_str::<AgentServerMessage>(&wire).unwrap(), message);
        }
    }
}

#[cfg(test)]
mod runtime_snapshot_tests {
    use super::*;

    #[test]
    fn runtime_snapshot_protocol_round_trips_reconnect_state() {
        let message = AgentServerMessage::RuntimeSnapshot {
            session_id: "child".into(),
            snapshot: AgentRuntimeSnapshot {
                root_session_id: "root".into(),
                family_revision: 9,
                branches_authoritative: true,
                running_background_tasks: Some(vec![BackgroundJobRuntime {
                    job_id: "job-1".into(),
                    session_id: "child".into(),
                    started_at: 123,
                }]),
                background_jobs_epoch: Some("server-1".into()),
                background_jobs_revision: Some(4),
                branches: vec![SubtaskLifecycle {
                    session_id: "child".into(),
                    parent_session_id: "root".into(),
                    status: "outstanding".into(),
                    started_at: Some(123),
                }],
                execution: Some(ExecutionActivity {
                    execution_id: "execution".into(),
                    root_session_id: "root".into(),
                    root_message_id: "message".into(),
                    completed_ms: 5_000,
                    active_segments: [("provider".into(), 10_000)].into(),
                    session_activities: [(
                        "child".into(),
                        ProviderActivity {
                            completed_ms: 2_000,
                            active_segments: [("provider".into(), 10_000)].into(),
                        },
                    )]
                    .into(),
                    revision: 4,
                    finished: false,
                }),
            },
        };
        let json = serde_json::to_string(&message).unwrap();
        let decoded: AgentServerMessage = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded, message);
    }

    #[test]
    fn subagent_metadata_round_trips_without_a_lifecycle_status() {
        let message = AgentServerMessage::SubagentMetadata {
            session_id: "child".into(),
            title: Some("Renamed child".into()),
            agent: Some("build".into()),
            parent_session_id: Some("root".into()),
        };
        let json = serde_json::to_string(&message).unwrap();
        assert!(!json.contains("status"));
        assert_eq!(
            serde_json::from_str::<AgentServerMessage>(&json).unwrap(),
            message
        );
    }

    #[test]
    fn provider_oauth_attempt_id_round_trips_opaquely() {
        let message = AgentClientMessage::ConnectOauthCallback {
            provider_id: "openai".into(),
            method_index: 0,
            code: Some("callback-code".into()),
            attempt_id: Some("attempt_opaque".into()),
        };
        let encoded = serde_json::to_string(&message).unwrap();
        assert!(encoded.contains("attempt_opaque"));
        assert!(!encoded.contains("Personal"));
        assert_eq!(
            serde_json::from_str::<AgentClientMessage>(&encoded).unwrap(),
            message
        );
    }
}
