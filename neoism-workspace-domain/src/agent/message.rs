#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum NeoismAgentMessageKind {
    User,
    Assistant,
    Reasoning,
    Tool,
    System,
    Subtask,
    Compaction,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum NeoismAgentOutputKind {
    Text,
    Code,
    Todos,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct NeoismAgentTodo {
    pub status: String,
    pub content: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NeoismAgentMessage {
    pub id: String,
    pub kind: NeoismAgentMessageKind,
    pub title: String,
    pub text: String,
    pub status: String,
    pub tool: String,
    /// Server-issued identity of one model response's tool-call batch.
    pub tool_batch_id: Option<String>,
    pub agent_kind: Option<super::icon::AgentKind>,
    pub mcp: Option<super::mcp_icon::McpToolPresentation>,
    /// UI-only executed calls; never authoritative provider parts.
    pub composition_children: Vec<NeoismAgentMessage>,
    /// Explicit compact-by-default context, including native edit calls.
    pub composition_child: bool,
    pub output_kind: NeoismAgentOutputKind,
    pub lang: String,
    pub line_offset: Option<usize>,
    pub todos: Vec<NeoismAgentTodo>,
    pub detail: String,
    pub usage: Option<NeoismAgentUsage>,
    /// Display name of who sent this message. Only meaningful on `User`
    /// messages (the presence orb + hover tooltip seed off it). `None` =
    /// the local user, resolved at render time to the local presence name
    /// (see `NeoismAgentPane::local_presence_name`). In a shared session
    /// the server would tag each broadcast user part with its sender's
    /// name; see the `TODO(shared-author)` seam in `api_mapping::part_block`.
    pub author: Option<String>,
    pub sender: Option<neoism_protocol::agent::SenderProfile>,
    pub images: Vec<NeoismAgentImage>,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct NeoismAgentImage {
    pub filename: String,
    pub url: AgentImagePayload,
    pub mime: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct NeoismAgentUsage {
    pub input: u64,
    pub output: u64,
    pub reasoning: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    pub total: u64,
    pub cost_micros: u64,
    pub context_limit: Option<u64>,
}

impl NeoismAgentMessage {
    pub(super) fn compaction(text: impl Into<String>, reason: impl Into<String>) -> Self {
        let mut message = Self::new(NeoismAgentMessageKind::Compaction, text);
        message.title = "Compaction".to_string();
        message.status = reason.into();
        message.tool = "compaction_summary".into();
        message
    }

    fn new(kind: NeoismAgentMessageKind, text: impl Into<String>) -> Self {
        Self {
            id: String::new(),
            kind,
            title: String::new(),
            text: text.into(),
            status: String::new(),
            tool: String::new(),
            tool_batch_id: None,
            agent_kind: None,
            mcp: None,
            composition_children: Vec::new(),
            composition_child: false,
            output_kind: NeoismAgentOutputKind::Text,
            lang: String::new(),
            line_offset: None,
            todos: Vec::new(),
            detail: String::new(),
            usage: None,
            author: None,
            sender: None,
            images: Vec::new(),
        }
    }
}