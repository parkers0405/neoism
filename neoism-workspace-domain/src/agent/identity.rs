/// POD agent identity. Mirrors the desktop enum variant-for-variant so
/// the view code can switch on `AgentKind` without dragging in PTY /
/// install / detection machinery.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AgentKind {
    Claude,
    Codex,
    OpenCode,
    Antigravity,
    Cursor,
    Grok,
    Kiro,
    Fx,
    Neoism,
}

impl AgentKind {
    /// Stable lowercase id used for palette/modal tags and for
    /// round-tripping through `IdeToolInstallFinished`. Matches the
    /// binary name on disk in every case.
    pub fn id(self) -> &'static str {
        match self {
            AgentKind::Claude => "claude",
            AgentKind::Codex => "codex",
            AgentKind::OpenCode => "opencode",
            AgentKind::Antigravity => "antigravity",
            AgentKind::Cursor => "cursor",
            AgentKind::Grok => "grok",
            AgentKind::Kiro => "kiro",
            AgentKind::Fx => "fx",
            AgentKind::Neoism => "neoism",
        }
    }

    pub fn from_id(id: &str) -> Option<Self> {
        match id {
            "claude" => Some(AgentKind::Claude),
            "codex" => Some(AgentKind::Codex),
            "opencode" => Some(AgentKind::OpenCode),
            "neoism" | "neoism-agent" => Some(AgentKind::Neoism),
            _ => Self::from_external_agent(id),
        }
    }

    /// External child identity comes only from persisted metadata or a canonical
    /// agent value, never a task title, model name, or substring of a label.
    pub fn from_external_agent(agent: &str) -> Option<Self> {
        let agent = agent.trim().to_ascii_lowercase();
        let agent = agent.strip_suffix("-subagent").unwrap_or(&agent);
        match agent {
            "opencode" | "open-code" => Some(Self::OpenCode),
            "claude" | "claude-code" | "claude-agent" => Some(Self::Claude),
            "codex" | "openai-codex" => Some(Self::Codex),
            "antigravity" | "agy" => Some(Self::Antigravity),
            "cursor" | "cursor-agent" => Some(Self::Cursor),
            "grok" | "grok-build" => Some(Self::Grok),
            "kiro" | "kiro-cli" => Some(Self::Kiro),
            "fx" => Some(Self::Fx),
            _ => None,
        }
    }

    pub fn from_canonical_agent(agent: &str) -> Option<Self> {
        match agent.trim().to_ascii_lowercase().as_str() {
            "neoism" | "neoism-agent" => Some(Self::Neoism),
            _ => Self::from_external_agent(agent),
        }
    }
}