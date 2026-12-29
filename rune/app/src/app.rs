//! The application state every view reads, and the daemon event loop that changes it. Feature
//! modules (`agent`, `home`, `tabs`) add their own `impl App` blocks next to their views.

use crate::agent::Session;
use crate::daemon::{Daemon, Family, Inbound, Inbox};
use crate::ui::status::GitSummary;
use serde_json::json;
use crate::home::Terminal;
use crate::tabs::Tab;
use crate::ui::theme::{Palette, Type, palette};
use crate::wordmark::Wordmark;
use neoism_protocol::agent::ThreadSummary;
use neoism_protocol::pty::ServerMessage as PtyServer;
use rune::ImageCache;
use std::collections::{HashMap, VecDeque};

#[derive(Clone, Debug, PartialEq)]
pub enum Connection {
    Connecting,
    Connected,
    Reconnecting { since: std::time::Instant, visible: bool },
    Disconnected(String),
}

impl Connection {
    fn disconnected(&mut self, reason: String, now: std::time::Instant) {
        match self {
            Self::Connected => *self = Self::Reconnecting { since: now, visible: false },
            Self::Reconnecting { .. } => {},
            _ => *self = Self::Disconnected(reason),
        }
    }

    /// Schedule one redraw when recovery stops being a brief interruption.
    pub fn reconnect_notice(&mut self, now: std::time::Instant) -> (Option<std::time::Duration>, bool) {
        let Self::Reconnecting { since, visible } = self else { return (None, false) };
        if *visible { return (None, false); }
        let remaining = std::time::Duration::from_secs(10).saturating_sub(now.saturating_duration_since(*since));
        if !remaining.is_zero() { return (Some(remaining), false); }
        *visible = true;
        (None, true)
    }
}

#[cfg(test)]
#[test]
fn reconnects_stay_quiet_until_a_continuous_outage_lasts_ten_seconds() {
    use std::time::{Duration, Instant};
    let now = Instant::now();
    let mut connection = Connection::Connected;
    connection.disconnected("Connection reset by peer".into(), now);
    assert_eq!(connection.reconnect_notice(now), (Some(Duration::from_secs(10)), false));
    connection.disconnected("Retry failed".into(), now + Duration::from_secs(8));
    assert_eq!(connection.reconnect_notice(now + Duration::from_secs(9)), (Some(Duration::from_secs(1)), false));
    assert_eq!(connection.reconnect_notice(now + Duration::from_secs(10)), (None, true));
    assert_eq!(connection.reconnect_notice(now + Duration::from_secs(11)), (None, false));
    connection = Connection::Connected;
    assert_eq!(connection.reconnect_notice(now + Duration::from_secs(12)), (None, false));
    connection.disconnected("Another interruption".into(), now + Duration::from_secs(13));
    assert_eq!(connection.reconnect_notice(now + Duration::from_secs(13)), (Some(Duration::from_secs(10)), false));
    let mut initial = Connection::Connecting;
    initial.disconnected("Authentication failed".into(), now);
    assert_eq!(initial, Connection::Disconnected("Authentication failed".into()));
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sidebar {
    Conversations,
    Files,
    Notes,
}

/// Window keyboard focus zones (`rune/README.md`, "Keyboard focus and the cursor").
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Focus {
    Content,
    Sidebar,
    Details,
    Buffers(usize),
    Workspaces(usize),
}


pub struct App {
    pub(crate) chat_chrome: crate::shells::chat_first::DesktopChrome,
    pub(crate) chat_sidebar_last: Sidebar,
    pub(crate) editor_vi: bool,
    pub(crate) mobile_composer_menu: bool,
    pub(crate) mobile_pairing: crate::shells::chat_first::Pairing,
    pub(crate) device_invite: Option<crate::ui::phone_share::PendingInvite>,
    pub(crate) pairing_copy: Option<rune::SecretCopy>,
    pub(crate) pairing_copied_until: Option<std::time::Instant>,
    pub(crate) device_qr: Option<String>,
    pub(crate) mobile_backgrounds: crate::settings::mobile_backgrounds::State,
    pub(crate) mobile_dictation: Option<Box<crate::mobile_dictation::Dictation>>,
    pub workspaces: Vec<crate::workspace::Entry>,
    pub workspace_active: usize,
    /// Window-wide round-robin cursor; deliberately not swapped with workspace state.
    pub(crate) inbox_next: Option<String>,
    pub workspace_id: String,
    pub workspace_ready: bool,
    /// The connection is a new one after a lost one: once the workspace is registered on it,
    /// the conversations are followed and brought up to date again (`agent/resync.rs`).
    pub agent_resync_due: bool,
    pub workspace_closing: Option<u64>,
    pub quit_requested: bool,
    /// The agent transcript's selecting drag, and the text its last release copied.
    pub selection: crate::agent::timeline::Selecting,
    pub copied_selection: Option<String>,
    /// Every scroll view's wheel and trackpad motion (`ui/scroll.rs`).
    pub scrollers: crate::ui::scroll::Scrollers,
    /// The activity line is pinned above the composer (following an overflowing transcript).
    pub activity_pinned: bool,
    /// The field-focus sync has run once (a composer is focused before it does).
    pub field_synced: bool,
    /// Keeps Rune drawing every vblank while the app steps a motion itself (a wheel glide, a
    /// trackpad coast, the cursor trail), so `poll` steps it once a frame.
    pub heartbeat: crate::ui::motion::Heartbeat,
    /// The question-rail tick under the pointer: (conversation, tick).
    pub question_hover: Option<(String, usize)>,
    /// The status line's mode pill transition (scramble and colour cross-fade).
    pub mode_pill: crate::ui::status::ModePill,
    /// The composer chips' last labels (agent, model, thinking) and when each changed.
    pub chip_scramble: [(String, f64); 3],
    pub chip_scramble_moving: bool,
    /// The input bar's stars twinkle on these few phases (live opacities).
    pub star_twinkle: [rune::Live<f32>; 6],
    /// The chat table the wheel was last turned over, and when. Hover is held on whatever was
    /// under the pointer when a scroll began, so a table that slides under it mid-scroll is not
    /// "hovered": its scroll bar shows by this instead (`agent/table.rs`).
    pub table_offsets: std::cell::RefCell<HashMap<String, rune::Live<[f32; 2]>>>,
    pub table_hover: Option<String>,
    pub table_active: Option<(String, std::time::Instant)>,
    pub table_gesture: crate::agent::table::ScrollGesture,
    pub font_families: (String, String),
    /// Agent turns fold to a work row and the reply (`agent/focus.rs`); off shows every call.
    pub focused_view: bool,
    /// The running turn's work row: its dots and its shimmer (`agent/focus.rs`).
    pub work_dots: rune::LiveText,
    pub work_ink: rune::Live<rune::Color>,
    /// A sent message slides to the top of the view, the reply filling in under it (`agent/turn.rs`).
    pub turn_at_top: bool,
    pub fonts_dirty: bool,
    /// The table the views were last built for.
    pub table_seen: Option<String>,
    /// When the conversation list and defaults were last asked for again after a catalog reset.
    pub catalog_asked: Option<std::time::Instant>,
    /// The first Esc of an Esc-Esc stop on a running chat.
    pub esc_at: Option<std::time::Instant>,
    /// The hovered Systems/Servers category tab (or the settings back button).
    pub palette_category_hover: Option<usize>,
    /// Window recovery writes (`session.rs`), and whether the window closed its last workspace.
    pub session_writer: crate::session::Writer,
    pub session_closed: bool,
    pub resources_closed: bool,
    pub closing_connections: Vec<crate::workspace::ClosingConnection>,
    pub tab_hover: Option<u64>,
    /// The hovered title that slides to show its whole text (`ui/marquee.rs`).
    pub marquee: crate::ui::marquee::Marquee,
    pub role_marquee: crate::ui::marquee::Marquee,
    pub workspace_hover: Option<String>,
    pub chrome_reveal: Vec<String>,
    /// A tab strip's wheel glide target (strip key, offset, when set).
    pub strip_target: Option<(String, f32, std::time::Instant)>,
    pub chrome_scroll: std::rc::Rc<std::cell::RefCell<std::collections::HashMap<String, [f32; 2]>>>,
    pub tab_drag: Option<crate::ui::tab_drag::TabDrag>,
    pub suppress_tab_press: bool,
    pub status_tick: Option<std::time::Instant>,
    /// The live turn's animated status line ("Crafting . . . · 4.2s model").
    pub activity: Option<crate::agent::Activity>,
    pub replay: Option<crate::replay::Replay>,
    /// The open universal modal (About, confirmations).
    pub modal: Option<crate::ui::modal::Modal>,
    /// An explicit directory change waiting for the shell or workspace host.
    pub(crate) pending_cd: Option<crate::workspace::DirectoryChange>,
    /// The terminal tab whose directory the workspace follows (`mainTerminals`); `None` falls back
    /// to the first eligible terminal.
    pub main_terminal: Option<u64>,
    /// Dashboard project folders the user closed in the conversations panel.
    pub collapsed_projects: std::collections::HashSet<String>,
    /// The app clipboard: the last yank, also what `p` falls back to.
    pub clipboard: Option<String>,
    /// The notes sidebar (the workspace's notes vault).
    pub notes: crate::tree::Tree,
    /// The open app menu (rail hamburger).
    pub menu: Option<crate::ui::menu::Menu>,
    /// The open right-click menu, and the name-or-confirm card one of its rows opened.
    pub context: Option<crate::ui::context::Menu>,
    pub prompt: Option<crate::ui::context::Prompt>,
    pub(crate) minister_draft: Option<crate::ui::context::MinisterDraft>,
    pub(crate) minister_tip: Option<(String, String)>,
    /// A tree row being dragged to another folder, and whether its release was a drop (the
    /// row's own click is skipped then).
    pub tree_dnd: Option<crate::tree::drag::TreeDrag>,
    pub tree_press_suppressed: bool,
    /// A folder the main terminal reported, being confirmed with the daemon before the
    /// workspace moves there (request id, folder), and the last one it refused.
    pub root_probe: Option<(u64, String)>,
    pub root_refused: Option<String>,
    /// The open Settings page.
    pub settings: Option<crate::settings::Settings>,
    pub keybindings: serde_json::Value,
    pub databases: HashMap<String, crate::database::Database>,
    /// The window wallpaper (`ui.window.background-image`).
    pub wallpaper: crate::ui::wallpaper::Wallpaper,
    /// The window size in points, from the root layout.
    pub window: [f32; 2],
    pub background_previews: std::cell::RefCell<crate::palette::backgrounds::Cache>,
    /// Pixels decoded off-thread, waiting for the image cache.
    pub decoded_previews: std::sync::Arc<std::sync::Mutex<Vec<crate::palette::backgrounds::Decoded>>>,
    /// The file tree sidebar.
    pub tree: crate::tree::Tree,
    /// The editor cursor moved: scroll it into view after its next layout.
    pub editor_follow: bool,
    /// The file tree's scroll (offset, max, viewport) and its pending follow target.
    pub tree_follow: crate::ui::follow::Follow,
    /// The conversations panel's keyboard row and its follow.
    pub conv_selected: usize,
    /// The conversations panel's search field.
    pub conv_query: rune::TextEdit,
    /// The search field was focused at the last `sync_field_focus` (a newly focused one was clicked).
    pub conv_query_seen: bool,
    /// The project filter is on "All projects": every project's chats, grouped by folder,
    /// without leaving the workspace's own directory.
    pub conv_all: bool,
    /// The all-projects catalog: projects and their chats, five at a time.
    pub catalog: crate::agent::Catalog,
    pub thread_paging: crate::agent::ThreadPaging,
    /// Conversations that finished while off screen and have not been opened since.
    pub finished: std::collections::HashSet<String>,
    /// Outstanding work survives catalog resets without showing stale spinners.
    pub awaiting_finish: std::collections::HashSet<String>,
    pub neo_completed: std::collections::HashSet<String>,
    /// The reply being answered in particular: its conversation, and its opening words.
    pub reply_to: Option<(String, String)>,
    /// A fork asked of the daemon and not yet answered.
    pub fork_confirmation: Option<(String, String)>,
    pub fork_pending: Option<(String, std::time::Instant)>,
    /// The conversations panel's keyboard stop above the list (New chat or the directory row).
    pub conv_header: Option<crate::agent::ConvHeader>,
    /// The conversations panel's project dropdown, while open.
    pub project_menu: Option<crate::agent::ProjectMenu>,
    /// Confirmed folder choices by server ID; None is this machine.
    pub added_projects: std::collections::HashMap<Option<String>, Vec<String>>,
    /// The "Add project" card, while open.
    pub project_add: Option<crate::agent::ProjectAdd>,
    /// A create or clone the daemon is doing for the card.
    pub project_job: Option<crate::agent::ProjectJob>,
    pub conv_follow: crate::ui::follow::Follow,
    /// A `g` waiting for its second key (`gg`).
    pub pending_g: bool,
    /// A vim count typed in the file tree (`12G`, `5j`).
    pub tree_count: Option<usize>,
    /// Open files by workspace-relative path.
    pub buffers: HashMap<String, crate::editor::Buffer>,
    /// The open project finder (`Alt+S`).
    pub finder: Option<crate::finder::Finder>,
    /// This person's presence name (their orb seed and message author).
    pub local_name: String,
    pub(crate) senders: crate::agent::sender::Senders,
    /// The active workspace's presence and shared-document plane (`collab`).
    pub collab: crate::collab::Collab,
    /// Other people's carets blink on this, lit for the first half of each half second.
    pub peer_blink: rune::Live<f32>,
    /// Presence orbs (profile pictures) shown so far.
    pub orbs: crate::ui::orb::Orbs,
    /// Wakes the UI thread (poll) from views and background work.
    pub waker: Option<rune::Waker>,
    #[cfg(target_os = "ios")]
    pub(crate) mobile_photo: Option<crate::mobile_photo::Pending>,
    #[cfg(any(target_os = "ios", target_os = "macos"))]
    pub(crate) mobile_qr: Option<crate::mobile_qr::Pending>,
    pub mermaid_cache: crate::mermaid::Cache,
    pub mermaid_sources: std::collections::HashSet<String>,
    pub mermaid_view_version: u64,
    /// The window cursor: focus bar on chrome, block caret in fields, one trail between them.
    pub cursor: crate::ui::cursor::Cursor,
    /// Laid-out rects of focusable chrome (`pane-tab:N`, `workspace-tab:N`), for the cursor.
    pub rects: HashMap<String, [f32; 4]>,
    /// Sub-agent families: child sessions, their roots and roster order.
    pub families: crate::agent::Families,
    /// What the catalog says each conversation is doing (`running`, `background`,
    /// `permission`, `idle`), for the sidebar's loader.
    pub thread_activity: std::collections::HashMap<String, String>,
    /// The session each family's one event stream was resumed on. A stream covers the whole
    /// family: a second one would deliver every event twice.
    pub stream_owner: std::collections::HashMap<String, String>,
    /// Sub-agents with a stream of their own beside the one that follows their family.
    pub stream_extra: std::collections::HashSet<String>,
    /// What was sent to the agent, for tests to read.
    #[cfg(test)]
    pub agent_sent: std::cell::RefCell<Vec<String>>,
    /// Child conversations whose history is being fetched ahead of a click.
    pub prefetching: std::collections::HashSet<String>,
    /// How many child rows the sidebar listed at the last frame.
    pub family_rows: usize,
    /// Background tasks still running, by family root (`RuntimeSnapshot.running_background_tasks`).
    pub background_job_versions: HashMap<String, (String, u64)>,
    pub background_jobs: std::collections::HashMap<String, usize>,
    pub background_started: HashMap<String, std::time::Instant>,
    pub header_hover: Option<crate::agent::HeaderStep>,
    /// Branch and line counts from the daemon's Git `RepoStatus` watch.
    pub git: Option<crate::ui::status::GitSummary>,
    pub git_panel: crate::git::State,
    pub splash: crate::home::SplashState,
    /// The open centered picker (`Alt+P`, themes), above everything else.
    pub picker: Option<crate::palette::Picker>,
    /// Rune can still blur the previous frame's input after an action closes its picker.
    pub dismissed_picker_query: rune::TextEdit,
    pub workflows: Option<crate::workflows::Panel>,
    pub(crate) neo: crate::agent::neo::State,
    pub(crate) neo_lights: crate::ui::neo::Lights,
    pub(crate) neo_profile: crate::ui::neo::Profile,
    pub(crate) mobile_outbox: crate::agent::delivery::Outbox,
    pub reply_tasks: crate::agent::task_state::Store,
    pub automation_cache: Option<crate::workflows::Panel>,
    pub(crate) page_forward: crate::shells::chat_first::PageForward,
    pub(crate) build_link: Option<crate::shells::chat_first::BuildLink>,
    /// The file browser modal (Change Directory, attaching a picture).
    pub browser: Option<crate::browser::Browser>,
    /// The open form (Add / Edit Server, Add system).
    pub form: Option<crate::servers::form::Form>,
    /// The window's server and any connection in progress (kept across a server switch).
    pub server: crate::servers::flow::ServerState,
    /// The palette's and finder's list slides, mirrored for the window cursor.
    pub list_residual: crate::ui::rows::Residual,
    /// The open diagnostics popup over a status pill (`editor/diag_popup.rs`).
    pub diag_popup: Option<crate::editor::diag_popup::DiagPopup>,
    /// Code blocks whose Copy button was just pressed: their two labels' opacities and when
    /// the button goes back to "Copy" (`agent::timeline`, `poll`).
    pub copy_feedback: Vec<(rune::Live<f32>, rune::Live<f32>, std::time::Instant)>,
    /// When a streaming reply's text last re-ran the views (`agent::StreamPace`).
    pub stream_pace: crate::agent::StreamPace,
    /// A scripted workload for frame-pacing checks (`NEOISM_RUNE_DRIVE`, `drive.rs`).
    pub drive: Option<crate::drive::Drive>,
    pub daemon: Option<Daemon>,
    pub inbox: Option<Inbox>,
    pub images: Option<ImageCache>,
    pub connection: Connection,
    pub pal: &'static Palette,
    pub system_theme: crate::settings::system_theme::SystemTheme,
    pub ty: Type,
    pub(crate) desktop_zoom: Option<f32>,
    pub workspace_name: String,
    pub cwd: String,
    pub threads: Vec<ThreadSummary>,
    pub sessions: HashMap<String, Session>,
    pub tabs: Vec<Tab>,
    pub(crate) chat_navigation: crate::tabs::ChatNavigation,
    /// Index of the focused pane's active tab.
    pub active: usize,
    /// The split panes and the tabs each one holds.
    pub layout: crate::panes::Layout,
    /// The tab an unfocused pane is drawing while its content is built (see `active_tab`).
    pub render_tab: std::cell::Cell<Option<usize>>,
    /// The tab whose composer `sync_field_focus` last left focused.
    pub field_tab: Option<u64>,
    pub next_tab: u64,
    pub sidebar: Option<Sidebar>,
    pub sidebar_widths: std::collections::HashMap<&'static str, f32>,
    /// The `/` commands, the pickers above the composer, and the model/agent/effort choice.
    pub composer: crate::agent::slash::Composer,
    /// Composer attachments and the image preview (`agent::attach`).
    pub attach: crate::agent::attach::Attachments,
    /// The composer whose paperclip the pointer is over.
    pub composer_attach_hover: Option<u64>,
    pub focus: Focus,
    pub agent: String,
    pub model: String,
    pub effort: String,
    pub wordmark: Wordmark,
    pub(crate) config_poll_at: Option<std::time::Instant>,
    pub fps: Option<u32>,
    pub fps_presented: bool,
    pub fps_meter: std::rc::Rc<std::cell::RefCell<crate::ui::fps::Meter>>,
    /// The FPS pill's reading: live text, so a new reading never re-runs the views.
    pub fps_live: rune::LiveText,
    /// When the FPS pill last changed (it refreshes at most twice a second).
    pub fps_at: Option<std::time::Instant>,
    /// Tool rows: expansion, selected group children, spinner clock, service icons.
    pub mcp_icons: crate::agent::mcp::Icons,
    pub tools: crate::agent::tools::ToolState,
    /// Home block terminals by tab id, and the tabs whose `CreatePty` is still in flight.
    pub terminals: HashMap<u64, Terminal>,
    pub pending_pty: VecDeque<u64>,
    pub liquid_glass_selection: bool,
    pub markdown_spellcheck: bool,
    pub glass_selection_policy: (bool, bool),
    pub goal_celebration: crate::goal_celebration::Celebration,
    pub connection_celebration: crate::connection_celebration::Celebration,
    #[cfg(target_os = "macos")]
    pub(crate) launch_documents: Option<Vec<std::path::PathBuf>>,
}

impl App {
    pub fn new() -> App {
        let cwd = std::env::current_dir().map(|p| p.display().to_string()).unwrap_or_default();
        Self::new_at(cwd)
    }

    pub(crate) fn new_at(cwd: String) -> App {
        Self::new_surface(cwd)
    }

    pub(crate) fn new_surface(cwd: String) -> App {
        Self::surface_with_chrome(cwd, Default::default())
    }

    pub(crate) fn surface_with_chrome(cwd: String, chat_chrome: crate::shells::chat_first::DesktopChrome) -> App {
        Self::build_surface(cwd, Default::default(), cfg!(target_os = "ios"), chat_chrome)
    }

    #[cfg(test)]
    pub(crate) fn surface_with_senders(cwd: String, senders: crate::agent::sender::Senders, phone: bool) -> App {
        Self::build_surface(cwd, senders, phone, Default::default())
    }

    fn build_surface(cwd: String, senders: crate::agent::sender::Senders, phone: bool, chat_chrome: crate::shells::chat_first::DesktopChrome) -> App {
        let config = crate::config::load();
        let desktop_zoom = if cfg!(target_os = "ios") { None } else { crate::config::desktop_zoom() };
        let mut wordmark = Wordmark::default();
        wordmark.fire_enabled = config.wordmark_fire;
        let mut cursor = crate::ui::cursor::Cursor::default();
        cursor.liquid_glass = config.liquid_glass_cursor;
        let home = crate::startup::home();
        let workspace_name = std::path::Path::new(&cwd).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or("~".into());
        let (local_name, gold) = if phone {
            let profile = senders.phone_profile();
            (profile.author, profile.gold)
        } else {
            (crate::ui::orb::local_display_name(config.display_name.as_deref()), config.gold_avatar)
        };
        let mut app = App {
            chat_chrome,
            chat_sidebar_last: Sidebar::Conversations,
            editor_vi: config.editor_vi,
            mobile_composer_menu: false,
            mobile_pairing: Default::default(),
            device_invite: None,
            pairing_copy: None,
            pairing_copied_until: None,
            device_qr: None,
            mobile_backgrounds: Default::default(),
            mobile_dictation: None,
            #[cfg(target_os = "macos")]
            launch_documents: None,
            liquid_glass_selection: config.liquid_glass_selection,
            markdown_spellcheck: config.markdown_spellcheck,
            glass_selection_policy: (false, false),
            goal_celebration: Default::default(),
            connection_celebration: Default::default(),
            table_gesture: Default::default(),
            role_marquee: Default::default(),
            marquee: Default::default(), workspaces: Vec::new(), workspace_active: 0, workspace_id: crate::workspace::new_id(), workspace_ready: false, agent_resync_due: false, workspace_closing: None, quit_requested: false, selection: Default::default(), copied_selection: None, scrollers: Default::default(), activity_pinned: false, field_synced: false, heartbeat: Default::default(), question_hover: None, mode_pill: Default::default(), chip_scramble: Default::default(), chip_scramble_moving: false, star_twinkle: std::array::from_fn(|_| rune::Live::new(0.5)), table_offsets: Default::default(), table_hover: None, table_active: None, table_seen: None, catalog_asked: None, esc_at: None, palette_category_hover: None, session_writer: Default::default(), session_closed: false, resources_closed: false, closing_connections: Vec::new(), tab_hover: None, workspace_hover: None, chrome_reveal: Vec::new(), strip_target: None, chrome_scroll: Default::default(), tab_drag: None, suppress_tab_press: false,
            diag_popup: None,
            copy_feedback: Vec::new(),
            stream_pace: Default::default(),
            drive: crate::drive::Drive::from_env(),
            daemon: None,
            inbox: None,
            inbox_next: None,
            images: None,
            connection: Connection::Connecting,
            pal: palette(&config.theme),
            system_theme: crate::settings::system_theme::SystemTheme::new(&config.theme),
            ty: Type { size: desktop_zoom.unwrap_or(config.font_size), weight: config.font_weight, code_family: crate::ui::fonts::code_family(&config.font_families.1) },
            desktop_zoom,
            font_families: config.font_families,
            turn_at_top: config.turn_at_top,
            work_dots: rune::LiveText::new(""), work_ink: rune::Live::new(rune::Color::WHITE),
            // Tests and headless scenes draw the full trace unless they ask for this.
            focused_view: config.focused_view && !cfg!(test) && std::env::var_os("NEOISM_RUNE_OFFLINE").is_none(),
            fonts_dirty: true,
            workspace_name: if cwd == home { "~".into() } else { workspace_name },
            cwd,
            threads: Vec::new(),
            sessions: HashMap::new(),
            tabs: Vec::new(),
            chat_navigation: Default::default(),
            active: 0,
            layout: Default::default(),
            render_tab: Default::default(),
            field_tab: None,
            next_tab: 1,
            sidebar: None,
            sidebar_widths: Default::default(),
            attach: Default::default(),
            composer_attach_hover: None,
            composer: crate::agent::slash::Composer::new(config.model.as_deref(), config.variant.as_deref()),
            focus: Focus::Content,
            agent: "Build".into(),
            model: crate::agent::title_case(config.model.as_deref().unwrap_or("openai/gpt-6.1-sol")),
            effort: crate::agent::title_case(config.variant.as_deref().unwrap_or("medium")),
            wordmark,
            config_poll_at: None,
            fps: None,
            fps_presented: false,
            fps_meter: Default::default(),
            fps_live: rune::LiveText::new(""),
            fps_at: None,
            mcp_icons: Default::default(),
            tools: Default::default(),
            picker: None,
            dismissed_picker_query: rune::TextEdit::new(""),
            workflows: None,
            neo: Default::default(),
            neo_lights: Default::default(),
            neo_profile: Default::default(),
            mobile_outbox: Default::default(),
            reply_tasks: Default::default(),
            automation_cache: None,
            page_forward: Default::default(),
            build_link: None,
            browser: None,
            form: None,
            server: Default::default(),
            list_residual: Default::default(),
            activity: None, replay: None,
            modal: None,
            pending_cd: None,
            main_terminal: None,
            collapsed_projects: Default::default(),
            clipboard: None,
            notes: Default::default(),
            menu: None,
            context: None,
            prompt: None,
            minister_draft: None,
            minister_tip: None,
            tree_dnd: None,
            tree_press_suppressed: false,
            root_probe: None,
            root_refused: None,
            settings: None,
            databases: HashMap::new(),
            keybindings: crate::config::read()["keybinds"]["keys"].clone(),
            wallpaper: crate::ui::wallpaper::Wallpaper::from_config(&crate::config::read()),
            window: [1252.0, 674.0],
            background_previews: Default::default(),
            decoded_previews: Default::default(),
            tree: Default::default(),
            editor_follow: false,
            tree_follow: Default::default(),
            conv_selected: 0,
            conv_query: rune::TextEdit::new(""),
            conv_query_seen: false,
            conv_all: false,
            catalog: Default::default(),
            thread_paging: Default::default(),
            finished: Default::default(),
            awaiting_finish: Default::default(),
            neo_completed: Default::default(),
            reply_to: None,
            fork_confirmation: None,
            fork_pending: None,
            conv_header: None,
            project_menu: None,
            added_projects: Default::default(),
            project_add: None,
            project_job: None,
            conv_follow: Default::default(),
            pending_g: false,
            tree_count: None,
            buffers: HashMap::new(),
            finder: None,
            collab: crate::collab::Collab::new(&local_name),
            peer_blink: rune::Live::new(1.0),
            orbs: crate::ui::orb::Orbs::new(gold.then(|| local_name.clone())),
            senders,
            local_name,
            status_tick: None,
            waker: None,
            #[cfg(target_os = "ios")]
            mobile_photo: None,
            #[cfg(any(target_os = "ios", target_os = "macos"))]
            mobile_qr: None,
            mermaid_cache: Default::default(),
            mermaid_sources: Default::default(),
            mermaid_view_version: 0,
            cursor,
            rects: HashMap::new(),
            families: Default::default(),
            thread_activity: Default::default(),
            stream_owner: Default::default(),
            stream_extra: Default::default(),
            #[cfg(test)]
            agent_sent: Default::default(),
            prefetching: Default::default(),
            family_rows: 0,
            background_job_versions: Default::default(), background_jobs: Default::default(), background_started: Default::default(),
            header_hover: None,
            // The local branch until the daemon's Git watch reports counts.
            git: None,
            git_panel: Default::default(),
            splash: Default::default(),
            terminals: HashMap::new(),
            pending_pty: Default::default(),
        };
        app.open_starting_tab();
        app.workspaces.push(crate::workspace::Entry { id: app.workspace_id.clone(), title: app.workspace_name.clone(), server: None, state: None });
        app
    }

    pub fn display_cwd(&self) -> String {
        let home = crate::startup::home();
        if !home.is_empty() && self.cwd.starts_with(&home) { format!("~{}", &self.cwd[home.len()..]) } else { self.cwd.clone() }
    }

    pub(crate) fn apply_inbound(&mut self, event: Inbound) -> bool {
        if matches!(&event, Inbound::Agent(_)) || matches!(&event, Inbound::Reply { family, .. } if family == "Files") {
            self.mobile_outbox.received_reply();
        }
        match event {
            Inbound::Agent(message) => {
                let delta = matches!(*message, neoism_protocol::agent::AgentServerMessage::ContentDelta { .. });
                let applied = self.apply_agent(*message);
                if delta { self.stream_pace.pending = true; }
                applied && !delta
            }
            Inbound::Crdt { request_id, message } => self.apply_crdt(request_id, *message),
            Inbound::Reply { family, request_id, message } if family == "Config" && message.get("Config").is_some() => {
                self.apply_config_reply(request_id, &message)
            }
            event => { self.apply(event); true }
        }
    }

    /// Event-handler tests consume their fixture synchronously; native polling uses `drain_budgeted`.
    #[cfg(test)]
    pub fn drain_current(&mut self) -> bool {
        let Some(inbox) = &self.inbox else { return false };
        let events: Vec<Inbound> = inbox.lock().unwrap().drain(..).collect();
        let mut changed = false;
        let owner = self.workspace_id.clone();
        for event in events {
            changed |= self.apply_inbound(event);
            // Close acknowledgement may dispose this workspace and select its neighbour.
            // The remaining old-socket events must never be applied to that neighbour.
            if self.workspace_id != owner { break; }
        }
        changed
    }

    pub(crate) fn apply(&mut self, event: Inbound) {
        if let Inbound::Reply { family, request_id, message } = &event {
            if matches!(family.as_str(), "Files" | "Config") {
                if let Some(error) = message.get("Error") { self.editor_save_error(Some(*request_id), error["message"].as_str().unwrap_or("Save rejected")); }
            }
        }
        match event {
            // Retrying must not reset the quiet window or hide an initial connection failure.
            Inbound::Connecting => if matches!(self.connection, Connection::Connecting | Connection::Connected) { self.connection = Connection::Connecting },
            Inbound::Connected { again } => {
                self.mobile_outbox.connected();
                if !self.workspace_profile_device() { self.neo_profile.disconnect(); }
                self.connection = Connection::Connected;
                self.retry_chat_images();
                self.workspace_ready = false;
                self.agent_resync_due |= again;
                self.server.link.answered();
                self.server.link.verifying_reconnect = again && self.paired_chat_device();
                if self.agent_instance() {
                    self.workspace_ready = true;
                    if !again { self.conv_all = true; }
                    self.workspace_chat_ready();
                    return;
                }
                if self.paired_chat_device() {
                    self.reset_paired_tree();
                    // The isolated chat socket does not register or switch daemon workspaces.
                    self.server.link.adopt = None;
                    if !self.agent_resync_due { self.conv_all = true; }
                    self.workspace_ready = true;
                    if !cfg!(target_os = "ios") { self.list_dir(Sidebar::Files, ""); }
                    self.workspace_chat_ready();
                    return;
                }
                self.register_workspace();
                if !cfg!(target_os = "ios") {
                    self.collab_reconnect();
                    self.tree_reconnected();
                    if !self.remote_project_workspace() { self.git_connected(); }
                }
            }
            // The lid opened on a connection that survived it: nothing was lost on the way
            // here, but the agent behind the daemon may have moved on meanwhile.
            Inbound::Woke => self.socket_woke(),
            Inbound::PairedRecovered => self.server.link.verifying_reconnect = false,
            Inbound::LocalNeo(started, avatar) => {
                if self.neo_profile.local_edit.is_none_or(|edit| started > edit) { self.neo_lights.set_local(avatar); }
            }
            Inbound::Disconnected(reason) => { if !self.workspace_profile_device() { self.neo_profile.disconnect(); } self.paired_neo_disconnected(); self.reset_paired_tree(); self.goal_celebration.cancel(); self.connection.disconnected(reason, std::time::Instant::now()); self.tunnel_lost(); self.git_disconnected(); self.database_disconnected(); self.directory_disconnected(); self.editor_save_error(None, "Connection lost; buffer kept open. Verify the file before retrying."); },
            Inbound::Agent(message) => { self.apply_agent(*message); }
            Inbound::Crdt { request_id, message } => { self.apply_crdt(request_id, *message); }
            Inbound::Editor(message) => self.apply_editor_message(*message),
            // Live PTY output is uncorrelated (request 0); a reattach replays backlog under its request.
            Inbound::Reply { family, message, request_id } if family == "Pty" => {
                if self.apply_harness_status(request_id, &message) { return; }
                if let Ok(typed) = serde_json::from_value::<PtyServer>(message) { self.apply_pty(typed, request_id == 0); }
            }
            Inbound::Reply { family, message, request_id } if family == "Git" => {
                if let Ok(typed) = serde_json::from_value(message) { self.apply_git_panel(typed, request_id); }
            }
            Inbound::Reply { family, message, .. } if family == "Search" => {
                if let Ok(typed) = serde_json::from_value(message) { self.apply_search(typed); }
            }
            Inbound::Reply { family, message, request_id } if family == "Files" => {
                if self.skill_file_reply(request_id, &message) { return; }
                if self.paired_file_reply(request_id, &message) { return; }
                if self.root_probe_reply(request_id, &message) { return; }
                if let Some(error) = message["Error"]["message"].as_str()
                    && (self.tree_creation_error(request_id, error) || self.tree_listing_error(request_id, error)) { return; }
                self.apply_files(&message);
                if let Some(listing) = message.get("DirListing") {
                    self.apply_tree_listing_reply(request_id, listing["path"].as_str().unwrap_or_default(), &listing["entries"]);
                }
                if let Some(renamed) = message.get("Renamed") {
                    self.apply_tree_renamed(request_id, renamed["from"].as_str().unwrap_or_default(), renamed["to"].as_str().unwrap_or_default());
                }
                if let Some(deleted) = message.get("Deleted") {
                    self.apply_tree_changed(&[deleted["path"].as_str().unwrap_or_default()]);
                }
                if let Some(created) = message.get("FileCreated") {
                    self.apply_file_created(created["path"].as_str().unwrap_or_default(), created["is_dir"].as_bool().unwrap_or(false));
                }
                if let Some(written) = message.get("FileWritten") {
                    self.apply_file_written(written["path"].as_str().unwrap_or_default(), request_id);
                }
                if let Some(paths) = message["Changed"]["paths"].as_array() {
                    let paths: Vec<String> = paths.iter().filter_map(|p| p.as_str().map(str::to_owned)).collect();
                    self.apply_tree_watch_changed(message["Changed"]["root"].as_str().unwrap_or_default(), &paths);
                    self.apply_files_changed(&paths);
                }
                if let Some(file) = message.get("FileContent") {
                    let path = file["path"].as_str().unwrap_or_default().to_owned();
                    let bytes: Vec<u8> = serde_json::from_value(file["bytes"].clone()).unwrap_or_default();
                    self.apply_file_content(&path, &bytes);
                    self.apply_opened_file(&path, &bytes);
                }
            }
            Inbound::Reply { family, message, request_id } if family == "Workspace" => {
                self.workspace_reply(request_id, &message);
                if let Some(dir) = message["NotesVaultResolved"]["notes_vault_dir"].as_str() { self.apply_notes_vault(dir); }
                if let Some(error) = message["Error"]["message"].as_str() { self.tree_listing_error(request_id, error); }
            }
            Inbound::Database { request_id, message } => self.apply_database_reply(request_id, message),
            Inbound::Reply { family, message, request_id } if family == "Config" => { self.apply_config_reply(request_id, &message); }
            Inbound::Reply { family, message, .. } if family == "Editor" => self.apply_editor_reply(message),
            Inbound::Reply { .. } => {}
        }
    }

    /// Subscribe to the workspace's Git status (branch and changed line counts).
    pub(crate) fn watch_git(&self) {
        if let Some(daemon) = &self.daemon {
            daemon.send_scoped(Family::Git, json!({"WatchStatus": {"token": crate::git::WATCH_TOKEN}}), &self.cwd);
        }
    }

    pub(crate) fn update_git_summary(&mut self, branch: Option<&str>, files: &[neoism_protocol::git::GitFileChange]) {
        self.git = branch.map(|branch| GitSummary {
            branch: branch.to_owned(),
            added: files.iter().map(|f| u64::from(f.additions)).sum(),
            deleted: files.iter().map(|f| u64::from(f.deletions)).sum(),
        });
    }
}
