//! Responsive chat-first layout and shell chrome composition.

#[cfg(target_os = "ios")]
use super::native_header;
use super::{
    navigation::{
        close_history, compact_width, new_chat, new_terminal_tab, open_settings, switch_sidebar,
        toggle_history, toggle_sidebar,
    },
    pairing::{device_picker, pairing_view},
    preferences::{HeaderStyle, header_palette},
};
use crate::app::{App, Connection, Focus, Sidebar};
use crate::tabs::TabKind;
use crate::ui::{ChildIf, feather::Icon, theme::{glyph, rgb}};
use rune::{Cx, El, col, el, row, text};

pub(super) const HEADER_HEIGHT: f32 = 56.0;
pub(super) const HEADER_INSET: f32 = 12.0;
pub(super) const HEADER_BUTTON: f32 = 44.0;
const TITLE_HEIGHT: f32 = 40.0;

const PROFILE_PILL: f32 = 28.0;
const PROFILE_PILL_WITH_LINK: f32 = 46.0;
const PROFILE_TOP: f32 = (HEADER_HEIGHT - HEADER_BUTTON) / 2.0;

// Match the sidebar and reply rig at the user's scale, without reducing the original header.
fn profile_avatar(app: &App) -> f32 {
    (crate::ui::neo::REPLY_AVATAR * app.ty.scale()).max(34.0)
}

// Keep the original clearance for the moving portrait, independent of the toolbar buttons.
fn profile_slot(app: &App) -> f32 {
    profile_avatar(app) + 10.0
}

// Leave room for a connection change without moving the transcript's scroll anchor.
fn profile_inset(app: &App) -> f32 {
    profile_slot(app) + if app.chat_chrome.single_line_profile { 0.0 } else { PROFILE_PILL_WITH_LINK }
}

#[cfg(test)]
#[path = "tests/floating_header.rs"]
mod floating_header;

pub(crate) fn root(app: &App, cx: &mut Cx<App>) -> El {
    let p = app.pal;
    let [top, right, bottom, left] = cx.safe_area();
    let chrome = cx.chrome_insets();
    let native_titlebar = chrome.height > 0.0 && (chrome.leading > 0.0 || chrome.trailing > 0.0);
    let history = app.sidebar == Some(Sidebar::Conversations);
    let filesystem = !app.agent_instance();
    let files = filesystem && app.sidebar == Some(Sidebar::Files);
    let notes = filesystem && !cfg!(target_os = "ios") && app.sidebar == Some(Sidebar::Notes);
    let pairing = app.mobile_pairing.gate || app.mobile_pairing.adding;
    let tool = !cfg!(target_os = "ios") && !matches!(app.active_tab().kind, TabKind::Agent { .. });
    let show_wallpaper = !pairing && (!tool || matches!(app.active_tab().kind, TabKind::Editor { .. } | TabKind::Terminal)) && app.wallpaper.active();
    let session = match &app.active_tab().kind {
        TabKind::Agent { session } => session.as_deref(),
        _ => None,
    };
    let link = if !app.composer.outbox.is_empty() { "Queued until connected" }
        else if app.server.link.current.is_none() { "" }
        else if app.daemon.is_none() { "Not paired" }
        else { match &app.connection {
            Connection::Connected if app.workspace_ready || app.agent_resync_due => "",
            Connection::Connected | Connection::Connecting => "Connecting",
            Connection::Reconnecting { visible: false, .. } => "",
            Connection::Reconnecting { visible: true, .. } => "Reconnecting",
            Connection::Disconnected(_) => "Retrying",
        }};
    let desktop_chrome = !cfg!(target_os = "ios") && !pairing;
    let header_colors = if desktop_chrome { header_palette(app) } else { p };
    let header_fill = rgb(header_colors.bg).alpha(if desktop_chrome && show_wallpaper && app.chat_chrome.header == HeaderStyle::Wallpaper { 0.72 } else { 1.0 });
    if native_titlebar { cx.caption_color(rgb(header_colors.fg)); }
    let available = (app.window[0] - left - right).max(0.0);
    let compact = compact_width(app.window[0]);
    let side_open = history || files || notes;
    let docked = side_open && (!compact || tool);
    const SIDEBAR_KEY: &str = "chat-shell";
    let default_sidebar_width = if side_open && tool && compact { available * 0.42 }
        else if compact { (available - 48.0).clamp(0.0, 380.0) } else { 350.0 };
    let min_sidebar_width = if compact { 180.0 } else { 220.0 };
    let max_sidebar_width = if docked { available - if compact { 200.0 } else { 280.0 } } else { available - 48.0 };
    let max_sidebar_width = max_sidebar_width.min(600.0);
    let resizable = desktop_chrome && side_open;
    let sidebar_width = if resizable {
        crate::ui::sidebar::width(app, SIDEBAR_KEY, default_sidebar_width, min_sidebar_width, max_sidebar_width)
    } else { default_sidebar_width };
    let studio = !pairing && (!side_open || docked) && (app.minister_studio().is_some()
        || (app.is_neo() && app.neo_lights.open && app.workflows.is_none() && app.skills_page().is_none()));
    let room = available - if docked { sidebar_width } else { 0.0 };
    let studio_width = if !studio { 0.0 } else if compact || room < 600.0 { room } else {
        crate::ui::sidebar::width(app, SIDEBAR_KEY, default_sidebar_width, min_sidebar_width, max_sidebar_width).min(room - 280.0)
    };
    let show_git = filesystem && desktop_chrome && app.git_panel.open && !studio;
    let git_max = crate::ui::sidebar::chrome_max(app).min((available - if docked { sidebar_width } else { 0.0 } - 220.0).max(0.0));
    let git_default = crate::git::WIDTH * app.ty.scale();
    let git_width = if show_git { crate::ui::sidebar::width(app, "git", git_default, 180.0, git_max) } else { 0.0 };
    let chat_width = (available - studio_width - git_width - if docked && !pairing { sidebar_width } else { 0.0 }).max(0.0);
    let workspace_tabs = desktop_chrome && app.chat_chrome.workspace_tabs;
    // Keep the original strip mounted during a drag. Committed splits own their strips.
    let split = desktop_chrome && app.layout.is_split();
    let content_tabs = desktop_chrome && !split && app.content_tabs_visible();
    let tabs_visible = workspace_tabs || content_tabs;
    let nav_height = if workspace_tabs && content_tabs { 84.0 } else { HEADER_HEIGHT };
    let titlebar_height = if native_titlebar { chrome.height } else if desktop_chrome { 30.0 } else { 0.0 };
    let header_bottom = top + nav_height + titlebar_height;
    let chat_visible = !app.reading_copy() && app.workflows.is_none() && app.skills_page().is_none();
    let resolving = app.resolving_neo_view(chat_width);
    let opening_neo = resolving.is_some();
    let minister = session.as_deref().filter(|_| !opening_neo && !app.is_neo())
        .and_then(|id| app.appointment(id).map(|(role, profile)| (id, role, profile)));
    let has_title = chat_visible && (session.is_some() || opening_neo) && (!history || docked) && (opening_neo || app.is_neo() || minister.is_some() || !(desktop_chrome && app.chat_chrome.hide_chat_title));
    let show_link = !link.is_empty();
    let profile = !pairing && !split && has_title && (opening_neo || app.is_neo() || minister.is_some());
    let inline_profile = profile && app.chat_chrome.single_line_profile;
    let phone_profile = !desktop_chrome && profile;
    let phone_overlay = phone_profile && !side_open && !studio;
    let floating = profile && (desktop_chrome || phone_overlay);
    #[cfg(target_os = "ios")]
    let glass = native_header::update(app, history, profile && !inline_profile);
    #[cfg(not(target_os = "ios"))]
    let glass = false;
    let title_colors = if floating { p } else { header_colors };
    let title_below_tabs = tabs_visible && (has_title || show_link);
    let with_sidebar_divider = |panel: El| if title_below_tabs && !floating {
        panel.child(el().key("sidebar-divider").pin(None, Some(TITLE_HEIGHT), Some(0.0), Some(0.0))
            .w(1.0).fill(rgb(p.border)))
    } else { panel.border_sides([0.0, 1.0, 0.0, 0.0], rgb(p.border)) };
    let sidebar_frame = |panel: El| {
        let panel = with_sidebar_divider(panel);
        if resizable {
            crate::ui::sidebar::view(app, SIDEBAR_KEY, panel, default_sidebar_width, min_sidebar_width, max_sidebar_width, false)
        } else { panel.w(sidebar_width) }
    };
    let title_gap = if compact && minister.is_some() && !tabs_visible { 6.0 } else { 12.0 };
    // Fit the title and optional second line even at large transcript scales.
    let mut title_type = app.ty;
    if profile { title_type.size = title_type.size.min(16.0); }
    let pill_height = if show_link { PROFILE_PILL_WITH_LINK } else { PROFILE_PILL };
    let avatar_size = if profile { profile_avatar(app) } else { 34.0 };
    let slot = profile_slot(app);
    let status = || text(link).font(title_type.sans(11.0, 550.0)).color(rgb(p.fg).alpha(0.85)).truncate();
    let profile_control = |key: &'static str, portrait: El, title: El| {
        if !profile || inline_profile {
            let title = if inline_profile && show_link {
                col().min_w(0.0).shrink().child(title).child(status())
            } else { title };
            return row().key(key).min_w(0.0).shrink().gap(7.0).center_y()
                .h(if inline_profile { slot } else if compact && !show_link { HEADER_BUTTON } else { 34.0 }).child(portrait).child(title);
        }
        let pill = col().min_w(0.0).px(12.0).h(pill_height).radius(pill_height / 2.0).center();
        let pill = if glass {
            // UIKit supplies the rim and shadow. Frost only the content below it.
            pill.backdrop_blur(8.0).fill(rgb(p.bg).mix(rgb(p.fg), 0.07).alpha(0.78))
        } else { header_surface(app, pill, crate::glass_selection::PROFILE_SLOT, title_colors, desktop_chrome) };
        #[cfg(target_os = "ios")]
        let pill = pill.on_layout(|_: &mut App, rect| native_header::place_profile(rect));
        col().key(key).min_w(0.0).shrink().items_center()
            .child(el().w(slot).h(slot).center().child(portrait))
            .child(pill.child(title).child_if(show_link, status))
    };
    let heading = || col().min_w(0.0).px(title_gap).items_center().gap(2.0)
        .child_if(has_title, || {
            if let Some((id, role, profile)) = minister {
                let control = profile_control("minister-profile",
                    crate::ui::neo::chat_portrait(app, profile.avatar, avatar_size, id, "header", None),
                    text(profile.name.clone()).key("mobile-chat-title").font(title_type.sans(15.0, 600.0))
                        .color(rgb(title_colors.fg)).truncate().min_w(0.0).shrink());
                // Center within the padded space left by the controls, not the intrinsic title width.
                let slot = row().w_full().justify_center();
                if !app.can_manage_cabinet() { return slot.child(control); }
                let session = id.to_owned();
                return slot.child(control.label(format!("Edit {role:?}: {}", profile.name)).cursor(rune::Cursor::Pointer)
                    .on_press(move |a: &mut App| a.edit_minister(&session)));
            }
            let name = if opening_neo { app.neo_lights.name.clone() } else { app.tab_title(app.active_tab()) };
            let title = text(name).key("mobile-chat-title")
                .max_w(f32::INFINITY).font(title_type.sans(15.0, 600.0)).color(rgb(title_colors.fg)).truncate();
            if opening_neo || app.is_neo() {
                let header = profile_control("neo-customize",
                    crate::ui::neo::navigation_avatar(app, avatar_size, app.neo_typing(), "neo-avatar").key("neo-avatar"),
                    title.shrink())
                    .label(format!("Customize {}", app.neo_lights.name)).cursor(rune::Cursor::Pointer)
                    .on_press(|a: &mut App| {
                        a.tabs[a.active].draft.focused = false;
                        a.neo_lights.rename = None;
                        super::studio::dismiss(a);
                        a.neo_lights.open = !a.neo_lights.open;
                    });
                row().w_full().justify_center().child(header)
            } else { title }
        })
        .child_if(show_link && !profile, || text(link).font(app.ty.sans(11.0, 550.0)).color(rgb(title_colors.dim)));
    let sidebar_switch = filesystem && desktop_chrome && side_open;
    let switch_gap = 6.0;
    let switch_width = if sidebar_switch { HEADER_BUTTON + switch_gap } else { 0.0 };
    let show_new_chat = !side_open && !glass;
    let nav = row().key("mobile-controls").w_full().h(nav_height).px(HEADER_INSET).center_y()
        .child(if glass { el().w(HEADER_BUTTON) } else {
            if desktop_chrome { button(app, "mobile-history", if side_open { "Close sidebar" } else { "Open sidebar" }, Icon::Menu, true).on_press(toggle_sidebar) }
            else { button(app, "mobile-history", if history { "Close chats" } else { "Open chats" }, Icon::Menu, desktop_chrome).on_press(toggle_history) }
        })
        .child_if(sidebar_switch, || button(app, "mobile-sidebar-switch", if files { "Show Chats" } else { "Show Files" },
            if files { Icon::Sparkles } else { Icon::Folder }, desktop_chrome).ml(switch_gap).on_press(switch_sidebar))
        .child_if(docked, || el().w(if desktop_chrome {
            (sidebar_width - HEADER_INSET - HEADER_BUTTON - switch_width).max(0.0)
        } else { (sidebar_width - switch_width).max(0.0) }))
        .child_if(desktop_chrome && !content_tabs, || tab_arrows(app, header_colors).ml(title_gap))
        .child(if tabs_visible {
            col().key("desktop-header-tabs").grow(1.0).shrink().min_w(0.0)
                .child_if(workspace_tabs, || crate::ui::workspace_tabs::view(app, false))
                .child_if(content_tabs, || row().w_full().center_y()
                    .child(tab_arrows(app, header_colors).ml(12.0))
                    .child(crate::panes::tab_row(app, app.layout.focused(), false).w(0.0).grow(1.0).min_w(0.0)))
        } else if profile { el().grow(1.0) } else { heading().grow(1.0).shrink() })
        .child_if(filesystem && desktop_chrome, || button(app, "mobile-new-terminal", "New terminal tab", Icon::Terminal, true)
            .mr(if show_new_chat { 6.0 } else { 0.0 }).on_press(new_terminal_tab))
        .child_if(show_new_chat, || button(app, "mobile-new-chat", "New chat", Icon::Edit, desktop_chrome).on_press(new_chat))
        .child_if(!desktop_chrome && !show_new_chat, || el().w(HEADER_BUTTON));
    let render: fn(&App, f32) -> El = if floating { floating_chat } else { tab_content };
    let chat = row().key("mobile-chat-body").w_full().grow(1.0).shrink().clip_rounded(0.0)
        .child_if(history && !pairing, || sidebar_frame(sidebar(app)))
        .child_if((files || notes) && !pairing, || sidebar_frame(col().h_full().fill(rgb(p.bg))
            .child(crate::tree::view::view_with_header(app, notes.then(|| notes_header(app))).h(0.0).grow(1.0).shrink())
            .child(sidebar_settings(app))))
        .child_if(!studio || chat_width > 0.0, || col().key("mobile-chat-content").h_full().w(chat_width).clip_rounded(0.0)
            // On a phone, push the full-width chat offscreen rather than crushing its layout.
            .min_w(chat_width)
            .child_if(cfg!(target_os = "ios") && show_wallpaper, || crate::ui::wallpaper::view(app))
            .child_if(title_below_tabs && !floating, || row().key("desktop-content-header").w_full().h(TITLE_HEIGHT)
                .fill(header_fill).center().child(heading().w_full().shrink()))
            .child(if pairing {
                let height = app.window[1] - top - bottom - titlebar_height;
                pairing_view(app, chat_width, height)
            } else if app.reading_copy() {
                crate::agent::replicas::transcript(app)
            } else if let Some(loading) = resolving {
                if floating { col().pt(profile_inset(app)).child(loading.h(0.0).grow(1.0)) } else { loading }
            } else if split || content_tabs {
                crate::panes::view(app, chat_width, render)
            } else {
                render(app, chat_width)
            }.w_full().grow(1.0).shrink())
            // Only the intrinsic portrait/name control handles input, not the centering slot.
            .child_if(floating && desktop_chrome, || heading().pin(Some(0.0), Some(PROFILE_TOP), Some(0.0), None))
            .child_if(side_open && !docked && !pairing, || el().key("mobile-close-chats-edge").label("Close sidebar")
                .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0)).on_press(close_history)))
        .child_if(studio, || super::studio::panel(app, studio_width))
        .child_if(show_git, || crate::ui::sidebar::view(app, "git", crate::git::view(app).fill(rgb(p.bg)), git_default, 180.0, git_max, true));
    if !cfg!(target_os = "ios") { crate::ui::window_cursor::track_caret(app, cx); }
    let shell = col().key("app-shell").w_full().h_full().fill(rgb(p.bg))
        .pt(top).pr(right).pb(bottom).pl(left)
        .on_layout(move |a: &mut App, [_, _, w, h]: [f32; 4]| {
            a.window = [w, h];
            if desktop_chrome { a.dialog_insets = [left.max(right), (top + titlebar_height).max(bottom)]; }
        });
    let shell = if !app.neo_lights.reduced && (app.is_neo() || app.cabinet_available() || app.minister_draft.is_some()) {
        shell.on_pointer_move_local(|a: &mut App, p, tx| {
            a.neo_pointer(p.window_x, p.window_y);
            tx.live_only();
        })
    } else { shell };
    // A screenshot has no text, and the transcript can be active without a focused input.
    let editor_paste = app.focus == crate::app::Focus::Content && app.active_buffer().is_some()
        && app.settings.is_none() && app.picker.is_none() && app.browser.is_none();
    let shell = if desktop_chrome && (!side_open || docked) && app.modal.is_none()
        && (editor_paste || (chat_visible && app.accepts_chat_image_paste())) {
        shell.on_paste_content(|a: &mut App, content, _| a.paste_window_content(content))
    } else { shell };
    let mut nav = (!pairing).then_some(nav);
    shell
        .child_if(!cfg!(target_os = "ios") && show_wallpaper, || crate::ui::wallpaper::view(app))
        .child_if(desktop_chrome, || el().key("mobile-chrome-backdrop").pin(Some(0.0), Some(0.0), Some(0.0), None)
            .h(header_bottom).fill(header_fill)
            .corners(if !side_open && !title_below_tabs { [0.0, 0.0, 16.0, 16.0] } else { [0.0; 4] }))
        .child_if(titlebar_height > 0.0, || el().key("mobile-titlebar").w_full().h(titlebar_height).window_drag()
            .child_if(filesystem && desktop_chrome, || row().h(titlebar_height).gap(5.0).center_y()
                .pin(None, Some(0.0), Some(chrome.trailing + 8.0), None)
                .children(crate::collab::view::titlebar_peers(app))
                .child(crate::ui::phone_share::button(app, titlebar_height))))
        .children(if phone_overlay { None } else { nav.take() })
        .child_if(phone_profile && !phone_overlay, || el().h(slot - HEADER_BUTTON + if inline_profile { 0.0 } else { pill_height }))
        .child(chat)
        .children(nav.map(|bar| bar.pin(Some(left), Some(top), Some(right), None).w(available)))
        .child_if(phone_profile, || {
            let edge = HEADER_INSET + HEADER_BUTTON;
            heading().pin(Some(left + edge), Some(top + PROFILE_TOP), Some(right + edge), None)
        })
        .child_if(filesystem && desktop_chrome && app.chat_chrome.status_bar, || crate::ui::status::view(app))
        .child_if(desktop_chrome && !app.chat_chrome.status_bar && app.chat_chrome.show_fps && app.fps.is_some(), || {
            row().key("bottom-fps").pin(None, None, Some(8.0), Some(6.0)).center_y().px(6.0).h(20.0)
                .radius(6.0).fill(rgb(app.pal.surface))
                .child(text(if app.fps_presented { "FPS" } else { "SUB" }).font(app.ty.small()).color(rgb(app.pal.dim)))
                .child(text(crate::ui::status::fps_label(app.fps.unwrap_or(0))).font(app.ty.small()).color(rgb(app.pal.cyan)).live_text(&app.fps_live))
        })
        .child_if(desktop_chrome && app.tab_drag.is_some(), || crate::ui::tab_drag::overlay(app))
        .child_if(desktop_chrome && app.picker.is_none() && !app.mobile_pairing.device_keyboard_active() && app.cursor.placed() && !app.cursor.native_glass, || crate::ui::window_cursor::cursor_quad(app))
        .child_if(tool && !pairing, || crate::editor::lsp_view::overlay(app))
        .child_if(tool && !pairing, || crate::home::block_menu_overlay(app))
        .child_if(tool && !pairing && app.diag_popup.is_some(), || crate::editor::diag_popup::view(app))
        .child_if(files && !pairing && app.tree_dnd.is_some(), || crate::tree::drag::ghost(app))
        .child_if(history && app.mobile_pairing.devices && !pairing, || device_picker(app, header_bottom, bottom))
        .child_if(app.mobile_pairing.compute.menu.is_some() && !pairing && app.settings.is_none(), || super::compute::menu(app))
        .child_if(!opening_neo && chat_visible && app.settings.is_none() && (!history || !compact) && !pairing, || crate::agent::overlay(app, [top, right, bottom, left]))
        .child_if(app.mobile_composer_menu && (!history || !compact) && !pairing, || crate::agent::mobile_menu(app))
        .child_if(app.project_menu.is_some(), || crate::agent::project_menu(app))
        .child_if(app.project_add.is_some(), || crate::agent::project_add(app))
        .child_if(app.picker.is_some(), || crate::palette::view(app))
        .child_if(desktop_chrome && (app.picker.is_some() || app.mobile_pairing.device_keyboard_active()) && app.cursor.placed() && !app.cursor.native_glass, || crate::ui::window_cursor::cursor_quad(app))
        .children(app.minister_tip.as_ref().and_then(|(chat, id)| {
            let (_, _, profile) = minister.filter(|(active, ..)| *active == chat && !studio && (!history || docked))?;
            let scale = app.ty.scale();
            Some(row().key(format!("minister-tip:{id}")).instant_changes().transition(rune::Transition::none())
                .anchored(format!("minister-reply:{id}"), rune::Side::Bottom, rune::Align::Start, 3.0 * scale)
                .max_w((app.window[0] - 24.0).max(1.0)).px(9.0 * scale).py(5.0 * scale)
                .radius(7.0 * scale).fill(rgb(p.surface)).border(1.0, rgb(p.border))
                .child(text(profile.name.clone()).font(app.ty.sans(12.0, 600.0)).color(rgb(p.fg)).wrap_anywhere().shrink())
                .on_press(|a: &mut App| a.minister_tip = None))
        }))
        .child_if(app.browser.is_some(), || crate::browser::view::view(app))
        .child_if(app.form.is_some(), || crate::servers::form::view(app))
        .child_if(app.settings.is_some(), || {
            let inset = if compact { 8.0 } else { 12.0 };
            let (layer, [width, height]) = if cfg!(target_os = "ios") {
                (crate::ui::modal::layer("settings-layer").pt(top + titlebar_height).pb(bottom).pl(left).pr(right),
                 [(app.window[0] - left - right - inset * 2.0).max(1.0),
                  (app.window[1] - top - bottom - titlebar_height - inset * 2.0).max(1.0)])
            } else {
                (crate::ui::modal::layer("settings-layer"), crate::ui::modal::available(app, inset))
            };
            layer.fill(rune::Color::BLACK.alpha(0.5))
                .on_press(|a: &mut App| a.settings = None)
                .on_wheel(|_: &mut App, _, _: &mut rune::Tx| true)
                .child(col().key("settings-modal").w(width).h(height).radius(16.0).clip_rounded(16.0)
                    .fill(rgb(p.bg)).border(1.0, rgb(p.border)).shadow(8.0, 28.0, rune::Color::BLACK.alpha(0.4))
                    .on_press(|_: &mut App| {})
                    .child(crate::settings::mobile_view(app, app.window[0] - width).grow(1.0).shrink()))
                .children(crate::settings::view::chrome_dropdown(app, width))
                .child_if(app.composer.picker.is_some(), || crate::agent::slash::picker_card(app, [top, right, bottom, left]))
        })
        .children(crate::workflows::automation_menu(app))
        .children(crate::workflows::schedule_modal(app))
        .child_if(desktop_chrome && app.menu.is_some(), || crate::ui::menu::view(app))
        .child_if(app.modal.is_some(), || crate::ui::modal::chat_view(app, bottom))
        .child_if(app.context.is_some(), || crate::ui::context::menu_view_in(app, [top, right, bottom, left]))
        .child_if(app.prompt.is_some(), || crate::ui::context::prompt_view(app))
        .child_if(app.server.progress().is_some(), || crate::servers::flow::progress_view(app))
        .child(crate::agent::pdf::preview(app, [top, right, bottom, left], chrome.height))
        .child_if(desktop_chrome, || crate::goal_celebration::view(app))
        .child_if(desktop_chrome, || crate::connection_celebration::view(app))
        .child_if(!cfg!(target_os = "ios"), || app.heartbeat.view())
        .children(crate::ui::phone_share::copy_toast(app))
        .children(super::sync_ui::view(app))
}

pub(crate) fn composer_footer(app: &App, plus: Option<El>, send: Option<El>) -> El {
    use crate::agent::slash::{Kind, provider_mark};
    let p = app.pal;
    let s = app.ty.scale();
    let tab = app.active_tab().id;
    let active = app.composer.picker.as_ref().map(|p| p.kind);
    let model = app.composer.model_display_name();
    let font = app.ty.sans(12.5, 500.0);
    let ink = |kind| rgb(if active == Some(kind) { p.fg } else { p.dim });
    row().key(format!("chat-composer-footer:{tab}")).w_full()
        .pl(if plus.is_some() { 7.0 * s } else { 16.0 * s })
        .pr(if send.is_some() { 7.0 * s } else { 16.0 * s }).pb(7.0 * s).center_y()
        .on_layout_tx(move |a: &mut App, rect: [f32; 4], tx: &mut rune::Tx| {
            a.rects.insert(format!("chat-composer-footer:{tab}"), rect);
            if !a.composer.picker.as_ref().is_some_and(|p| matches!(p.kind, Kind::Model | Kind::Context)) { tx.live_only(); }
        })
        .children(plus)
        .children(app.context_label().map(|label| el().key("chat-context-usage").role("button").label(format!("Context usage: {label}"))
            .h(26.0 * s).mr(12.0 * s).center().cursor(rune::Cursor::Pointer)
            .child(text(label).font(font.clone()).color(ink(Kind::Context)))
            .on_press_tx(|a: &mut App, tx: &mut rune::Tx| {
                a.mobile_composer_menu = false;
                a.toggle_context_panel();
                tx.animated();
            })))
        .child(el().grow(1.0))
        .child(row().key("chat-composer-model").role("button").label(format!("Choose model: {model}"))
            .h(26.0 * s).gap(5.0 * s).center_y().shrink().min_w(0.0).cursor(rune::Cursor::Pointer)
            .child(provider_mark(app, 13.0 * s))
            .child(text(model).font(font).color(ink(Kind::Model)).truncate().shrink())
            .child(text(crate::ui::theme::glyph::CHEVRON_DOWN).font(app.ty.icon_sized(10.0)).color(ink(Kind::Model)))
            .on_press_tx(|a: &mut App, tx: &mut rune::Tx| {
                a.mobile_composer_menu = false;
                let close = a.composer.picker.as_ref().is_some_and(|p| p.kind == Kind::Model);
                a.close_prompt_picker();
                if !close { a.open_selection(Kind::Model); }
                tx.animated();
            }))
        .children(send.map(|button| button.ml(8.0 * s)))
}

fn floating_chat(app: &App, width: f32) -> El {
    let TabKind::Agent { session } = &app.active_tab().kind else { return tab_content(app, width); };
    crate::agent::timeline::pane_at_width(app, session.as_deref(), Some(width), profile_inset(app))
}

fn tab_content(app: &App, width: f32) -> El {
    if app.render_tab.get().is_none() {
        if let Some(picker) = app.skills_page() { return super::skills::view(app, picker, width); }
        if let Some(panel) = &app.workflows { return crate::workflows::page(app, panel, width); }
    }
    match &app.active_tab().kind {
        TabKind::Editor { .. } => crate::editor::view(app),
        TabKind::Image { path } => crate::image_viewer::view(app, path),
        TabKind::Home | TabKind::Terminal => crate::home::view(app),
        TabKind::Database { .. } => crate::database::view(app),
        TabKind::GitDiff => crate::git::review(app),
        TabKind::Agent { session } => crate::agent::timeline::mobile_pane(app, session.as_deref(), width),
        TabKind::Skills => match app.chat_navigation.skills.as_deref() {
            Some(picker) => super::skills::view(app, picker, width),
            None => el().center().child(text("Loading skills…").font(app.ty.tab()).color(rgb(app.pal.dim))),
        },
        TabKind::Automations => match app.chat_navigation.automations.as_deref() {
            Some(panel) => crate::workflows::page(app, panel, width),
            None => el().center().child(text("Loading automations…").font(app.ty.tab()).color(rgb(app.pal.dim))),
        },
    }
}

fn sidebar(app: &App) -> El {
    let p = app.pal;
    col().key("mobile-chat-sidebar").h_full().fill(rgb(p.bg))
        .child(row().w_full().h(39.0).px(16.0).center_y()
            .child(text("Chats").font(app.ty.sans(20.0, 650.0)).color(rgb(p.fg)).grow(1.0)))
        .child(crate::agent::sidebar::conversations(app).w_full().grow(1.0).shrink())
        .child(sidebar_settings(app))
}

fn notes_header(app: &App) -> El {
    use crate::tree::view::SCROLL_KEY;
    let (p, s) = (app.pal, app.ty.scale());
    let action = |key, label, icon, size, folder| {
        let ready = app.notes.root.is_some();
        let button = el().key(key).label(label).w(26.0 * s).h(26.0 * s).ml(7.0 * s).radius(7.0 * s).center()
            .child(text(icon).font(app.ty.icon_sized(size)).color(rgb(if ready { p.dim } else { p.muted })));
        if ready {
            button.hover(rgb(p.hover)).cursor(rune::Cursor::Pointer).on_press(move |a: &mut App| {
                a.notes.query.focused = false;
                a.notes_create(folder);
            })
        } else { button }
    };
    col().key("notes-header").w_full()
        .child(row().w_full().h(39.0).px(16.0).center_y()
            .child(text("Notes").font(app.ty.sans(20.0, 650.0)).color(rgb(p.fg)).grow(1.0)))
        .child(row().w_full().h(48.0).pl(16.0 * s).pr(10.0 * s).center_y().gap(2.0 * s)
            .child(text(glyph::SEARCH_LINE).font(app.ty.icon_sized(13.0)).color(rgb(p.muted)).mr(8.0 * s))
            .child(rune::text_input(&app.notes.query, app.ty.chat_sized(14.0)).key("notes-search").label("Search notes")
                .caret(rgb(p.fg), crate::ui::cursor::selection(app)).placeholder("Search", rgb(p.muted)).color(rgb(p.fg)).grow(1.0).shrink()
                .on_edit(|a: &mut App| &mut a.notes.query)
                .on_input_change(|a: &mut App, tx: &mut rune::Tx| {
                    a.notes.selected = 0;
                    a.rects.remove("tree-row");
                    a.scrollers.stop(SCROLL_KEY);
                    tx.scroll_to_instant(SCROLL_KEY, 0.0, 0.0);
                })
                .on_input_key(|a: &mut App, e: &rune::KeyEvent, tx: &mut rune::Tx| {
                    if crate::keys::shortcut(a, e, tx) { return true; }
                    if matches!(e.key, rune::Key::Down | rune::Key::Escape) {
                        a.notes.query.focused = false;
                        a.focus = Focus::Sidebar;
                        return true;
                    }
                    false
                }))
            .child(action("notes-new-folder", "New folder", glyph::FOLDER_PLUS_LINE, 14.5, true))
            .child(action("notes-new-note", "New Markdown note", glyph::COMPOSE, 12.5, false)))
}

fn tab_arrows(app: &App, p: &crate::ui::theme::Palette) -> El {
    let pane = app.layout.focused();
    let back = pane.active.checked_sub(1).and_then(|i| pane.tabs.get(i)).copied();
    let forward = pane.tabs.get(pane.active + 1).copied();
    row().key("desktop-tab-arrows").h(32.0).px(2.0).gap(1.0).center_y()
        .children([
            ("desktop-prev-tab", "Previous tab", Icon::ArrowLeft, back),
            ("desktop-next-tab", "Next tab", Icon::ArrowRight, forward),
        ].into_iter().map(|(key, label, icon, target)| {
            let next = key == "desktop-next-tab";
            let page = app.page_arrow(next);
            let linked = page.is_none() && app.linked_destination(next).is_some();
            let enabled = page.unwrap_or(linked || target.is_some());
            let label = if page.is_some() || linked { if next { "Forward" } else { "Back" } } else { label };
            let arrow = el().key(key).label(label).w(30.0).h(28.0).radius(7.0).center()
                .child(crate::ui::feather::view(app, icon, 16.0, p.fg).opacity(if enabled { 0.9 } else { 0.32 }));
            if !enabled { return arrow; }
            if page.is_some() {
                arrow.hover(rgb(p.hover)).cursor(rune::Cursor::Pointer).on_press(move |a: &mut App| a.step_page(next))
            } else if linked {
                arrow.hover(rgb(p.hover)).cursor(rune::Cursor::Pointer).on_press(move |a: &mut App| a.step_link(next))
            } else if let Some(id) = target {
                arrow.hover(rgb(p.hover)).cursor(rune::Cursor::Pointer).on_press(move |a: &mut App| {
                    a.close_prompt_picker();
                    a.select_tab(id);
                    a.focus = Focus::Content;
                })
            } else { arrow }
        }))
}

fn sidebar_settings(app: &App) -> El {
    let p = app.pal;
    row().key("mobile-settings").label("Settings").w_full().h(54.0).px(18.0).gap(10.0).center_y()
        .on_layout(|a: &mut App, r| { a.rects.insert("conv-header:settings".into(), r); })
        .fill(rgb(p.bg)).border_sides([1.0, 0.0, 0.0, 0.0], rgb(p.border)).hover(rgb(p.hover))
        .child(crate::ui::feather::view(app, Icon::Settings, 17.0, p.fg))
        .child(text("Settings").font(app.ty.sans(14.0, 550.0)).color(rgb(p.fg)).grow(1.0))
        .child(crate::ui::feather::view(app, Icon::Right, 14.0, p.dim))
        .on_press(open_settings)
}

pub(crate) fn splash_links(app: &App, width: f32) -> El {
    let p = app.pal;
    let phone = cfg!(target_os = "ios") || super::navigation::compact_width(app.window[0]);
    let compact = width < 310.0 || (phone && width < 370.0);
    let link = |key: &'static str, label: &'static str, icon: El| {
        row().key(key).role("button").label(label).h(if phone { 44.0 } else { 40.0 }).px(if compact { 4.0 } else { 12.0 })
            .gap(if compact { 5.0 } else { 8.0 }).center_y().hover_group().cursor(rune::Cursor::Pointer)
            .child(icon)
            .child(col().child(text(label).key(format!("{key}-label"))
                .font(app.ty.sans(if compact { 12.0 } else { 14.0 }, 550.0)).color(rgb(p.fg)))
                .child(el().key(format!("{key}-underline")).h(1.0).fill(rgb(p.fg)).group_opacity(0.0, 1.0)
                    .pin(Some(0.0), None, Some(0.0), Some(-1.0))))
    };
    let mut arrow = el().w(17.0).h(17.0);
    if let Some(images) = &app.images {
        let svg = format!(r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 20 20"><path d="M3 4v4a5 5 0 0 0 5 5h9m-4-4 4 4-4 4" fill="none" stroke="#{:06x}" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"/></svg>"##, p.dim);
        arrow = arrow.pixels(images.svg(svg.into_bytes(), 17.0, 2.0).pixels());
    }
    row().justify_between().flex_wrap()
        .child(link("switch-to-neo", "Switch to agent chat", arrow).on_press(App::open_neo))
        .child(link("splash-settings", "Settings", crate::ui::feather::view(app, Icon::Settings, 15.0, p.dim)).on_press(open_settings))
}

pub(crate) fn neo_welcome(app: &App, available: f32, fade_top: f32, foot: f32) -> El {
    let p = app.pal;
    let compact = available < 480.0 || app.window[1] - foot < 340.0;
    let size = if compact { 68.0 } else { 96.0 };
    col().key("neo-welcome").pin(Some(12.0), Some(fade_top), Some(12.0), Some(foot))
        .instant_changes().transition(rune::Transition::none())
        .items_center().justify_center().gap(if compact { 8.0 } else { 14.0 }).clip_rounded(0.0)
        .child(crate::ui::neo::portrait(app, size, app.neo_lights.look, true).key("neo-welcome-avatar"))
        .child(text("What’s on your mind?").font(app.ty.sans(if compact { 18.0 } else { 23.0 }, 550.0)).color(rgb(p.fg)))
}

pub(crate) fn welcome(app: &App) -> El {
    let tab = app.active_tab().id;
    let available = app.rects.get(&format!("agent-area:{tab}")).map_or(app.window[0], |r| r[2]);
    col().items_center().justify_center()
        .child(crate::wordmark::view(app, &crate::wordmark::host_key("agent", tab), splash_width(available)))
}

pub(super) fn splash_width(available: f32) -> f32 { (available - 72.0).clamp(100.0, 460.0) }

pub(super) fn button(app: &App, key: &'static str, label: &'static str, icon: Icon, desktop_chrome: bool) -> El {
    let p = if desktop_chrome { header_palette(app) } else { app.pal };
    let base = el().key(key).label(label).w(HEADER_BUTTON).h(HEADER_BUTTON).radius(HEADER_BUTTON / 2.0).center();
    let slot = match key {
        "mobile-history" => 0,
        "mobile-sidebar-switch" => 1,
        "mobile-new-terminal" => 2,
        _ => 3,
    };
    header_surface(app, base, slot, p, desktop_chrome).child(crate::ui::feather::view(app, icon, 18.0, p.fg))
}

fn header_surface(app: &App, base: El, slot: u32, p: &crate::ui::theme::Palette, desktop: bool) -> El {
    let glass = desktop && app.cursor.liquid_glass && crate::glass_selection::header_supported();
    if glass && app.glass_selection_policy.0 {
        crate::glass_selection::header_button(base, slot, p)
    } else {
        let fill = rgb(p.bg).mix(rgb(p.fg), 0.07);
        // Rune has four backdrop slots. Don't spend them blurring a solid toolbar
        // before the floating profile can sample the transcript.
        let solid_toolbar = desktop && slot != crate::glass_selection::PROFILE_SLOT
            && !(app.wallpaper.active() && app.chat_chrome.header == HeaderStyle::Wallpaper);
        let face = if glass { base.fill(fill) }
            else if solid_toolbar { base.fill(fill.alpha(0.78)) }
            else { base.backdrop_blur(8.0).fill(fill.alpha(0.78)) };
        face.border(1.0, rgb(p.fg).alpha(if glass { 0.42 } else { 0.16 }))
            .shadow(2.0, 8.0, rune::Color::BLACK.alpha(0.12)).hover(rgb(p.hover))
    }
}