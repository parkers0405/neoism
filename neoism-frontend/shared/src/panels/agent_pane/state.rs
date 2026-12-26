//! Shared non-IO state for the agent pane views.

mod caches;
mod connect;
pub use connect::connect_options_from_catalog;
pub mod external_options;
mod hit_rects;
mod ingest;
mod input_edit;
mod permissions;
pub mod picker;
mod pickers_state;
mod questions;
mod selection;
mod session;
mod session_cache;
mod session_verbs;
pub mod side_panel;
mod queue;
mod streaming;
mod timeline;

use std::cell::{Cell, RefCell};
use std::collections::hash_map::DefaultHasher;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::hash::{Hash, Hasher};
use web_time::Duration;

use serde_json::{json, Value};
use neoism_paint::{
    DirtyKind, NodeSourceRange, VirtualAgentAdapter, VirtualAgentMessage,
    VirtualAgentMessageUpdate, VirtualAgentRole, VirtualMeasuredLayout, VirtualScroll,
    VirtualSourceRevision, VirtualSurface, VirtualSurfaceCommand, VirtualSurfaceConfig,
    VirtualViewport,
};
use web_time::Instant;

use self::picker::{NeoismAgentPicker, NeoismAgentPickerKind, NeoismAgentPickerOption};
pub use self::pickers_state::{mcp_action_options, mcp_options_from_status};
use self::side_panel::{BranchStatus, BranchStatusTransition, NeoismAgentSidePanel};
use crate::panels::agent_pane::input_controller::{self, AgentInputBuffer, InputWrapRow};
use crate::panels::agent_pane::interaction_policy;
use crate::panels::agent_pane::outbound::OutboundAgentCommand;
use crate::panels::agent_pane::permission_policy::{self, PermissionReplyStart};
use crate::panels::agent_pane::selection_model::SelectableLine;
use crate::panels::agent_pane::status_policy;
use crate::panels::agent_pane::timeline_scroll_policy::{
    ctrl_u_d_scroll_delta, step_timeline_spring, TimelineScrollOwner,
};

const CONFIG_CHIP_REVEAL_MS: f32 = 320.0;
const CONFIG_CHIP_LOADING_TIMEOUT_MS: f32 = 15_000.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ConfigChipTransition {
    Loading { elapsed_ms: f32 },
    Settling { elapsed_ms: f32 },
}

#[derive(Clone, Debug, Default)]
pub struct ConfigChipHydration {
    requested_at: Option<Instant>,
    completed: bool,
}

impl ConfigChipHydration {
    pub fn begin(&mut self) {
        self.begin_at(Instant::now());
    }

    fn begin_at(&mut self, now: Instant) {
        if self.transition_at(now).is_none() {
            self.requested_at = Some(now);
            self.completed = false;
        }
    }

    pub fn complete(&mut self) {
        // Loading and reveal share one clock. Cached defaults get the reveal;
        // a slow request has already played it and must not start another.
        self.completed = true;
    }

    pub fn cancel(&mut self) {
        self.requested_at = None;
        self.completed = false;
    }

    pub fn transition(&self) -> Option<ConfigChipTransition> {
        self.transition_at(Instant::now())
    }

    fn transition_at(&self, now: Instant) -> Option<ConfigChipTransition> {
        let elapsed_ms = now
            .saturating_duration_since(self.requested_at?)
            .as_secs_f32()
            * 1000.0;
        if self.completed {
            return (elapsed_ms < CONFIG_CHIP_REVEAL_MS)
                .then_some(ConfigChipTransition::Settling { elapsed_ms });
        }
        (elapsed_ms < CONFIG_CHIP_LOADING_TIMEOUT_MS)
            .then_some(ConfigChipTransition::Loading { elapsed_ms })
    }
}
use crate::panels::agent_pane::usage_policy::{
    usage_detail_lines, usage_summary_label, UsageSnapshot,
};

use crate::panels::agent_pane::question_policy::NeoismAgentPendingQuestion;

#[derive(Clone, Debug, Default)]
pub struct NeoismAgentPaneSnapshot {
    pub input: Option<String>,
    pub messages: Vec<NeoismAgentMessage>,
    pub agent: Option<String>,
    pub model: Option<String>,
    pub directory: Option<String>,
    pub session_id: Option<String>,
    pub streaming_state: Option<NeoismAgentStreamingState>,
    pub pending_permission: Option<NeoismAgentPendingPermission>,
}

const DEFAULT_AGENT: &str = "build";
const DEFAULT_MODEL: &str = "";
const FILE_MENTION_LIMIT: usize = 10;
#[allow(dead_code)]
const FILE_MENTION_SCAN_LIMIT: usize = 512;
#[allow(dead_code)]
const FILE_MENTION_VISIT_LIMIT: usize = 6000;
#[allow(dead_code)]
const FILE_MENTION_MAX_DEPTH: usize = 8;
const MAX_INLINE_ATTACHMENT_BYTES: u64 = 20 * 1024 * 1024;
#[allow(dead_code)]
const ABORT_STREAM_SUPPRESSION: Duration = Duration::from_secs(5);
const TOOL_EXPAND_ANIMATION: Duration = Duration::from_millis(190);
const CODE_COPY_FEEDBACK_ANIMATION: Duration = Duration::from_millis(1_400);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NeoismAgentMode {
    Build,
    Plan,
}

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

mod image_payload;
pub use image_payload::AgentImagePayload;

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

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NeoismAgentPendingPermission {
    pub id: String,
    pub session_id: String,
    pub parent_session_id: Option<String>,
    pub source_agent: Option<String>,
    pub source_title: Option<String>,
    pub title: String,
    pub permission: String,
    pub patterns: Vec<String>,
    pub selected: usize,
    pub responding: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NeoismAgentPermissionChoice {
    Once,
    Always,
    Reject,
}

impl NeoismAgentPermissionChoice {
    pub fn reply(self) -> &'static str {
        match self {
            Self::Once => "once",
            Self::Always => "always",
            Self::Reject => "reject",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct MarkdownBlocksKey {
    text_hash: u64,
    text_len: usize,
    width_bucket: i32,
    scale_bucket: i32,
}

type CachedMarkdownBlocks =
    std::rc::Rc<Vec<crate::panels::agent_pane::view::markdown::AssistantMarkdownBlock>>;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct TimelineMeasureKey {
    id: u64,
    kind: NeoismAgentMessageKind,
    output_kind: NeoismAgentOutputKind,
    width_bucket: i32,
    scale_bucket: i32,
    tool_expanded: bool,
    tool_archived: bool,
    title: u64,
    text: u64,
    status: u64,
    tool: u64,
    lang: u64,
    line_offset: Option<usize>,
    todos: u64,
    detail: u64,
    images: u64,
    selected_tool_group_child: u64,
}

#[cfg(test)]
pub(crate) type TimelineLayoutRow =
    super::view::timeline::TimelineLayoutRow<NeoismAgentMessage>;

// State and rendering transfer the same vectors without rebuilding history.
pub(crate) type TimelineLayoutCache =
    super::view::timeline::TimelineLayoutCache<NeoismAgentMessage>;

#[derive(Clone, Debug)]
struct AgentTimelineHistoryState {
    oldest_loaded_cursor: Option<String>,
    has_older: bool,
    loading_older: bool,
    last_requested_session_id: Option<String>,
    /// Message count for the next older page, sized from the previous page so
    /// one page stays within a frame's idle time on every thread it crosses.
    older_page_limit: usize,
}

impl Default for AgentTimelineHistoryState {
    fn default() -> Self {
        Self {
            oldest_loaded_cursor: None,
            has_older: true,
            loading_older: false,
            last_requested_session_id: None,
            older_page_limit: OLDER_PAGE_INITIAL_MESSAGES,
        }
    }
}

const OLDER_PAGE_MAX_MESSAGES: usize = 64;
/// Unknown sizes start small; text-only history grows back toward the max.
const OLDER_PAGE_INITIAL_MESSAGES: usize = 24;
const OLDER_PAGE_MIN_MESSAGES: usize = 8;
/// Every page is parsed by the frontend, re-encoded for the native timeline
/// and parsed again there, all on the display thread. About 11ms per MB was
/// measured end to end, so this budget keeps one page near 2ms.
const OLDER_PAGE_TARGET_BYTES: usize = 160 * 1024;

fn history_message_bytes(message: &NeoismAgentMessage) -> usize {
    message.text.len()
        + message.detail.len()
        + message.title.len()
        + message.composition_children.iter().map(history_message_bytes).sum::<usize>()
}

/// Size the next older page from the previous request. The limit counts
/// server messages, each of which may expand into many timeline rows.
fn next_older_page_limit(requested: usize, messages: &[NeoismAgentMessage]) -> usize {
    let bytes = messages.iter().map(history_message_bytes).sum::<usize>();
    if bytes == 0 {
        return requested;
    }
    (requested * OLDER_PAGE_TARGET_BYTES / bytes)
        .clamp(OLDER_PAGE_MIN_MESSAGES, OLDER_PAGE_MAX_MESSAGES)
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TimelineVirtualRowMeasurement {
    pub source_index: usize,
    pub source_end_index: usize,
    pub height: f32,
    pub visual_line_count: u32,
}

#[derive(Default)]
pub struct TimelineDirtyMarks {
    pub ids: BTreeSet<String>,
    pub indices: BTreeSet<usize>,
}

#[derive(Clone, Copy, Debug)]
struct TimelineAnchor {
    content_y: f32,
    screen_y: f32,
}

#[derive(Clone, Debug)]
struct TimelineViewAnchor {
    key: crate::panels::agent_pane::view::timeline::TimelineViewAnchorKey,
    screen_offset: f32,
}

#[derive(Clone, Copy, Debug)]
struct ToolExpandAnimation {
    started_at: Instant,
    expanding: bool,
    start_progress: f32,
}

impl ToolExpandAnimation {
    fn is_active(self) -> bool {
        Instant::now().saturating_duration_since(self.started_at) < TOOL_EXPAND_ANIMATION
    }

    fn progress(self) -> f32 {
        let duration = TOOL_EXPAND_ANIMATION.as_secs_f32().max(0.001);
        let t = (Instant::now()
            .saturating_duration_since(self.started_at)
            .as_secs_f32()
            / duration)
            .clamp(0.0, 1.0);
        let eased = ease_out_cubic(t);
        let target = if self.expanding { 1.0 } else { 0.0 };
        self.start_progress + (target - self.start_progress) * eased
    }
}

impl NeoismAgentMessage {
    /// Bounded identity payload; hash all retained UI content without duplicating it in virtual Markdown.
    pub fn composition_fingerprint(&self) -> u64 {
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        for child in &self.composition_children {
            (&child.id, &child.title, &child.text, &child.detail, &child.status, &child.tool, &child.lang, child.line_offset, child.composition_child).hash(&mut hasher);
        }
        hasher.finish()
    }

    /// The exact body selected by tool rendering, not request metadata.
    pub(crate) fn tool_reveal_body(&self) -> &str {
        if self.kind == NeoismAgentMessageKind::Tool && !self.detail.trim().is_empty() {
            &self.detail
        } else {
            &self.text
        }
    }

    pub(super) fn user(text: impl Into<String>) -> Self {
        Self::new(NeoismAgentMessageKind::User, text)
    }

    pub(super) fn assistant(text: impl Into<String>) -> Self {
        Self::new(NeoismAgentMessageKind::Assistant, text)
    }

    pub(super) fn reasoning(text: impl Into<String>) -> Self {
        let mut message = Self::new(NeoismAgentMessageKind::Reasoning, text);
        message.title = "Thinking".to_string();
        message
    }

    pub(super) fn tool(
        title: impl Into<String>,
        text: impl Into<String>,
        status: impl Into<String>,
        tool: impl Into<String>,
        output_kind: NeoismAgentOutputKind,
        lang: impl Into<String>,
        todos: Vec<NeoismAgentTodo>,
    ) -> Self {
        let mut message = Self::new(NeoismAgentMessageKind::Tool, text);
        message.title = title.into();
        message.status = status.into();
        message.tool = tool.into();
        message.output_kind = output_kind;
        message.lang = lang.into();
        message.todos = todos;
        message
    }

    pub(super) fn system(title: impl Into<String>, text: impl Into<String>) -> Self {
        let mut message = Self::new(NeoismAgentMessageKind::System, text);
        message.title = title.into();
        message
    }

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

impl From<&NeoismAgentUsage> for UsageSnapshot {
    fn from(usage: &NeoismAgentUsage) -> Self {
        Self {
            input: usage.input,
            output: usage.output,
            reasoning: usage.reasoning,
            cache_read: usage.cache_read,
            cache_write: usage.cache_write,
            total: usage.total,
            cost_micros: usage.cost_micros,
            context_limit: usage.context_limit,
        }
    }
}

#[derive(Clone, Debug)]
pub struct NeoismWordmarkState {
    pub hover: [f32; 6],
    pub last_frame_at: Option<Instant>,
    pub rect: Option<[f32; 4]>,
    pub animation: crate::primitives::wordmark_animation::WordmarkAnimation,
    pub startup_pending: bool,
    pub auto_animate: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NeoismAgentStreamingState {
    Idle,
    Thinking,
    Working,
    Generating,
    Compacting,
    WaitingSubagents,
    BackgroundTasks,
    /// Transient backoff after a recoverable provider error: the server is
    /// retrying the in-flight run. Clears back to a normal streaming/idle
    /// state as soon as the run resumes or finishes.
    Retrying,
}

impl NeoismAgentStreamingState {
    pub fn label(self) -> &'static str {
        match self {
            Self::Idle => "",
            Self::Thinking => "Pondering",
            Self::Working => "Tinkering",
            Self::Generating => "Crafting",
            Self::Compacting => "Compacting",
            Self::WaitingSubagents => "Sub-agents working",
            Self::BackgroundTasks => "Background",
            Self::Retrying => "Retrying",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NeoismAgentNoticeLevel {
    Info,
    Warn,
    Error,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NeoismAgentUiEvent {
    Notice {
        message: String,
        level: NeoismAgentNoticeLevel,
    },
    Dialog {
        title: String,
        body: String,
    },
    CloseTab,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum NeoismAgentInputAttachment {
    Text {
        token: String,
        text: String,
    },
    Skill {
        token: String,
        name: String,
        description: String,
    },
    File {
        token: String,
        filename: String,
        url: AgentImagePayload,
        mime: String,
    },
}

impl NeoismAgentInputAttachment {
    fn token(&self) -> &str {
        match self {
            Self::Text { token, .. }
            | Self::Skill { token, .. }
            | Self::File { token, .. } => token,
        }
    }
}

impl NeoismAgentPane {
    pub fn input_images(&self) -> Vec<NeoismAgentImage> {
        self.input_attachments
            .iter()
            .filter_map(|attachment| match attachment {
                NeoismAgentInputAttachment::File {
                    filename,
                    url,
                    mime,
                    ..
                } if mime.starts_with("image/") => Some(NeoismAgentImage {
                    filename: filename.clone(),
                    url: url.clone(),
                    mime: mime.clone(),
                }),
                _ => None,
            })
            .collect()
    }
}

impl Default for NeoismWordmarkState {
    fn default() -> Self {
        Self {
            hover: [0.0; 6],
            last_frame_at: None,
            rect: None,
            animation: Default::default(),
            startup_pending: true,
            auto_animate: false,
        }
    }
}

pub struct NeoismAgentPane {
    footer_growth: crate::panels::agent_pane::response_footer::Growth,
    tool_motion: crate::panels::agent_pane::tool_motion::ToolMotionState,
    pub(crate) text_reveal: crate::panels::agent_pane::text_reveal::TextRevealState,
    pub(super) input: String,
    /// Whether the keyboard/help strip below the composer is
    /// visible. `/hints` toggles this pane-local presentation preference.
    input_help_visible: bool,
    pub(super) messages: Vec<NeoismAgentMessage>,
    pub(super) mode: NeoismAgentMode,
    pub(super) agent: Option<String>,
    /// Rearms the footer chip's rainbow/scramble transition when the user
    /// switches agents (including Build/Plan via Tab).
    agent_label_changed_at: Option<Instant>,
    config_chip_hydration: ConfigChipHydration,
    pub(super) model: String,
    pub(super) connection_id: Option<String>,
    /// Pane-level credential choice keyed by provider. This deliberately
    /// outlives a session so fresh chats do not repeatedly ask API vs OAuth.
    provider_connection_preferences: HashMap<String, String>,
    /// Model waiting for secret-free connection reconciliation.
    pub(super) pending_account_model: Option<String>,
    pub(super) thinking: Option<String>,
    pub(super) session_id: Option<String>,
    pub(super) new_chat_source: side_panel::ConversationSource,
    pub(super) session_sources: HashMap<String, side_panel::ConversationSource>,
    pub(super) parent_session_id: Option<String>,
    pub(super) directory: Option<String>,
    #[allow(dead_code)]
    pub(super) server: String,
    pub(super) picker: Option<NeoismAgentPicker>,
    mcp_catalog_refresh: pickers_state::McpCatalogRefresh,
    /// In-progress `/connect` provider-auth flow (catalog + chosen
    /// provider/method), held while any connect picker stage is open.
    connect: Option<connect::ConnectFlow>,
    pending_connect: Option<connect::PendingConnect>,
    file_mention_anchor: Option<usize>,
    /// `@`-mention candidate paths (mention-root-relative, `/`-separated).
    /// Hosts without a local filesystem (web) feed these through
    /// [`NeoismAgentPane::set_file_mention_candidates`]; the pane ranks
    /// them per keystroke with the desktop's `fuzzy_score` policy.
    file_mention_candidates: Vec<String>,
    #[allow(dead_code)]
    event_stream: Option<()>,
    #[allow(dead_code)]
    background_tx: (),
    #[allow(dead_code)]
    background_rx: (),
    cursor_rect: Option<[f32; 4]>,
    cursor_byte: usize,
    /// Soft-wrapped visual rows of the input (byte spans + per-boundary
    /// x offsets), registered by the renderer each frame — the same
    /// wrap the caret is placed with. Up/Down movement walks these;
    /// `input_wrap_len` guards against a frame of staleness after the
    /// text changes.
    input_wrap_rows: std::rc::Rc<Vec<InputWrapRow>>,
    input_viewport: super::input_viewport::InputViewport,
    input_wrap_len: usize,
    /// Sticky caret x carried between consecutive Up/Down presses so a
    /// run of vertical moves keeps aiming at the column it started in
    /// (see [`AgentInputBuffer::goal_x`]). Cleared by edits and
    /// horizontal moves.
    input_goal_x: Option<f32>,
    input_attachments: Vec<NeoismAgentInputAttachment>,
    ui_events: Vec<NeoismAgentUiEvent>,
    pending_user_prompts: Vec<String>,
    /// `(expanded, composer-echo)` pairs for prompts whose transcript echo
    /// uses the compact composer form (text attachments expanded on send).
    /// Inbound server echoes are canonicalized back through this so the
    /// timeline keeps ONE bubble instead of a token + expanded pair.
    /// Mirrors the desktop pane's `prompt_echo_aliases`.
    prompt_echo_aliases: Vec<(String, String)>,
    queue_handoff: status_policy::QueueHandoff,
    prompt_admission: status_policy::PromptAdmission,
    queued_prompt_count: usize,
    queued_prompt_preview: Option<String>,
    pending_compact: Option<String>,
    sent_history: Vec<String>,
    history_index: Option<usize>,
    history_draft: String,
    last_control_c_at: Option<Instant>,
    pub(super) abort_requested_at: Option<Instant>,
    expanded_tool_ids: BTreeSet<String>,
    selected_tool_group_child: Option<(String, String)>,
    tool_expand_anims: HashMap<String, ToolExpandAnimation>,
    tool_hit_rects: Vec<(String, [f32; 4])>,
    diff_scroll_rects: Vec<(String, [f32; 4], f32)>,
    diff_scroll_offsets: HashMap<String, f32>,
    /// Per-block horizontal viewports for rendered Markdown code and tables.
    /// Geometry is rebuilt every frame; offsets persist by message/block key.
    markdown_horizontal_scroll_rects: Vec<(String, [f32; 4], f32)>,
    markdown_horizontal_scroll_offsets: HashMap<String, f32>,
    markdown_horizontal_scrollbars: Vec<interaction_policy::MarkdownHorizontalScrollbar>,
    markdown_horizontal_scrollbar_drag:
        Option<interaction_policy::MarkdownHorizontalScrollbarDrag>,
    markdown_horizontal_scroll_hover_key: Option<String>,
    copied_code_feedback: Option<(String, Instant)>,
    permission_choice_hit_rects: Vec<(NeoismAgentPermissionChoice, [f32; 4])>,
    question_option_hit_rects: Vec<(usize, [f32; 4])>,
    /// Rect of the prompt-picker card (permission / question) drawn last
    /// frame — folded into the same occlusion path as the "/" picker so
    /// chrome text can't bleed through it.
    prompt_picker_rect: Option<[f32; 4]>,
    link_hit_rects: Vec<(String, [f32; 4])>,
    mermaid_raw_blocks: BTreeSet<u64>,
    pub composer_interactions: crate::panels::agent_pane::composer_interactions::ComposerInteractions,
    pub conversation_header:
        crate::panels::agent_pane::conversation_header::ConversationHeader,
    usage_chip_rect: Option<[f32; 4]>,
    composer_control_rect: Option<[f32; 4]>,
    status_chip_rects: Vec<Option<[f32; 4]>>,
    status_chip_activated: Option<(usize, Instant)>,
    background_status_rect: Option<[f32; 4]>,
    background_task_details_expanded: bool,
    hover_link_target: Option<String>,
    selectable_lines: Vec<SelectableLine>,
    /// Logical count of `selectable_lines` for the current frame; the Vec
    /// retains its `String` allocations across frames so per-frame "clear"
    /// is O(1) with no alloc/free churn.
    selectable_lines_len: usize,
    selection_content_offset: Option<f32>,
    selection_history: BTreeMap<(i64, i64), SelectableLine>,
    selection_anchor: Option<SelectionPoint>,
    selection_focus: Option<SelectionPoint>,
    touch_word_edges: Option<(SelectionPoint, SelectionPoint)>,
    timeline_scroll_px: f32,
    timeline_follow_bottom: bool,
    timeline_content_height_px: f32,
    timeline_viewport_height_px: f32,
    timeline_viewport_rect: Option<[f32; 4]>,
    timeline_paint_region: Option<crate::panels::agent_pane::view::timeline::TimelinePaintRegion>,
    pending_timeline_anchor: Option<TimelineAnchor>,
    timeline_view_anchor: Option<TimelineViewAnchor>,
    pending_timeline_prepend_height_px: Option<f32>,
    pending_timeline_prepend_delta_px: Option<f32>,
    timeline_last_scroll_at: Option<Instant>,
    timeline_velocity_px_s: f32,
    timeline_last_tick_at: Option<Instant>,
    /// Bottom-relative spring destination: wheel notches use a fixed target;
    /// automatic follow uses zero. Precision trackpad input leaves this unset.
    timeline_wheel_target_px: Option<f32>,
    timeline_scroll_owner: TimelineScrollOwner,
    timeline_history_position_hydrated: bool,
    /// Geometry belongs to a live arrival, not history/cache/layout hydration.
    /// Retained across reveal measurement passes; reset by history and navigation.
    timeline_live_growth: bool,
    /// A reopened trace reveals old rows; baseline that disclosure before following new output.
    timeline_trace_reveal_pending: bool,
    /// Per-gesture inertia tuning for precision trackpad input.
    timeline_scroll_decay_tau: f32,
    timeline_scroll_stop_px_s: f32,
    pub json_ui: RefCell<super::view::markdown::json_render::Runtime>,
    timeline_measure_cache: RefCell<HashMap<TimelineMeasureKey, f32>>,
    markdown_blocks_cache:
        RefCell<HashMap<MarkdownBlocksKey, (CachedMarkdownBlocks, u64)>>,
    markdown_blocks_tick: Cell<u64>,
    markdown_blocks_source_bytes: Cell<usize>,
    timeline_layout_epoch: u64,
    timeline_layout_cache: RefCell<Option<TimelineLayoutCache>>,
    timeline_dirty_message_ids: BTreeSet<String>,
    timeline_dirty_message_indices: BTreeSet<usize>,
    /// First source row whose trace was observed live during this visit to the
    /// session. Family navigation parks this with the transcript so returning
    /// from a subagent retains visible reasoning and tools. A cold visit still
    /// presents settled answer-only history.
    timeline_live_trace_start: Option<usize>,
    /// Id of the user message the live-trace window is anchored after; kept
    /// alongside the index so list replacements/prepends re-derive the same
    /// turn boundary instead of drifting to the latest turn.
    timeline_live_trace_anchor: Option<String>,
    /// Bumped on every timeline message mutation, including the
    /// dirty-mark paths that deliberately do NOT bump
    /// `timeline_layout_epoch` (those patch the view's layout cache
    /// in place). The virtual timeline keys its rebuild off this so
    /// streamed appends/edits reach the virtual surface — keying off
    /// the epoch alone left it holding the pre-stream message list,
    /// and its visible-source range then culled every new row (blank
    /// timeline while heights kept growing).
    timeline_content_revision: u64,
    timeline_history: AgentTimelineHistoryState,
    /// Parked background sessions keyed by session id — the shared
    /// port of desktop's multi-session cache. Switching away parks the
    /// active conversation here; events for non-active sessions stream
    /// into their entry; switching back restores instantly. Bounded by
    /// `session_cache::MAX_CACHED_SESSIONS` (LRU, active/subagents
    /// pinned).
    session_cache: HashMap<String, session_cache::CachedAgentSession>,
    virtual_timeline: NeoismAgentVirtualTimeline,
    virtual_timeline_enabled: bool,
    scrollbar_thumb_rect: Option<[f32; 4]>,
    timeline_question_targets: Option<crate::panels::agent_pane::question_rail::TimelineQuestionTargets>,
    timeline_question_targets_session: Option<String>,
    scrollbar_track_rect: Option<[f32; 4]>,
    scrollbar_hovered: super::view::timeline::TimelineScrollbarHover,
    scrollbar_drag: Option<ScrollbarDrag>,
    streaming_state: NeoismAgentStreamingState,
    streaming_started_at: Option<Instant>,
    streaming_state_changed_at: Option<Instant>,
    streaming_tool_label: Option<String>,
    subagent_waiting_started_at: Option<Instant>,
    background_tasks_started_at: Option<Instant>,
    running_background_task_count: usize,
    background_task_authority: super::background_runtime::BackgroundTaskAuthority,
    active_subagent_ids: BTreeSet<String>,
    active_subagent_started_at: HashMap<String, u64>,
    runtime_snapshot_root: Option<String>,
    runtime_snapshot_revision: u64,
    terminal_subagent_revisions: HashMap<String, (String, u64)>,
    execution_activity: Option<ExecutionActivityState>,
    execution_timer_anchor: Option<ExecutionTimerAnchor>,
    pending_permission: Option<NeoismAgentPendingPermission>,
    pending_permission_queue: VecDeque<NeoismAgentPendingPermission>,
    /// `/yolo` — while true, every permission request auto-answers
    /// "Yes" the moment it lands (session-scoped, client-side).
    skip_permissions: bool,
    pending_question: Option<NeoismAgentPendingQuestion>,
    pending_question_queue: VecDeque<NeoismAgentPendingQuestion>,
    /// In-progress inline rename on the `/sessions` picker:
    /// `(session_id, edit buffer)`. `None` when no rename is active.
    /// Mirrors desktop's `session_rename` (pane/input.rs).
    session_rename: Option<(String, String)>,
    model_context_limit: Option<u64>,
    /// Context limits from the most recent provider catalog, keyed by the
    /// canonical `provider/model` reference. Keeping the catalog here makes
    /// config-default and provider-catalog replies order-independent: those
    /// requests are issued together and may complete in either order.
    model_context_limits: HashMap<String, u64>,
    model_options: Vec<NeoismAgentPickerOption>,
    provider_readiness: Option<crate::panels::agent_pane::api_mapping::ProviderReadiness>,
    provider_readiness_checked_at: Option<Instant>,
    recent_model_options: Vec<NeoismAgentPickerOption>,
    agent_options: Vec<NeoismAgentPickerOption>,
    skill_options: Vec<NeoismAgentPickerOption>,
    session_options: Vec<NeoismAgentPickerOption>,
    session_picker_next_cursor: Option<String>,
    session_picker_requested_cursor: Option<String>,
    subagent_options: Vec<NeoismAgentPickerOption>,
    /// Queue of "the user just asked to do X" records the host drains
    /// between event cycles to perform the actual IO. See
    /// `outbound::OutboundAgentCommand`. Append-only from the shared
    /// pane; the host calls `drain_pending_outbound` to consume.
    pending_outbound: VecDeque<OutboundAgentCommand>,
    /// Queued easter-egg skit (`/piss` …). The render loop consumes it
    /// exactly once via `take_fx_request` to stamp the skit's start on
    /// its own animation clock. Mirrors the desktop pane's fx trio.
    fx_requested: Option<crate::panels::agent_pane::view::fx::AgentFxKind>,
    /// Follow-up prompt held until the skit's key moment passes
    /// (`fire_fx_prompt`), so the model reacts to a done deed rather
    /// than a play-by-play.
    fx_pending_prompt: Option<String>,
    /// The running skit + its start time on the render animation clock.
    fx_started: Option<(crate::panels::agent_pane::view::fx::AgentFxKind, f32)>,
    pub wordmark: NeoismWordmarkState,
    pub activity_animation: crate::primitives::wordmark_animation::WordmarkAnimation,
    pub activity_status_rects: Vec<[f32; 4]>,
    activity_session_id: Option<String>,
    pub(super) side_panel: NeoismAgentSidePanel,
    catalog_toggle_requested: bool,
    detail_panel: NeoismAgentSidePanel,
    /// The local peer's presence display name (the same seed the editor
    /// caret / top-chrome presence orb use — e.g. `piss-desktop`). Pushed
    /// by the host each frame. Used as the fallback author for user
    /// messages that carry no explicit `author`, so a message the local
    /// user sent renders their own presence orb + a "You" tooltip. `None`
    /// on hosts that don't publish presence (falls back to a generic orb).
    local_presence_name: Option<String>,
    visible_user_orb_active: bool,
    visible_running_tool_active: bool,
}

#[derive(Clone, Debug)]
struct NeoismAgentVirtualTimeline {
    adapter: VirtualAgentAdapter,
    surface: VirtualSurface,
    revision: u64,
    layout_epoch: u64,
    /// Mirror of the pane's `timeline_content_revision` at last sync.
    /// Dirty-mark message mutations (streamed deltas/appends) bump the
    /// content revision without touching the layout epoch.
    content_revision: u64,
    measured_layout_epoch: u64,
    measured_content_revision: u64,
    measured_width_bucket: i32,
    measured_scale_bucket: i32,
    measured_row_count: usize,
    measured_content_height_bits: u32,
    last_session_id: Option<String>,
    message_signatures: Vec<VirtualAgentMessageSignature>,
    last_visible_nodes: usize,
    last_visible_source_range: Option<(usize, usize)>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct VirtualAgentMessageSignature {
    id: String,
    role: VirtualAgentRole,
    tool_name: Option<String>,
    markdown_hash: u64,
    markdown_len: u64,
}

impl Default for NeoismAgentVirtualTimeline {
    fn default() -> Self {
        Self {
            adapter: VirtualAgentAdapter::new("neoism-agent-pane"),
            surface: VirtualSurface::new(VirtualSurfaceConfig {
                overscan_px: 1200.0,
                warm_distance_px: 18_000.0,
                cold_distance_px: 80_000.0,
                tile_height_px: 768.0,
                max_retained_chunks: 4096,
                ..VirtualSurfaceConfig::default()
            }),
            revision: 0,
            layout_epoch: u64::MAX,
            content_revision: u64::MAX,
            measured_layout_epoch: u64::MAX,
            measured_content_revision: u64::MAX,
            measured_width_bucket: i32::MIN,
            measured_scale_bucket: i32::MIN,
            measured_row_count: 0,
            measured_content_height_bits: f32::NAN.to_bits(),
            last_session_id: None,
            message_signatures: Vec::new(),
            last_visible_nodes: 0,
            last_visible_source_range: None,
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct ScrollbarDrag {
    pointer_start_y: f32,
    scroll_offset_start: f32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScrollbarHit {
    Thumb,
    Track,
}

#[derive(Clone, Copy, Debug)]
struct SelectionPoint {
    /// Position in the unscrolled timeline content. Stable across scroll
    /// passes — that's the whole point.
    content_y: f32,
    row_x: f32,
    byte_offset: usize,
    x: f32,
}

impl PartialEq for SelectionPoint {
    fn eq(&self, other: &Self) -> bool {
        (self.content_y - other.content_y).abs() < 0.5
            && (self.row_x - other.row_x).abs() < 0.5
            && self.byte_offset == other.byte_offset
    }
}

fn order_endpoints(
    a: SelectionPoint,
    b: SelectionPoint,
) -> (SelectionPoint, SelectionPoint) {
    if a.content_y < b.content_y
        || ((a.content_y - b.content_y).abs() < 0.5
            && (a.row_x < b.row_x
                || ((a.row_x - b.row_x).abs() < 0.5 && a.byte_offset <= b.byte_offset)))
    {
        (a, b)
    } else {
        (b, a)
    }
}

fn virtual_agent_role(kind: NeoismAgentMessageKind) -> VirtualAgentRole {
    match kind {
        NeoismAgentMessageKind::User => VirtualAgentRole::User,
        NeoismAgentMessageKind::Assistant
        | NeoismAgentMessageKind::Reasoning
        | NeoismAgentMessageKind::Subtask
        | NeoismAgentMessageKind::Compaction => VirtualAgentRole::Assistant,
        NeoismAgentMessageKind::Tool => VirtualAgentRole::Tool,
        NeoismAgentMessageKind::System => VirtualAgentRole::System,
    }
}

fn virtual_agent_markdown(message: &NeoismAgentMessage) -> String {
    let mut out = String::new();
    if !message.title.trim().is_empty() {
        out.push_str("### ");
        out.push_str(message.title.trim());
        out.push('\n');
    }
    if !message.status.trim().is_empty()
        && matches!(message.kind, NeoismAgentMessageKind::Tool)
    {
        out.push_str("status: ");
        out.push_str(message.status.trim());
        out.push('\n');
    }
    if !message.text.trim().is_empty() {
        out.push_str(message.text.trim_end());
    }
    if !message.detail.trim().is_empty()
        && message.detail.trim() != message.text.trim()
        && !crate::panels::agent_pane::view::tool_message::is_unsettled_edit_tool(
            &message.tool,
            &message.status,
        )
    {
        if !out.is_empty() {
            out.push_str("\n\n");
        }
        out.push_str(message.detail.trim_end());
    }
    if !message.composition_children.is_empty() {
        out.push_str(&format!("\ncomposition-content: {:016x}", message.composition_fingerprint()));
    }
    if out.trim().is_empty() {
        match message.kind {
            NeoismAgentMessageKind::User => "user",
            NeoismAgentMessageKind::Assistant => "assistant",
            NeoismAgentMessageKind::Reasoning => "reasoning",
            NeoismAgentMessageKind::Tool => "tool",
            NeoismAgentMessageKind::System => "system",
            NeoismAgentMessageKind::Subtask => "subtask",
            NeoismAgentMessageKind::Compaction => "compaction",
        }
        .to_string()
    } else {
        out
    }
}

fn virtual_agent_message_signature(
    message: &VirtualAgentMessage,
) -> VirtualAgentMessageSignature {
    VirtualAgentMessageSignature {
        id: message.id.clone(),
        role: message.role,
        tool_name: message.tool_name.clone(),
        markdown_hash: hash_value(&message.markdown),
        markdown_len: message.markdown.len() as u64,
    }
}

impl Default for NeoismAgentPane {
    fn default() -> Self {
        let (background_tx, background_rx) = ((), ());
        Self {
            input: String::new(),
            input_help_visible: true,
            messages: Vec::new(),
            mode: NeoismAgentMode::Build,
            agent: Some(DEFAULT_AGENT.to_string()),
            agent_label_changed_at: None,
            config_chip_hydration: ConfigChipHydration::default(),
            model: DEFAULT_MODEL.to_string(),
            connection_id: None,
            provider_connection_preferences: HashMap::new(),
            pending_account_model: None,
            thinking: None,
            session_id: None,
            new_chat_source: side_panel::ConversationSource::Neoism,
            session_sources: HashMap::new(),
            parent_session_id: None,
            directory: None,
            server: String::new(),
            picker: None,
            mcp_catalog_refresh: Default::default(),
            connect: None,
            pending_connect: None,
            file_mention_anchor: None,
            file_mention_candidates: Vec::new(),
            event_stream: None,
            background_tx,
            background_rx,
            cursor_rect: None,
            cursor_byte: 0,
            input_wrap_rows: Default::default(),
            input_viewport: super::input_viewport::InputViewport::default(),
            input_wrap_len: 0,
            input_goal_x: None,
            input_attachments: Vec::new(),
            ui_events: Vec::new(),
            pending_user_prompts: Vec::new(),
            prompt_echo_aliases: Vec::new(),
            queue_handoff: Default::default(),
            prompt_admission: status_policy::PromptAdmission::default(),
            queued_prompt_count: 0,
            queued_prompt_preview: None,
            pending_compact: None,
            sent_history: Vec::new(),
            history_index: None,
            history_draft: String::new(),
            last_control_c_at: None,
            abort_requested_at: None,
            expanded_tool_ids: BTreeSet::new(),
            selected_tool_group_child: None,
            tool_expand_anims: HashMap::new(),
            tool_hit_rects: Vec::new(),
            diff_scroll_rects: Vec::new(),
            diff_scroll_offsets: HashMap::new(),
            markdown_horizontal_scroll_rects: Vec::new(),
            markdown_horizontal_scroll_offsets: HashMap::new(),
            markdown_horizontal_scrollbars: Vec::new(),
            markdown_horizontal_scrollbar_drag: None,
            markdown_horizontal_scroll_hover_key: None,
            copied_code_feedback: None,
            permission_choice_hit_rects: Vec::new(),
            question_option_hit_rects: Vec::new(),
            prompt_picker_rect: None,
            link_hit_rects: Vec::new(),
            mermaid_raw_blocks: BTreeSet::new(),
            composer_interactions: Default::default(),
            conversation_header: Default::default(),
            usage_chip_rect: None,
            composer_control_rect: None,
            status_chip_rects: vec![None; 4],
            status_chip_activated: None,
            background_status_rect: None,
            background_task_details_expanded: false,
            hover_link_target: None,
            selectable_lines: Vec::new(),
            selectable_lines_len: 0,
            selection_content_offset: None,
            selection_history: BTreeMap::new(),
            selection_anchor: None,
            selection_focus: None,
            touch_word_edges: None,
            timeline_scroll_px: 0.0,
            timeline_follow_bottom: true,
            timeline_content_height_px: 0.0,
            timeline_viewport_height_px: 0.0,
            timeline_viewport_rect: None,
            timeline_paint_region: None,
            pending_timeline_anchor: None,
            timeline_view_anchor: None,
            pending_timeline_prepend_height_px: None,
            pending_timeline_prepend_delta_px: None,
            timeline_last_scroll_at: None,
            timeline_velocity_px_s: 0.0,
            timeline_last_tick_at: None,
            timeline_wheel_target_px: None,
            timeline_scroll_owner: TimelineScrollOwner::Wheel,
            timeline_history_position_hydrated: false,
            timeline_live_growth: false,
            timeline_trace_reveal_pending: false,
            timeline_scroll_decay_tau: Self::TIMELINE_TRACKPAD_DECAY_TAU,
            timeline_scroll_stop_px_s: Self::TIMELINE_TRACKPAD_STOP_PX_S,
            json_ui: RefCell::new(Default::default()),
            timeline_measure_cache: RefCell::new(HashMap::new()),
            text_reveal: Default::default(),
            footer_growth: Default::default(),
            tool_motion: Default::default(),
            markdown_blocks_cache: RefCell::new(HashMap::new()),
            markdown_blocks_tick: Cell::new(0),
            markdown_blocks_source_bytes: Cell::new(0),
            timeline_layout_epoch: 0,
            timeline_layout_cache: RefCell::new(None),
            timeline_dirty_message_ids: BTreeSet::new(),
            timeline_dirty_message_indices: BTreeSet::new(),
            timeline_live_trace_start: None,
            timeline_live_trace_anchor: None,
            timeline_content_revision: 0,
            timeline_history: AgentTimelineHistoryState::default(),
            session_cache: HashMap::new(),
            virtual_timeline: NeoismAgentVirtualTimeline::default(),
            virtual_timeline_enabled: true,
            scrollbar_thumb_rect: None,
            timeline_question_targets: None,
            timeline_question_targets_session: None,
            scrollbar_track_rect: None,
            scrollbar_hovered: Default::default(),
            scrollbar_drag: None,
            streaming_state: NeoismAgentStreamingState::Idle,
            streaming_started_at: None,
            streaming_state_changed_at: None,
            streaming_tool_label: None,
            subagent_waiting_started_at: None,
            background_tasks_started_at: None,
            running_background_task_count: 0,
            background_task_authority: Default::default(),
            active_subagent_ids: BTreeSet::new(),
            active_subagent_started_at: HashMap::new(),
            runtime_snapshot_root: None,
            runtime_snapshot_revision: 0,
            terminal_subagent_revisions: HashMap::new(),
            execution_activity: None,
            execution_timer_anchor: None,
            pending_permission: None,
            pending_permission_queue: VecDeque::new(),
            skip_permissions: false,
            pending_question: None,
            pending_question_queue: VecDeque::new(),
            session_rename: None,
            model_context_limit: None,
            model_context_limits: HashMap::new(),
            model_options: Vec::new(),
            provider_readiness: None,
            provider_readiness_checked_at: None,
            recent_model_options: Vec::new(),
            agent_options: Vec::new(),
            skill_options: Vec::new(),
            session_options: Vec::new(),
            session_picker_next_cursor: None,
            session_picker_requested_cursor: None,
            subagent_options: Vec::new(),
            pending_outbound: VecDeque::new(),
            fx_requested: None,
            fx_pending_prompt: None,
            fx_started: None,
            wordmark: NeoismWordmarkState::default(),
            activity_animation: Default::default(),
            activity_status_rects: Vec::new(),
            activity_session_id: None,
            side_panel: NeoismAgentSidePanel::default(),
            catalog_toggle_requested: false,
            detail_panel: NeoismAgentSidePanel::default(),
            local_presence_name: None,
            visible_user_orb_active: false,
            visible_running_tool_active: false,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ExecutionActivityState {
    pub execution_id: String,
    pub root_session_id: String,
    pub completed_ms: u64,
    pub active_segments: BTreeMap<String, u64>,
    pub session_activities: BTreeMap<String, ProviderActivityState>,
    pub revision: u64,
    pub finished: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProviderActivityState {
    pub completed_ms: u64,
    pub active_segments: BTreeMap<String, u64>,
}

impl ProviderActivityState {
    pub fn elapsed_ms_at(&self, now_ms: u64) -> u64 {
        self.active_segments
            .values()
            .fold(self.completed_ms, |total, started| {
                total.saturating_add(now_ms.saturating_sub(*started))
            })
    }
}

impl ExecutionActivityState {
    pub fn elapsed_ms_at(&self, now_ms: u64) -> u64 {
        self.active_segments
            .values()
            .fold(self.completed_ms, |total, started| {
                total.saturating_add(now_ms.saturating_sub(*started))
            })
    }

    pub fn elapsed_ms_for_session(&self, session_id: Option<&str>, now_ms: u64) -> u64 {
        match session_id.filter(|session_id| *session_id != self.root_session_id) {
            Some(session_id) => self
                .session_activities
                .get(session_id)
                .map_or(0, |activity| activity.elapsed_ms_at(now_ms)),
            None => self.elapsed_ms_at(now_ms),
        }
    }

    pub fn active_segment_count_for_session(&self, session_id: Option<&str>) -> usize {
        match session_id.filter(|session_id| *session_id != self.root_session_id) {
            Some(session_id) => self
                .session_activities
                .get(session_id)
                .map_or(0, |activity| activity.active_segments.len()),
            None => self.active_segments.len(),
        }
    }
}

#[derive(Clone, Debug)]
pub struct ExecutionTimerAnchor {
    execution_id: String,
    session_id: String,
    elapsed_ms: u64,
    active_segments: usize,
    observed_at: Instant,
}

impl ExecutionTimerAnchor {
    pub fn from_snapshot(
        snapshot: &ExecutionActivityState,
        session_id: Option<&str>,
        wall_ms: u64,
        observed_at: Instant,
        floor_ms: u64,
    ) -> Self {
        Self {
            execution_id: snapshot.execution_id.clone(),
            session_id: session_id.unwrap_or(&snapshot.root_session_id).to_string(),
            elapsed_ms: snapshot
                .elapsed_ms_for_session(session_id, wall_ms)
                .max(floor_ms),
            active_segments: snapshot.active_segment_count_for_session(session_id),
            observed_at,
        }
    }

    pub fn elapsed_ms_at(&self, now: Instant) -> u64 {
        self.elapsed_ms.saturating_add(
            (now.saturating_duration_since(self.observed_at).as_millis() as u64)
                .saturating_mul(self.active_segments as u64),
        )
    }

    pub fn matches(&self, execution_id: &str, session_id: &str) -> bool {
        self.execution_id == execution_id && self.session_id == session_id
    }
}

impl NeoismAgentPane {
    pub fn new() -> Self {
        Self::default()
    }

    /// Local JSON UI state changes do not alter message text, so invalidate
    /// both message-height memoization and the assembled timeline geometry.
    /// Keep the shaped Markdown/tree cache: reflow needs no new measurements.
    pub fn invalidate_json_ui_layout(&mut self) {
        self.timeline_measure_cache.borrow_mut().clear();
        self.text_reveal.invalidate_projections();
        self.invalidate_timeline_layout();
        self.continue_timeline_preparation();
    }

    /// Push the local peer's presence display name (the same seed the
    /// editor caret / top-chrome orb use). Used as the fallback author
    /// for user messages with no explicit `author`, so the local user's
    /// own messages render their own presence orb.
    pub fn set_local_presence_name(&mut self, name: Option<String>) {
        let name = name.and_then(|name| {
            let trimmed = name.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_string())
        });
        if self.local_presence_name != name {
            self.local_presence_name = name;
        }
    }

    /// The local peer's presence display name, if the host has published
    /// one — the fallback orb seed for authorless user messages.
    pub fn local_presence_name(&self) -> Option<&str> {
        self.local_presence_name.as_deref()
    }

    pub fn set_visible_running_tool_active(&mut self, active: bool) {
        self.visible_running_tool_active = active;
    }

    pub fn visible_user_orb_active(&self) -> bool {
        self.visible_user_orb_active
    }

    pub fn set_visible_user_orb_active(&mut self, active: bool) {
        self.visible_user_orb_active = active;
    }

    pub fn apply_snapshot(&mut self, snapshot: NeoismAgentPaneSnapshot) {
        if let Some(input) = snapshot.input {
            self.input = input;
            self.cursor_byte = self.input.len();
        }
        if !snapshot.messages.is_empty() || self.messages.is_empty() {
            self.messages = snapshot.messages;
            self.text_reveal.scope(self.session_id.as_deref());
            self.tool_motion.scope(self.session_id.as_deref());
            self.text_reveal.reconcile_history_with_footers(
                self.messages
                    .iter()
                    .flat_map(|m| std::iter::once(m).chain(m.composition_children.iter()))
                    .map(|m| (
                        m.id.as_str(), m.tool_reveal_body(),
                        (m.kind == NeoismAgentMessageKind::Assistant).then_some(m.status.as_str()),
                    )),
            );
            if self.background_tasks_started_at.is_some()
                || self.running_background_task_count > 0
            {
                self.refresh_background_task_activity_clock();
            }
            self.timeline_layout_epoch = self.timeline_layout_epoch.wrapping_add(1);
            self.timeline_dirty_message_ids.clear();
            self.timeline_dirty_message_indices.clear();
            self.timeline_layout_cache.borrow_mut().take();
        }
        if let Some(agent) = snapshot.agent {
            self.agent = (!agent.trim().is_empty()).then_some(agent);
        }
        if let Some(model) = snapshot.model {
            self.model = model;
        }
        if let Some(directory) = snapshot.directory {
            self.set_directory((!directory.trim().is_empty()).then_some(directory));
        }
        if let Some(session_id) = snapshot.session_id {
            let session_id = (!session_id.trim().is_empty()).then_some(session_id);
            if matches!(
                (&self.session_id, &session_id),
                (Some(current), Some(next)) if current != next
            ) {
                self.timeline_live_trace_start = None;
                self.timeline_live_trace_anchor = None;
            }
            if self.session_id != session_id {
                self.activity_animation.cancel();
                self.clear_activity_status_rects();
            }
            self.session_id = session_id;
            self.text_reveal.scope(self.session_id.as_deref());
            self.tool_motion.scope(self.session_id.as_deref());
        }
        if let Some(streaming_state) = snapshot.streaming_state {
            self.note_streaming(streaming_state, None);
        }
        self.pending_permission = snapshot.pending_permission;
    }

    pub fn with_directory(directory: Option<String>) -> Self {
        let mut pane = Self {
            directory,
            ..Self::default()
        };
        pane.apply_config_defaults();
        pane
    }

    // -----------------------------------------------------------------
    // Daemon-event ingress helpers.
    //
    // These mirror the desktop pane's `drain_server_updates` match arms
    // so the web/wasm bridge can dispatch `AgentServerMessage` variants
    // straight into the pane state without rewriting bookkeeping. Each
    // helper takes already-decoded primitive values — the bridge does
    // the protocol→primitive translation so this crate doesn't depend
    // on `neoism-protocol`.
    // -----------------------------------------------------------------

    /// Acknowledge a freshly-created agent-server session id. Mirrors
    /// `ThreadCreated` / `ThreadSwitched`.
    pub fn set_session_id(&mut self, session_id: Option<String>) {
        let session_id = session_id.and_then(|id| (!id.trim().is_empty()).then_some(id));
        let stays_in_family = session_id.as_deref().is_some_and(|target| {
            self.runtime_snapshot_root.as_deref() == Some(target)
                || self.active_subagent_ids.contains(target)
                || self
                    .side_panel
                    .subagents()
                    .iter()
                    .any(|entry| entry.id == target)
        });
        if self.session_id != session_id && !stays_in_family {
            self.execution_activity = None;
            self.execution_timer_anchor = None;
            self.runtime_snapshot_root = None;
            self.runtime_snapshot_revision = 0;
            self.terminal_subagent_revisions.clear();
        }
        if let Some(id) = session_id.as_ref() {
            self.new_chat_source = *self
                .session_sources
                .entry(id.clone())
                .or_insert(self.new_chat_source);
        }
        if self.session_id != session_id {
            self.dismiss_connect_for_scope_change();
            self.activity_animation.cancel();
            self.clear_activity_status_rects();
        }
        self.session_id = session_id;
    }

    /// Clear the active session if it matches `session_id`. Mirrors
    /// `ThreadDeleted`.
    pub fn clear_session_id_if(&mut self, session_id: &str) {
        // A deleted thread can never be switched back to — drop its
        // parked cache entry so it doesn't occupy an LRU slot.
        self.session_cache.remove(session_id);
        if self.session_id.as_deref() == Some(session_id) {
            self.activity_animation.cancel();
            self.clear_activity_status_rects();
            self.session_id = None;
            self.timeline_live_trace_start = None;
            self.timeline_live_trace_anchor = None;
            self.invalidate_timeline_layout();
        }
    }

    /// Set catalog scope independently of the selected chat's execution directory.
    /// `None` lists all projects; `Some` lists only that exact workspace.
    pub fn set_catalog_directory(&mut self, directory: Option<String>) {
        if self.side_panel.set_catalog_directory(directory) {
            self.session_picker_next_cursor = None;
            self.session_picker_requested_cursor = None;
            self.set_session_options(Vec::new());
        }
    }

    /// Bind the catalog to its authorized server endpoint. Hosts call this on
    /// endpoint changes, not on execution-directory changes. Explicit workspace
    /// catalog scope is retained until the host changes it.
    pub fn set_catalog_endpoint(&mut self, endpoint: String) {
        if self.server != endpoint {
            self.dismiss_connect_for_scope_change();
            self.server = endpoint;
            self.side_panel.invalidate_session_catalog();
            self.session_picker_next_cursor = None;
            self.session_picker_requested_cursor = None;
            self.set_session_options(Vec::new());
        }
    }

    /// Replace the directory (workspace root) label. The chrome's
    /// breadcrumbs / status pull from this.
    pub fn session_directory(&self) -> Option<&str> {
        self.directory.as_deref()
    }

    pub fn set_directory(&mut self, directory: Option<String>) {
        let directory = directory.and_then(|d| (!d.trim().is_empty()).then_some(d));
        if self.directory != directory {
            self.dismiss_connect_for_scope_change();
            self.skill_options.clear();
            // Execution-directory changes never change workspace catalog scope.
            // Only the authoritative host updates it (or the endpoint identity).
        }
        self.directory = directory;
    }

    /// Update the model's context-window limit, used by the usage chip.
    /// Mirrors the desktop `refresh_model_context_limit` /
    /// `ProviderState` flow.
    pub fn set_model_context_limit(&mut self, context_limit: Option<u64>) {
        self.model_context_limit = context_limit;
    }

    /// Cache all model limits advertised by the provider catalog and refresh
    /// the active model immediately. The workspace host requests config
    /// defaults and providers concurrently, so this must work whether the
    /// model or the catalog arrives first.
    pub fn set_model_context_limits(&mut self, context_limits: HashMap<String, u64>) {
        self.model_context_limits = context_limits;
        self.model_context_limit = self.model_context_limits.get(&self.model).copied();
    }

    /// Stamp a fresh usage snapshot onto the latest assistant message
    /// so `latest_usage()` / `usage_summary_label()` light up. Mirrors
    /// `UsageUpdate`.
    pub fn apply_usage(&mut self, mut usage: NeoismAgentUsage) {
        if usage.context_limit.is_none() {
            usage.context_limit = self.model_context_limit;
        }
        let target = self
            .messages
            .iter_mut()
            .rposition(|m| {
                matches!(
                    m.kind,
                    NeoismAgentMessageKind::Assistant | NeoismAgentMessageKind::Reasoning
                )
            })
            .or_else(|| self.messages.iter().rposition(|m| !m.id.is_empty()));
        if let Some(index) = target {
            self.messages[index].usage = Some(usage);
            self.mark_timeline_message_dirty_at(index);
        } else {
            // No assistant message yet — stash a synthetic system row so
            // the usage chip still has a usage value to read from.
            let mut placeholder = NeoismAgentMessage::system("usage", "");
            placeholder.id = format!("usage-{}", self.messages.len());
            placeholder.usage = Some(usage);
            self.messages.push(placeholder);
            self.mark_timeline_message_dirty_at(self.messages.len().saturating_sub(1));
        }
    }

    /// Reconcile the unanchored plan event with its canonical tool call.
    /// Standalone ACP plans have no call, so retain a completed fallback row.
    pub fn apply_todos(&mut self, todos: Vec<NeoismAgentTodo>) {
        let todos_id = "todos-snapshot";
        // Only the newest call can own a live plan event. Never rewrite an
        // older completed call merely because it also happens to be a todo.
        let target = self.messages.iter().rposition(|m| is_todo_call(m));
        let target_id = target.filter(|&index| {
            let row = &self.messages[index];
            row.status != "error" && ((!todos.is_empty()
                && (row.todos == todos || (row.todos.is_empty()
                    && row.output_kind != NeoismAgentOutputKind::Todos)))
                || (todos.is_empty() && row.todos.is_empty()
                    && row.output_kind == NeoismAgentOutputKind::Todos)
                || matches!(row.status.as_str(), "pending" | "running"))
        }).map(|index| self.messages[index].id.clone());
        // Replayed state is not a new timeline event. Keep the fallback ahead
        // of text that has streamed since the original plan arrived.
        if target_id.is_none() && self.messages.iter().any(|m| m.id == todos_id && m.todos == todos) {
            return;
        }
        let had_snapshot = self.messages.iter().any(|m| m.id == todos_id);
        self.messages.retain(|m| m.id != todos_id);
        if had_snapshot {
            self.invalidate_timeline_layout();
        }
        if let Some(id) = target_id {
            let index = self.messages.iter().position(|m| m.id == id).unwrap();
            self.messages[index].todos = todos;
            self.messages[index].output_kind = NeoismAgentOutputKind::Todos;
            self.mark_timeline_message_dirty_at(index);
            return;
        }
        // Even an empty plan is authoritative. Keep the marker at the live
        // tail so the sidebar masks historical checklists without erasing them.
        let mut row = NeoismAgentMessage::tool(
            "Todos",
            String::new(),
            "completed",
            "todowrite",
            NeoismAgentOutputKind::Todos,
            "",
            todos,
        );
        row.id = todos_id.to_string();
        self.messages.push(row);
        self.mark_timeline_message_dirty_at(self.messages.len().saturating_sub(1));
    }

    /// Clear only this request’s local admission feedback, never real queued prompts.
    pub fn compact_admission_failed(&mut self, session_id: &str, request_id: &str) {
        let pending = if self.session_id.as_deref() == Some(session_id) {
            Some(&mut self.pending_compact)
        } else {
            self.session_cache.get_mut(session_id).map(|cached| &mut cached.runtime.pending_compact)
        };
        if let Some(pending) = pending {
            if pending.as_deref() == Some(request_id) {
                *pending = None;
            }
        }
    }

    /// Admission notification only; never interrupt an existing stream.
    pub fn note_compaction_queued(&mut self) {
        self.queued_prompt_count = self.queued_prompt_count.max(1);
        if self.queued_prompt_preview.is_none() {
            self.queued_prompt_preview = Some("Compaction queued".to_string());
        }
        if self.queued_prompt_preview.as_deref() == Some("Compaction queued") {
            self.pending_compact = None;
        }
    }

    /// Consume the canonical queue envelope on both active and parked sessions.
    /// Keep identity and running evidence until after admission projection.
    pub fn apply_queue_event(&mut self, session_id: &str, properties: serde_json::Value) {
        use super::stream_events::{
            classify_session_event, SessionEventUpdate, SessionEventUpdateState,
        };
        let updates = classify_session_event(
            serde_json::json!({"type": "session.queue.updated", "properties": properties}),
            session_id,
            &mut SessionEventUpdateState::default(),
        );
        let active = self.session_id.as_deref() == Some(session_id);
        for update in updates {
            match update {
                SessionEventUpdate::DequeuedPrompt { text, message_id, author, sender } => {
                    if active {
                        self.note_dequeued_prompt_with_sender(text, message_id, author, sender);
                    } else {
                        let runtime = &mut self.cached_session_entry(session_id).runtime;
                        runtime.promote_queue_handoff();
                        runtime.prompt_admission.dequeue(message_id.as_deref());
                    }
                }
                SessionEventUpdate::QueueSnapshot { count: Some(count), preview, running, action, .. } => {
                    if active {
                        self.pending_compact = None;
                        self.queued_prompt_count = count;
                        self.queued_prompt_preview = preview;
                        self.reconcile_queue_handoff(None, running == Some(true), action.as_deref());
                    } else {
                        let runtime = &mut self.cached_session_entry(session_id).runtime;
                        runtime.pending_compact = None;
                        runtime.queued_prompt_count = count;
                        runtime.queued_prompt_preview = preview;
                        runtime.reconcile_queue_handoff(None, running == Some(true), action.as_deref());
                    }
                }
                _ => {}
            }
        }
    }

    /// Update the queued-prompt indicator. Mirrors `QueueUpdate`.
    pub fn apply_queue(
        &mut self,
        count: u32,
        preview: Option<String>,
        started_at: Option<u64>,
    ) {
        let decision = status_policy::queue_status_decision(
            count as usize,
            preview,
            started_at,
            self.is_streaming(),
        );
        self.pending_compact = None;
        self.queued_prompt_count = decision.count;
        self.queued_prompt_preview = decision.preview;
        self.reconcile_queue_handoff(decision.started_at, true, None);
        if decision.should_enter_generating && !self.suppress_streaming_after_abort() {
            self.note_streaming(NeoismAgentStreamingState::Generating, None);
        }
        if let Some(started_at) = decision
            .started_at
            .filter(|_| !self.suppress_streaming_after_abort())
        {
            let started = instant_from_epoch_millis(started_at);
            self.streaming_started_at = Some(started);
            self.streaming_state_changed_at.get_or_insert(started);
        }
    }

    /// Push a tool-card row into the timeline. `tool_use_id` is the
    /// stable id the agent-server uses; we reuse it as the message id
    /// so a follow-up `ToolUseResult` can find and update the same row.
    /// Mirrors `ToolUseRequest`.
    pub fn upsert_tool_card(
        &mut self,
        tool_use_id: String,
        tool: String,
        title: String,
        status: String,
        detail: String,
        output_kind: NeoismAgentOutputKind,
        lang: String,
    ) {
        let mut row = NeoismAgentMessage::tool(
            title,
            String::new(),
            status,
            tool,
            output_kind,
            lang,
            Vec::new(),
        );
        row.id = tool_use_id.clone();
        row.detail = detail;
        self.upsert_part_message(row);
    }

    /// Finalize the matching tool-card row with the daemon's reported
    /// status / output. Mirrors `ToolUseResult`.
    pub fn finalize_tool_card(
        &mut self,
        tool_use_id: &str,
        status: &str,
        output: Option<String>,
        error: Option<String>,
    ) {
        let Some(index) = self.messages.iter().position(|m| m.id == tool_use_id) else {
            // The card didn't exist (e.g. a tool that didn't gate via
            // permission and so never hit `ToolUseRequest`). Synthesize
            // a one-shot row so the user still sees what ran.
            let mut row = NeoismAgentMessage::tool(
                String::new(),
                output.clone().unwrap_or_default(),
                status.to_string(),
                String::new(),
                NeoismAgentOutputKind::Text,
                "",
                Vec::new(),
            );
            row.id = tool_use_id.to_string();
            if let Some(err) = error {
                row.detail = err;
            }
            self.upsert_part_message(row);
            self.mark_timeline_message_dirty_at(self.messages.len().saturating_sub(1));
            return;
        };
        let before = (
            self.messages[index].status.clone(),
            self.messages[index].tool_reveal_body().to_owned(),
        );
        let message = &mut self.messages[index];
        message.status = status.to_string();
        if let Some(out) = output {
            if !out.trim().is_empty() {
                message.text = out;
            }
        }
        if let Some(err) = error {
            message.detail = err;
        }
        self.record_live_tool_mutation(index, Some(before));
        self.mark_timeline_message_and_next_dirty_at(index);
    }

    /// Record a daemon-proposed file edit as a tool-card row carrying
    /// the unified-diff patch. Mirrors `EditProposed`.
    pub fn record_edit_proposed(
        &mut self,
        edit_id: String,
        path: String,
        patch: String,
        tool: Option<String>,
    ) {
        let tool_name = tool.unwrap_or_else(|| "edit".to_string());
        let mut row = NeoismAgentMessage::tool(
            path.clone(),
            patch,
            "pending",
            tool_name,
            NeoismAgentOutputKind::Code,
            "diff",
            Vec::new(),
        );
        row.id = edit_id;
        row.detail = path;
        self.upsert_part_message(row);
    }

    /// Mark a previously-proposed edit as applied. Mirrors
    /// `EditApplied`.
    pub fn record_edit_applied(&mut self, edit_id: &str, _bytes_written: u64) {
        if let Some(index) = self.messages.iter().position(|m| m.id == edit_id) {
            let before = (
                self.messages[index].status.clone(),
                self.messages[index].tool_reveal_body().to_owned(),
            );
            self.messages[index].status = "completed".to_string();
            self.record_live_tool_mutation(index, Some(before));
            self.mark_timeline_message_and_next_dirty_at(index);
        }
    }

    /// Mark a previously-proposed edit as rejected. Mirrors
    /// `EditRejected`.
    pub fn record_edit_rejected(&mut self, edit_id: &str, reason: Option<String>) {
        if let Some(index) = self.messages.iter().position(|m| m.id == edit_id) {
            let before = (
                self.messages[index].status.clone(),
                self.messages[index].tool_reveal_body().to_owned(),
            );
            self.messages[index].status = "error".to_string();
            if let Some(reason) = reason {
                if !reason.trim().is_empty() {
                    self.messages[index].detail = reason;
                }
            }
            self.record_live_tool_mutation(index, Some(before));
            self.mark_timeline_message_and_next_dirty_at(index);
        }
    }

    /// Apply a provider-state snapshot. Mirrors `ProviderState`.
    pub fn apply_provider_state(
        &mut self,
        provider_id: Option<String>,
        model: Option<String>,
        agent: Option<String>,
        thinking: Option<String>,
        context_limit: Option<u64>,
    ) {
        let _ = provider_id; // surface-only today; reserved for richer UI
        if let Some(model) = model {
            self.set_model_local(model);
        }
        if let Some(agent) = agent {
            self.set_agent_local(agent);
        }
        if let Some(thinking) = thinking {
            self.set_thinking_local(thinking);
        }
        // A ProviderState/ConfigDefaults message commonly carries no limit.
        // That means "not included", not "this model has no context window".
        // Clearing here made unrelated agent/thinking updates erase a limit
        // that the provider catalog had already resolved.
        if context_limit.is_some() {
            self.set_model_context_limit(context_limit);
        }
    }

    /// Apply a complete provider snapshot from the persisted session. Unlike
    /// partial mutation acknowledgements, missing connection/thinking values
    /// authoritatively clear stale local selections.
    pub fn apply_authoritative_provider_state(
        &mut self,
        model: Option<String>,
        connection_id: Option<String>,
        agent: Option<String>,
        thinking: Option<String>,
        context_limit: Option<u64>,
    ) {
        if let Some(model) = model {
            self.set_model_local(model);
        }
        self.connection_id = connection_id.filter(|value| !value.is_empty());
        self.remember_current_provider_connection();
        if let Some(agent) = agent {
            self.set_agent_local(agent);
        }
        self.thinking = thinking.filter(|value| !value.is_empty());
        if context_limit.is_some() {
            self.set_model_context_limit(context_limit);
        }
    }

    /// Apply workspace defaults without racing a session-specific provider
    /// snapshot or an explicit choice the user already made.
    pub fn apply_config_defaults_if_unset(
        &mut self,
        model: Option<String>,
        agent: Option<String>,
        thinking: Option<String>,
    ) {
        self.config_chip_hydration.complete();
        if self.session_id.is_some() {
            return;
        }
        if self.model.is_empty() {
            if let Some(model) = model {
                self.set_model_local(model);
            }
        }
        if self.agent.is_none() {
            if let Some(agent) = agent {
                self.set_agent_local(agent);
            }
        }
        if self.thinking.is_none() {
            if let Some(thinking) = thinking {
                self.set_thinking_local(thinking);
            }
        }
    }

    pub fn finish_config_defaults_loading(&mut self) {
        self.config_chip_hydration.complete();
    }

    /// Record a session-idle transition. Mirrors `SessionIdle`.
    pub fn note_session_idle(&mut self) {
        // Clear unconditionally: an interrupted/reconnected stream can retain
        // a non-idle enum even when its local start clock was never restored.
        self.note_streaming(NeoismAgentStreamingState::Idle, None);
        // Keep an abort guard through the old run's idle edge. Local submit
        // or the queued successor's dequeue/start releases it, not late parts.
    }

    pub fn note_dequeued_prompt(
        &mut self,
        text: String,
        message_id: Option<String>,
        author: Option<String>,
    ) {
        self.note_dequeued_prompt_with_sender(text, message_id, author, None);
    }

    fn note_dequeued_prompt_with_sender(
        &mut self,
        text: String,
        message_id: Option<String>,
        author: Option<String>,
        sender: Option<neoism_protocol::agent::SenderProfile>,
    ) {
        // Mirror desktop `insert_dequeued_user_prompt`: a queued prompt
        // dequeues in expanded form; show the compact composer echo.
        let text = self.compact_user_prompt_text(&text).unwrap_or(text);
        let text = text.trim().to_string();
        if text.is_empty() {
            return;
        }
        self.promote_queue_handoff();
        if !self.prompt_admission.dequeue(message_id.as_deref()) {
            self.consume_dequeued_prompt_preview(&text);
        }
        let current_turn_start = self
            .messages
            .iter()
            .rposition(|message| message.kind != NeoismAgentMessageKind::User)
            .map(|index| index + 1)
            .unwrap_or(0);
        let message_id = message_id.unwrap_or_default();
        let existing_index = self
            .messages
            .iter()
            .position(|message| !message_id.is_empty() && message.id == message_id)
            .or_else(|| {
                self.messages[current_turn_start..]
                    .iter()
                    .position(|message| {
                        is_user_prompt(message, &text)
                            && (message_id.is_empty() || message.id.is_empty())
                    })
                    .map(|index| current_turn_start + index)
            });
        if let Some(index) = existing_index {
            if self.messages[index].id.is_empty() {
                self.messages[index].id = message_id;
            }
            if self.messages[index].author.is_none() {
                self.messages[index].author = author;
            }
            if self.messages[index].sender.is_none() && sender.is_some() {
                self.messages[index].sender = sender;
                self.mark_timeline_message_dirty_at(index);
            }
            return;
        }
        let mut message = NeoismAgentMessage::user(text);
        message.id = message_id;
        message.author = author;
        message.sender = sender;
        self.messages.push(message);
        self.mark_timeline_message_dirty_at(self.messages.len().saturating_sub(1));
    }

    fn consume_dequeued_prompt_preview(&mut self, text: &str) {
        if self.queued_prompt_count > 0 {
            self.queued_prompt_count = self.queued_prompt_count.saturating_sub(1);
        }
        let preview_matches = self
            .queued_prompt_preview
            .as_deref()
            .is_some_and(|preview| preview.trim() == text.trim());
        if self.queued_prompt_count == 0 || preview_matches {
            self.queued_prompt_preview = None;
        }
    }

    /// Record a free-form notice. Mirrors `Notice`.
    pub fn push_notice_event(
        &mut self,
        title: String,
        body: String,
        level: NeoismAgentNoticeLevel,
    ) {
        // System row mirrors the desktop pane's `system_message` path
        // for inline notices; the toast/banner pipeline picks the level
        // off `ui_events`.
        self.system_message(title, body.clone());
        self.push_notice(body, level);
    }

    /// Record a subagent status/activity event. Mirrors
    /// `SubagentUpdate`.
    pub fn note_subagent_event(
        &mut self,
        session_id: String,
        status: BranchStatus,
        title: Option<String>,
        agent: Option<String>,
        current_tool: Option<String>,
        started_at: Option<u64>,
    ) {
        if session_id.is_empty() {
            return;
        }
        let applied = self.note_subagent_observed_runtime(
            session_id.clone(),
            status,
            current_tool,
            started_at,
        );
        if !applied {
            // Metadata attached to late activity may refine a row that is
            // still visible, but must never recreate a pruned terminal child.
            if self
                .side_panel
                .subagents()
                .iter()
                .any(|entry| entry.id == session_id)
            {
                self.upsert_live_subagent_entry(&session_id, title, agent);
            }
            self.sync_subagent_waiting_clock();
            return;
        }
        self.upsert_live_subagent_entry(&session_id, title, agent);
        if self.session_id.as_deref() == Some(session_id.as_str())
            && matches!(status, BranchStatus::Completed | BranchStatus::Stopped)
        {
            // The root conversation receives `SessionIdle`; a viewed child
            // instead terminates through its SubagentUpdate lifecycle.
            self.note_streaming(NeoismAgentStreamingState::Idle, None);
            self.abort_requested_at = None;
        }
        if matches!(
            status,
            BranchStatus::Active | BranchStatus::WaitingPermission
        ) {
            self.set_task_message_status(&session_id, "running");
        } else {
            let status_label = match status {
                BranchStatus::Completed => "completed",
                BranchStatus::Stopped => "error",
                _ => "running",
            };
            self.set_task_message_status(&session_id, status_label);
        }
        self.sync_subagent_waiting_clock();
        if matches!(status, BranchStatus::Completed | BranchStatus::Stopped) {
            // The child may be parked while its completion lands on the root
            // family stream. Settle that cached per-session verb on the same
            // authoritative edge so tab switching cannot restore stale work.
            self.cache_note_session_idle(&session_id);
            // A terminal Task/subtask edge is authoritative for this child.
            // Once it removes the final active branch, discard only the
            // aggregate waiting hint/hold; a concurrently running parent verb
            // remains untouched. This also covers protocols that do not emit a
            // separate execution.finished event for foreground Task results.
            if self.active_subagent_count() == 0 {
                self.note_waiting_subagents_hint();
            }
            // The daemon publishes the terminal family snapshot before the
            // final SubagentUpdate. Reconcile again on that last ordered edge
            // so stale root/parked-tab "Crafting" state cannot survive it.
            let root_session_id = self
                .execution_activity
                .as_ref()
                .map(|activity| activity.root_session_id.clone());
            if let Some(root_session_id) = root_session_id {
                let branch_ids = self
                    .side_panel
                    .subagents()
                    .iter()
                    .skip(1)
                    .map(|entry| entry.id.clone())
                    .chain(std::iter::once(session_id))
                    .collect::<BTreeSet<_>>();
                self.reconcile_authoritative_family_transients(
                    &root_session_id,
                    branch_ids.iter().map(String::as_str),
                );
            }
        }
    }

    /// Refine an existing child row without implying any lifecycle state.
    /// Returns false when the child is no longer tracked, ensuring a late
    /// metadata event cannot recreate a completed/pruned subagent.
    pub fn note_subagent_metadata(
        &mut self,
        session_id: &str,
        title: Option<String>,
        agent: Option<String>,
    ) -> bool {
        let Some((existing_title, existing_agent)) = self
            .side_panel
            .subagents()
            .iter()
            .find(|entry| entry.id == session_id)
            .map(|entry| (entry.title.clone(), entry.time_label.clone()))
        else {
            return false;
        };
        self.side_panel.upsert_subagent(
            session_id.to_string(),
            title.unwrap_or(existing_title),
            agent.unwrap_or(existing_agent),
        );
        true
    }

    /// Drive a compaction lifecycle event. Mirrors `Compaction`.
    pub fn note_compaction(
        &mut self,
        phase: CompactionPhase,
        text: Option<String>,
        reason: Option<String>,
    ) {
        self.note_compaction_with_continuation(phase, text, reason, None);
    }

    pub fn note_compaction_with_continuation(
        &mut self,
        phase: CompactionPhase,
        text: Option<String>,
        reason: Option<String>,
        run_continues: Option<bool>,
    ) {
        match phase {
            CompactionPhase::Started => {
                let reason_label = reason.unwrap_or_else(|| "auto".to_string());
                self.start_compaction_message(String::new(), reason_label);
                self.note_streaming(NeoismAgentStreamingState::Compacting, None);
            }
            CompactionPhase::Delta => {
                if let Some(text) = text {
                    self.apply_compaction_delta(&text);
                }
            }
            CompactionPhase::Ended => {
                self.pending_compact = None;
                let summary = text.unwrap_or_default();
                let kind = reason.unwrap_or_else(|| "done".to_string());
                self.finish_compaction_message(&summary, &kind);
                if self.streaming_state == NeoismAgentStreamingState::Compacting {
                    // This semantic boundary is final, not a transient idle gap.
                    self.side_panel.clear_status_display_hold();
                    self.note_streaming(
                        if run_continues == Some(true) {
                            NeoismAgentStreamingState::Generating
                        } else {
                            NeoismAgentStreamingState::Idle
                        },
                        None,
                    );
                }
            }
        }
    }

    /// Replace the timeline with a freshly-fetched history page.
    /// Mirrors `HistoryChunk`, reconciled through the same pipeline the
    /// desktop pane runs on `AgentSessionUpdate::Messages`
    /// (`desktop/src/neoism/agent/pane/ingest.rs`): canonicalize expanded
    /// prompt echoes, keep optimistic user echoes the snapshot hasn't
    /// caught up to, and never let a stale snapshot truncate assistant /
    /// reasoning text that streamed in while the fetch was in flight.
    pub fn apply_history(&mut self, messages: Vec<NeoismAgentMessage>) {
        if messages.is_empty() && !self.messages.is_empty() {
            return;
        }
        let optimistic_trace = (self.timeline_live_trace_anchor.as_deref() == Some(""))
            .then(|| {
                let start = self.timeline_live_trace_start?;
                let prompt = self.messages.get(start.checked_sub(1)?)?;
                (prompt.kind == NeoismAgentMessageKind::User).then(|| {
                    let first_live_id = self
                        .messages
                        .iter()
                        .skip(start)
                        .find(|message| !message.id.is_empty())
                        .map(|message| message.id.clone());
                    (prompt.text.clone(), first_live_id)
                })
            })
            .flatten();
        let messages = self.compact_inbound_user_texts(messages);
        let messages = self.merge_pending_user_prompts(messages);
        let messages = self.preserve_streamed_response_text(messages);
        let messages = self.preserve_background_completion_cards(messages);
        let footer_only = self.messages.len() == messages.len()
            && self.messages.iter().zip(&messages).all(|(old, new)| {
                if old == new {
                    return true;
                }
                let mut same = old.clone();
                same.status.clone_from(&new.status);
                old.kind == NeoismAgentMessageKind::Assistant && same == *new
            });
        if footer_only && self.messages != messages {
            self.timeline_live_growth = false;
        }
        // An echo of already-arrived live text must not consume its pending
        // measurement (the final delta can be followed by idle/history before paint).
        let footer_dirty: Vec<usize> = if footer_only {
            self.messages.iter().zip(&messages).enumerate()
                .filter(|(_, (old, new))| old != new)
                .map(|(index, _)| index).collect()
        } else {
            Vec::new()
        };
        if !self.timeline_history_position_hydrated || (!footer_only && messages != self.messages) {
            self.prepare_timeline_history_position();
        }
        self.text_reveal.scope(self.session_id.as_deref());
        self.tool_motion.scope(self.session_id.as_deref());
        crate::panels::agent_pane::response_footer::record_refresh(
            &mut self.text_reveal,
            &mut self.tool_motion,
            self.messages.iter()
                .filter(|m| m.kind == NeoismAgentMessageKind::Assistant)
                .map(|m| (m.id.as_str(), m.status.as_str())),
            messages.iter()
                .filter(|m| m.kind == NeoismAgentMessageKind::Assistant)
                .map(|m| (m.id.as_str(), m.status.as_str())),
        );
        if footer_only {
            self.footer_growth.record_with_edge(
                messages.iter().zip(&self.messages)
                    .filter(|(new, old)| {
                        old.status.trim().is_empty()
                            && !new.status.trim().is_empty()
                            && !new.text.trim().is_empty()
                    })
                    .map(|(new, _)| new.id.clone()),
                self.timeline_follow_bottom && !self.is_subagent_session(),
                self.timeline_viewport_rect,
            );
        }
        self.messages = messages;
        self.retain_inflight_child_trace();
        self.text_reveal.scope(self.session_id.as_deref());
        self.tool_motion.scope(self.session_id.as_deref());
        self.text_reveal.reconcile_history_with_footers(
            self.messages
                .iter()
                .flat_map(|m| std::iter::once(m).chain(m.composition_children.iter()))
                    .map(|m| (
                        m.id.as_str(), m.tool_reveal_body(),
                        (m.kind == NeoismAgentMessageKind::Assistant).then_some(m.status.as_str()),
                    )),
        );
        if let Some((prompt, first_live_id)) = optimistic_trace {
            let end = first_live_id
                .as_deref()
                .and_then(|id| self.messages.iter().position(|message| message.id == id))
                .unwrap_or(self.messages.len());
            let anchor = self.messages[..end].iter().rposition(|message| {
                message.kind == NeoismAgentMessageKind::User && message.text == prompt
            });
            let anchor = if end < self.messages.len() {
                anchor.or_else(|| {
                    self.messages[..end]
                        .iter()
                        .rposition(|message| message.kind == NeoismAgentMessageKind::User)
                })
            } else {
                anchor
            };
            if let Some(index) = anchor {
                self.timeline_live_trace_anchor = Some(self.messages[index].id.clone());
                self.timeline_live_trace_start = Some(index + 1);
            } else if end < self.messages.len() {
                self.timeline_live_trace_anchor = None;
            }
        }
        if self.background_tasks_started_at.is_some()
            || self.running_background_task_count > 0
        {
            self.refresh_background_task_activity_clock();
        }
        self.rebase_current_turn_trace();
        if footer_only {
            for index in footer_dirty {
                self.mark_timeline_message_dirty_at(index);
            }
        } else {
            self.invalidate_timeline_layout();
        }
        self.clamp_timeline_scroll();
    }

    /// Apply either the initial transcript or a cursor continuation. Older
    /// pages prepend without replacing live messages and release the paging
    /// latch even when the server reports the final page.
    pub fn apply_history_page(
        &mut self,
        messages: Vec<NeoismAgentMessage>,
        next_cursor: Option<String>,
    ) {
        self.apply_history_page_with_kind(messages, next_cursor, None);
    }

    pub fn apply_history_page_with_kind(
        &mut self,
        mut messages: Vec<NeoismAgentMessage>,
        next_cursor: Option<String>,
        history_older: Option<bool>,
    ) {
        if !history_older.unwrap_or(self.timeline_history.loading_older) {
            self.apply_history(messages);
            self.timeline_history.oldest_loaded_cursor = next_cursor.clone();
            self.timeline_history.has_older = next_cursor.is_some();
            // A head refresh may complete while an older request is still
            // queued/in flight. Only that continuation can release its latch.
            if !self.timeline_history.loading_older {
                self.timeline_history.last_requested_session_id = None;
            }
            return;
        }

        self.timeline_history.loading_older = false;
        self.timeline_history.last_requested_session_id = None;
        self.timeline_history.older_page_limit =
            next_older_page_limit(self.timeline_history.older_page_limit, &messages);
        let existing = self
            .messages
            .iter()
            .map(|message| message.id.as_str())
            .collect::<HashSet<_>>();
        messages.retain(|message| {
            message.id.is_empty() || !existing.contains(message.id.as_str())
        });
        self.timeline_history.oldest_loaded_cursor = next_cursor.clone();
        self.timeline_history.has_older = next_cursor.is_some();
        if messages.is_empty() {
            return;
        }
        self.timeline_live_growth = false;
        self.footer_growth.clear();
        let previous_height = self.timeline_content_height_px;
        let prepended = messages.len();
        self.messages.splice(0..0, messages);
        if self.timeline_live_trace_anchor.as_deref() == Some("") {
            if let Some(start) = &mut self.timeline_live_trace_start {
                *start = start.saturating_add(prepended);
            }
        }
        self.rebase_current_turn_trace();
        self.invalidate_timeline_layout();
        self.pending_timeline_prepend_height_px = Some(previous_height);
    }

    // -----------------------------------------------------------------
    // Easter-egg skits (`/piss`, `/cuss`, …) — mirrors the desktop
    // pane's fx trio in `pane/render_state.rs`. The pane only owns the
    // request/timer state; `view::fx` renders the animation and the
    // render loop drives the timer through the `AgentPaneView` fx hooks.
    // -----------------------------------------------------------------

    /// Queue the animation; the follow-up prompt is held until the
    /// skit's key moment passes (`fire_fx_prompt`), so the model reacts
    /// to a done deed rather than a play-by-play.
    pub(crate) fn start_fx_easter_egg(
        &mut self,
        kind: crate::panels::agent_pane::view::fx::AgentFxKind,
    ) {
        use crate::panels::agent_pane::view::fx::AgentFxKind;
        self.fx_requested = Some(kind);
        self.fx_pending_prompt = Some(
            crate::panels::agent_pane::view::fx::followup_prompt(kind)
            .to_string(),
        );
    }

    pub fn take_fx_request(
        &mut self,
    ) -> Option<crate::panels::agent_pane::view::fx::AgentFxKind> {
        self.fx_requested.take()
    }

    pub fn fx_started(
        &self,
    ) -> Option<(crate::panels::agent_pane::view::fx::AgentFxKind, f32)> {
        self.fx_started
    }

    pub fn set_fx_started(
        &mut self,
        at: Option<(crate::panels::agent_pane::view::fx::AgentFxKind, f32)>,
    ) {
        self.fx_started = at;
    }

    /// True while a skit is queued or on screen — keeps the agent pane
    /// registered as an animation owner so frames flow even when no
    /// reply is streaming yet.
    pub(crate) fn fx_active(&self) -> bool {
        self.fx_requested.is_some() || self.fx_started.is_some()
    }

    /// Send the held skit prompt. Mirrors `submit()`'s send path but
    /// bypasses the input box and picker handling — the user may be
    /// mid-draft (or have a picker open) when the skit's timer fires,
    /// and neither must be disturbed. Idempotent — the pending text is
    /// consumed on the first call.
    pub fn fire_fx_prompt(&mut self) {
        let Some(text) = self.fx_pending_prompt.take() else {
            return;
        };
        if self.is_subagent_session() {
            return;
        }
        self.remember_sent_prompt(&text);
        let was_streaming = self.is_streaming();
        self.abort_requested_at = None;
        if !was_streaming {
            self.note_streaming(NeoismAgentStreamingState::Thinking, None);
        }
        if let Err(error) = self.send_prompt_with_echo(&text, &text, !was_streaming) {
            self.system_message("Prompt failed", error);
            if !was_streaming {
                self.note_streaming(NeoismAgentStreamingState::Idle, None);
            }
        }
    }
}

/// Compaction lifecycle phase ingested via [`NeoismAgentPane::note_compaction`].
/// Mirrors `neoism_protocol::agent::CompactionPhase` so the wasm bridge
/// can translate one-for-one without exposing the protocol crate.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompactionPhase {
    Started,
    Delta,
    Ended,
}

/// Inline-able attachments (images / PDFs) up to
/// [`MAX_INLINE_ATTACHMENT_BYTES`] become `data:` URLs so the bytes
/// survive the wire to a remote daemon; everything else — or an
/// unreadable / oversized file — falls back to a `file://` URL a local
/// agent server can read directly. Desktop parity:
/// `desktop/src/neoism/agent/pane.rs::attachment_url_for_path`. On
/// hosts without a filesystem (wasm) the metadata read fails and the
/// `file://` fallback is returned; byte-based attach flows
/// ([`NeoismAgentPane::attach_file_bytes`]) never call this.
fn attachment_url_for_path(path: &std::path::Path, mime: &str) -> String {
    use base64::Engine as _;
    if input_controller::attachment_mime_can_inline(mime) {
        if let Ok(metadata) = std::fs::metadata(path) {
            if metadata.len() <= MAX_INLINE_ATTACHMENT_BYTES {
                if let Ok(bytes) = std::fs::read(path) {
                    let encoded = base64::engine::general_purpose::STANDARD.encode(bytes);
                    return format!("data:{mime};base64,{encoded}");
                }
            }
        }
    }
    input_controller::file_url(path)
}

fn compact_directory_label(path: &str) -> String {
    let mut label = path.trim().replace('\\', "/");
    if label.is_empty() {
        return "-".to_string();
    }
    if let Ok(home) = std::env::var("HOME") {
        let home = home.trim_end_matches('/').replace('\\', "/");
        if label == home {
            label = "~".to_string();
        } else if let Some(rest) = label.strip_prefix(&format!("{home}/")) {
            label = format!("~/{rest}");
        }
    }
    if !label.ends_with('/') {
        label.push('/');
    }
    if label.chars().count() <= 44 {
        return label;
    }
    let trimmed = label.trim_end_matches('/');
    let parts = trimmed
        .split('/')
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>();
    if parts.len() <= 3 {
        return label;
    }
    let tail_start = parts.len().saturating_sub(2);
    let tail = parts[tail_start..].join("/");
    if trimmed.starts_with("~/") {
        format!("~/.../{tail}/")
    } else if trimmed.starts_with('/') {
        format!("/.../{tail}/")
    } else {
        format!("{}/.../{tail}/", parts[0])
    }
}

impl NeoismAgentMessage {
    pub(super) fn with_id(mut self, id: impl Into<String>) -> Self {
        self.id = id.into();
        self
    }
}

fn merge_stream_part_message(
    mut existing: NeoismAgentMessage,
    incoming: NeoismAgentMessage,
) -> NeoismAgentMessage {
    // Ordered SSE part snapshots replace text, including retry resets. Only
    // unordered REST reconciliation may preserve a longer local prefix.
    if matches!(
        incoming.kind,
        NeoismAgentMessageKind::Assistant
            | NeoismAgentMessageKind::Reasoning
            | NeoismAgentMessageKind::Compaction
    ) {
        existing.text.clear();
    }
    merge_part_message(existing, incoming)
}

fn is_todo_call(message: &NeoismAgentMessage) -> bool {
    message.kind == NeoismAgentMessageKind::Tool
        && message.id != "todos-snapshot"
        && matches!(message.tool.to_ascii_lowercase().as_str(), "todowrite" | "todo_write" | "todo")
}

fn merge_part_message(
    existing: NeoismAgentMessage,
    mut incoming: NeoismAgentMessage,
) -> NeoismAgentMessage {
    let preserve_terminal_tool_status = existing.kind == NeoismAgentMessageKind::Tool
        && incoming.kind == NeoismAgentMessageKind::Tool
        && (same_nonempty_id(&existing, &incoming)
            || same_task_message_id(&existing, &incoming))
        && is_terminal_task_status(&existing.status)
        && matches!(incoming.status.as_str(), "pending" | "running");
    let terminal_tool_status = existing.status.clone();
    let terminal_tool_text = preserve_terminal_tool_status.then(|| existing.text.clone());
    let terminal_tool_detail =
        preserve_terminal_tool_status.then(|| existing.detail.clone());
    if incoming.usage.is_none() {
        incoming.usage = existing.usage;
    }
    if incoming.kind == NeoismAgentMessageKind::User
        && existing.kind == NeoismAgentMessageKind::User
    {
        if incoming.sender.is_none() { incoming.sender = existing.sender; }
        if incoming.text.trim().is_empty() {
            incoming.text = existing.text.clone();
        }
        for image in existing.images {
            if !incoming.images.contains(&image) {
                incoming.images.push(image);
            }
        }
    } else if incoming.images.is_empty() {
        incoming.images = existing.images;
    }
    if matches!(
        incoming.kind,
        NeoismAgentMessageKind::Assistant
            | NeoismAgentMessageKind::Reasoning
            | NeoismAgentMessageKind::Compaction
    ) && matches!(
        existing.kind,
        NeoismAgentMessageKind::Assistant
            | NeoismAgentMessageKind::Reasoning
            | NeoismAgentMessageKind::Compaction
    ) {
        if incoming.text.is_empty() || existing.text.starts_with(&incoming.text) {
            incoming.text = existing.text.clone();
        }
    }
    if incoming.kind == NeoismAgentMessageKind::Tool
        && existing.kind == NeoismAgentMessageKind::Tool
    {
        incoming.agent_kind = incoming.agent_kind.or(existing.agent_kind);
        if incoming.text.trim().is_empty() {
            incoming.text = existing.text;
        }
        // Pending detail is verbatim raw input, not output to carry into a new state.
        if incoming.detail.trim().is_empty() && existing.status != "pending" {
            incoming.detail = existing.detail;
        }
        if incoming.todos.is_empty() && incoming.output_kind != NeoismAgentOutputKind::Todos
            && incoming.status != "error"
        {
            incoming.todos = existing.todos;
            if !incoming.todos.is_empty() && existing.output_kind == NeoismAgentOutputKind::Todos {
                incoming.output_kind = NeoismAgentOutputKind::Todos;
            }
        }
        if incoming.output_kind == NeoismAgentOutputKind::Text
            && existing.output_kind != NeoismAgentOutputKind::Text
            && incoming.status != "error"
        {
            incoming.output_kind = existing.output_kind;
        }
        if incoming.lang.is_empty() {
            incoming.lang = existing.lang;
        }
        if incoming.line_offset.is_none() {
            incoming.line_offset = existing.line_offset;
        }
        if preserve_terminal_tool_status {
            incoming.status = terminal_tool_status;
            if let Some(text) = terminal_tool_text.filter(|text| !text.is_empty()) {
                incoming.text = text;
            }
            if let Some(detail) = terminal_tool_detail.filter(|detail| !detail.is_empty())
            {
                incoming.detail = detail;
            }
            if incoming.tool == "task" {
                rewrite_task_status_markers(&mut incoming.text, &incoming.status);
                rewrite_task_status_markers(&mut incoming.detail, &incoming.status);
            }
        }
    }
    incoming
}

fn same_streamed_part_identity(a: &NeoismAgentMessage, b: &NeoismAgentMessage) -> bool {
    same_nonempty_id(a, b) || same_task_message_id(a, b)
}

fn same_task_message_id(a: &NeoismAgentMessage, b: &NeoismAgentMessage) -> bool {
    a.kind == NeoismAgentMessageKind::Tool
        && b.kind == NeoismAgentMessageKind::Tool
        && a.tool == "task"
        && b.tool == "task"
        && task_id_from_task_message(a).is_some_and(|task_id| {
            task_id_from_task_message(b).as_deref() == Some(task_id.as_str())
        })
}

fn is_terminal_task_status(status: &str) -> bool {
    matches!(status, "completed" | "error")
}

fn rewrite_task_status_markers(field: &mut String, status: &str) {
    for marker in [
        "status: running",
        "status: queued",
        "status: working",
        "status: busy",
        "status: completed",
        "status: error",
        "status: stopped",
        "status: failed",
    ] {
        if field.contains(marker) {
            *field = field.replace(marker, &format!("status: {status}"));
            return;
        }
    }
}

#[allow(dead_code)]
fn same_message_identity(a: &NeoismAgentMessage, b: &NeoismAgentMessage) -> bool {
    // User messages are keyed by their text. The locally-pushed copy has an
    // empty id; the server's refresh assigns an id later — without this
    // special case the user prompt loses its prior_index slot and gets
    // sorted past the assistant reply on idle.
    if a.kind == NeoismAgentMessageKind::User && b.kind == NeoismAgentMessageKind::User {
        return a.text.trim() == b.text.trim();
    }
    if !a.id.is_empty() || !b.id.is_empty() {
        return !a.id.is_empty() && a.id == b.id;
    }
    a.kind == b.kind && a.title == b.title && a.text == b.text
}

#[allow(dead_code)]
fn same_nonempty_id(a: &NeoismAgentMessage, b: &NeoismAgentMessage) -> bool {
    !a.id.is_empty() && a.id == b.id
}

#[allow(dead_code)]
fn is_streamed_live_part(message: &NeoismAgentMessage) -> bool {
    matches!(
        message.kind,
        NeoismAgentMessageKind::Assistant
            | NeoismAgentMessageKind::Reasoning
            | NeoismAgentMessageKind::Tool
            | NeoismAgentMessageKind::Subtask
            | NeoismAgentMessageKind::Compaction
    )
}

fn part_delta_message_kind(kind: Option<&str>) -> NeoismAgentMessageKind {
    match kind {
        Some("reasoning" | "thinking") => NeoismAgentMessageKind::Reasoning,
        Some("compaction") => NeoismAgentMessageKind::Compaction,
        _ => NeoismAgentMessageKind::Assistant,
    }
}

#[allow(dead_code)]
fn is_user_prompt(message: &NeoismAgentMessage, prompt: &str) -> bool {
    message.kind == NeoismAgentMessageKind::User && message.text.trim() == prompt.trim()
}

pub fn branch_status_from_runtime(status: &str) -> BranchStatus {
    match status {
        "completed" | "idle" => BranchStatus::Completed,
        "blocked" | "retry" => BranchStatus::WaitingPermission,
        "error" | "failed" | "stopped" => BranchStatus::Stopped,
        _ => BranchStatus::Active,
    }
}

pub fn task_message_status_from_runtime(status: &str) -> Option<&'static str> {
    match status {
        "completed" | "idle" => Some("completed"),
        "error" | "stopped" | "failed" => Some("error"),
        "running" | "active" | "busy" | "blocked" | "retry" => Some("running"),
        _ => None,
    }
}

fn task_message_status_from_branch(status: BranchStatus) -> Option<&'static str> {
    match status {
        BranchStatus::Completed => Some("completed"),
        BranchStatus::Stopped => Some("error"),
        BranchStatus::WaitingPermission => Some("running"),
        BranchStatus::Active => None,
    }
}

fn instant_from_epoch_millis(epoch_millis: u64) -> Instant {
    #[cfg(target_arch = "wasm32")]
    {
        let _ = epoch_millis;
        return Instant::now();
    }

    #[cfg(not(target_arch = "wasm32"))]
    {
        let now_millis = web_time::SystemTime::now()
            .duration_since(web_time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64;
        let elapsed = now_millis.saturating_sub(epoch_millis);
        Instant::now()
            .checked_sub(Duration::from_millis(elapsed))
            .unwrap_or_else(Instant::now)
    }
}

fn unix_millis() -> u64 {
    web_time::SystemTime::now()
        .duration_since(web_time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

#[allow(dead_code)]
fn task_id_from_task_message(message: &NeoismAgentMessage) -> Option<String> {
    message
        .detail
        .lines()
        .chain(message.text.lines())
        .find_map(|line| {
            line.trim()
                .strip_prefix("task_id:")
                .and_then(|rest| rest.split_whitespace().next())
                .map(str::to_string)
        })
}

fn background_job_id_from_message(message: &NeoismAgentMessage) -> Option<String> {
    message
        .detail
        .lines()
        .chain(message.text.lines())
        .find_map(|line| {
            line.trim()
                .strip_prefix("job_id:")
                .or_else(|| line.trim().strip_prefix("jobId:"))
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .and_then(|value| value.split_whitespace().next())
                .map(ToOwned::to_owned)
        })
}

fn background_job_status_from_message(message: &NeoismAgentMessage) -> Option<&str> {
    message
        .detail
        .lines()
        .chain(message.text.lines())
        .find_map(|line| {
            line.trim()
                .strip_prefix("status:")
                .map(str::trim)
                .and_then(|value| value.split_whitespace().next())
        })
}

fn background_task_message_is_running(message: &NeoismAgentMessage) -> bool {
    message.kind == NeoismAgentMessageKind::Tool
        && message.tool == "background_task"
        && background_job_status_from_message(message) == Some("running")
}

fn background_completion_job_id_from_message(
    message: &NeoismAgentMessage,
) -> Option<String> {
    let text = format!("{}\n{}", message.detail, message.text).to_ascii_lowercase();
    if !text.contains("background shell task has finished")
        && !text.contains("background shell task finished")
        && !text.contains("background task has finished")
        && message.tool != "background_task_result"
    {
        return None;
    }
    match background_job_status_from_message(message) {
        Some("completed" | "cancelled" | "error" | "timed_out") => {}
        Some(_) => return None,
        None if message.status == "completed" => {}
        None => return None,
    }
    background_job_id_from_message(message)
}

fn background_task_empty_snapshot(message: &NeoismAgentMessage) -> bool {
    if message.kind != NeoismAgentMessageKind::Tool
        || message.tool != "background_task_result"
    {
        return false;
    }
    let text = format!("{}\n{}", message.detail, message.text).to_ascii_lowercase();
    text.contains("no background tasks exist")
        || text.contains("no background tasks are running")
}

fn running_background_task_count(messages: &[NeoismAgentMessage]) -> usize {
    use std::collections::BTreeSet;

    let messages = messages
        .iter()
        .rposition(background_task_empty_snapshot)
        .map_or(messages, |index| &messages[index + 1..]);
    let completed = messages
        .iter()
        .filter_map(background_completion_job_id_from_message)
        .collect::<BTreeSet<_>>();

    messages
        .iter()
        .filter(|message| background_task_message_is_running(message))
        .filter_map(background_job_id_from_message)
        .filter(|job_id| !completed.contains(job_id))
        .collect::<BTreeSet<_>>()
        .len()
}

fn active_background_task_summaries(messages: &[NeoismAgentMessage]) -> Vec<String> {
    use std::collections::BTreeSet;

    let messages = messages
        .iter()
        .rposition(background_task_empty_snapshot)
        .map_or(messages, |index| &messages[index + 1..]);
    let completed = messages
        .iter()
        .filter_map(background_completion_job_id_from_message)
        .collect::<BTreeSet<_>>();

    messages
        .iter()
        .filter(|message| background_task_message_is_running(message))
        .filter_map(|message| {
            let job_id = background_job_id_from_message(message)?;
            if completed.contains(&job_id) {
                return None;
            }
            let command = background_task_command_from_message(message)
                .unwrap_or_else(|| message.title.as_str().to_string());
            Some(format!("{} · running · {}", job_id, command))
        })
        .collect()
}

fn background_task_command_from_message(message: &NeoismAgentMessage) -> Option<String> {
    let text = if message.detail.trim().is_empty() {
        message.text.as_str()
    } else {
        message.detail.as_str()
    };
    if let Ok(value) = serde_json::from_str::<Value>(text) {
        if let Some(command) = value
            .get("command")
            .or_else(|| value.get("description"))
            .and_then(Value::as_str)
        {
            let command = command.trim();
            if !command.is_empty() {
                return Some(command.to_string());
            }
        }
    }
    text.lines().find_map(|line| {
        line.trim()
            .strip_prefix("command:")
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(ToString::to_string)
    })
}

fn hash_value<T: Hash>(value: &T) -> u64 {
    let mut hasher = DefaultHasher::new();
    value.hash(&mut hasher);
    hasher.finish()
}

fn hash_agent_message_text_for_measure(text: &str) -> u64 {
    const FULL_HASH_LIMIT: usize = 24 * 1024;
    if text.len() <= FULL_HASH_LIMIT || text.contains("neoism-html") {
        // Fence completion and middle-of-source edits can change projected
        // artifact layout even when the sampled prefix/suffix are identical.
        return hash_value(&text);
    }
    let bytes = text.as_bytes();
    let mut hasher = DefaultHasher::new();
    bytes.len().hash(&mut hasher);
    bytes[..bytes.len().min(4096)].hash(&mut hasher);
    bytes[bytes.len().saturating_sub(8192)..].hash(&mut hasher);
    hasher.finish()
}

fn f32_measure_bucket(value: f32) -> i32 {
    (value.max(0.0) * 4.0).round() as i32
}

fn ease_out_cubic(t: f32) -> f32 {
    let inv = 1.0 - t.clamp(0.0, 1.0);
    1.0 - inv * inv * inv
}

#[cfg(test)]
mod queue_tests;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod conversation_header_tests;
#[cfg(test)]
#[path = "state/footer_tests.rs"]
mod footer_tests;
#[cfg(test)]
#[path = "state/composition_tests.rs"]
mod composition_tests;

fn slash_options() -> Vec<NeoismAgentPickerOption> {
    crate::panels::agent_pane::command_controller::slash_options()
}

pub mod perf {
    use web_time::Instant;
    pub fn enabled() -> bool {
        false
    }
    pub fn now() -> Option<Instant> {
        None
    }
    pub fn elapsed_us(started: Option<Instant>) -> Option<u128> {
        started.map(|s| Instant::now().saturating_duration_since(s).as_micros())
    }
}
