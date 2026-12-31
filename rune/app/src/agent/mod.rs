//! The Neoism agent: conversation state fed by the daemon's `Agent` family, and its surfaces
//! (sidebar, transcript, composer). References: `rune/reference/04..13*.png`.

pub mod mcp;

pub(crate) mod activity;
pub(crate) use activity::flames as activity_flames;
mod anchor;
pub mod attach;
pub(crate) mod gallery;
pub mod pdf;
mod composer;
mod composer_tokens;
pub(crate) mod prompts;
mod question_policy;
pub(crate) mod family;
mod header;
mod history;
mod outcome;
mod skeleton;
mod projects;
mod project_add;
pub(crate) mod prose;
mod resync;
pub(crate) mod delivery;
mod catalog;
mod cabinet;
pub(crate) use cabinet::CabinetRole;
pub(crate) mod neo;
pub(crate) mod sidebar;
pub(crate) use sidebar::loader;
pub(crate) mod table;
pub(crate) mod task_state;
mod ticks;
mod typography;
pub mod slash;
mod user;
pub(crate) mod sender;
pub mod timeline;
mod turn;
mod focus;
pub mod tools;

pub use activity::Activity;
pub use composer::overlay;
pub(crate) use composer::mobile_menu;
pub use family::Families;
pub use header::Step as HeaderStep;
pub use projects::{ProjectMenu, view as project_menu};
pub use catalog::Catalog;
pub use project_add::{ProjectAdd, ProjectJob, view as project_add};

/// Conversations asked for at a time in one project's list.
const THREAD_PAGE: u32 = 30;

/// Where one project's conversation list has got to (`ListThreads` pages).
#[derive(Default)]
pub struct ThreadPaging {
    scope: std::cell::RefCell<Option<String>>,
    /// The scope changed: the next head replaces the list outright.
    fresh: std::cell::Cell<bool>,
    next: Option<String>,
    extended: bool,
    loading: bool,
}
pub use sidebar::{ConvHeader, ConvRow, catalog_scope};

use crate::app::App;
use crate::daemon::Family;
use crate::tabs::TabKind;
use neoism_protocol::agent::{
    AgentClientMessage, AgentServerMessage, ContentKind, HistoryMessage, HistoryMessageKind, PromptDelivery,
    Role, StreamingState, ThreadSummary, TodoItem,
};
use serde_json::{Value, json};

/// Older pages are sized by bytes, as in the GPUiX fix (`rune/README.md`, data rules).
const OLDER_PAGE_TARGET_BYTES: usize = 160 * 1024;
const HEAD_PAGE: u32 = 80;

/// How often a streaming reply's new text re-runs the views.
///
/// A provider sends text as fast as it writes it, a delta every few milliseconds from a fast
/// model, and each one applied its own commit: a commit a frame for as long as the reply ran.
/// The text is applied as it arrives; the views show it at most `StreamPace::RATE` times a
/// second (and at once with anything else that re-runs them).
#[derive(Default)]
pub struct StreamPace {
    /// Text arrived that no view run has shown yet.
    pub pending: bool,
    shown: Option<std::time::Instant>,
    // Only live deltas opt in. Opacity, never a clipped source string, paces the words.
    live_append: Option<(String, String, u64)>,
    portrait_pending: bool,
    #[cfg(any(target_os = "ios", test))]
    activation: usize,
    #[cfg(any(target_os = "ios", test))]
    last_activation_sync: Option<std::time::SystemTime>,
}

impl StreamPace {
    fn forget_append(&mut self, session: &str) {
        if self.live_append.take_if(|(id, _, _)| id == session).is_some() {
            self.portrait_pending = false;
        }
    }

    /// Thirty view runs a second: a new batch of words every 33 ms.
    const INTERVAL: std::time::Duration = std::time::Duration::from_millis(33);

    /// Whether pending text is due a view run now, else how long until it is.
    pub fn due(&self, now: std::time::Instant) -> (bool, Option<std::time::Duration>) {
        if !self.pending { return (false, None); }
        let interval = if self.portrait_pending { std::time::Duration::from_millis(16) } else { Self::INTERVAL };
        match self.shown.map(|shown| now.saturating_duration_since(shown)) {
            Some(since) if since < interval => (false, Some(interval - since)),
            _ => (true, None),
        }
    }

    /// Pixel-only animation is stepped by Rune on subsequent display frames.
    pub fn ran(&mut self, now: std::time::Instant) {
        self.portrait_pending = false;
        if std::mem::take(&mut self.pending) { self.shown = Some(now); }
    }
}

#[derive(Default)]
pub struct Session {
    /// Streaming parts share their assistant message's identity even when delivered out of order.
    pub part_parents: std::collections::HashMap<String, String>,
    /// Text growth cannot reorder siblings. Recheck after structure, length or parent changes.
    pub(crate) part_order_cache: Option<(u64, usize, String)>,
    /// Each message's revision: bumped whenever anything about it changes. Transcript rows
    /// are cached by it (`rune::memo`).
    pub message_versions: std::collections::HashMap<String, u64>,
    /// Bumped whenever the transcript's row list may have changed (a message arrived or
    /// changed; not a reply's text growing). With the message count it keys `rows`.
    pub structure: u64,
    /// The transcript's row list as last computed (`Session::row_items`).
    pub rows: std::cell::RefCell<Option<(timeline::RowsKey, std::rc::Rc<Vec<timeline::RowItem>>)>>,
    /// User-question row indices, rebuilt with `rows`, not on scroll callbacks.
    pub question_rows: std::cell::RefCell<std::rc::Rc<Vec<usize>>>,
    pub scroll: std::rc::Rc<std::cell::Cell<(f32, f32)>>,
    pub following_bottom: std::rc::Rc<std::cell::Cell<bool>>,
    /// The wheel or trackpad glide's target and when it was set (`follow::wheel_base`).
    pub wheel_target: Option<(f32, std::time::Instant)>,
    /// Where the transcript was scrolled when it last showed, unless it was at its end. A
    /// conversation that is not showing (a sub-agent is, or another tab) has no scroll view;
    /// the one rebuilt for it starts at the end and is put back here.
    pub kept_scroll: Option<f32>,
    /// Desktop Neo: virtual rows actually visible, excluding the offscreen measurement buffer.
    visible_rows: std::ops::Range<usize>,
    return_row: Option<(String, f32)>,
    /// The conversation was on screen at the last frame.
    pub shown: bool,
    /// Frames left of putting `kept_scroll` back.
    pub restoring: u8,
    /// When the reader last moved up the transcript: older history loads ahead of someone
    /// heading toward it, never on its own (`anchor.rs`).
    pub scrolled_up_at: Option<std::time::Instant>,
    pub touch_scrolled_up: std::rc::Rc<std::cell::Cell<bool>>,
    /// Where each mounted row was last drawn (top below the viewport's top, height), the row
    /// a moving view is held by, and its last placement (`anchor.rs`).
    pub row_tops: std::collections::HashMap<String, (f32, f32)>,
    pub anchor: Option<anchor::Anchor>,
    pub placed: Option<anchor::Placed>,
    /// Turns opened to their full trace in the focused view, by their first message (`focus.rs`).
    pub open_turns: std::collections::HashSet<String>,
    work_completion: std::cell::OnceCell<rune::Live<[f32; 2]>>,
    /// The turn the last sent message opened at the top of the view (`turn.rs`).
    pub turn: Option<turn::Turn>,
    /// Questions whose rows are in view: only their `question_tops` are current.
    pub visible_questions: std::collections::HashSet<String>,
    /// Each question's row offset in the transcript, from its last layout (the question rail).
    pub question_tops: std::collections::HashMap<String, f32>,
    /// The question rail's lit tick, and the transcript viewport's height.
    pub rail_active: Option<usize>,
    /// Mounted tick colors and their inactive colors; selection changes publish only two fills.
    pub rail_colors: std::cell::RefCell<Vec<(rune::Live<rune::Color>, rune::Color)>>,
    /// The transcript is scrolled away from its end: the jump-to-latest button shows.
    pub away: bool,
    pub viewport_h: f32,
    pub width: f32,
    pub messages: Vec<HistoryMessage>,
    /// A live snapshot is authoritative, including an explicitly empty checklist.
    /// Until one arrives, reopened sessions project their most recent persisted checklist.
    pub todos: Option<Vec<TodoItem>>,
    pub goal: Option<slash::Goal>,
    pub goal_notice: Option<slash::GoalNotice>,
    history_edits: history::Edits,
    /// Lazy, bounded to loaded rows. Length catches append-only callers (echoes/notices);
    /// same-length replacements and reorders must call `invalidate_message_positions`.
    message_positions: Option<(usize, std::collections::HashMap<String, usize>)>,
    /// Unconfirmed echoes, retained for queued admission and server-echo reconciliation.
    pub pending_prompts: std::collections::HashMap<String, HistoryMessage>,
    personal_drafts: std::collections::HashMap<String, (u64, Vec<attach::Attached>)>,
    /// An idle send's bubble must reach the viewport before its activity line is revealed.
    pub activity_reveal: Option<(String, Option<std::time::Instant>)>,
    // Visual bridge only; never mark the agent busy from an optimistic send.
    crafting_wait: Option<(String, std::time::Instant)>,
    // A dispatched Neo prompt can precede the host's running event. Never set
    // streaming from a local echo: that would change queue and cancel semantics.
    neo_waiting: Option<(String, std::time::Instant)>,
    neo_stopped: bool,
    neo_settled_prompt: Option<String>,
    neo_started_at: Option<u64>,
    // Resume status and history race. An execution belongs to the family;
    // only its matching root prompt can recover a paired foreground turn.
    neo_join_prompt: Option<String>,
    neo_work_after: Option<(String, usize)>,
    neo_final_layout: std::cell::Cell<bool>,
    pub older_cursor: Option<String>,
    pub loaded: bool,
    first_history: skeleton::FirstHistory,
    /// What is loaded may be behind the conversation (the window was away from it): its
    /// newest page is on its way, or is fetched when it is next wanted (`resync.rs`).
    pub resync: bool,
    /// Rows appended after a head request can be newer than the entire page.
    refresh_from: Option<usize>,
    pub loading_older: bool,
    pub older_limit: u32,
    pub streaming: bool,
    /// A live provider phase, independent of whether there is a visible reasoning part.
    pub thinking_phase: bool,
    /// Cached work may have completed while this paired socket was down.
    pub(super) awaiting_turn_status: bool,
    /// When the running turn began: the server's time when it reports one (`QueueUpdate`),
    /// else when this client saw it start. It belongs to the conversation, not to the status
    /// line, so the timer counts the whole turn whether or not it is on screen.
    pub turn_started: Option<std::time::Instant>,
    pub queued_prompts: u32,
    pub status: Option<String>,
    retry_warning: Option<std::rc::Rc<str>>,
    pub compacting: bool,
    compaction_started: Option<std::time::Instant>,
    pub selection: Option<slash::Selection>,
    /// A local Neo effort choice includes the empty Off/None slider stop.
    pub neo_effort_chosen: bool,
    pub personal_model_chosen: bool,
    /// First message of a turn that streamed while open here; its tool and thinking rows stay
    /// visible. Reloaded history shows finished turns as prompt, answer and footer only.
    pub live_from: Option<usize>,
    /// The message `live_from` stood on (the turn's prompt). Rows are added above it when older
    /// history loads and may move when the history's order is applied: the index is found
    /// again from this, so finished turns never slide into the live window
    /// (`timeline_live_trace_anchor`).
    pub live_anchor: Option<String>,
    /// The session's context window from `ProviderState`, when the daemon knows it.
    pub context_limit: Option<u64>,
}

impl Session {
    // Peer prompts are normalized to system messages before reaching the timeline.
    fn neo_turn_prompt(&self) -> Option<&String> {
        self.messages.iter().rev().find(|m| m.kind == HistoryMessageKind::User
            || (m.kind == HistoryMessageKind::System && m.id.starts_with("msg_peer_"))).map(|m| &m.id)
    }

    fn neo_turn_settled(&self) -> bool {
        !self.streaming && self.neo_waiting.is_none() && self.neo_settled_prompt.is_some()
            && self.neo_turn_prompt() == self.neo_settled_prompt.as_ref()
    }

    fn set_compacting(&mut self, active: bool) {
        if self.compacting != active {
            self.compacting = active;
            self.compaction_started = active.then(std::time::Instant::now);
        }
    }

    fn neo_dispatched(&mut self, message_id: &str, now: std::time::Instant) {
        if !self.streaming && !self.neo_stopped && self.queued_prompts == 0
            && self.messages.iter().rev().find(|m| m.kind == HistoryMessageKind::User).is_some_and(|m| m.id == message_id) {
            self.neo_waiting = Some((message_id.to_owned(), now));
        }
    }

    fn inherits_neo_effort(&self) -> bool {
        !self.neo_effort_chosen && self.selection.as_ref().is_none_or(|s| s.thinking.is_empty())
    }

    /// GPUiX `session-todos.ts` semantics: do not revive work after a clear.
    pub fn session_todos(&self) -> &[TodoItem] {
        if let Some(todos) = &self.todos { return todos; }
        for message in self.messages.iter().rev() {
            if !message.todos.is_empty() || message.id == "todos-snapshot"
                || ["todowrite", "todo_write", "todo"].iter().any(|name| message.tool.eq_ignore_ascii_case(name))
            {
                return &message.todos;
            }
        }
        &[]
    }

    fn invalidate_message_positions(&mut self) {
        self.message_positions = None;
        self.part_order_cache = None;
    }

    fn message_position(&mut self, id: &str) -> Option<usize> {
        let valid = self.message_positions.as_ref().is_some_and(|(len, positions)|
            *len == self.messages.len() && positions.get(id).is_none_or(|&at|
                self.messages.get(at).is_some_and(|m| m.id == id)));
        if !valid {
            let mut positions = std::collections::HashMap::with_capacity(self.messages.len());
            for (at, message) in self.messages.iter().enumerate() {
                // Match the old first-row lookup even if a page contains duplicate IDs.
                positions.entry(message.id.clone()).or_insert(at);
            }
            self.message_positions = Some((self.messages.len(), positions));
        }
        self.message_positions.as_ref().unwrap().1.get(id).copied()
    }

    fn upsert_message(&mut self, mut message: HistoryMessage) {
        if let Some(at) = self.message_position(&message.id) {
            let existing = &self.messages[at];
            // A workflow notice's bare message event must not blank its text, whichever lands first.
            if existing.tool == WORKFLOW_NOTICE && message.tool == WORKFLOW_NOTICE && message.text.is_empty() { return; }
            // User text and image parts share their parent ID but arrive independently.
            // An image-only update must not erase the caption (or earlier photos).
            if (existing.kind == HistoryMessageKind::User && message.kind == HistoryMessageKind::User)
                || (neo_message(existing) && neo_message(&message)) {
                if message.text.trim().is_empty() { message.text = existing.text.clone(); }
                if message.author.is_none() { message.author = existing.author.clone(); }
                let mut attachments = existing.attachments.clone();
                for attachment in std::mem::take(&mut message.attachments) {
                    if !attachments.iter().any(|a| a.url == attachment.url && a.mime == attachment.mime && a.filename == attachment.filename) {
                        attachments.push(attachment);
                    }
                }
                message.attachments = attachments;
            }
            self.messages[at] = message;
        } else {
            insert_new(&mut self.messages, message);
            self.invalidate_message_positions();
        }
    }

    // The user echo (including a refreshed head) can beat dequeue. Retire its
    // connector in the insertion layout, not a second layout one line later.
    fn consume_echo(&mut self, message: &HistoryMessage, immediate: bool) -> bool {
        if message.kind == HistoryMessageKind::User { self.personal_drafts.remove(&message.id); }
        if message.kind != HistoryMessageKind::User || self.pending_prompts.remove(&message.id).is_none()
            || self.message_position(&message.id).is_some() { return false; }
        if immediate && !self.streaming { self.crafting_wait = Some((message.id.clone(), std::time::Instant::now())); }
        if self.queued_prompts > 0 {
            self.queued_prompts -= 1;
            self.structure += 1;
        }
        true
    }

    fn hide_pending_prompts(&mut self, queued: impl Fn(&str) -> bool) {
        if self.pending_prompts.is_empty() { return; }
        let hide = |id: &str| queued(id) && self.pending_prompts.contains_key(id);
        self.neo_waiting.take_if(|(id, _)| hide(id));
        self.crafting_wait.take_if(|(id, _)| hide(id));
        self.activity_reveal.take_if(|(id, _)| hide(id));
        let before = self.messages.len();
        self.messages.retain(|m| !hide(&m.id));
        if self.messages.len() != before {
            self.invalidate_message_positions();
            self.structure += 1;
            self.rebase_live();
        }
    }

    fn order_stream_parts(&mut self, part: &str, parent: Option<String>) {
        if let Some(parent) = parent && self.part_parents.get(part) != Some(&parent) {
            self.part_parents.insert(part.to_owned(), parent);
            self.part_order_cache = None;
        }
        let Some(parent) = self.part_parents.get(part) else { return };
        if self.part_order_cache.as_ref().is_some_and(|(revision, len, checked)|
            *revision == self.structure && *len == self.messages.len() && checked == parent) { return; }
        let parent = parent.clone();
        let slots: Vec<usize> = self.messages.iter().enumerate().filter(|(_, m)|
            self.part_parents.get(&m.id) == Some(&parent)
                && matches!(m.kind, HistoryMessageKind::Reasoning | HistoryMessageKind::Assistant))
            .map(|(i, _)| i).collect();
        if slots.windows(2).all(|pair| self.messages[pair[0]].kind == HistoryMessageKind::Reasoning
            || self.messages[pair[1]].kind != HistoryMessageKind::Reasoning) {
            self.part_order_cache = Some((self.structure, self.messages.len(), parent));
            return;
        }
        let mut rows: Vec<_> = slots.iter().map(|&i| self.messages[i].clone()).collect();
        rows.sort_by_key(|m| m.kind != HistoryMessageKind::Reasoning);
        let mut changed = false;
        for (i, row) in slots.into_iter().zip(rows) {
            changed |= self.messages[i].id != row.id;
            self.messages[i] = row;
        }
        if changed { self.invalidate_message_positions(); self.structure += 1; self.rebase_live(); }
        self.part_order_cache = Some((self.structure, self.messages.len(), parent));
    }

    /// Find the live turn again after rows were added or moved. With no anchor yet (the turn
    /// began before its prompt arrived), the first prompt at or after the old index becomes it.
    fn rebase_live(&mut self) {
        if self.live_anchor.as_deref().is_some_and(|id| id.starts_with("msg_peer_")) {
            self.live_anchor = None;
            self.live_from = self.live_from.map(|_| self.messages.iter().rposition(|m| m.kind == HistoryMessageKind::User).unwrap_or(0));
        }
        let Some(from) = self.live_from else { return };
        let found = match self.live_anchor.clone() {
            Some(id) => self.message_position(&id),
            None => self.messages.iter().enumerate().skip(from).find(|(_, m)| m.kind == HistoryMessageKind::User).map(|(i, _)| i),
        };
        if let Some(index) = found {
            if self.live_anchor.is_none() { self.live_anchor = Some(self.messages[index].id.clone()); }
            if index != from { self.live_from = Some(index); self.structure += 1; }
        }
    }

    /// Replace the transcript with the conversation's newest page (`resync.rs`): it shows
    /// its end, and older history loads from `older_cursor` as on a first load. Prompts typed
    /// here that the page does not know yet (still on their way) stay last.
    fn restart_at(&mut self, mut page: Vec<HistoryMessage>, older_cursor: Option<String>) {
        let known: std::collections::HashSet<&str> = page.iter().map(|m| m.id.as_str()).collect();
        let unsent = self.messages.iter().rev().take_while(|m| m.id.starts_with("msg_rune_")).filter(|m| !known.contains(m.id.as_str())).count();
        let at = (self.messages.len() - unsent).min(self.refresh_from.unwrap_or(usize::MAX));
        let tail = self.messages.split_off(at);
        if !tail.is_empty() {
            let mut live = tail;
            if overlaps(&live, &page) {
                merge_head(&mut live, page);
                page = live;
            } else {
                page.append(&mut live);
            }
        }
        self.messages = page;
        self.invalidate_message_positions();
        let loaded: std::collections::HashSet<&str> = self.messages.iter().map(|m| m.id.as_str()).collect();
        self.part_parents.retain(|id, _| loaded.contains(id.as_str()));
        self.older_cursor = older_cursor;
        self.older_limit = 24;
        self.loading_older = false;
        self.structure += 1;
        // A turn at work keeps showing its trace, from its prompt.
        self.live_anchor = None;
        self.live_from = self.live_from.map(|_| self.messages.iter().rposition(|m| m.kind == HistoryMessageKind::User).unwrap_or(0));
        self.rebase_live();
        // Nothing measured against the old rows holds; the view goes to the end.
        self.row_tops.clear();
        self.question_tops.clear();
        self.visible_questions.clear();
        self.anchor = None;
        self.placed = None;
        self.wheel_target = None;
        self.kept_scroll = None;
        self.restoring = 3;
    }

    /// Whether the transcript is only now coming on screen: not shown a frame ago, or still
    /// being put where it was left (`App::conversations_keep_scroll`).
    pub(crate) fn arriving(&self) -> bool { !self.shown || self.restoring > 0 }

    fn note_snapshot(&mut self, session_id: &str, message: &HistoryMessage, pace: &mut StreamPace) {
        // A final snapshot often adds metadata but leaves the displayed bytes alone.
        let track = pace.live_append.as_mut().filter(|(id, part, version)| id == session_id && part == &message.id
            && self.message_versions.get(part) == Some(version));
        let same = track.is_some() && self.message_position(&message.id).is_some_and(|at|
            self.messages[at].text == message.text && message.kind == HistoryMessageKind::Assistant);
        if !self.streaming && track.is_some() && !same && message.kind == HistoryMessageKind::Assistant {
            self.neo_final_layout.set(true);
        }
        self.note_message(message);
        if same && let Some((_, _, version)) = track { *version = self.message_versions[&message.id]; }
    }

    fn note_message(&mut self, message: &HistoryMessage) {
        // Any difference counts: a tool row draws its title, detail, todos and children too.
        let at = self.message_position(&message.id);
        let changed = at.is_none_or(|at| self.messages[at] != *message);
        if changed {
            // Content-only snapshots cannot change sibling ordering. Carry the parent's
            // checked revision forward rather than rescanning the transcript per snapshot.
            let same_kind = at.is_some_and(|at| self.messages[at].kind == message.kind);
            if same_kind {
                if let Some((revision, len, _)) = &mut self.part_order_cache
                    && *revision == self.structure && *len == self.messages.len() {
                    *revision += 1;
                }
            } else { self.part_order_cache = None; }
            *self.message_versions.entry(message.id.clone()).or_default() += 1;
            self.structure += 1;
        }
    }
}

/// A task card that says its sub-agent is at work, when it is not, says how it ended. The
/// server never settles the card of a background sub-agent: it reads `running` in every
/// update and history page from then on. A child nothing has said anything about yet is left
/// alone while its conversation's turn is live (the card arrives before the child is named).
fn settle_task_card(families: &family::Families, message: &mut HistoryMessage, live_turn: bool) -> bool {
    if message.tool != "task" { return false; }
    let launching = matches!(message.status.as_str(), "" | "pending" | "running" | "streaming");
    // An external background launch can complete its tool call before the child finishes.
    let acknowledged = message.status == "completed" && message.detail.lines().chain(message.text.lines())
        .any(|line| line.trim() == "status: running");
    if !launching && !acknowledged { return false; }
    let Some(child) = family::task_id(&message.detail, &message.text) else { return false };
    let status = match families.stopped(&child) {
        Some(true) => "error",
        Some(false) => "completed",
        None if acknowledged && families.working_now(&child) => "running",
        None if launching && !live_turn && !families.working_now(&child) => "completed",
        None => return false,
    };
    if message.status == status { return false; }
    message.status = status.into();
    true
}

pub(crate) struct QueuedPrompt {
    message: AgentClientMessage,
    workspace: Option<(crate::daemon::Target, String, String, bool)>,
}

impl App {
    fn send_agent(&self, message: AgentClientMessage) {
        if let AgentClientMessage::GetHistory { session_id, cursor: None, .. } = &message
            && self.daemon.is_some()
            && let Some(session) = self.sessions.get(session_id)
            && !session.loaded {
            session.first_history.request();
        }
        #[cfg(test)]
        self.agent_sent.borrow_mut().push(serde_json::to_string(&message).unwrap_or_default());
        if !self.route_personal(&message) && let Some(daemon) = &self.daemon { daemon.agent(&message); }
    }

    /// The conversation catalog for this root: one project's chats, or every project's at
    /// the `~` / `/` dashboard (`workspace_catalog_scope`).
    pub fn refresh_threads(&self) {
        let directory = self.conversation_directory();
        // Every project at once goes through the catalog, five chats a project.
        if directory.is_none() { return self.refresh_catalog(); }
        // Another project's list starts over; the same one refreshes its head in place.
        if *self.thread_paging.scope.borrow() != directory {
            *self.thread_paging.scope.borrow_mut() = directory.clone();
            self.thread_paging.fresh.set(true);
        }
        self.send_agent(AgentClientMessage::ListThreads { directory, limit: Some(THREAD_PAGE), cursor: None });
    }

    /// The list scrolled near its end loads what comes next by itself: a project's older
    /// conversations, or the next projects on the all-projects view.
    pub fn conversation_autoload(&mut self) {
        // The conversation on screen is read, however its tab was reached.
        if !self.finished.is_empty() && let TabKind::Agent { session: Some(session) } = &self.active_tab().kind
            && self.finished.contains(session) && !self.sidebar_neo(session) {
            let session = session.clone();
            self.finished.remove(&session);
        }
        if self.sidebar != Some(crate::app::Sidebar::Conversations) || !self.conv_query.text.trim().is_empty() { return; }
        let (offset, max, viewport) = self.conv_follow.scroll.get();
        if viewport <= 0.0 || max - offset > viewport { return; }
        if self.conversations_dashboard() {
            if self.catalog.more_projects() > 0 { self.load_more_projects(); }
        } else if !self.thread_paging.loading && let Some(cursor) = self.thread_paging.next.clone() {
            self.thread_paging.loading = true;
            let directory = self.conversation_directory();
            self.send_agent(AgentClientMessage::ListThreads { directory, limit: Some(THREAD_PAGE), cursor: Some(cursor) });
        }
    }

    /// Record a conversation's activity. One that goes from working to idle while it is not
    /// the conversation on screen is finished and unread until it is opened; working again
    /// clears that. Only changes seen from here on count: nothing is marked from history.
    pub(crate) fn note_activity(&mut self, session_id: &str, activity: &str, neo_completed: bool) {
        // Catalog idle can trail a versioned job list. Only a newer list can end
        // those jobs: a repeat snapshot at the same revision is ignored.
        if activity == "idle" && !(self.background_job_versions.contains_key(session_id)
            && self.background_jobs.get(session_id).is_some_and(|count| *count > 0)) {
            // Clear legacy counts and let a later catalog start follow an empty list.
            self.background_jobs.remove(session_id);
            self.background_started.remove(session_id);
        }
        let own = self.sidebar_neo(session_id);
        let auto_read = activity == "idle" && neo_completed && !own;
        if auto_read { self.neo_completed.insert(session_id.to_owned()); }
        else { self.neo_completed.remove(session_id); }
        let was_working = self.awaiting_finish.remove(session_id);
        if matches!(activity, "running" | "background") {
            self.awaiting_finish.insert(session_id.to_owned());
        }
        let viewed = if own { self.neo_seen(session_id) } else {
            matches!(&self.active_tab().kind, TabKind::Agent { session: Some(s) } if s == session_id)
        };
        if own && activity == "running" { self.neo.attention = None; }
        if activity != "idle" || auto_read {
            self.finished.remove(session_id);
        } else if was_working && !viewed && !self.families.is_child(session_id) && self.neo.attention.as_deref() != Some(session_id) {
            self.finished.insert(session_id.to_owned());
        }
        self.thread_activity.insert(session_id.to_owned(), activity.to_owned());
    }

    /// "Reply" under an answer: the next prompt in that conversation quotes it.
    pub fn reply_to_message(&mut self, session_id: &str, text: &str) {
        let line = text.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or_default();
        let excerpt: String = line.chars().take(240).collect();
        if excerpt.is_empty() { return; }
        self.reply_to = Some((session_id.to_owned(), excerpt));
        self.focus = crate::app::Focus::Content;
    }

    /// "Fork" under an answer: a new conversation holding this one up to that answer.
    pub fn fork_at(&mut self, session_id: &str, message_id: &str) {
        use crate::ui::modal::{Action, Button, Modal};
        if self.fork_pending.is_some() || self.modal.is_some() { return; }
        self.fork_confirmation = Some((session_id.to_owned(), message_id.to_owned()));
        self.modal = Some(Modal {
            title: "Fork this chat?".into(),
            body: "Open a new chat with a copy of the history through this message. The original stays unchanged. No agent will start.".into(),
            buttons: vec![
                Button { label: "Cancel".into(), key: "Esc".into(), action: Action::Close },
                Button { label: "Create fork".into(), key: String::new(), action: Action::ConfirmFork },
            ],
            selected: 0,
        });
    }

    pub fn confirm_fork(&mut self) {
        let Some((session_id, message_id)) = self.fork_confirmation.take() else { return; };
        if self.fork_pending.is_some() { return; }
        self.send_agent(AgentClientMessage::ForkThread { session_id: session_id.clone(), message_id: Some(message_id) });
        self.fork_pending = Some((session_id, std::time::Instant::now()));
    }

    /// A daemon that predates forking never answers the request: say so rather than leave the
    /// button looking dead. Returns how long is left to wait.
    pub fn fork_tick(&mut self) -> Option<std::time::Duration> {
        const WAIT: std::time::Duration = std::time::Duration::from_secs(4);
        let waited = self.fork_pending.as_ref()?.1.elapsed();
        if waited < WAIT { return Some(WAIT - waited); }
        self.fork_pending = None;
        self.modal = Some(crate::ui::modal::Modal::notice("Fork is not available yet",
            "The workspace daemon that is running did not answer the fork request.\n\nIt is older than this build of the app. Forking works once Neoism's daemon is restarted on a version that supports it."));
        None
    }

    /// A conversation in the open panel is at work: its status mark needs frames.
    pub fn sidebar_working(&self) -> bool {
        self.sidebar == Some(crate::app::Sidebar::Conversations)
            && ((sidebar::Status::for_neo(self).animated())
                || self.threads.iter().any(|t| !matches!(self.activity_of(t), "idle" | "permission") || self.sessions.get(&t.session_id).is_some_and(|s| s.compacting)))
    }

    pub(crate) fn workspace_chat_ready(&mut self) {
        self.agent_connected();
        if std::mem::take(&mut self.agent_resync_due) { self.agent_resync(true); }
        self.flush_chat_prompts();
    }

    fn flush_chat_prompts(&mut self) {
        if !self.workspace_ready || self.recovering_chat() || self.connection != crate::app::Connection::Connected { return; }
        for queued in std::mem::take(&mut self.composer.outbox) {
            if let Some((target, workspace, root, personal)) = &queued.workspace {
                if self.workspace_id != *workspace || self.cwd != *root
                    || self.daemon.as_ref().and_then(|d| d.http_target()).as_ref() != Some(target)
                    || (*personal && !matches!(&queued.message, AgentClientMessage::SubmitPrompt { session_id, .. }
                        if self.workspace_neo_target(session_id) == Some(target))) {
                    self.modal = Some(crate::ui::modal::Modal::notice("Message not sent", "The paired workspace or folder changed. Retry in the original conversation."));
                    continue;
                }
                if *personal && self.personal_client().is_none() {
                    self.composer.outbox.push(queued);
                    continue;
                }
            }
            self.dispatch_prompt(queued.message);
        }
    }

    pub(crate) fn agent_connected(&mut self) {
        self.refresh_neo_tasks();
        self.refresh_threads();
        if let Some(daemon) = &self.daemon {
            daemon.send(Family::Agent, json!({"GetConfigDefaults": {"directory": self.cwd}}));
        }
        self.slash_connected();
    }

    pub(crate) fn open_linked_chat(&mut self, target: &str) {
        // Single-chat mode retires the old tab, but one linked transcript must survive
        // with its measured rows. The tab's draft still takes the ordinary save path.
        if self.single_chat_view() && self.chat_navigation.view == Some(self.active_tab().id)
            && let Some(id) = self.active_session() && id != target {
            let old = self.chat_navigation.parked.replace(id);
            self.open_conversation(target);
            if let Some(old) = old { self.release_closed_agent(&old); }
        } else {
            self.open_conversation(target);
        }
    }

    pub fn open_conversation(&mut self, session_id: &str) {
        self.close_automations();
        crate::shells::chat_first::select_chat_from_history(self);
        // Opening a finished conversation reads it.
        if !self.sidebar_neo(session_id) { self.finished.remove(session_id); }
        if let Some(index) = self.tabs.iter().position(|t| t.kind == TabKind::Agent { session: Some(session_id.into()) }) {
            self.select_tab(self.tabs[index].id);
            if self.single_chat_view() { self.leave_chat_view(); }
            return;
        }
        // A tab already showing this conversation's family (one of its sub-agents, or the
        // conversation while a sub-agent is asked for) switches in place: one tab per family.
        let root = self.families.root_of(session_id).to_owned();
        let family = self.tabs.iter().find(|t| matches!(&t.kind, TabKind::Agent { session: Some(id) } if self.families.root_of(id) == root)).map(|t| t.id);
        if let Some(tab) = family {
            self.select_tab(tab);
            if self.single_chat_view() { self.leave_chat_view(); }
            self.view_session(session_id);
            return;
        }
        self.open_chat_with_draft(Some(session_id.into()));
        self.load_session(session_id);
    }

    /// A restored conversation tab (`session.rs`) loads like an opened one.
    pub(crate) fn load_session_history(&mut self, session_id: &str) { self.load_session(session_id); }

    pub(crate) fn release_closed_agent(&mut self, session_id: &str) {
        if self.chat_navigation.parked.as_deref() == Some(session_id) { return; }
        let root = self.families.root_of(session_id).to_owned();
        if self.tabs.iter().any(|tab| matches!(&tab.kind, TabKind::Agent { session: Some(id) } if self.families.root_of(id) == root)) { return; }
        if let Some(owner) = self.stream_owner.remove(&root) {
            self.send_agent(AgentClientMessage::StopStream { session_id: owner });
        }
        let extra: Vec<String> = self.stream_extra.iter().filter(|id| self.families.root_of(id) == root).cloned().collect();
        for id in extra {
            self.stream_extra.remove(&id);
            self.send_agent(AgentClientMessage::StopStream { session_id: id });
        }
        self.sessions.retain(|id, _| self.families.root_of(id) != root);
    }

    /// Fetch a session's newest page and follow its stream, once.
    fn load_session(&mut self, session_id: &str) {
        // The catalog may arrive before this transcript exists (joining/SSH or reopening a
        // closed tab). No new busy event is required for a turn already in flight.
        let running = self.thread_activity.get(session_id).map(|activity| activity == "running")
            .unwrap_or_else(|| self.threads.iter().find(|t| t.session_id == session_id).is_some_and(|t| self.activity_of(t) == "running"));
        self.sessions.entry(session_id.into()).or_default();
        if running { self.set_streaming(session_id, true); }
        let session = self.sessions.entry(session_id.into()).or_default();
        self.mobile_outbox.overlay(session_id, session);
        if session.loaded {
            // Loaded before the window was away and not caught up since: now it is wanted.
            if session.resync && !self.prefetching.contains(session_id) { self.refresh_transcript(session_id); }
            self.preload_family_history();
            return;
        }
        session.older_limit = 24;
        self.follow_family(session_id);
        self.send_agent(AgentClientMessage::GetHistory { session_id: session_id.into(), cursor: None, limit: Some(HEAD_PAGE) });
        self.preload_family_history();
    }

    /// Follow the stream that carries `session_id`'s events. One stream carries a whole family
    /// (the agent sends every descendant's events on its conversation's), and the daemon binds
    /// a stream to a session on `SwitchThread` as much as on `ResumeStream`: either one, sent
    /// for a sub-agent whose conversation is already followed, delivers each of the
    /// sub-agent's events twice. Its reply then streamed with every word doubled.
    fn follow_family(&mut self, session_id: &str) {
        let root = self.families.root_of(session_id).to_owned();
        let owner = self.stream_owner.get(&root).cloned();
        match owner {
            // The conversation itself is followed, which covers this session; or this session
            // is the one already followed.
            Some(owner) if owner == root || owner == session_id => {}
            // Only a sub-agent of it is, and this is another one: the first one's stream does
            // not carry it.
            Some(_) if session_id != root => {
                self.send_agent(AgentClientMessage::SwitchThread { session_id: session_id.into() });
                self.send_agent(AgentClientMessage::ResumeStream { session_id: session_id.into() });
                self.stream_extra.insert(session_id.to_owned());
            }
            // The conversation, or the first of the family to open.
            _ => {
                self.send_agent(AgentClientMessage::SwitchThread { session_id: session_id.into() });
                self.send_agent(AgentClientMessage::ResumeStream { session_id: session_id.into() });
                if let Some(previous) = self.stream_owner.insert(root.clone(), session_id.to_owned()) { self.stream_extra.insert(previous); }
                if session_id == root { self.drop_child_streams(&root); }
            }
        }
    }

    /// Ask the daemon for a conversation's settings (`SwitchThread`), which also binds its
    /// stream: one already followed is only asked, another is followed properly.
    pub(crate) fn switch_conversation(&mut self, session_id: &str) {
        if self.stream_owner.get(session_id).is_some_and(|owner| owner == session_id) {
            self.send_agent(AgentClientMessage::SwitchThread { session_id: session_id.into() });
        } else {
            self.follow_family(session_id);
        }
    }

    /// The conversation `root` is followed: the streams bound to its sub-agents before that
    /// (opened first, or before anything said whose they were) would repeat its events.
    fn drop_child_streams(&mut self, root: &str) {
        let extra: Vec<String> = self.stream_extra.iter().filter(|id| id.as_str() != root && self.families.root_of(id) == root).cloned().collect();
        for id in extra {
            self.stream_extra.remove(&id);
            self.send_agent(AgentClientMessage::StopStream { session_id: id });
        }
    }

    /// The families changed: a session followed as a conversation of its own may have turned
    /// out to be a sub-agent of one that is followed too.
    fn fold_streams(&mut self) {
        let children: Vec<String> = self.stream_owner.keys().filter(|key| self.families.root_of(key) != key.as_str()).cloned().collect();
        for key in children {
            let Some(owner) = self.stream_owner.remove(&key) else { continue };
            let root = self.families.root_of(&key).to_owned();
            match self.stream_owner.get(&root) {
                Some(_) => { self.stream_extra.insert(owner); }
                None => { self.stream_owner.insert(root.clone(), owner); }
            }
        }
        let followed: Vec<String> = self.stream_owner.iter().filter(|(root, owner)| root == owner).map(|(root, _)| root.clone()).collect();
        for root in followed { self.drop_child_streams(&root); }
    }

    /// Fetch the history of every sub-agent in the families that are open, ahead of a click
    /// (`preloadFamilyHistory`): opening one then shows it at once. A few at a time.
    pub(crate) fn preload_family_history(&mut self) {
        const IN_FLIGHT: usize = 4;
        const PAGE: u32 = 200;
        let roots: Vec<String> = self.tabs.iter().filter_map(|t| match &t.kind { TabKind::Agent { session: Some(id) } => Some(self.families.root_of(id).to_owned()), _ => None }).collect();
        let mut wanted = Vec::new();
        for root in roots {
            for member in self.families.roster(&root) {
                let known = self.sessions.get(&member.id).is_some_and(|s| s.loaded && (!s.resync || s.loading_older)) || self.prefetching.contains(&member.id);
                if !known && !wanted.contains(&member.id) { wanted.push(member.id.clone()); }
            }
        }
        for id in wanted {
            if self.prefetching.len() >= IN_FLIGHT { break; }
            self.prefetching.insert(id.clone());
            let session = self.sessions.entry(id.clone()).or_default();
            if !session.loaded { session.older_limit = 24; }
            self.send_agent(AgentClientMessage::GetHistory { session_id: id, cursor: None, limit: Some(PAGE) });
        }
    }

    /// A sub-agent that stopped settles the task card that launched it. The card's own update
    /// arrives with the parent's next step, which can be long after: until then it would keep
    /// turning its loader beside a sub-agent the sidebar already shows as done.
    pub(crate) fn settle_task_cards(&mut self) {
        let families = &self.families;
        for session in self.sessions.values_mut() {
            let streaming = session.streaming;
            let mut changed = Vec::new();
            for message in session.messages.iter_mut() {
                if settle_task_card(families, message, streaming) { changed.push(message.id.clone()); }
            }
            for id in changed {
                *session.message_versions.entry(id).or_default() += 1;
                session.structure += 1;
            }
        }
    }

    fn update_background_jobs(&mut self, root: String, tasks: &[neoism_protocol::agent::BackgroundJobRuntime], epoch: Option<&str>, revision: Option<u64>) {
        if let (Some(epoch), Some(revision)) = (epoch, revision) {
            if self.background_job_versions.get(&root).is_some_and(|(old, rev)| old == epoch && *rev >= revision) { return; }
            self.background_job_versions.insert(root.clone(), (epoch.to_owned(), revision));
        } else if self.background_job_versions.contains_key(&root) {
            // An unsequenced attach snapshot can't supersede live, sequenced changes.
            return;
        }
        // A job delta can lead the catalog. Never let it end a model turn or
        // manufacture an unread reply; only catalog events own completion badges.
        if tasks.is_empty() {
            self.background_started.remove(&root);
        } else {
            if let Some(started) = tasks.iter().filter_map(|task| activity::instant_from_epoch_millis(task.started_at)).min() {
                self.background_started.insert(root.clone(), started);
            }
        }
        self.background_jobs.insert(root, tasks.len());
    }

    /// Whether any conversation the sidebar lists is at work (its loader is turning).
    pub fn sidebar_running(&self) -> bool {
        self.threads.iter().any(|t| self.activity_of(t) != "idle") || self.families.sidebar_count() > 0
    }

    /// The catalog already combines foreground work, permissions and background jobs.
    /// Session-stream job counts can lag it and are only a fallback for legacy rows.
    pub fn activity_of<'a>(&'a self, thread: &'a ThreadSummary) -> &'a str {
        self.thread_activity.get(&thread.session_id).map(String::as_str)
            .or(thread.catalog_activity.as_deref())
            .unwrap_or_else(|| {
                if thread.busy { "running" }
                else if self.background_count(&thread.session_id) > 0 { "background" }
                else { "idle" }
            })
    }

    /// Per frame: remember where each showing transcript is scrolled and put one that just came
    /// back (a sub-agent or another tab was showing) where it was left. A transcript left at
    /// its end comes back at its end. Returns whether a position is still being put back.
    pub(crate) fn conversations_keep_scroll(&mut self, tx: &mut rune::Tx) -> bool {
        const FRAMES: u8 = 3;
        let showing: Vec<String> = self.layout.panes().iter().filter_map(|pane| pane.active_tab())
            .filter_map(|id| self.tabs.iter().find(|t| t.id == id))
            .filter_map(|tab| match &tab.kind { TabKind::Agent { session: Some(id) } => Some(id.clone()), _ => None })
            .collect();
        let mut restoring = false;
        for (id, session) in self.sessions.iter_mut() {
            let shown = session.loaded && showing.contains(id);
            if !cfg!(target_os = "ios") && session.shown && !shown && !session.visible_rows.is_empty() {
                self.scrollers.stop(&format!("conversation:{id}"));
                session.remember_neo_position();
            }
            if shown && !session.shown {
                // One virtual reveal, then up to four measured placements with a layout between.
                session.restoring = if session.return_row.is_some() { 9 } else { FRAMES };
            }
            session.shown = shown;
            if !shown { continue; }
            if session.return_row.is_some() {
                restoring |= session.restore_neo_position(id, tx);
                continue;
            }
            if session.restoring > 0 {
                session.restoring -= 1;
                session.wheel_target = None;
                // Left at its end, it comes back at its end, wherever that is now.
                match session.kept_scroll {
                    Some(offset) => tx.scroll_to_instant(format!("conversation:{id}"), 0.0, offset),
                    None => tx.scroll_to_bottom_instant(format!("conversation:{id}")),
                }
                restoring = true;
            } else {
                let (offset, max) = session.scroll.get();
                session.kept_scroll = (max - offset > 2.0).then_some(offset);
            }
        }
        restoring
    }

    /// The window is leaving this workspace: none of its conversations are on screen any more.
    pub(crate) fn conversations_hidden(&mut self) {
        self.scrollers.stop(&self.conversation_list_key());
        for session in self.sessions.values_mut() {
            if !cfg!(target_os = "ios") && session.shown && !session.visible_rows.is_empty() { session.remember_neo_position(); }
            session.shown = false;
        }
    }

    /// Per frame: sub-agents that finished a moment ago leave the sidebar on time. Returns when
    /// to look again and whether the list changed.
    pub(crate) fn family_rows_tick(&mut self) -> (Option<std::time::Duration>, bool) {
        let count = self.families.sidebar_count();
        let changed = std::mem::replace(&mut self.family_rows, count) != count;
        (self.families.next_expiry(), changed)
    }

    /// Show `session_id` in the active agent tab: a sub-agent opened from a task card or the
    /// family header replaces the view in place, as GPUiX's `openThread(thread, false, root)`.
    pub fn view_session(&mut self, session_id: &str) {
        let index = self.active;
        if !matches!(self.tabs[index].kind, TabKind::Agent { .. }) { return; }
        self.tabs[index].kind = TabKind::Agent { session: Some(session_id.to_owned()) };
        self.restore_composer_selection();
        // A sub-agent still at work shows its trace from the start when opened
        // (`retain_inflight_child_trace`): its tools and thinking are the content.
        let working = self.families.working_now(session_id);
        let session = self.sessions.entry(session_id.to_owned()).or_default();
        session.wheel_target = None;
        if working && session.live_from.is_none() {
            session.live_from = Some(0);
            session.live_anchor = session.messages.first().map(|m| m.id.clone());
            session.structure += 1;
        }
        self.load_session(session_id);
    }

    fn recover_neo_turn(&mut self, id: &str) {
        let Some(s) = self.sessions.get(id) else { return };
        let Some(prompt) = &s.neo_join_prompt else { return };
        if !s.loaded || s.resync || s.streaming || s.compacting || s.neo_stopped || s.neo_waiting.is_some()
            || s.neo_settled_prompt.as_ref() == Some(prompt)
            || s.messages.iter().rev().find(|m| m.kind == HistoryMessageKind::User).is_none_or(|m| m.id != *prompt) {
            return;
        }
        self.set_streaming(id, true);
    }

    // Personal Neo may have no catalog row. Settle both sources of foreground
    // activity on an explicit end, without replacing permission or background work.
    fn finish_session_turn(&mut self, id: &str) {
        if self.sidebar_neo(id) && self.thread_activity.get(id)
            .map_or_else(|| self.sessions.get(id).is_some_and(|s| s.streaming), |v| v == "running") {
            self.note_activity(id, "idle", false);
        }
        if let Some(s) = self.sessions.get_mut(id) { s.neo_waiting = None; }
        self.set_streaming(id, false);
    }

    // Catalog pushes and refreshed summaries can both trail the session stream.
    fn apply_catalog_activity(&mut self, id: &str, activity: &str, completed: bool) {
        if activity == "running" && self.sessions.get(id).is_some_and(Session::neo_turn_settled) { return; }
        if activity != "running" && let Some(s) = self.sessions.get_mut(id) {
            if activity == "idle" { s.set_compacting(false); }
            s.neo_waiting = None;
        }
        if self.sessions.contains_key(id) { self.set_streaming(id, activity == "running"); }
        if activity == "permission" && let Some(s) = self.sessions.get_mut(id) {
            s.neo_settled_prompt = None;
        }
        self.note_activity(id, activity, completed);
    }

    /// A turn starts or ends. The live turn keeps its trace rows (`live_from`); when it ends the
    /// head page is fetched again for the server-composed footer and settled rows.
    fn set_streaming(&mut self, session_id: &str, streaming: bool) {
        let ending_neo = !streaming && self.is_neo_session(session_id);
        // A sub-agent starting before any of its rows arrived is still a turn seen live.
        if streaming && self.families.is_child(session_id) { self.sessions.entry(session_id.to_owned()).or_default(); }
        let Some(session) = self.sessions.get_mut(session_id) else { return };
        session.awaiting_turn_status = false;
        session.crafting_wait = None;
        session.neo_join_prompt = None;
        if !streaming {
            session.thinking_phase = false;
            session.neo_work_after = None;
            if ending_neo && session.streaming {
                session.neo_final_layout.set(true);
                session.neo_settled_prompt = session.neo_turn_prompt().cloned();
            }
            session.activity_reveal = None;
            session.set_retry_warning(None);
            if session.streaming { session.neo_stopped = false; }
        }
        if streaming || session.streaming { session.neo_waiting = None; }
        if session.streaming == streaming { return; }
        session.streaming = streaming;
        // A turn's rows differ while it runs (`focus.rs`): the list is computed again.
        session.structure += 1;
        if streaming {
            session.turn_started.get_or_insert_with(std::time::Instant::now);
            if session.live_from.is_none() {
                let from = session.messages.iter().rposition(|m| m.kind == HistoryMessageKind::User).unwrap_or(session.messages.len());
                session.live_from = Some(from);
                session.live_anchor = session.messages.get(from).map(|m| m.id.clone());
            }
        } else {
            session.status = None;
            session.turn_started = None;
            self.send_agent(AgentClientMessage::GetHistory { session_id: session_id.into(), cursor: None, limit: Some(HEAD_PAGE) });
            self.settle_task_cards();
        }
    }

    pub(crate) fn recovering_chat(&self) -> bool {
        matches!(self.connection, crate::app::Connection::Reconnecting { .. }) || self.agent_resync_due
    }

    fn neo_dispatched(&mut self, message: &AgentClientMessage) {
        if let AgentClientMessage::SubmitPrompt { session_id, message_id, mode, .. } = message
            && mode.as_deref() == Some("neo") && self.connection == crate::app::Connection::Connected
            && let Some(s) = self.sessions.get_mut(session_id) {
            s.neo_dispatched(message_id, std::time::Instant::now());
        }
    }

    fn send_or_queue_prompt(&mut self, message: AgentClientMessage) {
        // Only hold new submissions. Replaying a write that might have reached the host risks a second turn.
        let personal = matches!(&message, AgentClientMessage::SubmitPrompt { session_id, .. } if self.workspace_neo_target(session_id).is_some());
        if self.recovering_chat() || (personal && self.personal_client().is_none()) {
            let workspace = self.daemon.as_ref().and_then(|d| d.http_target())
                .filter(|t| crate::daemon::workspace_chat(t).is_some())
                .map(|target| (target, self.workspace_id.clone(), self.cwd.clone(), personal));
            self.composer.outbox.push(QueuedPrompt { message, workspace });
        } else {
            self.dispatch_prompt(message);
        }
    }

    fn dispatch_prompt(&mut self, message: AgentClientMessage) {
        if let AgentClientMessage::SubmitPrompt { session_id, .. } = &message
            && let Some(target) = self.workspace_neo_target(session_id).cloned() {
            let Some((daemon, destination)) = self.personal_client().cloned().zip(crate::daemon::workspace_chat(&target)) else {
                self.modal = Some(crate::ui::modal::Modal::notice("Neo message not sent", "Reconnect to the original paired system and retry."));
                return;
            };
            self.neo_dispatched(&message);
            // The socket thread checks the destination again before writing.
            daemon.paired_prompt(crate::daemon::Family::Agent, destination, message);
            return;
        }
        self.neo_dispatched(&message);
        if self.workspace_profile_device() && self.remote_project_workspace()
            && let Some(daemon) = &self.daemon && let Some(target) = daemon.http_target() {
            if self.server.link.current.as_ref().is_some_and(|s| s.endpoint == target.url && s.auth_token == target.auth_token) {
                // Socket admission checks the confirmed workspace, not the chat directory.
                // CreateThread carries that directory; subsequent prompts address its session ID.
                daemon.workspace_prompt(target, self.workspace_id.clone(), self.cwd.clone(), message);
            } else {
                self.modal = Some(crate::ui::modal::Modal::notice("Message not sent", "The paired system changed. Retry in the original conversation."));
            }
            return;
        }
        self.send_agent(message);
    }

    /// The first prompt of a new conversation waits for `ThreadCreated`, then submits.
    pub fn create_thread(&mut self, index: usize, text: String) {
        // Slash commands and follow-up actions can bypass the normal submit guard.
        if self.waiting_for_remote_project() {
            if self.tabs[index].draft.text.is_empty() { self.tabs[index].draft.replace_text(&text); }
            self.modal = Some(crate::ui::modal::Modal::notice("Remote folder not confirmed", "Select a folder before starting a new chat."));
            return;
        }
        self.tabs[index].creating_since = (self.instant_crafting() && !text.starts_with('/')
            && (self.phone_crafting() || self.composer.selection.agent != "neo")).then(std::time::Instant::now);
        self.tabs[index].pending_prompt = Some(text);
        let directory = self.begin_chat_directory(index);
        self.send_or_queue_prompt(AgentClientMessage::CreateThread {
            title: None,
            directory,
            agent: Some(self.composer.selection.agent.clone()).filter(|a| !a.is_empty()),
            model: Some(self.composer.selection.model.clone()).filter(|m| !m.is_empty()),
            connection_id: self.composer.selection.connection_id.clone(),
            external_provider: None,
            thinking: Some(self.composer.selection.thinking.clone()).filter(|t| !t.is_empty()),
        });
    }

    pub(crate) fn submit_prompt(&mut self, session_id: &str, text: String) {
        let mode = if self.is_neo_session(session_id) { Some("neo".to_owned()) }
            else { Some(self.composer.selection.agent.clone()).filter(|a| !a.is_empty()) };
        let draft = self.workspace_neo_target(session_id).and_then(|_| self.tabs.iter().find(|t|
            matches!(&t.kind, TabKind::Agent { session: Some(id) } if id == session_id)))
            .map(|t| (t.id, self.attach.pending.get(&t.id).cloned().unwrap_or_default()));
        let (attachments, echo) = self.take_attachments(session_id);
        let author = self.local_name.clone();
        let sender = self.local_sender_profile();
        let turn_at_top = self.turn_at_top;
        let paired = self.paired_chat_device() && self.server.link.current.as_ref().is_some_and(|s| s.auth_token.is_some());
        let immediate = self.instant_crafting() && !self.is_neo_session(session_id);
        let message_id = format!("msg_rune_{}", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0));
        let message_id = if paired || self.workspace_profile_device() { format!("{message_id}_{}", uuid::Uuid::new_v4().simple()) } else { message_id };
        self.record_sender(session_id, &message_id);
        let session = self.sessions.entry(session_id.into()).or_default();
        session.clear_history_redo();
        let echo = HistoryMessage {
            id: message_id.clone(),
            role: Role::User,
            kind: HistoryMessageKind::User,
            author: Some(author.clone()),
            sender: sender.clone(),
            title: String::new(),
            text: text.clone(),
            status: String::new(),
            tool: String::new(),
            agent_kind: None,
            tool_batch_id: None,
            mcp: None,
            composition_children: Vec::new(),
            output_kind: None,
            lang: String::new(),
            line_offset: None,
            detail: String::new(),
            todos: Vec::new(),
            usage: None,
            attachments: echo,
            created_at: 0,
        };
        // Idle sends keep their immediate bubble. Busy prompts wait for consumption.
        let idle = !session.streaming && session.queued_prompts == 0;
        // A reliable receipt acknowledges admission, not consumption. Keep the
        // steer out of history until dequeue or the first matching user echo.
        if idle {
            session.messages.push(echo.clone());
            if mode.as_deref() == Some("neo") {
                session.neo_work_after = None;
                self.neo_lights.direct_send(&message_id);
                session.neo_stopped = false;
                // A paired echo can wait behind another request. Only dispatch
                // transfers the waiting indicator to the new prompt.
                if !paired { session.neo_waiting = None; }
            } else if immediate {
                session.crafting_wait = Some((message_id.clone(), std::time::Instant::now()));
            } else { session.activity_reveal = Some((message_id.clone(), None)); }
            if turn_at_top { session.open_turn(&message_id); }
            if paired { session.invalidate_message_positions(); session.structure += 1; }
        }
        // A local send resumes following, even for a steer with no immediate bubble.
        // The optional turn-at-top mode already owns the scroll for a new turn.
        if !(idle && turn_at_top) {
            self.scrollers.stop(&format!("conversation:{session_id}"));
            session.forget_rows();
            session.return_row = None;
            session.kept_scroll = None;
            session.restoring = 1;
        }
        let prompt = AgentClientMessage::SubmitPrompt {
            session_id: session_id.into(),
            message_id,
            text,
            author: Some(author),
            sender,
            attachments,
            mode,
            model: Some(self.composer.selection.model.clone()).filter(|m| !m.is_empty()),
            connection_id: self.composer.selection.connection_id.clone(),
            thinking: Some(self.composer.selection.thinking.clone()).filter(|t| !t.is_empty()),
            // The host queues steers until it can consume them at a safe boundary.
            delivery: PromptDelivery::Steer,
        };
        if paired {
            self.mobile_outbox.enqueue(prompt, !idle);
            // Even an idle send can race the host becoming busy. A receipt
            // retires the retry copy, not this ID's eligibility for admission.
            if self.mobile_outbox.failure(session_id, &echo.id).is_none() {
                session.pending_prompts.insert(echo.id.clone(), echo);
            } else if !idle {
                session.upsert_message(echo);
            }
        } else {
            if let Some(draft) = draft { session.personal_drafts.insert(echo.id.clone(), draft); }
            session.pending_prompts.insert(echo.id.clone(), echo);
            self.send_or_queue_prompt(prompt);
            self.recover_personal_draft(session_id, None);
        }
    }

    pub fn load_fixture(&mut self, session_id: &str, title: &str, json: &str) {
        let messages: Vec<HistoryMessage> = serde_json::from_str(json).unwrap_or_default();
        for message in &messages { self.mcp_icons.prepare_message(message); }
        let session = self.sessions.entry(session_id.into()).or_default();
        session.messages = messages;
        session.invalidate_message_positions();
        session.part_parents.clear();
        session.loaded = true;
        self.threads.push(ThreadSummary {
            session_id: session_id.into(), title: title.into(), directory: Some(self.cwd.clone()), model: None, agent: None,
            external_provider: None, updated_at: 0, message_count: 0, catalog_activity: None, neo_completed: false, busy: false, pinned: false,
            ..serde_json::from_value(json!({"session_id": session_id, "title": title})).unwrap()
        });
        self.open_tab(TabKind::Agent { session: Some(session_id.into()) });
    }

    pub fn stop(&mut self, session_id: &str) {
        if let Some(s) = self.sessions.get_mut(session_id) { s.crafting_wait = None; }
        if self.is_neo_session(session_id) && let Some(s) = self.sessions.get_mut(session_id) {
            s.neo_waiting = None;
            s.neo_stopped = true;
        }
        self.stream_pace.forget_append(session_id);
        self.send_agent(AgentClientMessage::CancelInflight { session_id: session_id.into() });
    }

    /// Conservatively request views, except for events explicitly ignored by this dispatch.
    /// Content deltas are paced separately by the inbox drain.
    pub(crate) fn apply_agent(&mut self, mut message: AgentServerMessage) -> bool {
        match &mut message {
            AgentServerMessage::HistoryChunk { session_id, messages, .. }
            | AgentServerMessage::SessionHistoryEdited { session_id, messages: Some(messages), .. } => self.restore_senders(session_id, messages),
            AgentServerMessage::MessageUpdated { session_id, message, .. } => self.restore_senders(session_id, std::slice::from_mut(message)),
            _ => {}
        }
        match &message {
            AgentServerMessage::Error { .. } => {
                if !self.paired_chat_device() && let Some(id) = self.active_session() && let Some(s) = self.sessions.get_mut(&id) {
                    // Error is unscoped and can be from another chat or a catalog fetch.
                    // Paired delivery has its own correlated rejection and session.error.
                    s.neo_waiting = None;
                }
            }
            AgentServerMessage::MobilePromptReady => {
                if !self.paired_chat_device() { return false; }
                self.mobile_outbox.ready = true;
                return true;
            }
            AgentServerMessage::MobilePromptReceipt { session_id, message_id, accepted, retryable, error } => {
                let changed = self.mobile_outbox.receipt(session_id, message_id, *accepted, *retryable, error.as_deref());
                if changed && !accepted && !retryable && let Some(s) = self.sessions.get_mut(session_id) {
                    s.neo_waiting.take_if(|(id, _)| id == message_id);
                    s.crafting_wait.take_if(|(id, _)| id == message_id);
                    if let Some(prompt) = s.pending_prompts.remove(message_id) { s.upsert_message(prompt); }
                }
                return changed;
            }
            AgentServerMessage::HistoryChunk { session_id, messages, .. } => self.mobile_outbox.reconcile(session_id, messages),
            AgentServerMessage::MessageUpdated { session_id, message, .. } => self.mobile_outbox.reconcile(session_id, std::slice::from_ref(message)),
            _ => {}
        }
        if let AgentServerMessage::NeoProfile { session, avatar, request_id, error } = message {
            return self.receive_neo_profile(session, avatar, request_id, error);
        }
        if let AgentServerMessage::NeoAppearance(avatar) = message {
            if !self.paired_chat_device() || self.neo_profile.ready() { return false; }
            self.neo_lights.set_paired(Some(avatar));
            return true;
        }
        if let AgentServerMessage::NeoOpened { request_id, session_id } = message {
            return self.paired_neo_reply(request_id, session_id);
        }
        // Older daemons sent these reserved internal notes as user messages.
        // Correct them before turn boundaries, question rails, or bubbles see them.
        match &mut message {
            AgentServerMessage::HistoryChunk { messages, .. }
            | AgentServerMessage::SessionHistoryEdited { messages: Some(messages), .. } => {
                for message in messages { normalize_peer_message(message); normalize_workflow_notice(message); }
            }
            AgentServerMessage::MessageUpdated { message, .. } => { normalize_peer_message(message); normalize_workflow_notice(message); }
            _ => {}
        }
        if self.apply_prompt_event(&message) { return true; }
        match &message {
            AgentServerMessage::HistoryChunk { messages, .. } => for m in messages { self.mcp_icons.prepare_message(m); },
            AgentServerMessage::MessageUpdated { message, .. } => self.mcp_icons.prepare_message(message),
            _ => {}
        }
        // Live queue events retain their full admission envelope; reconnect hydration uses
        // the typed snapshot. Both describe waiting work, not messages already consumed.
        let queue = match &message {
            AgentServerMessage::QueueUpdate { session_id, count, started_at, .. } => {
                let started = started_at.and_then(activity::instant_from_epoch_millis);
                // Attach hydration carries a live run's start time, not another StreamingState.
                // A queue count alone is only waiting work and must not start a loader.
                if let (Some(_), Some(epoch)) = (started, *started_at) {
                    let personal = self.sidebar_neo(session_id);
                    let session = self.sessions.entry(session_id.clone()).or_default();
                    if personal {
                        // A replayed attach snapshot cannot restart the run it describes.
                        if session.neo_started_at.is_some_and(|old| old > epoch || (old == epoch && !session.streaming)) {
                            // Its final empty queue can arrive after idle. Accept just the
                            // correction, never an older run's count or a local send's removal.
                            if session.neo_started_at == Some(epoch) && *count == 0
                                && session.queued_prompts > 0 && session.pending_prompts.is_empty() {
                                session.queued_prompts = 0;
                                session.structure += 1;
                                return true;
                            }
                            return false;
                        }
                        session.neo_started_at = Some(epoch);
                        session.neo_settled_prompt = None;
                    }
                    self.set_streaming(session_id, true);
                }
                let session = self.sessions.entry(session_id.clone()).or_default();
                match started {
                    Some(started) => session.turn_started = Some(started),
                    None if !session.streaming => session.turn_started = None,
                    None => {}
                }
                Some((session_id, *count))
            }
            AgentServerMessage::SessionEvent { session_id, kind, properties } if kind == "session.queue.updated" =>
                properties["queue"]["count"].as_u64().and_then(|n| u32::try_from(n).ok()).map(|count| (session_id, count)),
            _ => None,
        };
        let mut admitted = None;
        let mut primary = None;
        if let AgentServerMessage::SessionEvent { session_id, kind, properties } = &message {
            if kind == "session.queue.updated" {
                let neo = self.is_neo_session(session_id);
                let animate = self.active_session().as_deref() == Some(session_id.as_str()) && neo;
                let immediate = self.instant_crafting() && !neo;
                let session = self.sessions.entry(session_id.clone()).or_default();
                primary = properties["queue"]["primaryMessageID"].as_str();
                let id = properties["messageID"].as_str()
                    .or_else(|| properties["messageId"].as_str())
                    .or_else(|| properties["request"]["messageID"].as_str())
                    .or_else(|| properties["request"]["messageId"].as_str());
                if properties["action"] == "enqueue" {
                    admitted = id;
                    // The host publishes this ID after its durable commit. A lost
                    // receipt must not time out into a visible failure while queued.
                    if let Some(prompt) = id.and_then(|id| session.pending_prompts.get(id)) {
                        self.mobile_outbox.reconcile(session_id, std::slice::from_ref(prompt));
                    }
                    // A delayed enqueue cannot put an already consumed row back in the queue.
                    if let Some(id) = id && !session.pending_prompts.contains_key(id)
                        && session.message_position(id).is_some() { return false; }
                }
                if animate && let Some((_, count)) = queue {
                    if count == 0 || (count > session.queued_prompts && properties["action"] == "enqueue") {
                        self.neo_lights.queue_entry(session_id, count > 0);
                    }
                }
                match properties["action"].as_str() {
                    Some("dequeue") => {
                        if let Some(prompt) = id.and_then(|id| session.pending_prompts.remove(id)) {
                            session.personal_drafts.remove(&prompt.id);
                            self.mobile_outbox.reconcile(session_id, std::slice::from_ref(&prompt));
                            if session.message_position(&prompt.id).is_none() {
                                if animate { self.neo_lights.direct_send(&prompt.id); }
                                if immediate && !session.streaming { session.crafting_wait = Some((prompt.id.clone(), std::time::Instant::now())); }
                                if !session.streaming && !session.neo_stopped && self.mobile_outbox.ready && neo {
                                    session.neo_waiting = Some((prompt.id.clone(), std::time::Instant::now()));
                                }
                            }
                            session.note_message(&prompt);
                            session.upsert_message(prompt);
                            session.rebase_live();
                        }
                    }
                    Some("clear") => {
                        session.hide_pending_prompts(|id| Some(id) != primary);
                        session.pending_prompts.retain(|id, _| Some(id.as_str()) == primary);
                        session.personal_drafts.retain(|id, _| Some(id.as_str()) == primary);
                    }
                    _ => {},
                }
            }
        }
        if let Some((session_id, count)) = queue {
            let session = self.sessions.entry(session_id.clone()).or_default();
            // The server can enqueue a send before this client has observed its busy status.
            if count > 0 && !session.pending_prompts.is_empty() {
                // The primary is starting, not waiting, even while another steer is queued.
                let queued = |id: &str| Some(id) != primary && admitted.is_none_or(|target| target == id);
                if self.neo_lights.sent.as_ref().is_some_and(|s| queued(&s.id) && session.pending_prompts.contains_key(&s.id)) {
                    self.neo_lights.finish_send();
                }
                session.hide_pending_prompts(queued);
                self.mobile_outbox.defer(session_id, queued);
            }
            if session.queued_prompts != count {
                session.queued_prompts = count;
                session.structure += 1; // Remeasure the virtual activity row when its child appears/disappears.
            }
            return true;
        }
        // The runtime snapshot also counts the family's background tasks (when it reports them).
        // A resumed Neo stream may hydrate only the runtime, without a queue
        // update. Confirm cached work, never start a new turn from a snapshot.
        if let AgentServerMessage::RuntimeSnapshot { session_id, snapshot } = &message
            && let Some(run) = &snapshot.execution
            && !run.finished && run.root_session_id == *session_id
            && let Some(session) = self.sessions.get_mut(session_id)
            // A drop can fall between the mobile receipt and the first running
            // event. The pending dispatch is also existing work to confirm.
            && session.awaiting_turn_status && (session.streaming || session.neo_waiting.is_some())
        {
            session.awaiting_turn_status = false;
        }
        // Live events can invalidate the host's attach-time QueueUpdate. Personal
        // Neo has no catalog row to supply the missed running edge either.
        if let AgentServerMessage::RuntimeSnapshot { session_id, snapshot } = &message
            && self.paired_neo_stream(session_id)
            && let Some(s) = self.sessions.get_mut(session_id).filter(|s| !s.streaming)
        {
            s.neo_join_prompt = snapshot.execution.as_ref().filter(|run| {
                !run.finished && run.root_session_id == *session_id && !run.root_message_id.is_empty()
                    && run.session_activities.get(session_id).is_some_and(|root| !root.active_segments.is_empty()
                        || (run.active_segments.is_empty() && snapshot.branches.is_empty()
                            && !self.background_jobs.get(session_id).is_some_and(|count| *count > 0)
                            && snapshot.running_background_tasks.as_ref().is_none_or(Vec::is_empty)))
            }).map(|run| run.root_message_id.clone());
            self.recover_neo_turn(session_id);
        }
        if let AgentServerMessage::RuntimeSnapshot { session_id, snapshot } = &message
            && let Some(jobs) = &snapshot.running_background_tasks
        {
            let root = if snapshot.root_session_id.is_empty() { self.families.root_of(session_id).to_owned() } else { snapshot.root_session_id.clone() };
            if !root.is_empty() { self.update_background_jobs(root, jobs, snapshot.background_jobs_epoch.as_deref(), snapshot.background_jobs_revision); }
        }
        if let AgentServerMessage::BackgroundTasksUpdated { session_id, epoch, revision, tasks } = &message {
            self.update_background_jobs(self.families.root_of(session_id).to_owned(), tasks, Some(epoch), Some(*revision));
        }
        // The daemon found its stream from the agent again: what was said in between is in
        // the history only.
        if let AgentServerMessage::SessionEvent { session_id, kind, .. } = &message && kind == "stream.resumed" {
            let session_id = session_id.clone();
            if let Some(session) = self.sessions.get_mut(&session_id) { session.set_retry_warning(None); }
            self.agent_stream_resumed(&session_id);
            return true;
        }
        if self.families.note(&message) {
            // A family gained or changed a member: its chats are fetched ahead of a click, and
            // a sub-agent that stopped settles the card that launched it.
            let stopped: Vec<String> = self.sessions.keys().filter(|id| self.families.stopped(id).is_some()).cloned().collect();
            for id in stopped { self.set_streaming(&id, false); }
            self.settle_task_cards();
            self.fold_streams();
            self.preload_family_history();
            return true;
        }
        // Session idle ends a turn, not a child's task lifecycle: a follow-up may already be
        // queued. Only the family/lifecycle events above finish the sidebar child.
        self.goal_celebration.observe(&message);
        if let Some(changed) = self.apply_goal_event(&message) { return changed; }
        if self.apply_slash_event(&message) { return true; }
        match message {
            AgentServerMessage::TodoUpdate { session_id, todos } => {
                self.sessions.entry(session_id).or_default().todos = Some(todos);
            }
            AgentServerMessage::ChatImage { session_id, source, bytes, preview } => {
                if self.workspace_neo_target(&session_id).is_some() { return false; }
                if preview { self.apply_chat_preview(&session_id, &source, bytes); }
                else { self.apply_chat_image(&session_id, &source, bytes); }
            }
            AgentServerMessage::ChatImageBase64 { .. } => {} // Normalized on the socket thread.
            AgentServerMessage::ThreadForked { session_id, source_session_id } => {
                self.refresh_threads();
                if self.fork_pending.as_ref().is_some_and(|(source, _)| source == &source_session_id) {
                    self.fork_pending = None;
                    self.open_conversation(&session_id);
                }
            }
            AgentServerMessage::Cabinet(snapshot) => {
                self.catalog.cabinet_link = self.cabinet_link();
                self.catalog.cabinet = snapshot;
                self.minister_tip = None;
                self.reconcile_minister_saves();
                self.catalog.cabinet_error = None;
            }
            // Read-only clients only receive background snapshots, including from
            // older hosts. Drop stale roles without interrupting chat with a save error.
            AgentServerMessage::CabinetError(_) | AgentServerMessage::CabinetRejected { .. } | AgentServerMessage::CabinetUpdateFailed if !self.can_manage_cabinet() => {
                self.catalog.cabinet = Default::default();
                self.catalog.cabinet_link = None;
                self.minister_tip = None;
            }
            AgentServerMessage::CabinetUpdateFailed => {
                self.minister_save_failed("Cabinet update failed. Restart the local host and try again.");
            }
            AgentServerMessage::CabinetRejected { session_id, directory, reason } => {
                self.minister_rejected(&session_id, &directory, reason.guidance());
            }
            AgentServerMessage::CabinetError(reason) => {
                use neoism_protocol::agent::CabinetFailure::*;
                self.minister_save_failed(match reason {
                    LocalOnly => "Manage the Cabinet from the local desktop.",
                    Unauthorized => "Cabinet access denied. Reconnect to your local desktop host.",
                    Ineligible | InvalidChange => neoism_protocol::agent::CabinetRejection::Conflict.guidance(),
                    Incompatible => "Cabinet needs a compatible host. Update and restart the local host.",
                    Server => "The local host could not load or save the Cabinet. Check host storage and retry.",
                    Unavailable => "Cannot reach the local agent. Restart your local host and retry.",
                });
            }
            AgentServerMessage::SessionProjects { catalog_identity, items, pinned_sessions, .. } => self.apply_session_projects(&catalog_identity, items, pinned_sessions),
            AgentServerMessage::SessionProjectsChanged => if self.conversations_dashboard() { self.refresh_catalog(); },
            AgentServerMessage::ProjectSessionPage { catalog_identity, directory, requested_cursor, threads, next_cursor, .. } => self.apply_project_page(&catalog_identity, &directory, requested_cursor, threads, next_cursor),
            AgentServerMessage::ProjectSessionPageFailed { catalog_identity, directory, requested_cursor, .. } => self.project_page_failed(&catalog_identity, &directory, requested_cursor),
            AgentServerMessage::ThreadListFailed { .. } => self.thread_paging.loading = false,
            AgentServerMessage::ThreadList { threads, requested_cursor, next_cursor } => {
                let threads = self.separate_neo_threads(threads);
                // A refreshed catalog is newer evidence than a cached activity event. In
                // particular, recover from a missed idle event instead of keeping its loader
                // alive forever. Legacy rows without catalog activity do not replace it.
                for thread in &threads {
                    if let Some(activity) = &thread.catalog_activity {
                        self.set_streaming(&thread.session_id, activity == "running");
                        self.note_activity(&thread.session_id, activity, thread.neo_completed);
                    }
                }
                let paging = &mut self.thread_paging;
                if requested_cursor.is_some() {
                    // An older page, asked for as the list neared its end.
                    paging.loading = false;
                    paging.extended = true;
                    paging.next = next_cursor;
                    self.threads.retain(|t| !threads.iter().any(|n| n.session_id == t.session_id));
                    self.threads.extend(threads);
                } else if paging.extended && !paging.fresh.get() {
                    // A refreshed head keeps the older pages already loaded, and their cursor.
                    let older: Vec<ThreadSummary> = self.threads.drain(..).filter(|t| !threads.iter().any(|n| n.session_id == t.session_id)).collect();
                    self.threads = threads;
                    self.threads.extend(older);
                } else {
                    paging.fresh.set(false);
                    paging.extended = false;
                    paging.loading = false;
                    paging.next = next_cursor;
                    self.threads = threads;
                }
                self.refresh_sessions_menu();
            }
            AgentServerMessage::ThreadCreated { session_id, directory, .. } => {
                if let Some(index) = self.pending_chat(directory.as_deref()) {
                    self.tabs[index].kind = TabKind::Agent { session: Some(session_id.clone()) };
                    self.tabs[index].project = None;
                    let prompt = self.tabs[index].pending_prompt.take().unwrap_or_default();
                    self.tabs[index].creating_since = None;
                    let session = self.sessions.entry(session_id.clone()).or_default();
                    session.selection = self.tabs[index].selection.clone().or_else(|| Some(self.composer.selection.clone()));
                    session.loaded = true;
                    // Follow the new conversation's stream before the first prompt goes out, so
                    // its streaming state, deltas and tool rows arrive live.
                    self.send_agent(AgentClientMessage::SwitchThread { session_id: session_id.clone() });
                    self.stream_owner.insert(session_id.clone(), session_id.clone());
                    self.send_agent(AgentClientMessage::ResumeStream { session_id: session_id.clone() });
                    if prompt.starts_with('/') {
                        if !self.send_new_goal(&session_id, &prompt) {
                            self.send_agent(AgentClientMessage::SlashCommand { session_id, text: prompt });
                        }
                    } else {
                        self.submit_prompt(&session_id, prompt);
                    }
                }
                self.refresh_threads();
            }
            AgentServerMessage::ThreadUpdated { session_id, title, pinned } => {
                if !self.update_thread_metadata(&session_id, title.as_deref(), pinned) && !self.families.is_child(&session_id) {
                    // The catalog also sends ThreadUpdated for chats created by another client.
                    self.refresh_threads();
                }
            }
            AgentServerMessage::HistoryChunk { session_id, messages, next_cursor } => {
                // A page requested before leaving a chat must not repopulate the closed view.
                if !self.sessions.contains_key(&session_id) {
                    self.prefetching.remove(&session_id);
                    return false;
                }
                // A read started before an edit cannot resurrect the removed turn.
                if self.sessions.get(&session_id).is_some_and(|s| !s.history_edits.pending.is_empty()) { return false; }
                // Task cards name their child sessions; seed the family so it can be walked.
                if !self.families.is_child(&session_id) && self.families.seed_from_history(&session_id, &messages) { self.fold_streams(); }
                self.prefetching.remove(&session_id);
                let mut messages = messages;
                identify_anonymous_rows(&mut messages);
                let id = session_id.clone();
                let active_neo = self.active_session().as_deref() == Some(id.as_str()) && self.is_neo_session(&id);
                let immediate = self.instant_crafting() && !self.is_neo_session(&id);
                let session = self.sessions.entry(session_id).or_default();
                session.first_history = Default::default();
                let older = session.loading_older;
                for message in &mut messages {
                    session.preserve_sender(message);
                    settle_task_card(&self.families, message, session.streaming);
                }
                for message in &messages {
                    if !older && session.consume_echo(message, immediate) && active_neo {
                        self.neo_lights.direct_send(&message.id);
                    }
                    session.note_snapshot(&id, message, &mut self.stream_pace);
                }
                if session.loading_older {
                    // Size the next page from this one (bytes per server message).
                    let bytes: usize = messages.iter().map(message_bytes).sum();
                    if bytes > 0 {
                        let next = (session.older_limit as usize * OLDER_PAGE_TARGET_BYTES / bytes).clamp(8, 64);
                        session.older_limit = next as u32;
                    }
                    session.loading_older = false;
                    let known: std::collections::HashSet<String> = session.messages.iter().map(|m| m.id.clone()).collect();
                    let mut older: Vec<HistoryMessage> = messages.into_iter().filter(|m| !known.contains(&m.id)).collect();
                    older.append(&mut session.messages);
                    session.messages = older;
                    session.invalidate_message_positions();
                    session.older_cursor = next_cursor;
                    // The page lands above the reader and the view stays on its row: the
                    // scroller holds a row, not an offset (`anchor.rs`), so whatever glide
                    // or coast is running carries straight on.
                    // Row offsets measured before the page are all off by its height.
                    session.question_tops.clear();
                    // And every row's index by its length: the live turn is found again.
                    session.rebase_live();
                } else if std::mem::take(&mut session.resync) && session.loaded && !messages.is_empty()
                    && !overlaps(&session.messages[..session.refresh_from.unwrap_or(session.messages.len()).min(session.messages.len())], &messages) {
                    // The window was away for more than a page: laid over what is loaded,
                    // this one would leave a hole between the two. The transcript starts
                    // again at the conversation's end, and everything before it (what was
                    // loaded included) pages in above as it is scrolled to.
                    session.restart_at(messages, next_cursor);
                } else {
                    // The page's order is the conversation's: rows that arrived in another
                    // order (a reply's empty text part ahead of its thinking) take it.
                    if !session.loaded && !session.messages.is_empty() && !overlaps(&session.messages, &messages) {
                        // A cold live tail can beat its older REST baseline.
                        messages.append(&mut session.messages);
                    }
                    if merge_head(&mut session.messages, messages) { session.structure += 1; }
                    session.invalidate_message_positions();
                    if !session.loaded && session.streaming && session.live_anchor.is_none() {
                        session.live_from = Some(session.messages.iter().rposition(|m| m.kind == HistoryMessageKind::User).unwrap_or(0));
                    }
                    session.rebase_live();
                    if !session.loaded { session.older_cursor = next_cursor; }
                    session.loaded = true;
                }
                // A refresh that waited for this older page (the two answers look alike).
                if !older { session.refresh_from = None; }
                self.mobile_outbox.overlay(&id, session);
                if older && session.resync { self.refresh_transcript(&id); }
                if !older { self.recover_neo_turn(&id); }
                // The next sub-agent chat waiting to be fetched ahead.
                self.preload_family_history();
            }
            AgentServerMessage::SessionHistoryEdited { session_id, error, messages, next_cursor } => {
                self.agent_history_edited(&session_id, error, messages, next_cursor);
            }
            AgentServerMessage::MessageUpdated { session_id, mut message, parent_message_id } => {
                // A snapshot on either connection may trail the live deltas for
                // this same part, even within one drain of the window inbox.
                let preserve_append = message.kind == HistoryMessageKind::Assistant
                    && (self.paired_neo_stream(&session_id) || self.cabinet_profile(&session_id).is_some());
                let local_echo = message.kind == HistoryMessageKind::User && self.active_session().as_deref() == Some(session_id.as_str()) && self.is_neo_session(&session_id);
                let immediate = message.kind == HistoryMessageKind::User && self.instant_crafting() && !self.is_neo_session(&session_id);
                if message.tool == "neo_task" && self.is_neo_session(&session_id) { self.refresh_neo_tasks(); }
                let live = self.session_live(&session_id);
                let session = self.sessions.entry(session_id.clone()).or_default();
                let part = message.id.clone();
                // Pruning old outputs emits tool updates too. History may not contain those
                // parts (settled traces are omitted or paged out); they are not new live rows.
                // Known parts still update in place, and history pages own historical inserts.
                if message.kind == HistoryMessageKind::Tool && message.created_at > 0
                    && session.message_position(&message.id).is_none()
                    && session.messages.iter().rev().find(|m| m.kind == HistoryMessageKind::User && m.created_at > 0)
                        .is_some_and(|prompt| message.created_at < prompt.created_at)
                {
                    return false;
                }
                if (message.kind == HistoryMessageKind::Assistant && !message.text.is_empty())
                    || (message.kind == HistoryMessageKind::Tool && matches!(message.status.as_str(), "running" | "pending")) {
                    session.thinking_phase = false;
                }
                // Some hosts echo before dequeue. Only the first insertion owns the lift;
                // immediate sends and subsequent acknowledgements don't.
                session.preserve_sender(&mut message);
                if session.consume_echo(&message, immediate) && local_echo {
                    self.neo_lights.direct_send(&message.id);
                    if self.mobile_outbox.ready && !session.streaming && !session.neo_stopped {
                        session.neo_waiting = Some((message.id.clone(), std::time::Instant::now()));
                    }
                }
                settle_task_card(&self.families, &mut message, session.streaming);
                let at = session.message_position(&message.id);
                let previous = at.map(|at| &session.messages[at]);
                if preserve_append && session.streaming && let Some(old) = previous.filter(|m| m.kind == HistoryMessageKind::Assistant) {
                    keep_streamed_text(old, &mut message);
                }
                if previous.is_none() && message.kind == HistoryMessageKind::System && message.title == "Goal Started" {
                    session.goal_notice = Some(slash::GoalNotice::new(message.id.clone()));
                }
                self.tools.prepare_symbol(&message);
                if let (Some(at), Some(previous)) = (at, previous)
                    && tools::just_succeeded(previous, &message)
                    && std::env::var("NEOISM_REDUCED_MOTION").as_deref() != Ok("1")
                {
                    let scale = self.ty.scale();
                    if self.focused_view && live && focus::last_turn_folded(session, at)
                        && focus::step(previous, at) && focus::step(&message, at)
                    {
                        if let Some(offset) = session.work_completion.get() { tools::hop(offset, scale); }
                    } else {
                        self.tools.hop_symbol(&message.id, scale);
                    }
                }
                let rebase = previous.is_none_or(|m| m.kind != message.kind);
                let reply = message.kind == HistoryMessageKind::Assistant && !message.text.is_empty()
                    && previous.is_none_or(|m| m.text != message.text);
                session.note_snapshot(&session_id, &message, &mut self.stream_pace);
                session.upsert_message(message);
                session.order_stream_parts(&part, parent_message_id);
                if rebase {
                    session.rebase_live();
                    self.recover_neo_turn(&session_id);
                }
                if reply { self.note_neo_reply(&session_id); }
            }
            AgentServerMessage::ContentDelta { session_id, message_id, text, kind, parent_message_id } => {
                if matches!(kind, ContentKind::Text) && !text.is_empty() { self.note_neo_reply(&session_id); }
                let portrait = if matches!(kind, ContentKind::Text) && (self.is_neo_session(&session_id) || self.cabinet_profile(&session_id).is_some()) {
                    self.active_session().filter(|id| id == &session_id)
                } else { None };
                let paired = portrait.is_some() && self.paired_neo_stream(&session_id);
                let session = self.sessions.entry(session_id).or_default();
                if matches!(kind, ContentKind::Text) && !text.is_empty() { session.thinking_phase = false; }
                if paired && !session.loaded { session.first_history.live_fragment = true; }
                let part = message_id.clone();
                *session.message_versions.entry(message_id.clone()).or_default() += 1;
                if let Some(at) = session.message_position(&message_id) {
                    let message = &mut session.messages[at];
                    // A reply or a thought growing keeps the row list as it is; anything else
                    // (tool output, or text short enough to still decide its row) may not.
                    let prose = matches!(message.kind, HistoryMessageKind::Assistant | HistoryMessageKind::Reasoning) && message.text.len() >= 32;
                    if !prose { session.structure += 1; }
                    message.text.push_str(&text);
                } else {
                    session.structure += 1;
                    // A delta can beat its tool snapshot. Don't render tool output as prose
                    // outside the collapsed work group while waiting for the snapshot.
                    let (kind, tool) = match kind {
                        ContentKind::Tool { name } => (HistoryMessageKind::Tool, name),
                        ContentKind::Reasoning => (HistoryMessageKind::Reasoning, String::new()),
                        _ => (HistoryMessageKind::Assistant, String::new()),
                    };
                    insert_new(&mut session.messages, HistoryMessage {
                        id: message_id, role: Role::Assistant, kind, author: None, sender: None, title: String::new(), text,
                        status: String::new(), tool, agent_kind: None, tool_batch_id: None, mcp: None,
                        composition_children: Vec::new(), output_kind: None, lang: String::new(), line_offset: None,
                        detail: String::new(), todos: Vec::new(), usage: None, attachments: Vec::new(), created_at: 0,
                    });
                    session.invalidate_message_positions();
                }
                session.order_stream_parts(&part, parent_message_id);
                if let Some(session_id) = portrait && session.streaming && session.loaded && !session.resync && let Some(m) = session.messages.last()
                    && m.id == part && m.kind == HistoryMessageKind::Assistant {
                    let version = session.message_versions[&part];
                    self.stream_pace.live_append = Some((session_id, part, version));
                    self.stream_pace.portrait_pending = true;
                }
            }
            AgentServerMessage::Compaction { session_id, phase, run_continues, .. } => {
                let ended = matches!(phase, neoism_protocol::agent::CompactionPhase::Ended);
                let session = self.sessions.entry(session_id.clone()).or_default();
                session.set_compacting(!ended);
                if ended {
                    if run_continues == Some(false) {
                        self.finish_session_turn(&session_id);
                    }
                    self.send_agent(AgentClientMessage::GetHistory { session_id, cursor: None, limit: Some(HEAD_PAGE) });
                }
            }
            AgentServerMessage::StreamingState { session_id, state, label } => {
                if !matches!(state, StreamingState::Idle | StreamingState::Compacting)
                    && self.sessions.get(&session_id).is_some_and(Session::neo_turn_settled) { return false; }
                if matches!(state, StreamingState::Thinking | StreamingState::Working)
                    && self.paired_neo_stream(&session_id)
                    && let Some(s) = self.sessions.get_mut(&session_id) {
                    s.paired_work_resumed();
                }
                // Tool/reasoning parts can emit a derived streaming verb after the turn
                // ended. They describe its timeline, not whether the catalog is at work.
                let streaming = !matches!(state, StreamingState::Idle)
                    && self.thread_activity.get(&session_id).is_none_or(|activity| {
                        // A confirmed queue start or recovered runtime can lead Neo's catalog.
                        (activity == "running" || (activity == "idle" && self.sidebar_neo(&session_id)))
                            && self.session_live(&session_id)
                    });
                if matches!(state, StreamingState::Compacting) {
                    self.sessions.entry(session_id.clone()).or_default().set_compacting(true);
                } else if let Some(session) = self.sessions.get_mut(&session_id) {
                    session.set_compacting(false);
                }
                // Compaction can run without a model turn. Preserve the underlying state.
                if matches!(state, StreamingState::Idle) { self.finish_session_turn(&session_id); }
                else if !matches!(state, StreamingState::Compacting) { self.set_streaming(&session_id, streaming); }
                if let Some(session) = self.sessions.get_mut(&session_id) {
                    session.thinking_phase = streaming && matches!(state, StreamingState::Thinking);
                    session.status = label;
                }
            }
            // The daemon reports a conversation's turn as catalog activity (`running` / `idle`).
            AgentServerMessage::CatalogActivity { session_id, activity, neo_completed } => {
                self.apply_catalog_activity(&session_id, &activity, neo_completed);
            }
            // A part was withdrawn (a retried step): its row goes.
            AgentServerMessage::PartRemoved { session_id, part_id } => {
                if let Some(session) = self.sessions.get_mut(&session_id) {
                    session.part_parents.remove(&part_id);
                    session.part_order_cache = None;
                    let before = session.messages.len();
                    session.messages.retain(|m| m.id != part_id);
                    if session.messages.len() != before { session.invalidate_message_positions(); session.structure += 1; session.rebase_live(); }
                }
            }
            AgentServerMessage::SessionIdle { session_id, .. } => {
                if let Some(s) = self.sessions.get_mut(&session_id) { s.neo_stopped = false; s.set_compacting(false); }
                self.finish_session_turn(&session_id);
                // The session stream and whole-family catalog are independent. Recover a
                // missed catalog idle event without hiding genuinely active background work.
                self.refresh_threads();
            },
            // The agent service (re)started its catalog: on a cold start it comes up after the
            // daemon, and whatever was asked before it did went unanswered. Ask again.
            AgentServerMessage::CatalogReset { .. } => {
                self.refresh_neo_tasks();
                // What the old catalog said was running is only still running if the new one
                // says so again.
                self.thread_activity.clear();
                self.neo_completed.clear();
                for session in self.sessions.values_mut() { session.set_retry_warning(None); }
                for thread in &mut self.threads {
                    thread.catalog_activity = None;
                    thread.busy = false;
                }
                self.background_jobs.clear();
                self.background_started.clear();
                self.background_job_versions.clear();
                self.families.catalog_reset();
                self.settle_task_cards();
                if self.catalog_asked.is_none_or(|at| at.elapsed() > std::time::Duration::from_secs(2)) {
                    self.catalog_asked = Some(std::time::Instant::now());
                    self.agent_connected();
                }
            }
            AgentServerMessage::ProviderState { session_id, context_limit, .. } => {
                if let Some(limit) = context_limit.filter(|l| *l > 0) { self.sessions.entry(session_id).or_default().context_limit = Some(limit); }
            }
            AgentServerMessage::SessionEvent { session_id, kind, properties } if matches!(kind.as_str(), "session.error" | "message.updated")
                && !self.is_neo_session(&session_id) && !self.sidebar_neo(&session_id) => {
                if kind == "session.error" {
                    if self.phone_crafting() { self.set_streaming(&session_id, false); }
                    else if let Some(session) = self.sessions.get_mut(&session_id) { session.crafting_wait = None; }
                }
                let shown = self.sessions.get_mut(&session_id)
                    .is_some_and(|session| session.show_failure(&kind, &properties));
                if kind == "message.updated" { return shown; }
            }
            AgentServerMessage::SessionEvent { session_id, kind, .. } if kind == "session.error" && (self.is_neo_session(&session_id) || self.sidebar_neo(&session_id)) => {
                if self.sidebar_neo(&session_id) {
                    self.neo.attention = Some(session_id.clone());
                    self.finished.remove(&session_id);
                }
                if let Some(s) = self.sessions.get_mut(&session_id) {
                    s.neo_waiting = None;
                    s.neo_stopped = s.streaming;
                }
            }
            AgentServerMessage::SessionEvent { session_id, kind, properties } if kind == "prompt.rejected" => {
                let Some(id) = properties["messageId"].as_str() else { return false };
                let Some(session) = self.sessions.get_mut(&session_id) else { return false };
                let Some(prompt) = session.pending_prompts.remove(id) else { return false };
                let draft = session.personal_drafts.remove(id);
                if let Some(at) = session.message_position(id) {
                    session.messages.remove(at);
                    session.invalidate_message_positions();
                    session.structure += 1;
                    session.rebase_live();
                }
                session.activity_reveal = session.activity_reveal.take().filter(|(message, _)| message != id);
                session.neo_waiting.take_if(|(message, _)| message == id);
                session.crafting_wait.take_if(|(message, _)| message == id);
                if let Some((tab_id, files)) = draft {
                    self.recover_personal_draft(&session_id, Some((tab_id, prompt.text, files)));
                }
                let reason = properties["message"].as_str().unwrap_or("The agent server rejected the prompt.");
                self.modal = Some(crate::ui::modal::Modal::notice("Message not sent", reason));
            }
            AgentServerMessage::SessionEvent { session_id, kind, properties }
                if kind == "session.status" && properties["status"]["type"] == "retry" => {
                let status = &properties["status"];
                if !self.session_live(&session_id) { return false; }
                let Some(session) = self.sessions.get_mut(&session_id) else { return false };
                let warning = status["attempt"].as_u64().filter(|&attempt| attempt >= 3).map(|attempt| {
                    let reason: String = status["message"].as_str().unwrap_or_default().trim().chars()
                        .take(180).map(|c| if c.is_control() { ' ' } else { c }).collect();
                    let reason = if reason.trim().is_empty() { "Provider request failed" } else { reason.trim() };
                    std::rc::Rc::from(format!("Retrying ({attempt}): {reason}"))
                });
                return session.set_retry_warning(warning);
            }
            AgentServerMessage::SessionEvent { session_id, kind, properties }
                if kind == "message.part.updated" && properties["part"]["type"] == "step-finish" => {
                return self.sessions.get_mut(&session_id).is_some_and(|session| session.set_retry_warning(None));
            }
            // These carry no state consumed by Rune, including the family and slash
            // handlers above. Keep unclassified events conservative, not ignored.
            AgentServerMessage::SessionEvent { .. }
            | AgentServerMessage::MessageStart { .. }
            | AgentServerMessage::MessageEnd { .. }
            | AgentServerMessage::ThreadSwitched { .. } => return false,
            _ => {}
        }
        true
    }
}

impl Session {
    fn set_retry_warning(&mut self, warning: Option<std::rc::Rc<str>>) -> bool {
        if self.retry_warning == warning { return false; }
        if self.retry_warning.is_some() != warning.is_some() { self.structure += 1; }
        self.retry_warning = warning;
        true
    }
}

fn message_bytes(message: &HistoryMessage) -> usize {
    message.text.len() + message.detail.len() + message.title.len()
        + message.composition_children.iter().map(message_bytes).sum::<usize>()
}

/// A reply's text part before any of it has arrived. The daemon creates it when the turn
/// starts, ahead of the thinking and tool rows it then lists before it.
pub(crate) fn peer_message_scene(app: &mut App) {
    app.focused_view = true;
    app.load_fixture("fixture-peer", "Subagent follow-up", r#"[
        {"id":"ask","kind":"User","role":"User","text":"Ask the subagent whether the directional sprite tests passed."},
        {"id":"reply","kind":"Assistant","role":"Assistant","text":"The subagent confirmed that all seven directional sprite tests passed."}
    ]"#);
    app.apply_agent(AgentServerMessage::MessageUpdated { session_id: "fixture-peer".into(), parent_message_id: None,
        message: serde_json::from_value(json!({"id":"msg_peer_neo","kind":"System","role":"System","tool":"neo_message",
            "title":"Agent message","author":"Neo","text":"All seven sprite tests passed."})).unwrap() });
    // Replay the old daemon's user-role envelopes: no bubbles or extra turns.
    for id in ["msg_peer_stored", "msg_peer_live"] {
        app.apply_agent(AgentServerMessage::MessageUpdated { session_id: "fixture-peer".into(), parent_message_id: None,
            message: serde_json::from_value(json!({"id":id,"kind":"User","role":"User",
                "text":r#"{"message":"Requested sprite checks: 7 passed, 0 failed.","sender_session_id":"ses_child","recipient_session_id":"ses_parent","wake":false}"#})).unwrap() });
    }
}

/// Workflow notices posted into a chat, as the agent server sends them: user-role messages.
pub(crate) fn workflow_notice_scene(app: &mut App) {
    app.load_fixture("fixture-workflow", "Parker fleet", r#"[
        {"id":"ask","kind":"User","role":"User","text":"Keep an eye on the fleet race check."},
        {"id":"reply","kind":"Assistant","role":"Assistant","text":"Will do. Its runs report here."}
    ]"#);
    for (id, text) in [
        ("msg_wf_started", r#"Workflow "Parker fleet hourly race check" started (attempt 1)."#),
        ("msg_wf_done", r#"Workflow "Parker fleet hourly race check" completed (attempt 1). Run chat: `ses_0a1b2c3d4e5f`."#),
        ("msg_wf_failed", r#"Workflow "Parker fleet hourly race check" failed (attempt 2). Run chat: `ses_9f8e7d6c5b4a`."#),
    ] {
        app.apply_agent(AgentServerMessage::MessageUpdated { session_id: "fixture-workflow".into(), parent_message_id: None,
            message: serde_json::from_value(json!({"id":id,"kind":"User","role":"User","author":WORKFLOW_AUTHOR,"text":text})).unwrap() });
    }
}

/// The author the agent server stamps on a workflow's conversation notice (`workflow.rs`).
const WORKFLOW_AUTHOR: &str = "Neoism Workflow";
/// A normalized workflow notice is a `System` row with this tool (`timeline::workflow_notice`).
pub(crate) const WORKFLOW_NOTICE: &str = "workflow_notice";

/// The agent server posts a workflow's start and finish into its target chat as a user
/// message: `Workflow "<name>" <status> (attempt <n>).`, then ` Run chat: \`<id>\`.` when the
/// run had its own chat. It is a notice, not a question: no bubble, turn or rail mark. Its
/// status goes in `status` and the run chat's ID in `detail`. Only that exact shape is taken,
/// since a prompt's author is a display name its sender picks.
fn normalize_workflow_notice(message: &mut HistoryMessage) {
    if message.kind != HistoryMessageKind::User || message.author.as_deref() != Some(WORKFLOW_AUTHOR)
        || !message.attachments.is_empty() { return; }
    let text = message.text.trim();
    // The notice's message event comes before its text part. Kept with its author, the part merges in.
    if !text.is_empty() && !text.starts_with("Workflow \"") { return; }
    let (summary, run) = match text.rsplit_once(" Run chat: `") {
        Some((summary, rest)) => match rest.strip_suffix("`.") {
            Some(id) if !id.is_empty() && id.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-')) => (summary, id),
            _ => return,
        },
        None => (text, ""),
    };
    let status = summary.strip_suffix(").").and_then(|head| head.rsplit_once(" (attempt "))
        .filter(|(_, attempt)| !attempt.is_empty() && attempt.chars().all(|c| c.is_ascii_digit()))
        .and_then(|(head, _)| head.rsplit_once(' ')).map(|(_, status)| status)
        .filter(|status| matches!(*status, "started" | "completed" | "failed"));
    let Some(status) = status.or(text.is_empty().then_some("")) else { return };
    let (summary, status, run) = (summary.to_owned(), status.to_owned(), run.to_owned());
    message.kind = HistoryMessageKind::System;
    message.role = Role::System;
    message.title = "Workflow".into();
    message.tool = WORKFLOW_NOTICE.into();
    message.text = summary;
    message.status = status;
    message.detail = run;
}

fn neo_message(message: &HistoryMessage) -> bool {
    message.kind == HistoryMessageKind::System && message.tool == "neo_message"
}

fn normalize_peer_message(message: &mut HistoryMessage) {
    if message.kind != HistoryMessageKind::User || !message.id.starts_with("msg_peer_") { return; }
    message.kind = HistoryMessageKind::System;
    message.role = Role::System;
    message.title = "Agent message".into();
    message.author = None;
    message.text = serde_json::from_str::<Value>(&message.text).ok()
        .and_then(|envelope| envelope.get("message").and_then(|body| body.as_str()).map(str::to_owned))
        .unwrap_or_else(|| "Internal agent message".into());
}

fn placeholder(message: &HistoryMessage) -> bool {
    matches!(message.role, Role::Assistant) && matches!(message.kind, HistoryMessageKind::Assistant) && message.text.is_empty() && message.tool.is_empty()
}

/// A row seen for the first time goes last, but ahead of a reply that has not started: the
/// thinking that arrives after the empty reply part is shown before it, as the history has it.
fn insert_new(messages: &mut Vec<HistoryMessage>, message: HistoryMessage) {
    let mut at = messages.len();
    if !placeholder(&message) && message.kind != HistoryMessageKind::User {
        while at > 0 && placeholder(&messages[at - 1]) { at -= 1; }
    }
    messages.insert(at, message);
}

/// Some server-generated system rows have no part ID (notably compaction notices).
/// Give them an identity relative to the preceding real row, rather than conflating
/// every anonymous notice or making them compete for the same held slot.
fn identify_anonymous_rows(rows: &mut [HistoryMessage]) {
    use std::hash::{Hash, Hasher};
    let mut anchor = String::new();
    let mut occurrence = 0;
    for row in rows {
        if !row.id.is_empty() {
            if !row.id.starts_with("history-anonymous:") { anchor = row.id.clone(); occurrence = 0; }
            continue;
        }
        let mut hash = std::collections::hash_map::DefaultHasher::new();
        row.text.hash(&mut hash);
        row.title.hash(&mut hash);
        row.id = format!("history-anonymous:{anchor}:{}:{occurrence}", hash.finish());
        occurrence += 1;
    }
}

/// Whether any row of `page` is one the transcript already holds.
fn overlaps(messages: &[HistoryMessage], page: &[HistoryMessage]) -> bool {
    let held: std::collections::HashSet<&str> = messages.iter().map(|m| m.id.as_str()).collect();
    page.iter().any(|m| held.contains(m.id.as_str()))
}

/// A history page is read from the store a moment before or after the stream's events for
/// the same reply: its copy of a reply still being written can be shorter than what has
/// streamed. The text never goes back to it (the words after would be appended to less than
/// what came before them).
fn keep_streamed_text(old: &HistoryMessage, new: &mut HistoryMessage) {
    if matches!(new.kind, HistoryMessageKind::Assistant | HistoryMessageKind::Reasoning) && new.tool.is_empty()
        && old.text.len() > new.text.len() && old.text.starts_with(new.text.as_str()) {
        new.text = old.text.clone();
    }
}

/// Head refresh (the GPUiX `mergeHistoryHead` contract): rows the page knows take its copies
/// and its order, in the places those rows held; rows it doesn't know stay where they were;
/// rows new with the page land after the row the page puts before them. Returns whether any
/// row moved or arrived.
fn merge_head(messages: &mut Vec<HistoryMessage>, mut page: Vec<HistoryMessage>) -> bool {
    identify_anonymous_rows(messages);
    identify_anonymous_rows(&mut page);
    // Compaction refreshes can repeat a part ID. Keep its first position and latest
    // snapshot, as a normal MessageUpdated would, before assigning held-row slots.
    let mut unique = Vec::<HistoryMessage>::with_capacity(page.len());
    let mut positions = std::collections::HashMap::<String, usize>::new();
    for message in page {
        if let Some(&at) = positions.get(&message.id) { unique[at] = message; }
        else { positions.insert(message.id.clone(), unique.len()); unique.push(message); }
    }
    let page = unique;
    let mut seen = std::collections::HashSet::new();
    let before = messages.len();
    messages.retain(|m| seen.insert(m.id.clone()));
    let deduplicated = messages.len() != before;
    if messages.is_empty() {
        *messages = page;
        return false;
    }
    let paged: std::collections::HashSet<&str> = page.iter().map(|m| m.id.as_str()).collect();
    let slots: Vec<usize> = messages.iter().enumerate().filter(|(_, m)| paged.contains(m.id.as_str())).map(|(i, _)| i).collect();
    let held: std::collections::HashSet<String> = slots.iter().map(|i| messages[*i].id.clone()).collect();
    let mut moved = deduplicated;
    let mut slot = slots.iter();
    let mut arrivals: Vec<(Option<String>, HistoryMessage)> = Vec::new();
    let mut previous: Option<String> = None;
    let streamed: std::collections::HashMap<String, HistoryMessage> = messages.iter().filter(|m| held.contains(&m.id) && !m.text.is_empty()
        && matches!(m.kind, HistoryMessageKind::Assistant | HistoryMessageKind::Reasoning)).map(|m| (m.id.clone(), m.clone())).collect();
    for mut message in page {
        let id = message.id.clone();
        if held.contains(&id) {
            let at = *slot.next().expect("one slot per held row");
            moved |= messages[at].id != id;
            if let Some(old) = streamed.get(&id) { keep_streamed_text(old, &mut message); }
            messages[at] = message;
        } else {
            arrivals.push((previous.clone(), message));
        }
        previous = Some(id);
    }
    for (after, message) in arrivals {
        moved = true;
        let at = match after.and_then(|id| messages.iter().position(|m| m.id == id)) {
            Some(index) => index + 1,
            // The page starts with it: ahead of the page's first held row, else last.
            None => slots.first().copied().unwrap_or(messages.len()),
        };
        messages.insert(at.min(messages.len()), message);
    }
    // A reconnect can recover a durable assistant error after only the
    // ID-less queue error reached the live stream. Keep the durable row.
    if messages.iter().any(|m| m.id.starts_with("session-error:")) {
        moved |= outcome::remove_superseded_failures(messages);
    }
    moved
}

pub(crate) fn title_case(model: &str) -> String {
    model.split('/').map(|part| part.split('-').map(|w| {
        let mut c = w.chars();
        c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default()
    }).collect::<Vec<_>>().join("-")).collect::<Vec<_>>().join("/")
}

#[cfg(test)]
mod message_lookup_tests {
    use super::*;
    use neoism_protocol::agent::ContentKind;

    #[test]
    fn user_image_parts_keep_caption_and_all_photos_until_history_refresh() {
        let mut session = Session::default();
        let caption: HistoryMessage = serde_json::from_value(json!({
            "id":"prompt", "role":"User", "kind":"User", "text":"Look at these photos"
        })).unwrap();
        session.upsert_message(caption.clone());
        for filename in ["one.png", "two.png", "one.png"] {
            let image = serde_json::from_value(json!({
                "id":"prompt", "role":"User", "kind":"User", "text":"",
                "attachments":[{"filename":filename, "url":format!("file:///tmp/{filename}"), "mime":"image/png"}]
            })).unwrap();
            session.upsert_message(image);
            assert_eq!(session.messages[0].text, caption.text);
        }
        session.upsert_message(caption);
        assert_eq!(session.messages.len(), 1);
        let photos: Vec<_> = session.messages[0].attachments.iter().map(|a| a.filename.as_str()).collect();
        assert_eq!(photos, ["one.png", "two.png"]);
    }

    fn row(id: &str, text: &str) -> HistoryMessage {
        serde_json::from_value(json!({"id":id,"role":"Assistant","kind":"Assistant","text":text})).unwrap()
    }

    fn update(app: &mut App, id: &str, text: &str) {
        app.apply_agent(AgentServerMessage::MessageUpdated {
            session_id: "indexed".into(), message: row(id, text), parent_message_id: None,
        });
    }

    fn delta(app: &mut App, id: &str, text: &str) {
        app.apply_agent(AgentServerMessage::ContentDelta {
            session_id: "indexed".into(), message_id: id.into(), text: text.into(),
            kind: ContentKind::Text, parent_message_id: None,
        });
    }

    fn indexed_app() -> App {
        let mut app = App::new();
        // History for a closed session is intentionally discarded.
        app.open_conversation("indexed");
        app
    }

    fn history(app: &mut App, rows: Vec<HistoryMessage>) {
        app.apply_agent(AgentServerMessage::HistoryChunk {
            session_id: "indexed".into(), messages: rows, next_cursor: None,
        });
    }

    fn texts(app: &App) -> Vec<(&str, &str)> {
        app.sessions["indexed"].messages.iter().map(|m| (m.id.as_str(), m.text.as_str())).collect()
    }

    #[test]
    fn fork_requires_explicit_confirmation() {
        use crate::ui::modal::Action;
        let mut app = App::new();
        app.fork_at("source", "message");
        assert!(app.fork_pending.is_none());
        let modal = app.modal.as_ref().unwrap();
        let default = modal.buttons[modal.selected].action;
        assert_eq!(default, Action::Close);
        app.run_modal_action(default);
        assert!(app.fork_pending.is_none());
        app.fork_at("other", "message");
        app.run_modal_action(Action::ConfirmFork);
        assert_eq!(app.fork_pending.as_ref().unwrap().0, "other");
    }

    #[test]
    fn indexed_mutations_follow_older_prepend_and_same_length_head_reorder() {
        let mut app = indexed_app();
        history(&mut app, vec![row("a", "a"), row("b", "b")]);
        delta(&mut app, "a", "1"); // Warm the old positions.
        app.sessions.get_mut("indexed").unwrap().loading_older = true;
        history(&mut app, vec![row("older", "old")]);
        update(&mut app, "b", "updated b");
        delta(&mut app, "a", "2");
        assert_eq!(texts(&app), [("older", "old"), ("a", "a12"), ("b", "updated b")]);
        history(&mut app, vec![row("b", "updated b"), row("a", "a12")]);
        delta(&mut app, "a", "3");
        update(&mut app, "b", "full b");
        assert_eq!(texts(&app), [("older", "old"), ("b", "full b"), ("a", "a123")]);
    }

    #[test]
    fn indexed_mutations_survive_removal_id_reuse_and_restart() {
        let mut app = indexed_app();
        history(&mut app, vec![row("a", "a"), row("b", "b"), row("c", "c")]);
        delta(&mut app, "b", "1");
        app.apply_agent(AgentServerMessage::PartRemoved { session_id: "indexed".into(), part_id: "a".into() });
        delta(&mut app, "b", "2");
        update(&mut app, "a", "reused");
        delta(&mut app, "a", "!");
        assert_eq!(texts(&app), [("b", "b12"), ("c", "c"), ("a", "reused!")]);
        // Same count, different identities and positions. A disconnected head refresh
        // takes restart_at, discarding the previously indexed rows.
        app.sessions.get_mut("indexed").unwrap().resync = true;
        history(&mut app, vec![row("x", "x"), row("y", "y"), row("z", "z")]);
        update(&mut app, "a", "new incarnation");
        delta(&mut app, "y", "!");
        assert_eq!(texts(&app), [("x", "x"), ("y", "y!"), ("z", "z"), ("a", "new incarnation")]);
    }

    #[test]
    fn fixture_replacement_and_placeholder_insertion_update_the_right_rows() {
        let mut app = indexed_app();
        history(&mut app, vec![row("a", "a"), row("b", "b")]);
        delta(&mut app, "a", "1");
        let fixture = serde_json::to_string(&vec![row("b", "fixture b"), row("a", "fixture a")]).unwrap();
        app.load_fixture("indexed", "Index replacement", &fixture);
        delta(&mut app, "a", "!");
        update(&mut app, "b", "full b");
        update(&mut app, "empty", "");
        update(&mut app, "new", "before placeholder");
        delta(&mut app, "empty", "reply");
        assert_eq!(texts(&app), [("b", "full b"), ("a", "fixture a!"), ("new", "before placeholder"), ("empty", "reply")]);
    }

    #[test]
    fn indexed_updates_follow_hidden_echo_and_queue_consumption() {
        let mut app = indexed_app();
        history(&mut app, vec![row("answer", "answer")]);
        app.submit_prompt("indexed", "queued echo".into());
        let echo = app.sessions["indexed"].pending_prompts.values().next().unwrap().clone();
        delta(&mut app, "answer", "1");
        // Admission hides the optimistic bubble; later consumption reinserts it.
        app.sessions.get_mut("indexed").unwrap().hide_pending_prompts(|_| true);
        delta(&mut app, "answer", "2");
        app.apply_agent(AgentServerMessage::SessionEvent {
            session_id: "indexed".into(), kind: "session.queue.updated".into(),
            properties: json!({"action":"dequeue", "messageID":echo.id, "queue":{"count":0}}),
        });
        let mut confirmed = echo.clone();
        confirmed.text = "confirmed echo".into();
        app.apply_agent(AgentServerMessage::MessageUpdated {
            session_id: "indexed".into(), message: confirmed, parent_message_id: None,
        });
        delta(&mut app, "answer", "3");
        assert_eq!(texts(&app), [("answer", "answer123"), (echo.id.as_str(), "confirmed echo")]);
    }
}

#[cfg(test)]
mod prompt_queue_tests {
    use super::*;

    #[test]
    fn idle_sends_echo_immediately_but_server_queued_sends_wait_for_consumption() {
        let mut app = App::new();
        app.load_fixture("queue", "Admission race", "[]");
        app.submit_prompt("queue", "An ordinary idle send".into());
        assert_eq!(app.sessions["queue"].messages.len(), 1);
        let confirmed = app.sessions["queue"].messages[0].clone();
        app.apply_agent(AgentServerMessage::MessageUpdated {
            session_id: "queue".into(), message: confirmed.clone(), parent_message_id: None,
        });
        assert_eq!(app.sessions["queue"].messages.len(), 1);

        app.submit_prompt("queue", "The server is busy before this client knows".into());
        assert_eq!(app.sessions["queue"].messages.len(), 2);
        let raced = app.sessions["queue"].messages[1].clone();
        app.apply_agent(AgentServerMessage::SessionEvent {
            session_id: "queue".into(), kind: "session.queue.updated".into(),
            properties: json!({"action":"enqueue", "request":{"messageId":raced.id}, "queue":{"count":1}}),
        });
        assert_eq!(app.sessions["queue"].messages.len(), 1, "an authoritative queue snapshot must retract the unconsumed echo");
        let mut reply = confirmed.clone();
        reply.id = "current-reply".into();
        reply.role = Role::Assistant;
        reply.kind = HistoryMessageKind::Assistant;
        reply.text = "Finish the active turn first".into();
        app.apply_agent(AgentServerMessage::MessageUpdated { session_id: "queue".into(), message: reply, parent_message_id: None });
        app.apply_agent(AgentServerMessage::SessionEvent {
            session_id: "queue".into(), kind: "session.queue.updated".into(),
            properties: json!({"action":"dequeue", "messageId":raced.id, "queue":{"count":0}}),
        });
        let ids: Vec<_> = app.sessions["queue"].messages.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(ids, [confirmed.id.as_str(), "current-reply", raced.id.as_str()]);
    }

    #[test]
    fn queued_prompts_enter_the_transcript_only_when_consumed_and_in_consumption_order() {
        let mut app = App::new();
        app.load_fixture("queue", "Queued turns", r#"[{"id":"old-reply","role":"Assistant","kind":"Assistant","text":""}]"#);
        app.sessions.get_mut("queue").unwrap().streaming = true;
        app.submit_prompt("queue", "First steer".into());
        app.submit_prompt("queue", "Second steer".into());
        let first = app.sessions["queue"].pending_prompts.values().find(|p| p.text == "First steer").unwrap().clone();
        let second = app.sessions["queue"].pending_prompts.values().find(|p| p.text == "Second steer").unwrap().clone();
        let event = |action: &str, id: &str, count| AgentServerMessage::SessionEvent {
            session_id: "queue".into(), kind: "session.queue.updated".into(),
            properties: json!({"action": action, "request": {"messageId": id}, "queue": {"count": count}}),
        };
        app.apply_agent(event("enqueue", &first.id, 2));
        app.apply_agent(AgentServerMessage::SessionEvent {
            session_id: "queue".into(), kind: "session.prompt.admitted".into(),
            properties: json!({"request": {"messageId": first.id}}),
        });
        assert_eq!(app.sessions["queue"].messages.len(), 1, "admission and queue snapshots must not create a bubble");

        // Consumption, not submission order, decides where the bubble belongs. Keep the
        // old reply's placeholder ahead of it so a late final chunk cannot cross turns.
        app.apply_agent(event("dequeue", &second.id, 1));
        let ids = |app: &App| app.sessions["queue"].messages.iter().map(|m| m.id.clone()).collect::<Vec<_>>();
        assert_eq!(ids(&app), vec!["old-reply".to_owned(), second.id.clone()]);
        let update = |message| AgentServerMessage::MessageUpdated { session_id: "queue".into(), message, parent_message_id: None };
        app.apply_agent(update(second.clone()));
        assert_eq!(app.sessions["queue"].messages.len(), 2, "the server echo must merge with the dequeued row");
        let mut old_reply = app.sessions["queue"].messages[0].clone();
        old_reply.text = "The old turn's final output".into();
        app.apply_agent(update(old_reply));
        let mut next_reply = app.sessions["queue"].messages[0].clone();
        next_reply.id = "next-reply".into();
        next_reply.text = "Answer to the consumed steer".into();
        app.apply_agent(update(next_reply));
        // A real user part may beat the dequeue event. Neither event may duplicate it.
        app.apply_agent(update(first.clone()));
        app.apply_agent(event("dequeue", &first.id, 0));
        assert_eq!(ids(&app), vec!["old-reply".to_owned(), second.id, "next-reply".to_owned(), first.id]);
        assert!(app.sessions["queue"].pending_prompts.is_empty());

        app.submit_prompt("queue", "Cleared steer".into());
        let cleared = app.sessions["queue"].pending_prompts.keys().next().unwrap().clone();
        app.apply_agent(event("clear", "", 0));
        app.apply_agent(event("dequeue", &cleared, 0));
        assert_eq!(app.sessions["queue"].messages.len(), 4, "a cleared steer must not become a transcript message");
    }
}

#[cfg(test)]
mod cache_tests {
    use super::*;
    #[test]
    fn prompt_rejection_removes_only_the_failed_echo_and_shows_the_reason() {
        let mut app = App::new();
        app.load_fixture("rejected", "Rejected", "[]");
        app.submit_prompt("rejected", "First".into());
        app.submit_prompt("rejected", "Second".into());
        let session = &app.sessions["rejected"];
        let id = session.messages.iter().find(|m| m.text == "Second").unwrap().id.clone();
        assert!(app.apply_agent(AgentServerMessage::SessionEvent {
            session_id: "rejected".into(),
            kind: "prompt.rejected".into(),
            properties: serde_json::json!({ "messageId": id, "message": "HTTP 413" }),
        }));
        let session = &app.sessions["rejected"];
        assert!(!session.pending_prompts.contains_key(&id));
        assert!(session.messages.iter().all(|m| m.id != id));
        assert!(session.messages.iter().any(|m| m.text == "First"));
        assert_eq!(app.modal.as_ref().unwrap().body, "HTTP 413");
    }

    #[test]
    fn neo_peer_message_is_visible_without_adding_a_user_turn() {
        let mut app = App::new();
        peer_message_scene(&mut app);
        let messages = &app.sessions["fixture-peer"].messages;
        assert_eq!(messages.iter().filter(|m| m.kind == HistoryMessageKind::User).count(), 1);
        for (i, message) in messages.iter().enumerate().filter(|(_, m)| m.id.starts_with("msg_peer_")) {
            assert_eq!(tools::visible(message, i, 0), message.id == "msg_peer_neo");
        }
        assert_eq!(messages.iter().filter(|m| neo_message(m)).count(), 1);
    }

    #[test]
    fn workflow_notices_are_system_rows_with_their_run_chat_not_user_bubbles() {
        let user = |id: &str, author: Option<&str>, text: &str| serde_json::from_value::<HistoryMessage>(
            json!({"id":id,"role":"User","kind":"User","author":author,"text":text})).unwrap();
        let mut app = App::new();
        workflow_notice_scene(&mut app);
        let session = &app.sessions["fixture-workflow"];
        let done = session.messages.iter().find(|m| m.id == "msg_wf_done").unwrap();
        assert_eq!((done.kind, done.tool.as_str(), done.status.as_str()), (HistoryMessageKind::System, WORKFLOW_NOTICE, "completed"));
        assert_eq!(done.text, r#"Workflow "Parker fleet hourly race check" completed (attempt 1)."#);
        assert_eq!(done.detail, "ses_0a1b2c3d4e5f");
        let started = session.messages.iter().find(|m| m.id == "msg_wf_started").unwrap();
        assert_eq!((started.status.as_str(), started.detail.as_str()), ("started", ""));
        assert!(tools::visible(done, 2, 0), "the notice shows like a location notice");
        // No question-rail mark, live turn boundary or undo target.
        assert_eq!(session.messages.iter().filter(|m| m.kind == HistoryMessageKind::User).count(), 1);

        // Live: the bare message event and its text part merge, in either order.
        for (first, second) in [("", "Workflow \"W\" failed (attempt 3). Run chat: `ses_x`."), ("Workflow \"W\" failed (attempt 3). Run chat: `ses_x`.", "")] {
            app.load_fixture("live", "Live", "[]");
            for text in [first, second] {
                app.apply_agent(AgentServerMessage::MessageUpdated { session_id: "live".into(), parent_message_id: None,
                    message: user("msg_live", Some(WORKFLOW_AUTHOR), text) });
            }
            let notice = &app.sessions["live"].messages[0];
            assert_eq!((notice.kind, notice.text.as_str(), notice.status.as_str(), notice.detail.as_str()),
                (HistoryMessageKind::System, "Workflow \"W\" failed (attempt 3).", "failed", "ses_x"));
        }

        // A person's message, or a borrowed author on free text, stays a question.
        app.apply_agent(AgentServerMessage::HistoryChunk { session_id: "live".into(), next_cursor: None, messages: vec![
            user("plain", None, "Workflow \"W\" completed (attempt 1)."),
            user("spoof", Some(WORKFLOW_AUTHOR), "hello"),
            user("bad-id", Some(WORKFLOW_AUTHOR), "Workflow \"W\" completed (attempt 1). Run chat: `a b`."),
            user("history", Some(WORKFLOW_AUTHOR), "Workflow \"W\" started (attempt 1)."),
        ] });
        let kinds: Vec<_> = app.sessions["live"].messages.iter().map(|m| (m.id.as_str(), m.kind)).collect();
        assert!(kinds.contains(&("plain", HistoryMessageKind::User)));
        assert!(kinds.contains(&("spoof", HistoryMessageKind::User)));
        assert!(kinds.contains(&("bad-id", HistoryMessageKind::User)));
        assert!(kinds.contains(&("history", HistoryMessageKind::System)));
    }

    #[test]
    fn opening_a_workflow_run_chat_selects_its_conversation() {
        let mut app = App::new();
        workflow_notice_scene(&mut app);
        let run = app.sessions["fixture-workflow"].messages.iter().find(|m| m.id == "msg_wf_done").unwrap().detail.clone();
        app.open_conversation(&run);
        assert_eq!(app.active_tab().kind, TabKind::Agent { session: Some(run) });
    }

    #[test]
    fn compaction_notices_without_ids_keep_their_separate_positions() {
        let row = |id: &str, text: &str| serde_json::from_value::<HistoryMessage>(json!({"id":id,"role":"System","kind":"System","text":text})).unwrap();
        let page = vec![row("reply", "reply"), row("", "Compacting"), row("compact1", "summary"), row("", "Compacting"), row("compact2", "summary")];
        let mut rows = Vec::new();
        merge_head(&mut rows, page.clone());
        merge_head(&mut rows, page);
        assert_eq!(rows.len(), 5);
        assert_ne!(rows[1].id, rows[3].id);
        assert_eq!(rows[2].id, "compact1");
        assert_eq!(rows[4].id, "compact2");
    }

    #[test]
    fn repeated_compaction_rows_merge_once_without_losing_unpaged_history() {
        let row = |id: &str, text: &str| serde_json::from_value::<HistoryMessage>(json!({"id":id,"role":"Assistant","kind":"Assistant","text":text})).unwrap();
        let mut rows = vec![row("older", "old"), row("summary", "before"), row("tail", "tail")];
        merge_head(&mut rows, vec![row("summary", "partial"), row("summary", "finished"), row("new", "first"), row("new", "last")]);
        assert_eq!(rows.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(), ["older", "summary", "new", "tail"]);
        assert_eq!(rows[1].text, "finished");
        assert_eq!(rows[2].text, "last");
    }

    #[test]
    fn compaction_activity_ends_without_stopping_a_continuing_turn() {
        use neoism_protocol::agent::CompactionPhase;
        let mut app = App::new();
        app.sessions.entry("s".into()).or_default().streaming = true;
        for phase in [CompactionPhase::Started, CompactionPhase::Delta] {
            app.apply_agent(AgentServerMessage::Compaction { session_id: "s".into(), phase, run_continues: None, text: None, reason: None });
            assert_eq!(app.activity_state("s"), Some(activity::State::Compacting));
        }
        app.apply_agent(AgentServerMessage::Compaction { session_id: "s".into(), phase: CompactionPhase::Ended, run_continues: Some(true), text: None, reason: None });
        assert_ne!(app.activity_state("s"), Some(activity::State::Compacting));
        assert!(app.sessions["s"].streaming);
    }

    #[test]
    fn late_thinking_precedes_its_streaming_reply_without_crossing_steps() {
        let mut app = App::new();
        let delta = |app: &mut App, id: &str, parent: &str, kind, text: &str| app.apply_agent(AgentServerMessage::ContentDelta {
            session_id: "s".into(), message_id: id.into(), parent_message_id: Some(parent.into()), kind, text: text.into(),
        });
        use neoism_protocol::agent::ContentKind;
        delta(&mut app, "earlier", "step1", ContentKind::Text, "Previous reply");
        delta(&mut app, "reply", "step2", ContentKind::Text, "Already streaming");
        delta(&mut app, "thinking", "step2", ContentKind::Reasoning, "Planning");
        let order = |app: &App| app.sessions["s"].messages.iter().map(|m| m.id.as_str()).collect::<Vec<_>>().join(",");
        assert_eq!(order(&app), "earlier,thinking,reply");
        let structure = app.sessions["s"].structure;
        delta(&mut app, "reply", "step2", ContentKind::Text, " more text");
        assert_eq!(order(&app), "earlier,thinking,reply");
        assert!(app.sessions["s"].structure >= structure);
    }

    #[test]
    fn streaming_order_rechecks_late_parent_bindings_and_reloaded_history() {
        use neoism_protocol::agent::ContentKind;
        let mut app = App::new();
        let delta = |app: &mut App, id: &str, parent: &str, kind, text: &str| app.apply_agent(AgentServerMessage::ContentDelta {
            session_id: "s".into(), message_id: id.into(), parent_message_id: Some(parent.into()), kind, text: text.into(),
        });
        let text = "A sufficiently long streaming part whose text already has a stable row. ";
        delta(&mut app, "reply", "step1", ContentKind::Text, text);
        delta(&mut app, "thinking", "step2", ContentKind::Reasoning, text);
        delta(&mut app, "reply", "step1", ContentKind::Text, "more");
        let order = |app: &App| app.sessions["s"].messages.iter().map(|m| m.id.as_str()).collect::<Vec<_>>().join(",");
        assert_eq!(order(&app), "reply,thinking");
        delta(&mut app, "thinking", "step1", ContentKind::Reasoning, "continued");
        assert_eq!(order(&app), "thinking,reply");

        // A history refresh may replace the ordering without changing IDs or row count.
        let mut page = app.sessions["s"].messages.clone();
        page.reverse();
        app.sessions.get_mut("s").unwrap().restart_at(page, None);
        delta(&mut app, "reply", "step1", ContentKind::Text, " after reload");
        assert_eq!(order(&app), "thinking,reply");
        assert!(app.sessions["s"].messages[1].text.ends_with("more after reload"));
    }

    #[test]
    fn unchanged_history_keeps_other_message_versions() {
        let message: HistoryMessage = serde_json::from_value(json!({"id":"a", "role":"Assistant", "kind":"Assistant", "text":"first"})).unwrap();
        let mut session = Session::default();
        session.note_message(&message);
        session.messages.push(message.clone());
        let version = session.message_versions["a"];
        session.note_message(&message);
        assert_eq!(session.message_versions["a"], version);
        let mut changed = message.clone();
        changed.status = "Build · model".into();
        session.note_message(&changed);
        assert_eq!(session.message_versions["a"], version + 1);
        let mut other = message; other.id = "b".into();
        session.note_message(&other);
        assert_eq!(session.message_versions["a"], version + 1);
    }

    fn tool(id: &str, status: &str, detail: &str) -> HistoryMessage {
        serde_json::from_value(json!({"id": id, "role": "Assistant", "kind": "Tool", "tool": "bash", "title": "Bash", "status": status, "detail": detail})).unwrap()
    }

    #[test]
    fn old_tool_updates_do_not_append_to_the_live_tail_after_a_send() {
        let mut app = App::new();
        let prompt = |id: &str, at: u64| -> HistoryMessage {
            serde_json::from_value(json!({"id": id, "role": "User", "kind": "User", "text": id, "created_at": at})).unwrap()
        };
        let mut known = tool("known-old-tool", "completed", "original");
        known.created_at = 110;
        let session = app.sessions.entry("s".into()).or_default();
        session.loaded = true;
        session.messages = vec![prompt("old-prompt", 100), known.clone(), prompt("last-prompt", 200)];
        session.live_from = Some(2);
        session.live_anchor = Some("last-prompt".into());
        app.submit_prompt("s", "next question".into());
        app.set_streaming("s", true);
        let before = app.sessions["s"].messages.clone();
        let update = |app: &mut App, message: HistoryMessage| app.apply_agent(AgentServerMessage::MessageUpdated {
            session_id: "s".into(), message, parent_message_id: Some("old-step".into()),
        });
        // Pruning fans out updates for old parts absent from the loaded, settled history.
        for i in 0..10 {
            let mut old = tool(&format!("pruned-{i}"), "completed", "pruned output");
            old.created_at = 120 + i;
            assert!(!update(&mut app, old));
        }
        assert_eq!(app.sessions["s"].messages, before);
        // An old part already loaded is updated, not dropped or moved to the tail.
        known.detail = "updated output".into();
        update(&mut app, known.clone());
        assert_eq!(app.sessions["s"].messages[1], known);
        // A current tool can first arrive already completed; a missing timestamp is not
        // evidence of an old part either. Both must still become visible live rows.
        for (id, at) in [("current-tool", 300), ("untimed-tool", 0)] {
            let mut current = tool(id, "completed", "current output");
            current.created_at = at;
            update(&mut app, current);
        }
        let session = &app.sessions["s"];
        let shown: Vec<_> = session.messages.iter().enumerate()
            .filter(|(i, m)| tools::visible(m, *i, session.live_from.unwrap()))
            .filter(|(_, m)| m.kind == HistoryMessageKind::Tool)
            .map(|(_, m)| m.id.as_str()).collect();
        assert_eq!(shown, ["current-tool", "untimed-tool"]);
    }

    #[test]
    fn any_change_to_a_message_bumps_its_revision() {
        let mut app = App::new();
        let update = |app: &mut App, message: HistoryMessage| app.apply_agent(AgentServerMessage::MessageUpdated { session_id: "s".into(), message, parent_message_id: None });
        update(&mut app, tool("t", "running", ""));
        let first = app.sessions["s"].message_versions["t"];
        // A tool row draws its detail too: a change there alone is a new revision.
        update(&mut app, tool("t", "running", "line one"));
        assert_eq!(app.sessions["s"].message_versions["t"], first + 1);
        update(&mut app, tool("t", "running", "line one"));
        assert_eq!(app.sessions["s"].message_versions["t"], first + 1);
    }

    #[test]
    fn a_growing_reply_keeps_the_row_list_and_a_new_row_recomputes_it() {
        let mut app = App::new();
        let delta = |app: &mut App, text: &str| app.apply_agent(AgentServerMessage::ContentDelta {
            session_id: "s".into(), message_id: "a".into(), parent_message_id: None, kind: neoism_protocol::agent::ContentKind::Text, text: text.into(),
        });
        delta(&mut app, "The scheduler presents on the display clock. ");
        let key = |app: &App| { let s = &app.sessions["s"]; (s.structure, s.messages.len(), usize::MAX, false, false) };
        let rows = app.sessions["s"].row_items(key(&app));
        assert_eq!(*rows, vec![timeline::RowItem::Message(0)]);
        // More text for the same reply: same key, the very same list.
        delta(&mut app, "It never busy-waits.");
        assert!(std::rc::Rc::ptr_eq(&rows, &app.sessions["s"].row_items(key(&app))));
        // A tool call arrives: a new key and a new list.
        app.apply_agent(AgentServerMessage::MessageUpdated { session_id: "s".into(), message: tool("t", "running", ""), parent_message_id: None });
        let next = app.sessions["s"].row_items((key(&app).0, 2, 0, false, false));
        assert_eq!(*next, vec![timeline::RowItem::Message(0), timeline::RowItem::Message(1)]);
        // Its status changing may fold or unfold rows: the key moves again.
        let structure = app.sessions["s"].structure;
        app.apply_agent(AgentServerMessage::MessageUpdated { session_id: "s".into(), message: tool("t", "completed", ""), parent_message_id: None });
        assert!(app.sessions["s"].structure > structure);
    }

    #[test]
    fn older_history_loading_above_never_puts_finished_turns_in_the_live_window() {
        let mut app = App::new();
        let message = |id: &str, kind: &str, role: &str| -> HistoryMessage { serde_json::from_value(json!({"id": id, "role": role, "kind": kind, "text": id})).unwrap() };
        let session = app.sessions.entry("s".into()).or_default();
        session.loaded = true;
        session.messages = vec![message("old-prompt", "User", "User"), message("old-tool", "Tool", "Assistant"), message("old-answer", "Assistant", "Assistant"), message("prompt", "User", "User")];
        // A turn starts: its trace is live from its prompt.
        app.apply_agent(AgentServerMessage::StreamingState { session_id: "s".into(), state: neoism_protocol::agent::StreamingState::Working, label: None });
        app.apply_agent(AgentServerMessage::MessageUpdated { session_id: "s".into(), message: message("tool", "Tool", "Assistant"), parent_message_id: None });
        let shown = |app: &App| { let s = &app.sessions["s"]; s.messages.iter().enumerate().filter(|(i, m)| tools::visible(m, *i, s.live_from.unwrap_or(usize::MAX))).map(|(_, m)| m.id.clone()).collect::<Vec<_>>() };
        assert_eq!(shown(&app), ["old-prompt", "old-answer", "prompt", "tool"]);
        // An older page lands above: every index moves, the live turn does not.
        let session = app.sessions.get_mut("s").unwrap();
        session.loading_older = true;
        app.apply_agent(AgentServerMessage::HistoryChunk { session_id: "s".into(), next_cursor: None, messages: vec![
            message("ancient-prompt", "User", "User"), message("ancient-tool", "Tool", "Assistant"), message("ancient-think", "Reasoning", "Assistant"), message("ancient-answer", "Assistant", "Assistant"),
        ] });
        assert_eq!(shown(&app), ["ancient-prompt", "ancient-answer", "old-prompt", "old-answer", "prompt", "tool"]);
        assert_eq!(app.sessions["s"].live_from, Some(7));
    }

    #[test]
    fn thinking_is_shown_before_the_reply_it_precedes_while_streaming_and_once_settled() {
        let mut app = App::new();
        let message = |id: &str, kind: &str, role: &str, text: &str| -> HistoryMessage { serde_json::from_value(json!({"id": id, "role": role, "kind": kind, "text": text})).unwrap() };
        let update = |app: &mut App, m: HistoryMessage| app.apply_agent(AgentServerMessage::MessageUpdated { session_id: "s".into(), message: m, parent_message_id: None });
        let order = |app: &App| app.sessions["s"].messages.iter().map(|m| m.id.clone()).collect::<Vec<_>>();
        // As the daemon sends a turn: the prompt, the reply's empty text part, then the thinking.
        update(&mut app, message("user", "User", "User", "oq"));
        update(&mut app, message("reply", "Assistant", "Assistant", ""));
        update(&mut app, message("think", "Reasoning", "Assistant", ""));
        assert_eq!(order(&app), ["user", "think", "reply"]);
        app.apply_agent(AgentServerMessage::ContentDelta { session_id: "s".into(), message_id: "reply".into(), parent_message_id: None, kind: neoism_protocol::agent::ContentKind::Text, text: "What would you like me to do?".into() });
        // Once the reply has text, what follows it follows it.
        update(&mut app, message("usage", "System", "System", "8145 tokens"));
        assert_eq!(order(&app), ["user", "think", "reply", "usage"]);
        // Rows that did arrive out of order take the settled history's order.
        let session = app.sessions.get_mut("s").unwrap();
        session.loaded = true;
        session.messages.swap(1, 2);
        session.messages.push(message("local", "System", "System", "only here"));
        let structure = session.structure;
        app.apply_agent(AgentServerMessage::HistoryChunk { session_id: "s".into(), next_cursor: None, messages: vec![
            message("user", "User", "User", "oq"), message("think", "Reasoning", "Assistant", "**Seeking clarification**"), message("reply", "Assistant", "Assistant", "What would you like me to do?"),
            message("usage", "System", "System", "8145 tokens"), message("late", "System", "System", "new with the page"),
        ] });
        assert_eq!(order(&app), ["user", "think", "reply", "usage", "late", "local"]);
        assert!(app.sessions["s"].structure > structure, "the row list is rebuilt");
    }

    #[test]
    fn streamed_text_re_runs_the_views_at_most_thirty_times_a_second() {
        let mut pace = StreamPace::default();
        let start = std::time::Instant::now();
        assert_eq!(pace.due(start), (false, None), "nothing arrived");
        pace.pending = true;
        assert_eq!(pace.due(start), (true, None), "the first text shows at once");
        pace.ran(start);
        // More text right behind it waits out the interval, then shows.
        pace.pending = true;
        let soon = start + std::time::Duration::from_millis(10);
        assert_eq!(pace.due(soon), (false, Some(std::time::Duration::from_millis(23))));
        assert_eq!(pace.due(start + StreamPace::INTERVAL), (true, None));
        // Anything else that runs the views shows the text with it.
        pace.ran(soon);
        assert_eq!(pace.due(soon), (false, None));
    }

    #[test]
    fn ignored_agent_events_do_not_invalidate_views() {
        let mut app = App::new();
        let inbox: crate::daemon::Inbox = Default::default();
        app.inbox = Some(inbox.clone());
        let ignored = || [
            AgentServerMessage::SessionEvent { session_id: "s".into(), kind: "message.updated".into(), properties: json!({}) },
            AgentServerMessage::MessageStart { session_id: "s".into(), role: Role::Assistant, message_id: "a".into() },
            AgentServerMessage::MessageEnd { session_id: "s".into(), message_id: "a".into(), stop_reason: "end_turn".into() },
            AgentServerMessage::ThreadSwitched { session_id: "s".into() },
        ];
        let inbound = |message| crate::daemon::Inbound::Agent(Box::new(message));
        for message in ignored() {
            inbox.lock().unwrap().push_back(inbound(message));
            assert!(!app.drain_current(), "an ignored event must not re-run the views");
            assert!(!app.stream_pace.pending, "ignored events must not schedule a text commit either");
        }
        assert!(app.sessions.is_empty(), "ignored lifecycle events create no transcript state");
        assert!(inbox.lock().unwrap().is_empty());

        // Ignored events on either side must not mask a legitimate visible change.
        let mut queue = inbox.lock().unwrap();
        queue.extend(ignored().into_iter().map(inbound));
        queue.push_back(inbound(AgentServerMessage::CatalogActivity { neo_completed: false, session_id: "s".into(), activity: "running".into() }));
        queue.extend(ignored().into_iter().map(inbound));
        drop(queue);
        assert!(app.drain_current());
        assert_eq!(app.thread_activity["s"], "running");
        assert!(!app.drain_current(), "the inbox has been drained");
    }

    #[test]
    fn queue_resume_and_prompt_events_still_invalidate_views() {
        let mut app = App::new();
        let inbox: crate::daemon::Inbox = Default::default();
        app.inbox = Some(inbox.clone());
        for message in [
            AgentServerMessage::SessionEvent {
                session_id: "s".into(), kind: "session.queue.updated".into(),
                properties: json!({"queue":{"count":1}}),
            },
            AgentServerMessage::SessionEvent {
                session_id: "s".into(), kind: "stream.resumed".into(), properties: json!({}),
            },
            AgentServerMessage::QuestionAsked {
                session_id: "s".into(), request: json!({"id":"q","questions":[{"question":"Continue?"}]}),
            },
        ] {
            inbox.lock().unwrap().push_back(crate::daemon::Inbound::Agent(Box::new(message)));
            assert!(app.drain_current(), "handled state events must still update the UI");
            assert!(!app.stream_pace.pending);
        }
        assert_eq!(app.sessions["s"].queued_prompts, 1);
        assert!(!app.drain_current());
    }

    #[test]
    fn neo_bursts_commit_whole_on_the_next_frame_without_a_text_backlog() {
        let mut app = App::new();
        app.load_fixture("s", "Neo", "[]");
        let session = app.sessions.get_mut("s").unwrap();
        session.selection.get_or_insert_with(Default::default).agent = "neo".into();
        session.streaming = true;
        let delta = |text: &str| crate::daemon::Inbound::Agent(Box::new(AgentServerMessage::ContentDelta {
            session_id: "s".into(), message_id: "a".into(), parent_message_id: None, kind: ContentKind::Text, text: text.into(),
        }));
        let start = std::time::Instant::now();
        app.apply_inbound(delta("ab👩‍💻de\u{301}fghi"));
        app.stream_pace.ran(start);
        let markdown = "\n**bold**\n```rs\nlet x = 1;\n```\n";
        app.apply_inbound(delta(markdown));
        let next = start + std::time::Duration::from_millis(16);
        assert!(app.stream_pace.due(next).0);
        app.stream_pace.ran(next);
        assert!(!app.stream_pace.due(next + StreamPace::INTERVAL).0);
        assert_eq!(app.sessions["s"].messages[0].text, format!("ab👩‍💻de\u{301}fghi{markdown}"));
        app.stop("s");
        assert!(app.stream_pace.live_append.is_none());
        assert!(app.sessions["s"].messages[0].text.ends_with(markdown));
    }

    #[test]
    fn deltas_wait_for_the_stream_pace_and_other_events_do_not() {
        let mut app = App::new();
        app.load_fixture("s", "Regular", "[]");
        app.sessions.get_mut("s").unwrap().streaming = true;
        let inbox: crate::daemon::Inbox = Default::default();
        app.inbox = Some(inbox.clone());
        let delta = || crate::daemon::Inbound::Agent(Box::new(AgentServerMessage::ContentDelta {
            session_id: "s".into(), message_id: "a".into(), parent_message_id: None, kind: neoism_protocol::agent::ContentKind::Text, text: "word ".into(),
        }));
        inbox.lock().unwrap().push_back(delta());
        assert!(!app.drain_current(), "text alone does not re-run the views by itself");
        assert!(app.stream_pace.pending);
        assert_eq!(app.sessions["s"].messages[0].text, "word ", "but it is applied at once");
        assert!(!app.stream_pace.portrait_pending);
        inbox.lock().unwrap().extend([delta(), crate::daemon::Inbound::Agent(Box::new(AgentServerMessage::SessionIdle { session_id: "s".into() }))]);
        assert!(app.drain_current(), "a visible state event re-runs them now");
    }
}
