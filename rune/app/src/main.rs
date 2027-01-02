//! Neoism on Rune: a native daemon client that draws every surface with Rune elements.
//! See `rune/README.md` for the plan, the look and the motion this must match.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod agent;
mod app;
mod git;
mod browser;
mod cli;
mod unsync;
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
// Host services use crate-root names for their platform adapters.
#[cfg(not(target_os = "ios"))]
#[allow(dead_code)]
#[path = "host/ssh_hosts.rs"]
mod ssh_hosts;
#[cfg(not(target_os = "ios"))]
#[allow(dead_code)]
#[path = "host/system_registry.rs"]
mod system_registry;
#[allow(dead_code)]
#[path = "host/fast_servers.rs"]
mod fast_servers;
#[cfg(not(target_os = "ios"))]
#[allow(dead_code)]
#[path = "servers/service_process.rs"]
mod service_process;
// Presence uses the same Yrs buffer implementation as the daemon.
#[allow(dead_code, unused_imports)]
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
mod syntax;
mod ui;
mod workspace;
mod workflows;
mod wordmark;

use rune::{ImageCache, Tx};
use app::App;

// Reuse the checked-in Geist Sans source asset (SIL OFL 1.1) for offline releases.
const GEIST_SANS: &[u8] =
    include_bytes!("../../../assets/fonts/native/Geist/Geist-Variable.ttf");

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
        && let Ok(avatar) = neoism_protocol::agent::config_neo_avatar(&config::dir().join("config.json"), &config::state_dir(), None) {
        app.neo_lights.set_local(avatar);
    }
    app.waker = Some(waker.clone());
    let images = ImageCache::new(waker);
    app.wordmark.load(&images, wordmark::tint_for(app.pal));
    app.tools.icons.load(&images);
    app.images = Some(images);
    // Pairing owns the local daemon on desktop and the selected remote on iOS.
    chat_first::restore_device(app);
    if cfg!(target_os = "ios") { return app.sync_device_catalogs(false); }
    #[cfg(target_os = "macos")]
    let documents = app.launch_documents.take();
    #[cfg(target_os = "macos")]
    let (fresh, files) = documents.as_deref().map(|files| (true, files))
        .unwrap_or_else(|| (startup::fresh_window(), startup::files()));
    #[cfg(not(target_os = "macos"))]
    let (fresh, files) = (startup::fresh_window(), startup::files());
    // An explicit open never restores an unrelated workspace over the requested one.
    app.recover_session(fresh);
    app.sync_device_catalogs(false);
    for file in files { app.open_file(&file.to_string_lossy(), None); }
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
    let changed = changed | app.poll_system_theme(tx) | app.poll_unsync(tx);
    let changed = changed | goal_celebration::poll(app, tx);
    let changed = changed | connection_celebration::poll(app, tx);
    #[cfg(target_os = "ios")]
    {
        let generation = rune::activation_count();
        if app.mobile_pairing.activation != generation {
            app.mobile_pairing.activation = generation;
            app.activate_device_chats(generation);
        }
    }
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(1);
    // Reserve one turn for the separate personal socket, even under sustained load.
    let (inbound_changed, inbound_pending) = app.drain_budgeted(deadline, 256 - 16);
    let (mcp_wait, mcp_changed) = app.mcp_oauth_tick(std::time::Instant::now());
    if let Some(wait) = mcp_wait { wake!("mcp-oauth", wait); }
    let changed = changed | app.poll_workflows();
    let changed = changed | app.poll_neo_until(tx, deadline);
    let changed = changed | app.poll_neo_profile(tx);
    let changed = changed | app.poll_minister_saves(tx, std::time::Instant::now());
    let changed = changed | app.poll_mobile_outbox(tx, std::time::Instant::now());
    let changed = changed | app.poll_skill_attachments();
    let changed = changed | app.poll_personal_skill();
    let (reconnect_wait, reconnect_changed) = app.connection.reconnect_notice(std::time::Instant::now());
    if let Some(wait) = reconnect_wait { wake!("reconnect-notice", wait); }
    let changed = changed | reconnect_changed;
    let fonts_changed = app.sync_font_families(tx);
    let changed = changed | inbound_changed | mcp_changed | fonts_changed | app.take_decoded_previews() | app.poll_server() | app.sync_terminals(tx);
    let changed = changed | chat_first::poll_pairing(app) | app.poll_background_import();
    let changed = changed | app.device_history_tick(tx);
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
    // Visible avatars need their own frames even in an idle solo chat.
    if app.orbs_on_screen() && let Some(next) = app.orbs.tick() {
        wake!("orbs", next);
    }
    app.editor_follow_cursor(tx);
    app.tree_follow_selection(tx);
    app.conversation_follow(tx);
    app.conversation_autoload();
    let changed = changed | app.read_neo_reply() | app.dismiss_stale_appointment();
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
    let (target, cursor_wake) = ui::window_cursor::tick(app, std::time::Instant::now());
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

#[cfg(test)]
use keys::on_key;

fn window_app(init: impl FnOnce() -> App + 'static) -> rune::App<App> {
    let fps_meter = std::rc::Rc::new(std::cell::RefCell::new(ui::fps::Meter::default()));
    let state_meter = fps_meter.clone();
    let app = chat_first::window().init(move || {
        let mut state = init();
        state.fps_meter = state_meter;
        state
    });
    // The callback exposes a window-local asynchronous Metal feedback handle. Only the
    // explicitly labelled fallback counts drawn submissions, never unchanged/skipped frames.
    let trace = std::env::var("NEOISM_RUNE_FRAME_TRACE").as_deref() == Ok("1");
    let origin = std::time::Instant::now();
    // Presentation timestamps already written to the trace (callbacks can land out of order,
    // so only those at least 100 ms older than the newest are final).
    let mut traced_present: Option<std::time::Instant> = None;
    app.on_frame_encoded(move |frame| {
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
    })
}

fn main() {
    startup::record_crashes();
    if cfg!(target_os = "ios") {
        rune::set_app_id("ai.neoism.mobile");
    } else {
        // CLI-only commands answer before any window or daemon.
        let args: Vec<String> = std::env::args().skip(1).collect();
        let launch = match cli::dispatch(&args) { Ok(launch) => launch, Err(code) => std::process::exit(code) };
        startup::apply(&launch);
        let app_id = std::env::var("NEOISM_RUNE_APP_ID").unwrap_or_else(|_| "ai.neoism.rune".into());
        rune::set_app_id(Box::leak(app_id.into_boxed_str()));
        install_app_icon();
    }
    #[cfg(target_os = "macos")]
    rune::set_open_documents_handler(open_documents::receive);
    #[cfg(target_os = "macos")]
    window_app(open_documents::initial_state).run();
    #[cfg(not(target_os = "macos"))]
    window_app(chat_first::init).run();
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
