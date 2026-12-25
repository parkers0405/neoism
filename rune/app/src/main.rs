//! Neoism on Rune: a native daemon client that draws every surface with Rune elements.
//! See `rune/README.md` for the plan, the look and the motion this must match.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod agent;
mod app;
mod git;
mod browser;
mod cli;
mod collab;
mod clipboard;
mod session;
mod config;
mod daemon;
mod database;
mod drive;
mod editor;
mod finder;
mod ghostty;
mod glass_cursor;
mod glass_selection;
mod goal_celebration;
mod connection_celebration;
mod home;
mod image_viewer;
mod keys;
mod mermaid;
mod shells;
use shells::chat_first;
mod link_dispatch;
mod mobile_photo;
mod device_pair;
mod mobile_qr;
mod mobile_dictation;
#[cfg(target_os = "macos")]
mod open_documents;
mod palette;
mod replay;
mod panes;
mod servers;
mod settings;
// Renderer-neutral host modules shared with GPUiX. Keep the crate-root names for
// the shared code's `crate::ssh_hosts` and `crate::service_process` references.
#[allow(dead_code)]
#[path = "../../../neoism-frontend/shared/src/host/ssh_hosts.rs"]
mod ssh_hosts;
#[allow(dead_code)]
#[path = "../../../neoism-frontend/shared/src/host/system_registry.rs"]
mod system_registry;
#[allow(dead_code)]
#[path = "../../../neoism-frontend/shared/src/host/fast_servers.rs"]
mod fast_servers;
#[allow(dead_code)]
#[path = "servers/service_process.rs"]
mod service_process;
// The shared Yrs replica and presence plane (`neoism-frontend/shared/src/editor/crdt`), as
// every Neoism client compiles them; `cursor_style` is the one name they reach for outside.
#[allow(dead_code, unused_imports)]
#[path = "../../../neoism-frontend/shared/src/editor/crdt/mod.rs"]
mod crdt;
mod cursor_style {
    /// Seconds since first use: the process clock rainbow carets and presence orbs share.
    pub fn rainbow_now_seconds() -> f32 {
        static EPOCH: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
        EPOCH.get_or_init(std::time::Instant::now).elapsed().as_secs_f32()
    }
}
mod startup;
mod tabs;
mod tree;
mod ui;
mod workspace;
mod workflows;
mod wordmark;

#[cfg(test)]
mod touch_tests;

use rune::{AppSpec, ImageCache, KeyEvent, Tx};
use app::App;

// Reuse the checked-in Geist Sans source asset (SIL OFL 1.1) for offline releases.
const GEIST_SANS: &[u8] =
    include_bytes!("../../../neoism-agent/sdk/typescript/packages/gui/scripts/assets/geist/Geist-Variable.ttf");

pub const FONTS: &[&[u8]] = &[
    GEIST_SANS,
    include_bytes!("../assets/fonts/GeistMono-Regular.otf"),
    include_bytes!("../assets/fonts/GeistMono-Bold.otf"),
    include_bytes!("../assets/fonts/GeistMono-Italic.otf"),
    include_bytes!("../assets/fonts/GeistMono-BoldItalic.otf"),
    include_bytes!("../assets/fonts/CascadiaCodeNF-Regular.otf"),
    include_bytes!("../assets/fonts/PressStart2P-Regular.ttf"),
    include_bytes!("../assets/fonts/SymbolsNerdFontMono-Regular.ttf"),
];

fn setup(app: &mut App, waker: rune::Waker) {
    // iOS follows the paired host; headless fixtures must never create a profile.
    if !cfg!(target_os = "ios") && std::env::var_os("NEOISM_RUNE_OFFLINE").is_none()
        && let Ok(avatar) = neoism_protocol::agent::initialize_neo_avatar(&config::dir().join("neo-avatar.json")) {
        app.neo_lights.set_local(avatar);
    }
    app.waker = Some(waker.clone());
    let images = ImageCache::new(waker.clone());
    app.wordmark.load(&images, wordmark::tint_for(app.pal));
    app.tools.icons.load(&images);
    app.images = Some(images);
    // Headless renders (`--snap`, `--tree`) draw the reference look without a daemon.
    if !app.chat_first && std::env::var_os("NEOISM_RUNE_OFFLINE").is_none() {
        let wake = waker.clone();
        let (daemon, inbox) = daemon::Daemon::start(move || wake());
        app.daemon = Some(daemon);
        app.inbox = Some(inbox);
    }
    if app.chat_first { crate::shells::chat_first::restore_device(app); return; }
    #[cfg(target_os = "macos")]
    let documents = app.launch_documents.take();
    #[cfg(target_os = "macos")]
    let (fresh, files) = documents.as_deref().map(|files| (true, files))
        .unwrap_or_else(|| (startup::fresh_window(), startup::files()));
    #[cfg(not(target_os = "macos"))]
    let (fresh, files) = (startup::fresh_window(), startup::files());
    // An explicit open never restores an unrelated workspace over the requested one.
    app.recover_session(fresh);
    for file in files { app.open_file(&file.to_string_lossy(), None); }
}

/// `src/demo.rs` open with rust-analyzer attached and two diagnostics.
/// Finished blocks for the terminal scenes: command, output lines, exit status.
const TERMINAL_FIXTURE: [(&str, &[&str], i32); 3] = [
    ("git status --short", &[" M rune/app/src/home/view.rs", " M rune/app/src/workspace.rs", "?? rune/app/src/home/actions.rs"], 0),
    ("ls src", &["agent", "app.rs", "daemon.rs", "editor", "home", "keys.rs", "main.rs", "session.rs"], 0),
    ("cargo test --release", &["running 132 tests", "test result: ok. 132 passed; 0 failed"], 0),
];

fn lsp_fixture(s: &mut App) {
    s.open_file("src/demo.rs", None);
    s.apply_opened_file("src/demo.rs", b"fn main() {\n    let mut items = Vec::new();\n    items.pu\n    println!(\"{}\", items.len());\n}\n");
    s.apply_editor_reply(serde_json::json!({"LspSnapshot": {"surface_id": "rune-editor:src/demo.rs", "filetype": "rust",
        "servers": [{"name": "rust-analyzer", "binary": "rust-analyzer", "filetype": "rust", "state": "active"}]}}));
    let diag = |severity: &str, line: u32, col: u32, end: u32, message: &str| serde_json::json!({
        "severity": severity, "message": message, "source": "rust-analyzer", "line": line, "col": col, "end_line": line, "end_col": end, "lnum": line + 1});
    s.apply_editor_reply(serde_json::json!({"Diagnostics": {"surface_id": "rune-editor:src/demo.rs", "items": [
        diag("Warn", 1, 12, 17, "variable does not need to be mutable"),
        diag("Error", 2, 10, 12, "no field `pu` on type `Vec<_>`"),
    ]}}));
}

fn lsp_completion_fixture(app: &mut App) {
    lsp_fixture(app);
    if let Some(b) = app.active_buffer_mut() {
        b.doc.mode = editor::document::Mode::Insert;
        b.doc.set_cursor(editor::vim::Pos { line: 2, col: 12 });
        b.lsp.completion = Some(editor::lsp::Completion { seq: 9, line: 2, start: 10, items: Vec::new(), selected: 0 });
    }
    let item = |label: &str, kind: &str, detail: &str| serde_json::json!({"label": label, "kind": kind, "detail": detail, "insert_text": label});
    app.apply_editor_reply(serde_json::json!({"LspCompletions": {"seq": 9, "items": [
        item("push", "method", "fn(&mut self, T)"), item("push_within_capacity", "method", "fn(&mut self, T) -> Result"),
        item("pop", "method", "fn(&mut self) -> Option<T>"), item("capacity", "method", "fn(&self) -> usize"),
        item("PUBLIC", "constant", "usize"),
    ]}}));
}

fn poll(app: &mut App, clock: f64, tx: &mut Tx) -> bool {
    let started = std::time::Instant::now();
    #[cfg(feature = "frame-profile")]
    ui::fps::profile_start();
    let rerun = poll_frame(app, clock, tx);
    static BURN: std::sync::LazyLock<u64> = std::sync::LazyLock::new(|| std::env::var("NEOISM_RUNE_BURN_US").ok().and_then(|v| v.parse().ok()).unwrap_or(0));
    while (started.elapsed().as_micros() as u64) < *BURN { std::hint::spin_loop(); }
    ui::fps::polled(started, rerun);
    rerun
}

fn poll_frame(app: &mut App, clock: f64, tx: &mut Tx) -> bool {
    static TRACE_POLL: std::sync::LazyLock<bool> = std::sync::LazyLock::new(|| std::env::var_os("NEOISM_RUNE_TRACE_POLL").is_some());
    let mut wakes: Vec<(&str, std::time::Duration)> = Vec::new();
    macro_rules! wake { ($name:expr, $d:expr) => {{ let d = $d; if *TRACE_POLL { wakes.push(($name, d)); } tx.wake_after(d); }} }
    // Terminal output is parsed as it arrives; blocks and grids are re-read once per frame.
    let changed = drive::tick(app, clock, tx) | replay::tick(app, clock, tx) | app.poll_usage() | app.poll_harness_status();
    app.git_review_tick(tx);
    app.git_issues_tick(tx);
    let changed = changed | glass_selection::poll(app, tx);
    let changed = changed | app.poll_system_theme(tx);
    let changed = changed | goal_celebration::poll(app, tx);
    let changed = changed | connection_celebration::poll(app, tx);
    #[cfg(target_os = "ios")]
    app.chat_activation(rune::activation_count());
    let (inbound_changed, inbound_pending) = app.drain();
    let (mcp_wait, mcp_changed) = app.mcp_oauth_tick(std::time::Instant::now());
    if let Some(wait) = mcp_wait { wake!("mcp-oauth", wait); }
    let changed = changed | app.poll_workflows();
    let changed = changed | app.poll_neo(tx);
    let changed = changed | app.poll_neo_profile(tx);
    let changed = changed | app.poll_mobile_outbox(tx, std::time::Instant::now());
    let changed = changed | app.poll_skill_attachments();
    let changed = changed | app.poll_personal_skill();
    let (reconnect_wait, reconnect_changed) = app.connection.reconnect_notice(std::time::Instant::now());
    if let Some(wait) = reconnect_wait { wake!("reconnect-notice", wait); }
    let changed = changed | reconnect_changed;
    let fonts_changed = app.sync_font_families(tx);
    let changed = changed | inbound_changed | mcp_changed | fonts_changed | app.take_decoded_previews() | app.poll_server() | app.sync_terminals(tx);
    let changed = changed | (app.chat_first && crate::shells::chat_first::poll_pairing(app)) | app.poll_background_import();
    let changed = changed | crate::ui::phone_share::poll(app, tx);
    #[cfg(target_os = "ios")]
    let changed = changed | crate::mobile_dictation::poll(app, tx);
    #[cfg(any(target_os = "ios", target_os = "macos"))]
    let changed = changed | mobile_qr::poll(app);
    #[cfg(target_os = "ios")]
    let changed = changed | mobile_photo::poll(app);
    let (goal_wait, goal_changed) = app.goals_tick();
    if let Some(wait) = goal_wait { wake!("goal-age", wait); }
    let changed = changed | goal_changed;
    if inbound_pending { wake!("inbox", std::time::Duration::ZERO); }
    // Coalesce text edits separately from Rune's display-paced glyph animation.
    let (stream_due, stream_wait) = app.stream_pace.due(std::time::Instant::now());
    if let Some(wait) = stream_wait { wake!("stream", wait); }
    app.poll_closing_connections(tx);
    if app.picker.as_ref().is_some_and(|p| p.mode == palette::Mode::Servers) {
        wake!("server-list", std::time::Duration::from_secs(1));
    }
    if app.quit_requested {
        if !app.session_closed { app.save_session(true); }
        tx.quit();
        return true;
    }
    if let Some(wait) = app.save_session(false) { wake!("session", wait); }
    // The wordmark eases hover, shimmers and plays click effects off the frame clock.
    let visible_wordmarks = app.visible_wordmarks();
    // The wordmark's idle motion runs on live bindings: frames keep coming without re-running
    // the views; only a newly shown wordmark or a click effect rebuilds.
    let (wordmark_moving, animating) = app.wordmark.tick(&visible_wordmarks, clock);
    if wordmark_moving { wake!("wordmark", std::time::Duration::ZERO); }
    if animating { wake!("wordmark-effect", std::time::Duration::ZERO); }
    // Tools and conversation status marks share live offsets. Tabs move without the sidebar.
    app.tools.clock = clock;
    // A live write can trigger another poll. Gate the writes, not just the timer.
    let status_step = std::time::Duration::from_millis(62); // spinners only
    let status_now = std::time::Instant::now();
    let status_wait = app.status_tick.map_or(std::time::Duration::ZERO, |at| status_step.saturating_sub(status_now.duration_since(at)));
    let spinner = app.running_tools() || app.server.progress().is_some() || app.sidebar_working() || app.project_job.is_some()
        || app.composer.picker.as_ref().is_some_and(|p| p.oauth_wait().is_some())
        || app.tabs.iter().any(|t| agent::sidebar::Status::for_tab(app, &t.kind).animated());
    if spinner && status_wait.is_zero() {
        app.tools.spinner.tick(clock, app.ty.scale());
        if let Some(letters) = app.tools.script_letters.get() { letters.tick(clock as f32, app.ty.scale(), app.pal); }
    }
    // A chat table under the turning wheel shows its scroll bar.
    let (history_wait, history_changed) = app.history_skeleton_tick(std::time::Instant::now());
    if let Some(wait) = history_wait { wake!("history-skeleton", wait); }
    let changed = changed || history_changed;
    let (table_changed, table_held) = app.table_tick();
    // A hovered title too long for its tab or row slides to show the rest.
    let (marquee_wake, marquee_changed, marquee_moving) = app.marquee_tick(clock);
    if let Some(delay) = marquee_wake { wake!("marquee", delay); }
    let table_changed = table_changed | marquee_changed;
    if table_held { wake!("table-bar", std::time::Duration::from_millis(300)); }
    // The input bar's stars sparkle while one is on screen (live opacities, ten steps a second).
    if !app.chat_first && app.tick_stars(clock) { wake!("stars", std::time::Duration::from_millis(100)); }
    // Visible avatars need their own frames even in an idle solo chat.
    if app.orbs_on_screen() && let Some(next) = app.orbs.tick() {
        wake!("orbs", next);
    }
    app.editor_follow_cursor(tx);
    app.tree_follow_selection(tx);
    app.conversation_follow(tx);
    app.conversation_autoload();
    let changed = changed | app.read_neo_reply();
    app.touch_history_tick();
    if let Some(wait) = app.project_add_tick() { wake!("project-add", wait); }
    if let Some(wait) = app.fork_tick() { wake!("fork", wait); }
    if let Some(wait) = app.catalog_tick() { wake!("model-catalog", wait); }
    let mode_changing = app.tick_mode_pill() | app.tick_chip_scramble();
    // Wheel and trackpad motion on every scroll view, stepped on the frame clock.
    // A just-sent message glides to the top of its transcript (`agent/turn.rs`).
    let turning = app.turn_tick(tx);
    let gliding = app.scrollers.step(clock, tx) | app.editor_jump_springs(tx) | turning;
    // A transcript's steps hold a row rather than an offset (`agent/anchor.rs`).
    app.place_conversations(tx);
    let rail_bottom = app.rail_follow_bottom() | app.timeline_away_tick();
    if gliding { wake!("glide", std::time::Duration::ZERO); }
    if mode_changing { wake!("mode", std::time::Duration::ZERO); }
    let panes_changed = app.sync_panes();
    // A file that just came back on screen goes back to where it was scrolled.
    let scroll_restoring = app.editor_keep_scroll(tx) | app.conversations_keep_scroll(tx);
    // Sub-agents that finished a moment ago leave the conversations sidebar on time.
    let (family_wake, family_changed) = app.family_rows_tick();
    // A tree row being dragged: its target folder shivers and springs open on the frame clock.
    let (tree_dragging, tree_drag_changed) = app.tree_drag_tick();
    if tree_dragging { wake!("tree-drag", std::time::Duration::ZERO); }
    if let Some(delay) = family_wake { wake!("family-rows", delay); }
    if scroll_restoring { wake!("scroll-restore", std::time::Duration::ZERO); }
    app.tree_ensure_listed();
    // The directory-owning terminal's `cd` moves the workspace view with it.
    let panes_changed = app.follow_main_terminal() || panes_changed;
    app.follow_tab_chrome(tx);
    // Shared documents: send what was typed, carry out undo; then who is where.
    let shared_changed = app.collab_flush();
    let (presence_wake, presence_changed) = app.presence_tick();
    if let Some(delay) = presence_wake { wake!("presence", delay); }
    if let Some(delay) = app.peer_blink_tick() { wake!("peer-blink", delay); }
    let flashing = app.editor_tick();
    let external_landing = app.external_edit_tick();
    if external_landing { wake!("external-edit", std::time::Duration::ZERO); }
    let mouse_changed = app.editor_mouse_tick(tx);
    let diagrams_changed = app.mermaid_cache.poll();
    let spelling_changed = editor::markdown::spelling_changed(app);
    // Edited buffers re-sync to the language servers once typing settles.
    if let Some(delay) = app.lsp_tick() { wake!("lsp", delay); }
    if flashing { wake!("flash", std::time::Duration::ZERO); }
    let focus_changed = app.sync_field_focus();
    // A selecting drag resting at the transcript's edge keeps scrolling it.
    let edge_scrolling = app.timeline_edge_scroll(tx);
    if edge_scrolling { wake!("edge", std::time::Duration::ZERO); }
    // The live turn's status line animates on live bindings; it rebuilds only on state changes.
    let (activity_wait, activity_changed) = app.poll_chat_animation(clock);
    if let Some(wait) = activity_wait { wake!("activity", wait); }
    if spinner {
        if status_wait.is_zero() { app.status_tick = Some(status_now); }
        wake!("status", if status_wait.is_zero() { status_step } else { status_wait });
    } else { app.status_tick = None; }
    // The finder searches once its query settles.
    if let Some(delay) = app.finder_tick(std::time::Instant::now()) { wake!("finder", delay); }
    // A pressed Copy button reads "Copied" for a moment.
    if let Some(wait) = app.copy_feedback_tick() { wake!("copied", wait); }
    // A `/piss` … `/praise` skit plays on the frame clock.
    let skit = app.tick_effect();
    if skit { wake!("skit", std::time::Duration::ZERO); }
    // The cursor trails and blinks on its own schedule.
    app.browser_follow(tx);
    app.settings_reveal(tx);
    app.poll_config_reload(tx);
    let list_sliding = app.step_list_residual(clock);
    // In a file the cursor is part of the text: it rides the scroll rather than chasing it.
    let riding = app.cursor_riding();
    app.cursor.carry(riding.as_ref().map(|(key, offset)| (key.as_str(), *offset)));
    let target = app.cursor_target();
    let cursor_wake = app.cursor.tick(target, std::time::Instant::now());
    if let Some(delay) = cursor_wake { wake!("cursor", delay); }
    if std::env::var_os("NEOISM_RUNE_TRACE_CURSOR").is_some() {
        let q = app.cursor.trail.quad();
        eprintln!("cursor {:.3} target {:?} quad {:?}", clock, target.map(|t| t.map(|v| (v * 10.0).round() / 10.0)), q.map(|c| c.map(|v| (v * 10.0).round() / 10.0)));
    }
    // Everything the app steps itself once a frame (glides, the cursor trail, the yank flash,
    // the mode pill, the wordmark, skits) keeps Rune drawing every vblank
    // while it runs; a poll wake alone is held to a 16.7 ms timer on Linux, i.e. 60 fps.
    let per_frame = gliding || list_sliding || cursor_wake == Some(std::time::Duration::ZERO) || flashing || external_landing || mode_changing
        || wordmark_moving || animating || skit || edge_scrolling || marquee_moving;
    let clip = app.cursor_clip();
    // The blink is a live opacity and travel a live offset: only the block appearing, leaving,
    // changing shape (a trail) or clip re-runs the views (`Cursor::place`).
    let glass_changed = glass_cursor::update(app, target);
    let moving = per_frame || glass_cursor::animating();
    if cfg!(target_os = "macos") {
        // The display link handles zero-delay wakes directly. A synthetic spring
        // outlives each cursor blink and overlaps the next one.
        if moving { wake!("motion", std::time::Duration::ZERO); }
    } else {
        app.keep_vsync(moving);
    }
    let caret_changed = (app.cursor.place(clip) && !app.cursor.native_glass) | glass_changed;
    // Refresh the FPS pill when the measured rate moves; check again as old frames age out.
    // While animating, the pill shows the presentation rate; at rest it holds the last one.
    // At most twice a second, and through the pill's live text: only its first reading mounts
    // the pill (a view run); later readings repaint the label without re-running anything or
    // moving the pill chain (the label is three digits wide).
    let due = app.fps_at.is_none_or(|at| at.elapsed() >= std::time::Duration::from_millis(500));
    let mut fps_changed = false;
    if due {
        let meter = app.fps_meter.borrow();
        let fps = meter.rate(std::time::Instant::now());
        let presented = meter.is_presented();
        fps_changed = app.fps.is_some() != fps.is_some() || app.fps_presented != presented;
        app.fps = fps;
        app.fps_presented = presented;
        app.fps_at = Some(std::time::Instant::now());
        app.fps_live.set(ui::status::fps_label(fps.unwrap_or(0)));
    }
    let images_changed = app.inline_images_changed();
    if let Some(delay) = app.chat_image_retry_delay() { wake!("chat-images", delay); }
    let pdf_changed = crate::agent::pdf::poll(app);
    let rerun = spelling_changed || diagrams_changed || images_changed || pdf_changed || animating || changed || tree_drag_changed || table_changed || scroll_restoring || family_changed || shared_changed || presence_changed || stream_due || fps_changed || caret_changed || focus_changed || panes_changed || skit || activity_changed || flashing || mouse_changed || mode_changing || rail_bottom;
    // `NEOISM_RUNE_TRACE_POLL=1`: which term re-ran the views (each is a full view run).
    if *TRACE_POLL && (rerun || !wakes.is_empty()) {
        let terms = [("animating", animating), ("changed", changed), ("stream", stream_due), ("fps", fps_changed), ("caret", caret_changed),
            ("focus", focus_changed), ("panes", panes_changed), ("skit", skit), ("activity", activity_changed), ("flashing", flashing), ("mouse", mouse_changed), ("mode", mode_changing), ("rail", rail_bottom)];
        eprintln!("[poll] {:.3} rerun={} wakes={}", clock, terms.iter().filter(|(_, on)| *on).map(|(n, _)| *n).collect::<Vec<_>>().join(","),
            wakes.iter().map(|(n, d)| format!("{n}:{:.1}", d.as_secs_f64() * 1000.0)).collect::<Vec<_>>().join(","));
    }
    if rerun { app.stream_pace.ran(std::time::Instant::now()); }
    rerun
}

fn on_key(app: &mut App, event: &KeyEvent, tx: &mut Tx) -> bool {
    keys::on_key(app, event, tx)
}

fn app_spec() -> AppSpec<App> {
    AppSpec::<App> {
        fonts: FONTS,
        families: (ui::fonts::CHAT_SLOT, ui::fonts::MONO),
        setup: Some(setup),
        poll: Some(poll),
        on_key: Some(on_key),
        scenes: &[
            ("welcome", |_| {}),
            ("timeline-long-user-token", |s| {
                let token = "0123456789abcdef".repeat(8);
                s.load_fixture("long-user-token", "Long user token", &serde_json::json!([
                    {"id": "short", "role": "User", "kind": "User", "text": "Short message"},
                    {"id": "long", "role": "User", "kind": "User", "text": format!("> {token}\n\nCheck this identifier:\n{token}\nThanks!")},
                ]).to_string());
            }),
            ("timeline-inline-image", |s| {
                let source = concat!("An inline local preview:\n\n![NEOISM preview](", env!("CARGO_MANIFEST_DIR"), "/assets/splash/neoism-wordmark.png)");
                for image in s.message_images("inline-image", source).values() { let _ = image.wait(); }
                s.load_fixture("inline-image", "Inline image preview", &serde_json::json!([{
                    "id": "inline-image", "role": "Assistant", "kind": "Assistant", "text": source,
                }]).to_string());
            }),
            ("assistant-gallery", agent::gallery::scene),
            ("timeline-pdf", agent::pdf::scene),
            ("welcome-fire", |s| {
                s.wordmark.fire_enabled = true;
            }),
            ("welcome-fire-click", |s| {
                s.wordmark.fire_enabled = true;
                let key = wordmark::host_key("splash", s.active_tab().id);
                s.wordmark.replay(&key);
            }),
            ("welcome-fire-light", |s| {
                s.pal = ui::theme::palette("neoism_light");
                if let Some(images) = &s.images {
                    s.wordmark.load(images, wordmark::tint_for(s.pal));
                    for letter in &s.wordmark.letters { let _ = letter.wait(); }
                }
                s.wordmark.fire_enabled = true;
            }),
            ("welcome-fire-light-click", |s| {
                s.pal = ui::theme::palette("neoism_light");
                if let Some(images) = &s.images {
                    s.wordmark.load(images, wordmark::tint_for(s.pal));
                    for letter in &s.wordmark.letters { let _ = letter.wait(); }
                }
                s.wordmark.fire_enabled = true;
                let key = wordmark::host_key("splash", s.active_tab().id);
                s.wordmark.replay(&key);
            }),
            ("welcome-fire-themed", |s| {
                s.pal = ui::theme::palette("catppuccin_mocha");
                if let Some(images) = &s.images {
                    s.wordmark.load(images, wordmark::tint_for(s.pal));
                    for letter in &s.wordmark.letters { let _ = letter.wait(); }
                }
                s.wordmark.fire_enabled = true;
            }),
            ("git-panel", |s| git::fixture(s, false)),
            ("git-review", |s| git::fixture(s, true)),
            ("git-review-long", git::long_fixture),
            ("git-pulls", |s| git::pulls_fixture(s, false)),
            ("git-pull", |s| git::pulls_fixture(s, true)),
            ("git-pull-files", |s| { git::pulls_fixture(s, true); s.git_pull_files_fixture(); }),
            ("git-pull-loading", |s| { git::pulls_fixture(s, true); s.git_panel.pulls.detail = None; }),
            ("git-issues", |s| git::issues_fixture(s, false)),
            ("git-issue", |s| git::issues_fixture(s, true)),
            ("git-review-nowrap", |s| { git::fixture(s, true); s.git_panel.review.no_wrap = true; s.git_review_fixture_relayout(); }),
            ("git-review-split", |s| { git::fixture(s, true); s.git_panel.review.split = true; s.git_review_fixture_relayout(); }),
            ("agent-new", |s| { s.open_tab(tabs::TabKind::Agent { session: None }); }),
            ("agent-subagent-models", |s| {
                s.open_tab(tabs::TabKind::Agent { session: None });
                s.fixture_subagent_models();
            }),
            ("agent-external-work", |s| {
                use neoism_protocol::agent::AgentServerMessage;
                s.focused_view = true;
                s.load_fixture("root", "External subagents", r#"[
                    {"id":"prompt","kind":"User","role":"User","text":"Survey the frontend and backend."},
                    {"id":"read","kind":"Tool","role":"Assistant","tool":"read","title":"README.md","status":"completed"},
                    {"id":"claude","kind":"Tool","role":"Assistant","tool":"task","title":"Survey the frontend","agent_kind":"claude","status":"completed","detail":"task_id: frontend\nstatus: running"},
                    {"id":"codex","kind":"Tool","role":"Assistant","tool":"task","title":"Survey the backend","agent_kind":"codex","status":"completed","detail":"task_id: backend\nstatus: running"}
                ]"#);
                s.apply_agent(AgentServerMessage::CatalogFamily { session_id: "root".into(), snapshot: serde_json::json!({
                    "rootSessionId":"root", "familyRevision":1, "branches":[
                        {"sessionId":"frontend","parentSessionId":"root","status":"outstanding"},
                        {"sessionId":"backend","parentSessionId":"root","status":"outstanding"}
                    ]
                }) });
                s.apply_agent(AgentServerMessage::StreamingState { session_id: "root".into(), state: neoism_protocol::agent::StreamingState::Working, label: None });
            }),
            ("usage", |s| s.usage_fixture("accounts")),
            ("usage-loading", |s| s.usage_fixture("loading")),
            ("usage-empty", |s| s.usage_fixture("empty")),
            ("usage-error", |s| s.usage_fixture("error")),
            ("tasks", |s| s.fixture_tasks("multiline")),
            ("tasks-empty", |s| s.fixture_tasks("empty")),
            ("tasks-long", |s| s.fixture_tasks("long")),
            ("goals", |s| s.fixture_goals("active")),
            ("goals-paused", |s| s.fixture_goals("paused")),
            ("goal-celebration", goal_celebration::fixture),
            ("connected", connection_celebration::fixture),
            ("connected-light", |s| { s.pal = ui::theme::palette("neoism_light"); connection_celebration::fixture(s); }),
            ("goal-celebration-light", |s| { s.pal = ui::theme::palette("neoism_light"); goal_celebration::fixture(s); }),
            ("goals-complete", |s| s.fixture_goals("complete")),
            ("goals-empty", |s| s.fixture_goals("empty")),
            ("goals-loading", |s| s.fixture_goals("loading")),
            ("composer-tokens", |s| {
                s.open_tab(tabs::TabKind::Agent { session: None });
                s.insert_skill_pill("review", None);
                s.paste_composer_text(&"A substantial pasted block with Unicode λ and preserved line breaks.\n".repeat(100));
                s.tabs[s.active].draft.paste(" Explain this.");
                let img = image::RgbaImage::from_pixel(64, 40, image::Rgba([40, 100, 220, 255]));
                let mut bytes = std::io::Cursor::new(Vec::new());
                img.write_to(&mut bytes, image::ImageFormat::Png).expect("png");
                s.attach_bytes("picture.png", "image/png", bytes.into_inner());
            }),
            ("skills-mention", |s| {
                s.open_tab(tabs::TabKind::Agent { session: None });
                s.tabs[s.active].draft.paste("Please use $rev");
                s.composer_changed();
                s.apply_agent(neoism_protocol::agent::AgentServerMessage::SkillCatalog {
                    skills: serde_json::from_value(serde_json::json!([
                        {"name":"review", "description":"Review changes for bugs and regressions"},
                        {"name":"release", "description":"Prepare a release"}
                    ])).expect("skills fixture"),
                });
            }),
            // A sent message with an image and another waiting in the composer;
            // `NEOISM_RUNE_PREVIEW=1` opens the sent one full-window.
            ("agent-attach", |s| {
                s.load_fixture("attach", "Attachments", "[]");
                let png = |w: u32, h: u32, tint: u8| {
                    let img = image::RgbaImage::from_fn(w, h, |x, y| image::Rgba([(x * 255 / w) as u8, (y * 255 / h) as u8, tint, 255]));
                    let mut out = std::io::Cursor::new(Vec::new());
                    img.write_to(&mut out, image::ImageFormat::Png).expect("png");
                    out.into_inner()
                };
                s.attach_bytes("diagram.png", "image/png", png(480, 300, 200));
                if std::env::var_os("NEOISM_RUNE_PHOTO_STACK").is_some() {
                    for n in 1..4 {
                        s.attach_bytes(&format!("photo-{n}.png"), "image/png", png(420, 420, n * 60));
                    }
                }
                let i = s.active;
                s.tabs[i].draft.paste("what does this diagram show?");
                s.submit();
                s.attach_bytes("screenshot.png", "image/png", png(300, 420, 60));
                if std::env::var_os("NEOISM_RUNE_PREVIEW").is_some() {
                    s.attach.preview = Some(agent::attach::Preview { key: "history:".to_owned(), name: "diagram.png".into() });
                    let id = s.sessions.get("attach").and_then(|x| x.messages.last()).map(|m| m.id.clone()).unwrap_or_default();
                    if let Some(p) = &mut s.attach.preview { p.key = format!("history:{id}:0"); }
                }
            }),
            ("image-viewer", |s| {
                let path = concat!(env!("CARGO_MANIFEST_DIR"), "/assets/splash/neoism-wordmark.png");
                s.open_file(path, None);
                if let tabs::TabKind::Image { path } = &s.active_tab().kind {
                    if let Some(image) = s.viewer_file_image(s.active_tab().id, path) { let _ = image.wait(); }
                }
            }),
            ("sidebar", |s| s.sidebar = Some(app::Sidebar::Conversations)),
            ("model-accounts", |s| {
                use neoism_protocol::agent::{AgentServerMessage as M, ModelInfo, ProviderInfo, ProviderConnectionInfo};
                s.load_fixture("model-accounts", "Choose a model account", "[]");
                s.apply_agent(M::ProviderCatalog { providers: vec![ProviderInfo { id: "openai".into(), name: "OpenAI".into(),
                    models: vec![ModelInfo { id: "gpt-6.1-sol".into(), name: "GPT-6.1 Sol".into(), context_limit: None }] }],
                    catalog_status: None, request_id: None });
                s.run_slash("/model openai/gpt-6.1-sol", &mut rune::Tx::default());
                if std::env::var_os("NEOISM_RUNE_MODEL_MODAL").is_some() { s.composer.card_modal = true; }
                s.apply_agent(M::ConnectConnections { provider: "openai".into(), connections: ["Personal", "Work"].iter().enumerate().map(|(i, label)| ProviderConnectionInfo {
                    provider_id: "openai".into(), connection_id: format!("account-{i}"), label: (*label).into(), auth_type: "oauth".into(), is_default: i == 0,
                }).collect() });
            }),
            ("model-menu", |s| {
                use neoism_protocol::agent::{AgentServerMessage as M, ModelInfo, ProviderInfo};
                s.load_fixture("model-menu", "Model menu", "[]");
                let providers: [(&str, &str, &[(&str, &str)]); 2] = [
                    ("openai", "OpenAI", &[("gpt-6.2-sol", "GPT-6.2 Sol")]),
                    ("anthropic", "Anthropic", &[("claude-sonnet-5", "Claude Sonnet 5"), ("claude-opus-4-6", "Claude Opus 4.6"), ("claude-haiku-4-5", "Claude Haiku 4.5")]),
                ];
                s.apply_agent(M::ProviderCatalog { providers: providers.into_iter().map(|(id, name, models)| ProviderInfo { id: id.into(), name: name.into(),
                    models: models.iter().map(|&(id, name)| ModelInfo { id: id.into(), name: name.into(), context_limit: None }).collect() }).collect(), catalog_status: None, request_id: None });
                s.composer.selection.model = "anthropic/claude-sonnet-5".into();
                s.composer.selection.thinking = "high".into();
                s.sync_chips();
                s.open_selection(agent::slash::Kind::Model);
                if std::env::var_os("NEOISM_RUNE_MODEL_MODAL").is_some() { s.composer.card_modal = true; }
            }),
            ("reply-strip", |s| { s.load_fixture("reply", "Reply strip", include_str!("../fixtures/mcp-timeline.json")); s.reply_to_message("reply", "Hi! What are you working on? I can help with code, answer questions, or review a change."); }),
            ("reply-bubble", |s| s.load_fixture("reply-bubble", "Reply bubble", r#"[{"id":"u1","role":"User","kind":"User","author":"me","title":"","text":"> Six seveeen. Still going strong, huh? This quoted answer is long enough that it has to wrap inside the chip instead of running out past the edge of the bubble it sits in.\n\nhi","status":"","tool":"","output_kind":"Text","lang":"","line_offset":null,"detail":"","todos":[],"usage":null,"created_at":1}]"#)),
            ("sessions-menu", |s| {
                let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64);
                s.load_fixture("sessions-menu", "Sessions menu", "[]");
                s.threads = [("a", "Neoism Release", "/projects/neoism", 40, true), ("b", "Swift-Cursor", "/projects/neoism", 4_000, false), ("d", "Rune layout", "/projects/rune", 90_000, false), ("e", "Dotfiles", "", 700_000, false)]
                    .iter().map(|(id, title, dir, age, pinned)| serde_json::from_value(serde_json::json!({
                        "session_id": id, "title": title, "directory": (!dir.is_empty()).then_some(dir), "updated_at": now.saturating_sub(age * 1000), "pinned": pinned,
                    })).unwrap()).collect();
                s.thread_activity.insert("b".into(), "running".into());
                s.run_slash("/sessions", &mut rune::Tx::default());
            }),
            ("context-panel", |s| { s.load_fixture("ctx", "Context panel", include_str!("../fixtures/tools-timeline.json")); s.toggle_context_panel(); }),
            ("slash", |s| {
                s.open_tab(tabs::TabKind::Agent { session: None });
                let i = s.active;
                s.tabs[i].draft.replace_text("/");
                s.composer_changed();
            }),
            ("mcp-icons", |s| {
                s.open_tab(tabs::TabKind::Agent { session: None });
                s.open_mcp();
                s.apply_agent(neoism_protocol::agent::AgentServerMessage::McpCatalog {
                    status: serde_json::from_str(include_str!("../fixtures/mcp-catalog.json")).unwrap(), directory: None,
                });
            }),
            ("mcp-timeline", |s| {
                s.load_fixture("mcp-icons", "Server-supplied artwork", include_str!("../fixtures/mcp-timeline.json"));
                s.sessions.get_mut("mcp-icons").unwrap().live_from = Some(0);
            }),
            ("tab-overflow", |s| {
                for i in 0..16 { let path = format!("source_{i}.rs"); s.open_file(&path, None); s.apply_opened_file(&path, b"let value = 1;\n"); }
                for i in 0..12 { s.new_workspace(); s.workspace_name = format!("Workspace {i}"); }
                s.select_workspace(0);
            }),
            ("tab-reorder", |s| {
                s.workspace_name = "First".into();
                s.open_file("first.rs", None); s.apply_opened_file("first.rs", b"let first = 1;\n");
                s.open_tab(tabs::TabKind::Agent { session: None });
                s.new_workspace(); s.workspace_name = "Second".into();
                s.new_workspace(); s.workspace_name = "Third".into();
                s.select_workspace(0);
            }),
            ("splits", |s| {
                s.split(panes::Axis::Horizontal);
                s.open_tab(tabs::TabKind::Agent { session: None });
                s.split(panes::Axis::Vertical);
            }),
            ("palette", |s| s.open_picker(palette::Mode::Commands)),
            // Change Directory's folder browser, from the launch directory.
            ("browser", |s| s.open_file_browser(browser::Mode::ChooseDirectory)),
            // Forty file hits, for the finder's list and highlight springs.
            // The real Alt+S: the daemon's file search over the working directory (`--live`).
            ("finder", |s| {
                if let Ok(dir) = std::env::current_dir() { s.cwd = dir.display().to_string(); }
                s.open_finder(finder::Mode::Files);
            }),
            ("finder-hits", |s| {
                s.open_finder(finder::Mode::Files);
                if let Some(f) = &mut s.finder {
                    let count = std::env::var("NEOISM_RUNE_FINDER_HITS").ok().and_then(|n| n.parse().ok()).unwrap_or(40);
                    f.hits = (0..count).map(|i| finder::Hit::File { path: format!("src/module_{i:02}/file_{i:02}.rs") }).collect();
                    f.loading = false;
                }
            }),
            ("themes", |s| { s.open_picker(palette::Mode::Themes); s.move_picker(2); }),
            ("backgrounds", |s| { s.open_picker(palette::Mode::Backgrounds); s.move_picker(2); }),
            // `NEOISM_RUNE_FIXTURE=history.json`: render any recorded history page.
            // `NEOISM_RUNE_FILE=<path>`: a real file in the editor, for profiling it.
            ("file", |s| {
                let path = std::env::var("NEOISM_RUNE_FILE").unwrap_or_default();
                let bytes = std::fs::read(&path).unwrap_or_default();
                s.open_file(&path, None);
                s.apply_opened_file(&path, &bytes);
            }),
            ("fixture", |s| {
                let json = std::env::var("NEOISM_RUNE_FIXTURE").ok().and_then(|p| std::fs::read_to_string(p).ok()).unwrap_or_default();
                s.load_fixture("fixture", "Fixture", &json);
            }),
            ("app-menu", |s| { s.toggle_menu(); if let Some(m) = &mut s.menu { m.selected = 1; } }),
            ("settings", |s| {
                s.open_settings();
                if let Some(settings) = &mut s.settings {
                    settings.set_descriptors(serde_json::from_str(include_str!("../fixtures/settings-schema.json")).expect("settings fixture"));
                }
            }),
            ("settings-themes", |s| { s.open_settings(); if let Some(settings) = &mut s.settings { settings.category = settings::Category::Themes; settings.loading = false; } }),
            ("settings-backgrounds", |s| {
                s.open_settings();
                let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../neoism-frontend/shared/assets/illuminated/public-domain/reusable-art/A.jpeg");
                let config = serde_json::json!({"ui": {"window": {"background-image": {"path": path, "opacity": 0.6, "pixel-size": 12, "dither": 65}}}});
                s.reload_wallpaper_from(Some(config.clone()));
                if let Some(settings) = &mut s.settings {
                    settings.category = settings::Category::Backgrounds;
                    settings.loading = false;
                    settings.values = config;
                    settings.backgrounds = palette::backgrounds::catalog(&crate::config::dir(), Some(path));
                }
            }),
            ("keybinds", |s| { s.open_settings(); if let Some(settings) = &mut s.settings { settings.category = settings::Category::Keybinds; settings.loading = false; } }),
            ("database", database::fixture),
            ("editor-splits", |s| {
                s.open_file("left.rs", None); s.apply_opened_file("left.rs", b"let left_value = 1;\n");
                s.split(panes::Axis::Horizontal);
                s.open_file("right.rs", None); s.apply_opened_file("right.rs", b"let right_value = 2;\n");
            }),
            ("about", |s| s.modal = Some(ui::modal::Modal::about())),
            // Systems/Servers from the rail's server button, with fixed entries (not the
            // desktop registries) so renders are reproducible.
            ("systems", |s| { s.open_picker(palette::Mode::Systems); palette::systems_fixture(s); }),
            ("servers", |s| { s.open_picker(palette::Mode::Servers); palette::systems_fixture(s); s.move_picker(1); }),
            // The Add Server form (Host), its Join + Fast tunnel variant, and Add system.
            ("server-form", |s| s.open_server_form()),
            ("server-creating", servers::flow::progress_fixture),
            ("server-ready", |s| {
                let invite = "https://example.opentunnel.net/";
                s.server.ready_invite = Some(invite.into());
                s.modal = Some(ui::modal::Modal::fast_server_ready("Team project", invite));
            }),
            ("workspace-phone-share", |s| {
                // Offline fixture: a public test CA (private key discarded), not a live invite.
                let invite = include_str!("../fixtures/device-v2-qr.txt").trim();
                s.modal = Some(ui::phone_share::ready(s, invite.into()));
            }),
            ("server-form-join", |s| {
                s.open_server_form();
                if let Some(form) = &mut s.form { let mut draft = form.draft().unwrap_or_default(); draft.host = false; draft.fast = true; *form = servers::form::Form::server(draft); }
            }),
            ("system-form", |s| s.open_system_form()),
            ("system-settings", |s| {
                s.open_picker(palette::Mode::Systems);
                palette::systems_fixture(s);
                s.move_picker(1);
                s.accept_picker_now(None);
            }),
            // Terminal blocks with the toolbar on the newest (hovered), its actions menu, and a
            // filtered block; the Home terminal owns the working directory (filled star).
            ("terminal-actions", |s| {
                s.fixture_blocks(&TERMINAL_FIXTURE);
                let tab = s.active_tab().id;
                if let Some(term) = s.terminals.get_mut(&tab) { term.hovered = Some(9002); term.more = Some(9002); }
            }),
            ("terminal-filter", |s| {
                s.fixture_blocks(&TERMINAL_FIXTURE);
                let tab = s.active_tab().id;
                s.toggle_block_filter(tab, 9001);
                if let Some(term) = s.terminals.get_mut(&tab) { term.filter.as_mut().unwrap().1.replace_text("rs"); }
            }),
            ("terminal-actions-themed", |s| {
                s.pal = ui::theme::palette("catppuccin_mocha");
                s.fixture_blocks(&TERMINAL_FIXTURE);
                let tab = s.active_tab().id;
                if let Some(term) = s.terminals.get_mut(&tab) { term.hovered = Some(9002); term.more = Some(9002); }
            }),
            // A second terminal next to Home: Home keeps the directory until the star moves it.
            // A full-screen program with coloured rows (status bar, selection, panels).
            ("terminal-tui", |s| {
                let tab = s.active_tab().id;
                let Some(term) = s.terminals.get_mut(&tab) else { return };
                term.shell.session = Some(format!("fixture-{tab}"));
                term.shell.ready = true;
                let mut out = String::from("\x1b[?1049h\x1b[2J\x1b[H\x1b[44;97m Codex  ~/projects/neoism                              model: gpt-6.1 \x1b[0m\r\n");
                for i in 0..14 {
                    let bg = if i == 5 { "\x1b[48;5;238m" } else if i % 4 == 0 { "\x1b[48;5;235m" } else { "" };
                    out.push_str(&format!("{bg}  {i:>2}  line of program output with \x1b[32mcolour\x1b[39m and a \x1b[43;30m tag \x1b[0m{bg}   \x1b[0m\r\n"));
                }
                out.push_str("\x1b[42;30m NORMAL \x1b[0m\x1b[48;5;236m  main.rs  \x1b[0m");
                term.shell.feed(out.as_bytes(), None);
            }),
            // Plain finished blocks: hovering one swaps its status for the toolbar.
            ("terminal-scroll", |s| s.fixture_blocks(&TERMINAL_FIXTURE)),
            ("agent-permission", |s| {
                s.load_fixture("root", "Subagent permission", "[]");
                s.apply_agent(neoism_protocol::agent::AgentServerMessage::CatalogFamily { session_id: "root".into(), snapshot: serde_json::json!({"rootSessionId":"root","familyRevision":1,"branches":[{"sessionId":"child","parentSessionId":"root","title":"Explore","status":"outstanding"}]}) });
                s.apply_agent(neoism_protocol::agent::AgentServerMessage::ToolUseRequest { session_id:"child".into(), request_id:"p".into(), tool:"bash".into(), title:"Run cargo check?".into(), patterns:vec!["cargo check *".into()], args:serde_json::Value::Null, source_agent:Some("explore".into()) });
            }),
            ("agent-child-permission", |s| {
                use neoism_protocol::agent::AgentServerMessage;
                s.load_fixture("root", "Subagent permission", "[]");
                s.apply_agent(AgentServerMessage::CatalogFamily { session_id: "root".into(), snapshot: serde_json::json!({"rootSessionId":"root","familyRevision":1,"branches":[{"sessionId":"child","parentSessionId":"root","title":"Survey architecture","agent":"claude","status":"outstanding"}]}) });
                s.open_child("root", "child");
                s.apply_agent(AgentServerMessage::ToolUseRequest { session_id:"child".into(), request_id:"p".into(), tool:"read".into(), title:"Read AGENTS.md?".into(), patterns:vec!["AGENTS.md".into()], args:serde_json::Value::Null, source_agent:Some("claude".into()) });
            }),
            ("agent-question", |s| {
                s.load_fixture("root", "Model question", "[]");
                s.apply_agent(neoism_protocol::agent::AgentServerMessage::QuestionAsked { session_id:"root".into(), request:serde_json::json!({"id":"q","questions":[{"question":"Which environment should I deploy to?","options":[{"label":"Staging","description":"Validate before release"},{"label":"Production","description":"Deploy to users"}]},{"question":"Any release notes?"}]}) });
            }),
            // A Home tab running Codex next to a Terminal running Claude Code: logos and names.
            ("terminal-agent-tabs", |s| {
                s.fixture_blocks(&TERMINAL_FIXTURE[..1]);
                let home = s.active_tab().id;
                if let Some(term) = s.terminals.get_mut(&home) { term.program = Some("codex"); }
                s.open_tab(tabs::TabKind::Terminal);
                let terminal = s.active_tab().id;
                if let Some(term) = s.terminals.get_mut(&terminal) { term.program = Some("claude"); }
            }),
            ("terminal-owner", |s| {
                s.fixture_blocks(&TERMINAL_FIXTURE[..1]);
                let home = s.active_tab().id;
                s.split(panes::Axis::Horizontal);
                s.fixture_blocks(&TERMINAL_FIXTURE[1..2]);
                let second = s.active_tab().id;
                if let Some(term) = s.terminals.get_mut(&second) { term.shell.cwd = "/tmp".into(); }
                s.set_main_terminal(second);
                let _ = home;
            }),
            // The `~` dashboard: chats from every project, grouped by folder.
            // The panel's project dropdown under the directory row, over chats from three projects.
            ("projects-menu", |s| {
                let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64);
                s.threads = [("a", "Neoism Release", "/projects/neoism", 40, "anthropic/claude"), ("b", "Swift-Cursor", "/projects/neoism", 4_000, "openai/gpt"),
                    ("d", "Rune layout", "/projects/rune", 90_000, ""), ("e", "Dotfiles", "", 700_000, "google/gemini")]
                    .iter().map(|(id, title, dir, age, model)| serde_json::from_value(serde_json::json!({
                        "session_id": id, "title": title, "directory": (!dir.is_empty()).then_some(dir), "updated_at": now.saturating_sub(age * 1000), "model": model,
                    })).unwrap()).collect();
                s.sidebar = Some(app::Sidebar::Conversations);
                s.focus = app::Focus::Sidebar;
                s.tabs.iter_mut().for_each(|t| t.draft.focused = false);
                if std::env::var_os("NEOISM_RUNE_STATUS_MARKS").is_some() {
                    // Every status mark at once: running, background, compacting, needs you, idle.
                    for (id, activity) in [("a", "running"), ("b", "background"), ("e", "permission")] { s.thread_activity.insert(id.into(), activity.into()); }
                    s.sessions.entry("d".into()).or_default().compacting = true;
                    s.threads.push(serde_json::from_value(serde_json::json!({"session_id": "f", "title": "Finished chat", "directory": "/projects/rune"})).unwrap());
                    s.finished.insert("f".into());
                    for id in ["a", "b", "d", "e", "f"] {
                        s.open_tab(crate::tabs::TabKind::Agent { session: Some(id.into()) });
                    }
                    s.tabs.iter_mut().for_each(|t| t.draft.focused = false);
                    return;
                }
                s.conv_header = Some(agent::ConvHeader::Projects);
                s.open_project_menu();
            }),
            ("project-add", |s| { s.sidebar = Some(app::Sidebar::Conversations); s.open_project_add(); }),
            ("workflows", workflows::scene),
            ("project-add-github", |s| {
                s.sidebar = Some(app::Sidebar::Conversations);
                s.cwd = "/work/neoism".into();
                s.open_project_add();
                if let Some(add) = &mut s.project_add { add.source = Some(agent::ProjectSource::GitHub); add.query.replace_text("anomalyco/rune"); }
            }),
            ("conversations-dashboard", |s| {
                let home = crate::startup::home();
                s.cwd = home.clone();
                s.workspace_name = "~".into();
                s.threads = [("a", "Neoism Release", "/projects/neoism", 9), ("b", "Swift-Cursor", "/projects/neoism", 7),
                    ("c", "Dotfiles cleanup", home.as_str(), 8), ("d", "Rune layout", "/projects/rune", 5), ("e", "Pinned plan", "/projects/rune", 1)]
                    .iter().map(|(id, title, dir, at)| serde_json::from_value(serde_json::json!({
                        "session_id": id, "title": title, "directory": dir, "updated_at": 1_700_000_000_000u64 + at * 1000, "pinned": *id == "e",
                    })).unwrap()).collect();
                s.collapsed_projects.insert("/projects/rune".into());
                // The catalog's own rows: more chats in neoism, more projects after these.
                let rest = s.threads.clone();
                let page: Vec<neoism_protocol::agent::ThreadSummary> = rest.iter().filter(|t| t.directory.as_deref() == Some("/projects/neoism")).cloned().collect();
                s.apply_agent(neoism_protocol::agent::AgentServerMessage::SessionProjects { catalog_identity: "rune-sidebar".into(), generation: 0,
                    items: (0..15).map(|i| neoism_protocol::agent::SessionProjectSummary { directory: if i == 0 { "/projects/neoism".into() } else { format!("/projects/p{i}") }, updated_ms: 100 - i }).collect(),
                    pinned_sessions: Vec::new() });
                s.apply_agent(neoism_protocol::agent::AgentServerMessage::ProjectSessionPage { catalog_identity: "rune-sidebar".into(), directory: "/projects/neoism".into(),
                    requested_cursor: None, generation: 0, threads: page, next_cursor: Some("next".into()) });
                s.threads = rest;
                s.sidebar = Some(app::Sidebar::Conversations);
                s.focus = app::Focus::Sidebar;
                s.conv_selected = 1;
            }),
            // A long file and a long tree, for walking with held arrows.
            ("editor-long", |s| {
                s.open_file("src/app.rs", None);
                s.apply_opened_file("src/app.rs", include_bytes!("app.rs"));
                let entries: Vec<_> = (0..80).map(|i| serde_json::json!({"name": format!("file_{i:02}.rs"), "is_dir": false})).collect();
                s.apply_dir_listing("", &serde_json::Value::Array(entries));
                s.sidebar = Some(app::Sidebar::Files);
            }),
            // Large, wrapped file in a narrow split: scrolling must only mount visible rows.
            ("editor-wrap", |s| {
                s.open_file("src/wrapping.ts", None);
                s.apply_opened_file("src/wrapping.ts", include_bytes!("../assets/fixtures/wrapping.ts"));
                s.buffers.get_mut("src/wrapping.ts").unwrap().doc.cursor_col = 130;
            }),
            ("editor-stress", |s| {
                s.open_file("left.rs", None);
                s.apply_opened_file("left.rs", b"// Adjacent pane stays independent.\n");
                s.split(panes::Axis::Horizontal);
                let source: String = (0..20_000).map(|i| format!("pub fn item_{i}(value: usize) -> String {{ format!(\"value: {{}} — Unicode and a wrapped source line\", value + {i}) }}\n")).collect();
                s.open_file("stress.rs", None);
                s.apply_opened_file("stress.rs", source.as_bytes());
            }),
            ("editor-md", |s| {
                s.open_file("README.md", None);
                s.apply_opened_file("README.md", include_bytes!("../../README.md"));
            }),
            ("md-code-card", |s| {
                s.open_file("code-cards.md", None);
                s.apply_opened_file("code-cards.md", b"## Editable code cards\n\nThe deadline branch also preserves input fairness:\n\n```typescript\nif (kind === \"deadline\" || kind === \"yield-frame\") {\n  timer = setTimeout(\n    enqueue,\n    kind === \"yield-frame\" ? 0 : Math.max(0, delay)\n  );\n  delayed.add(timer);\n}\nelse enqueue();\n```\n\n| Item | Result |\n| --- | --- |\n| Code | Editable |\n\n```rust\nlet greeting = \"hello, world\";\n```\n");
            }),
            ("md-interactions", |s| {
                let mut source = String::from("| Item | Owner | Status | Details | Source | Updated | Notes | Result |\n| --- | --- | --- | --- | --- | --- | --- | --- |\n");
                for i in 0..120 {
                    source.push_str(&format!("| Row {i} | Neoism | Ready | Editable **Markdown** with native Rune cells | src/editor/markdown/table.rs | Today | Trackpad, Shift-wheel and draggable scrollbar | Passed |\n"));
                }
                source.push_str("\n## Tasks\n\n- [ ] Click without moving the caret\n- [] Shorthand checkbox\n- [x] Completed task\n");
                s.open_file("md-interactions.md", None);
                s.apply_opened_file("md-interactions.md", source.as_bytes());
            }),
            ("md-images", |s| {
                let base = concat!(env!("CARGO_MANIFEST_DIR"), "/assets/splash");
                let path = format!("{base}/images.md");
                s.open_file(&path, None);
                let path = s.active_buffer().unwrap().path.clone();
                s.apply_opened_file(&path, b"# Inline images\nProse before ![Neoism](neoism-wordmark.png) and after stays editable.\n\n![[neoism-wordmark.png|260]]\n\n![Missing image](missing.png)\n\n`![code stays source](not-loaded.png)`\n");
                // Fixture only: wait for deterministic headless pixels. Interactive
                // rendering never waits for the worker.
                if s.images.is_none() { s.images = Some(ImageCache::new(std::sync::Arc::new(|| {}))); }
                if let Some(image) = s.markdown_image_at("neoism-wordmark.png", base) { let _ = image.wait(); }
                if let Some(image) = s.markdown_image_at("missing.png", base) { let _ = image.wait(); }
                s.inline_images_changed();
            }),
            ("md-page", |s| {
                let base = concat!(env!("CARGO_MANIFEST_DIR"), "/..");
                let cover = "../neoism-frontend/shared/assets/illuminated/public-domain/reusable-art/N.jpg";
                let path = format!("{base}/field-notes.md");
                let source = format!("---\ntitle: Field notes\nicon: 🦊\ncover: {cover}\ntags: [rune, notes, images]\nstatus: Draft\n---\n\n## An illustrated page\n\nA cover, icon and title are optional. The properties above are still the same editable YAML.\n\n![[app/assets/splash/neoism-wordmark.png|320]]\n\nThe text, image source and metadata share the existing document and undo history.\n");
                s.open_file(&path, None);
                let path = s.active_buffer().unwrap().path.clone();
                s.apply_opened_file(&path, source.as_bytes());
                if s.images.is_none() { s.images = Some(ImageCache::new(std::sync::Arc::new(|| {}))); }
                for src in [cover, "app/assets/splash/neoism-wordmark.png"] {
                    if let Some(image) = s.markdown_image_at(src, base) { image.wait().expect("page fixture image must decode"); }
                }
                s.inline_images_changed();
            }),
            ("external-edit", |s| editor::external_edit::fixture(s, false)),
            ("external-edit-md", |s| editor::external_edit::fixture(s, true)),
            ("mermaid", |s| ui::mermaid::fixture(s, false)),
            ("md-mermaid", |s| ui::mermaid::fixture(s, true)),
            ("editor-git", |s| editor::git::fixture(s, false)),
            ("editor-git-md", |s| editor::git::fixture(s, true)),
            ("sidebar-long", |s| {
                s.threads = (0..40).map(|i| serde_json::from_value(serde_json::json!({
                    "session_id": format!("s{i}"), "title": format!("Conversation number {i}"), "pinned": i < 2,
                }))).collect::<Result<_, _>>().expect("fixture threads");
                s.sidebar = Some(app::Sidebar::Conversations);
                s.focus = app::Focus::Sidebar;
                // The opening composer would otherwise read as a click into it (sync_field_focus).
                s.tabs.iter_mut().for_each(|t| t.draft.focused = false);
            }),
            // A Rust buffer with a live language server: diagnostics and the `K` hover card.
            ("lsp", |s| {
                lsp_fixture(s);
                if let Some(b) = s.buffers.get_mut("src/demo.rs") {
                    b.doc.set_cursor(editor::vim::Pos { line: 1, col: 24 });
                    b.lsp.hover = Some(editor::lsp::Hover { seq: 7, text: None, anchor: None });
                }
                s.apply_editor_reply(serde_json::json!({"LspHoverResult": {"seq": 7, "line": 1, "character": 24,
                    "contents": "```rust\nalloc::vec::Vec\n\npub struct Vec<T, A = Global>\n```\n\n---\n\nA contiguous growable array type, written as `Vec<T>`, short for 'vector'."}}));
                // `NEOISM_RUNE_LONG_HOVER=1`: a card taller than its limit, with links (wheel and clicks).
                if std::env::var_os("NEOISM_RUNE_LONG_HOVER").is_some() {
                    let mut text = String::from("```rust\npub struct Vec<T>\n```\n\nSee [the Vec docs](https://doc.rust-lang.org/std/vec/struct.Vec.html).\n\n");
                    for i in 0..60 { text.push_str(&format!("Paragraph {i} of the documentation, long enough to wrap in the card.\n\n")); }
                    s.apply_editor_reply(serde_json::json!({"LspHoverResult": {"seq": 7, "line": 1, "character": 24, "contents": text}}));
                }
            }),
            // The real daemon: open the launch directory's `src/main.rs` (language servers attach).
            ("lsp-live", |s| s.open_file("src/main.rs", Some(2))),
            // Insert mode after `items.pu`: the completion menu.
            ("lsp-complete", lsp_completion_fixture),
            // Nine questions and answers: the question rail in the right gutter.
            ("question-rail", |s| {
                let messages: Vec<serde_json::Value> = (0..9).flat_map(|i| [
                    serde_json::json!({"id": format!("u{i}"), "role": "User", "kind": "User",
                        "text": format!("Question {i}: how does the **frame scheduler** keep `120 Hz` while the transcript streams and the wheel glides through long answers?")}),
                    serde_json::json!({"id": format!("a{i}"), "role": "Assistant", "kind": "Assistant",
                        "text": format!("## Answer {i}\n\n{}", "The scheduler presents on the display clock and never busy-waits. ".repeat(8))}),
                ]).collect();
                s.load_fixture("fixture-rail", "Question Rail", &serde_json::Value::Array(messages).to_string());
            }),
            // Company in a shared workspace: six people on the rail (four shown, this user first,
            // "+2"), five in the open file (three orbs and "+2" on its tree row; a selection, an
            // insert beam, a block and a rainbow caret in the editor), one in another file.
            ("presence", |s| {
                use neoism_protocol::crdt::{CrdtCursorPosition as At, CrdtPeerPresence, CrdtPresenceColor, CrdtSelectionRange};
                let entries: Vec<_> = ["notes.md", "server.rs", "shared.rs"].iter().map(|name| serde_json::json!({"name": name, "is_dir": false})).collect();
                s.apply_dir_listing("", &serde_json::Value::Array(entries));
                s.sidebar = Some(app::Sidebar::Files);
                s.open_file("shared.rs", None);
                s.apply_opened_file("shared.rs", b"use std::collections::HashMap;\n\nfn main() {\n    let mut seen = HashMap::new();\n    for word in [\"shared\", \"edits\", \"shared\"] {\n        *seen.entry(word).or_insert(0) += 1;\n    }\n    println!(\"{seen:?}\");\n}\n");
                let at = |line, column| At { line, column, offset: None };
                let file = |name: &str| app::App::buffer_id(&format!("{}/{name}", s.cwd.trim_end_matches('/')));
                let peer = |name: &str, buffer: String, color: [u8; 3], cursor: (u32, u32), selection: Option<((u32, u32), (u32, u32))>, insert: bool, rainbow: bool| CrdtPeerPresence {
                    buffer_id: buffer, peer_id: format!("{}@scene", name.to_lowercase()), display_name: name.to_owned(), client_os: (name == "Grace").then(|| "windows".to_owned()),
                    color: CrdtPresenceColor { r: color[0], g: color[1], b: color[2] }, cursor: at(cursor.0, cursor.1),
                    selection: selection.map(|(a, b)| CrdtSelectionRange { anchor: at(a.0, a.1), head: at(b.0, b.1) }), insert, rainbow, updated_at_ms: 0,
                };
                s.collab.stage(vec![
                    peer("Ada", file("shared.rs"), [0xe0, 0x6c, 0x75], (5, 24), Some(((4, 8), (5, 24))), false, false),
                    peer("Bob", file("shared.rs"), [0x61, 0xaf, 0xef], (3, 17), None, true, false),
                    peer("Cy", file("shared.rs"), [0xc6, 0x78, 0xdd], (7, 4), None, false, false),
                    peer("Dee", file("shared.rs"), [0xe5, 0xc0, 0x7b], (0, 4), None, true, true),
                    peer("Eli", file("shared.rs"), [0x56, 0xb6, 0xc2], (8, 1), None, true, false),
                    peer("Grace", file("server.rs"), [0x98, 0xc3, 0x79], (0, 0), None, false, false),
                ]);
                s.peer_hover = Some("bob@scene".into());
            }),
            // The conversations sidebar with a family at work: the root's loader, three
            // sub-agents under it (working, waiting on approval, just finished) on their line,
            // and a nested one a level further in.
            ("family", |s| {
                use neoism_protocol::agent::AgentServerMessage as M;
                s.load_fixture("root-a", "Refactor the frame scheduler", "[]");
                s.load_fixture("root-b", "Why does the tree flicker on resize", "[]");
                s.sidebar = Some(app::Sidebar::Conversations);
                s.apply_agent(M::CatalogActivity { neo_completed: false, session_id: "root-a".into(), activity: "running".into() });
                let branch = |id: &str, parent: &str, status: &str, title: &str, agent: &str, pending: bool| serde_json::json!({
                    "sessionId": id, "parentSessionId": parent, "status": status, "title": title, "agent": agent, "permissionPending": pending });
                let family = |revision: u64, last: &str| M::CatalogFamily { session_id: "root-a".into(), snapshot: serde_json::json!({
                    "rootSessionId": "root-a", "familyRevision": revision, "branches": [
                        branch("child-1", "root-a", "outstanding", "Explore the pacing code", "explore", false),
                        branch("child-1a", "child-1", "outstanding", "Read the scroll spring", "explore", false),
                        branch("child-2", "root-a", "outstanding", "Patch the present loop", "build", true),
                        branch("child-3", "root-a", last, "Summarise the trace", "general", false),
                    ] }) };
                s.apply_agent(family(1, "outstanding"));
                s.apply_agent(family(2, "completed"));
            }),
            ("tree-long", |s| {
                let entries: Vec<_> = (0..80).map(|i| serde_json::json!({"name": format!("file_{i:02}.rs"), "is_dir": false})).collect();
                s.apply_dir_listing("", &serde_json::Value::Array(entries));
                s.sidebar = Some(app::Sidebar::Files);
                s.focus = app::Focus::Sidebar;
            }),
            ("tree-git", tree::git::fixture),
            // A live turn mid-stream: the animated "Crafting . . ." status line.
            ("streaming", replay::start),
            ("streaming-retry", |s| {
                use neoism_protocol::agent::AgentServerMessage as M;
                s.load_fixture("fixture-retry", "Provider retry", include_str!("../fixtures/code-timeline.json"));
                s.apply_agent(M::CatalogActivity { neo_completed: false, session_id: "fixture-retry".into(), activity: "running".into() });
                s.apply_agent(M::SessionEvent { session_id: "fixture-retry".into(), kind: "session.status".into(),
                    properties: serde_json::json!({"status": {"type": "retry", "attempt": 3, "message": "Provider is overloaded"}}) });
            }),
            ("streaming-fire-themed", |s| {
                s.pal = ui::theme::palette("catppuccin_mocha");
                s.wordmark.fire_enabled = true;
                replay::start(s);
            }),
            ("streaming-no-fire", |s| {
                s.wordmark.fire_enabled = false;
                replay::start(s);
            }),
            ("optimistic-send", |s| {
                s.load_fixture("fixture-send", "Optimistic send", "[]");
                s.submit_prompt("fixture-send", "Show my message before Crafting appears.".into());
                s.apply_agent(neoism_protocol::agent::AgentServerMessage::CatalogActivity { neo_completed: false,
                    session_id: "fixture-send".into(), activity: "running".into(),
                });
            }),
            ("background-restored", |s| {
                use neoism_protocol::agent::{AgentRuntimeSnapshot, AgentServerMessage as M, BackgroundJobRuntime};
                s.load_fixture("fixture-background", "Restored background work", include_str!("../fixtures/tools-timeline.json"));
                s.apply_agent(M::CatalogActivity { neo_completed: false, session_id: "fixture-background".into(), activity: "background".into() });
                s.apply_agent(M::RuntimeSnapshot {
                    session_id: "fixture-background".into(),
                    snapshot: AgentRuntimeSnapshot {
                        root_session_id: "fixture-background".into(),
                        running_background_tasks: Some(vec![BackgroundJobRuntime {
                            job_id: "fixture-job".into(), session_id: "fixture-background".into(), started_at: 1,
                        }]),
                        ..Default::default()
                    },
                });
            }),
            ("background-attaching", |s| {
                use neoism_protocol::agent::AgentServerMessage as M;
                s.apply_agent(M::CatalogActivity { neo_completed: false, session_id: "fixture-background".into(), activity: "background".into() });
                s.open_conversation("fixture-background");
                s.apply_agent(M::HistoryChunk { session_id: "fixture-background".into(), messages: vec![], next_cursor: None });
            }),
            ("composer-switch", |s| {
                use neoism_protocol::agent::AgentServerMessage as M;
                let provider = |id: &str, provider: &str, model: &str, thinking: &str| M::ProviderState {
                    session_id: id.into(), authoritative: true, provider_id: Some(provider.into()), model: Some(model.into()),
                    connection_id: None, agent: Some("build".into()), thinking: Some(thinking.into()), context_limit: None,
                };
                s.workspace_name = "Alpha".into();
                s.load_fixture("openai-tab", "OpenAI tab", "[]");
                let first = s.active_tab().id;
                s.apply_agent(provider("openai-tab", "openai", "gpt-6.1-sol", "high"));
                s.load_fixture("router-tab", "Router tab", "[]");
                s.apply_agent(provider("router-tab", "openrouter", "anthropic/claude-sonnet-4.5", "low"));
                s.select_tab(first);
                // A late reply for the other tab must not replace the visible chips.
                s.apply_agent(provider("router-tab", "openrouter", "anthropic/claude-sonnet-4.5", "medium"));
                s.new_workspace();
                s.workspace_name = "Beta".into();
                s.load_fixture("remote-tab", "Other workspace", "[]");
                s.apply_agent(provider("remote-tab", "openrouter", "anthropic/claude-sonnet-4.5", "low"));
            }),
            ("background-task", |s| {
                use neoism_protocol::agent::{AgentServerMessage as M, BackgroundJobRuntime};
                s.load_fixture("background", "Background task", "[]");
                s.apply_agent(M::BackgroundTasksUpdated { session_id: "background".into(), epoch: "fixture".into(), revision: 1,
                    tasks: vec![BackgroundJobRuntime { job_id: "job".into(), session_id: "background".into(), started_at: 1 }] });
            }),
            ("compaction", |s| {
                use neoism_protocol::agent::{AgentServerMessage as M, CompactionPhase, BackgroundJobRuntime};
                s.load_fixture("compact", "Compacting conversation", r#"[{"id":"reply","role":"Assistant","kind":"Assistant","text":"Earlier conversation."}]"#);
                s.apply_agent(M::Compaction { session_id: "compact".into(), phase: CompactionPhase::Started,
                    run_continues: None, text: None, reason: None });
                s.apply_agent(M::BackgroundTasksUpdated { session_id: "compact".into(), epoch: "fixture".into(), revision: 1,
                    tasks: vec![BackgroundJobRuntime { job_id: "job".into(), session_id: "compact".into(), started_at: 1 }] });
                s.sidebar = Some(app::Sidebar::Conversations);
            }),
            ("goal-started", |s| {
                s.load_fixture("goal-started", "Working toward a goal", r#"[{"id":"goal-start","role":"System","kind":"System","title":"Goal Started","text":"Ship the native composer"},{"id":"reply","role":"Assistant","kind":"Assistant","text":"I will verify the composer and fix the goal workflow."}]"#);
            }),
            ("activity", |s| {
                s.load_fixture("fixture-activity", "Frame Pacing in Rust", include_str!("../fixtures/code-timeline.json"));
                if let Some(session) = s.sessions.get_mut("fixture-activity") {
                    session.live_from = Some(session.messages.len());
                    session.streaming = true;
                }
            }),
            ("remote-activity", |s| {
                use neoism_protocol::agent::AgentServerMessage as M;
                s.apply_agent(M::CatalogActivity { neo_completed: false, session_id: "remote-run".into(), activity: "running".into() });
                s.open_conversation("remote-run");
                s.apply_agent(M::HistoryChunk { session_id: "remote-run".into(), next_cursor: None,
                    messages: serde_json::from_value(serde_json::json!([
                        {"id": "prompt", "kind": "User", "role": "User", "text": "Check the remote workspace."},
                        {"id": "thought", "kind": "Reasoning", "role": "Assistant", "text": "Inspecting the workspace and planning the next steps."}
                    ])).unwrap() });
            }),
            ("thinking-wrap", |s| {
                s.load_fixture("fixture-thinking", "Thinking line wrapping", include_str!("../fixtures/thinking-timeline.json"));
                s.sessions.get_mut("fixture-thinking").unwrap().live_from = Some(0);
            }),
            ("work-transcript", |s| {
                s.load_fixture("fixture-work", "Conversation work transcript", include_str!("../fixtures/work-transcript.json"));
                s.sessions.get_mut("fixture-work").unwrap().streaming = true;
                s.sessions.get_mut("fixture-work").unwrap().live_from = Some(0);
            }),
            ("work-focused", |s| {
                s.focused_view = true;
                s.load_fixture("fixture-work", "Conversation work transcript", include_str!("../fixtures/work-transcript.json"));
                s.sessions.get_mut("fixture-work").unwrap().streaming = true;
                s.sessions.get_mut("fixture-work").unwrap().live_from = Some(0);
            }),
            ("work-focused-settled", |s| {
                s.focused_view = true;
                s.load_fixture("fixture-work", "Conversation work transcript", include_str!("../fixtures/work-transcript.json"));
            }),
            ("agent-messages", agent::peer_message_scene),
            ("work-focused-open", |s| {
                s.focused_view = true;
                s.load_fixture("fixture-work", "Conversation work transcript", include_str!("../fixtures/work-transcript.json"));
                let session = s.sessions.get_mut("fixture-work").unwrap();
                let first = session.messages[0].id.clone();
                session.open_turns.insert(first);
            }),
            ("work-transcript-expanded", |s| {
                s.load_fixture("fixture-work", "Conversation work transcript", include_str!("../fixtures/work-transcript.json"));
                s.sessions.get_mut("fixture-work").unwrap().streaming = true;
                s.sessions.get_mut("fixture-work").unwrap().live_from = Some(0);
                s.tools.expand("work-read..");
                s.tools.expand("work-read");
            }),
            ("queued", |s| {
                s.load_fixture("fixture-queued", "Queued steering messages", include_str!("../fixtures/code-timeline.json"));
                if let Some(session) = s.sessions.get_mut("fixture-queued") {
                    session.live_from = Some(session.messages.len());
                    session.streaming = true;
                }
                s.apply_agent(neoism_protocol::agent::AgentServerMessage::QueueUpdate {
                    session_id: "fixture-queued".into(), count: 2, preview: None, started_at: None,
                });
            }),
            // The first installed background behind the Home splash (no config is written).
            ("wallpaper", |s| {
                let image = std::fs::read_dir(config::dir().join("bg")).ok()
                    .and_then(|mut files| files.find_map(|f| f.ok().map(|f| f.path())));
                if let Some(path) = image {
                    s.wallpaper = ui::wallpaper::Wallpaper::from_config(&serde_json::json!({"ui": {"window": {"background-image": {"path": path, "opacity": 0.35}}}}));
                }
            }),
            ("timeline-report", |s| s.load_fixture("fixture-report", "Read-Only GPU Frame Analysis and Documentation Report", include_str!("../fixtures/report-timeline.json"))),
            ("code", |s| s.load_fixture("fixture-code", "Frame Pacing in Rust", include_str!("../fixtures/code-timeline.json"))),
            ("tool-cards", |s| {
                s.load_fixture("fixture-tool-cards", "Tool Cards", include_str!("../fixtures/tool-cards-timeline.json"));
                // Shown as the live turn, so its whole trace is visible.
                if let Some(session) = s.sessions.get_mut("fixture-tool-cards") { session.live_from = Some(0); }
            }),
            ("tool-cards-open", |s| {
                s.load_fixture("fixture-tool-cards", "Tool Cards", include_str!("../fixtures/tool-cards-timeline.json"));
                if let Some(session) = s.sessions.get_mut("fixture-tool-cards") { session.live_from = Some(0); }
                for id in ["prt_1c14b7a66001aYzMV0RbE1Psr2..", "prt_1c2505048001v1gMCUm75EWj9h", "prt_1c15712740011BAWLf1gNhsbMf:0",
                    "prt_1c250073a001g03n2pGaegM5tS", "prt_1c198dac10011iePQvpkkfkmwM",
                    "prt_1c198dac10011iePQvpkkfkmwM/compose/prt_1c198e302002zGwGCWKs45Ca8Z"] {
                    s.tools.expand(id);
                }
            }),
            ("timeline-tools", |s| s.load_fixture("fixture-tools", "Inspect Git History and GPU Sources; Edit Scratchpad", include_str!("../fixtures/tools-timeline.json"))),
        ],
        ..AppSpec::new("Neoism", (1252.0, 674.0), App::new, shells::full_workspace::root)
    }
}

fn window_app(init: impl FnOnce() -> App + 'static) -> rune::App<App> {
    // The app draws its own title band: macOS keeps its traffic lights in it and Windows its
    // caption buttons; on Linux the compositor's frame stays and there is no band.
    let fps_meter = std::rc::Rc::new(std::cell::RefCell::new(ui::fps::Meter::default()));
    let state_meter = fps_meter.clone();
    let mut app = rune::App::new(app_spec()).titlebar(rune::Titlebar::new(shells::full_workspace::TITLEBAR_H)).init(move || {
        let mut state = init();
        state.fps_meter = state_meter;
        state
    })
        .compositor(glass_selection::Compositor::default())
        .on_close(|app, _| app.close_window_resources())
        .on_quit(|app, _| app.close_window_resources());
    #[cfg(target_os = "macos")]
    { app = app.on_window(glass_cursor::attach); }
    // The callback exposes a window-local asynchronous Metal feedback handle. Only the
    // explicitly labelled fallback counts drawn submissions, never unchanged/skipped frames.
    let trace = std::env::var("NEOISM_RUNE_FRAME_TRACE").as_deref() == Ok("1");
    let origin = std::time::Instant::now();
    // Presentation timestamps already written to the trace (callbacks can land out of order,
    // so only those at least 100 ms older than the newest are final).
    let mut traced_present: Option<std::time::Instant> = None;
    app = app.on_frame_encoded(move |frame| {
        #[cfg(feature = "frame-profile")]
        if trace { ui::fps::profile_frame(frame); }
        fps_meter.borrow_mut().record(frame);
        if trace {
            // `[rune-present]`: when each drawable actually reached the screen (Metal
            // `presentedTime`), on the clock `[drive]` marks and `[rune-frame]` use.
            if let Some(feedback) = frame.presentation_feedback() {
                let times = feedback.timestamps();
                if let Some(newest) = times.last().copied() {
                    let settled = newest.checked_sub(std::time::Duration::from_millis(100)).unwrap_or(newest);
                    let after = traced_present;
                    for at in times.into_iter().filter(|at| *at <= settled && after.is_none_or(|last| *at > last)) {
                        eprintln!("[rune-present] mono_us={}", ui::fps::monotonic_us(at));
                        traced_present = Some(at);
                    }
                }
            }
            // `mono_us` is CLOCK_MONOTONIC, the clock Wayland presentation feedback reports in;
            // `work_us` runs from this frame's poll to the end of its encode (the UI thread's
            // share of the frame), `poll_us` is the poll alone.
            let (poll_us, work_us, rerun) = ui::fps::last_poll(frame.at());
            eprintln!("[rune-frame] seq={} at_us={} mono_us={} poll_us={} work_us={} rerun={} outcome={:?} hz={:?}", frame.seq(),
                frame.at().duration_since(origin).as_micros(), ui::fps::monotonic_us(frame.at()), poll_us, work_us, rerun,
                frame.outcome(), frame.refresh_hz());
        }
    });
    app
}

fn main() {
    startup::record_crashes();
    if cfg!(target_os = "ios") {
        chat_first::run();
        return;
    }
    // `neoism --version`, `neoism update` and the rest answer before any window or daemon.
    let args: Vec<String> = std::env::args().skip(1).collect();
    let launch = match cli::dispatch(&args) { Ok(launch) => launch, Err(code) => std::process::exit(code) };
    startup::apply(&launch);
    let chat_first_default = option_env!("NEOISM_CHAT_FIRST_DEFAULT") == Some("1");
    // The old name is still used by phone preview scripts and existing desktop launches.
    if std::env::var_os("NEOISM_CHAT_FIRST").is_some() || std::env::var_os("NEOISM_MOBILE").is_some()
        || (chat_first_default && std::env::var_os("NEOISM_WORKSPACE_UI").is_none() && launch.files.is_empty())
    {
        install_app_icon();
        chat_first::run();
        return;
    }
    // A distinct id per instance lets several builds run side by side (and be found by class).
    let app_id = std::env::var("NEOISM_RUNE_APP_ID").unwrap_or_else(|_| "ai.neoism.rune".into());
    rune::set_app_id(Box::leak(app_id.into_boxed_str()));
    install_app_icon();
    #[cfg(target_os = "macos")]
    rune::set_open_documents_handler(open_documents::receive);
    #[cfg(target_os = "macos")]
    window_app(open_documents::initial_state).run();
    #[cfg(not(target_os = "macos"))]
    window_app(App::new).run();
    workspace::finish_window_cleanup();
}

fn install_app_icon() {
    #[cfg(target_os = "macos")]
    let app_icon = include_bytes!("../../../misc/macos/neoism.icns").as_slice();
    #[cfg(target_os = "windows")]
    let app_icon = include_bytes!("../../../misc/windows/neoism.ico").as_slice();
    #[cfg(target_os = "linux")]
    let app_icon = include_bytes!("../../../neoism-frontend/shared/assets/icons/neoism.png").as_slice();
    #[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
    if let Err(err) = rune::set_app_icon(app_icon) {
        eprintln!("Could not set the Neoism app icon: {err}");
    }
}
