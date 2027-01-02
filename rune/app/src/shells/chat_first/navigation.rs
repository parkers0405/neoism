//! Sidebar, tab, and keyboard navigation for the chat-first shell.

use crate::app::{App, Focus, Sidebar};
use crate::tabs::TabKind;
use rune::{Key, KeyEvent, Tx};

pub(crate) fn open_history(app: &mut App) {
    app.tree.query.focused = false;
    app.notes.query.focused = false;
    app.mobile_composer_menu = false;
    app.close_prompt_picker();
    if cfg!(target_os = "ios") {
        app.tabs[app.active].draft.focused = false;
        app.focus = Focus::Sidebar;
    } else {
        if compact_width(app.window[0]) && matches!(app.active_tab().kind, TabKind::Agent { .. }) {
            app.tabs[app.active].draft.focused = false;
        }
        app.focus = Focus::Content;
    }
    app.sidebar = Some(Sidebar::Conversations);
    app.refresh_threads();
}

pub(crate) fn close_history(app: &mut App) {
    app.cancel_paired_neo();
    if let Some(sidebar @ (Sidebar::Files | Sidebar::Conversations)) = app.sidebar {
        app.chat_sidebar_last = sidebar;
    }
    app.tree.query.focused = false;
    app.notes.query.focused = false;
    app.sidebar = None;
    app.mobile_pairing.devices = false;
    app.close_project_menu();
    app.conv_query.focused = false;
    app.focus = Focus::Content;
}

pub(super) fn toggle_history(app: &mut App) {
    if app.sidebar == Some(Sidebar::Conversations) { close_history(app); } else { open_history(app); }
}

pub(super) fn toggle_sidebar(app: &mut App) {
    if app.sidebar.is_some() { close_history(app); }
    else if !app.agent_instance() && app.chat_sidebar_last == Sidebar::Files { app.click_tree(Sidebar::Files); }
    else { open_history(app); }
}

pub(super) fn switch_sidebar(app: &mut App) {
    if app.sidebar == Some(Sidebar::Files) {
        open_history(app);
    } else {
        app.conv_query.focused = false;
        app.mobile_pairing.devices = false;
        app.close_project_menu();
        app.click_tree(Sidebar::Files);
    }
}

pub(super) fn new_terminal_tab(app: &mut App) {
    app.close_prompt_picker();
    app.tree.query.focused = false;
    app.conv_query.focused = false;
    app.tabs[app.active].draft.focused = false;
    app.open_tab(TabKind::Terminal);
    app.focus = Focus::Content;
}

pub(crate) fn desktop_shortcut(app: &mut App, event: &KeyEvent, tx: &mut Tx) -> bool {
    if cfg!(target_os = "ios") || app.settings.is_some() || app.modal.is_some() || app.browser.is_some()
        || app.mobile_pairing.gate || app.mobile_pairing.adding { return false; }
    if (cfg!(target_os = "linux") || (cfg!(target_os = "macos") && matches!(event.key, Key::Command('c' | 'C'))))
        && crate::keys::clipboard_shortcut(app, event, tx) { return true; }
    let m = event.mods;
    // Rune also sets cmd for physical Ctrl on Linux and Windows. logo distinguishes Super.
    let alt_move = m.alt && m.shift && !m.logo;
    let ctrl_move = m.ctrl && m.alt && !m.shift && !m.logo;
    let mac_move = cfg!(target_os = "macos") && m.ctrl && m.shift && m.logo && !m.alt;
    let switch_tab = m.ctrl && m.shift && !m.alt && !m.logo;
    if (alt_move || ctrl_move || mac_move || switch_tab) && matches!(event.key, Key::Left | Key::Right) {
        if app.picker.is_some() || app.project_menu.is_some() || app.project_add.is_some() { return false; }
        let forward = event.key == Key::Right;
        if switch_tab {
            app.step_tab(forward);
            app.focus = Focus::Content;
        } else {
            app.move_chrome_tab(forward, (alt_move && m.ctrl) || matches!(app.focus, Focus::Workspaces(_)), tx);
        }
        tx.animated();
        return true;
    }
    if event.key == Key::Escape && matches!(app.focus, Focus::Buffers(_) | Focus::Workspaces(_)) {
        crate::keys::focus_down(app);
        return true;
    }
    let alt_only = m.alt && !m.ctrl && !m.cmd && !m.logo && !m.shift;
    if alt_only || (cfg!(target_os = "macos") && m.logo && m.ctrl && !m.alt && !m.shift) {
        let before = app.focus;
        match event.key {
            Key::Up => crate::keys::focus_up(app),
            Key::Down => crate::keys::focus_down(app),
            Key::Left => crate::keys::focus_step(app, true),
            Key::Right => crate::keys::focus_step(app, false),
            _ => {}
        }
        if matches!(event.key, Key::Up | Key::Down | Key::Left | Key::Right) {
            if app.focus == before && before == Focus::Content { return false; }
            if app.focus != Focus::Content {
                app.close_prompt_picker();
                app.tabs[app.active].draft.focused = false;
                app.tree.query.focused = false;
                app.conv_query.focused = false;
            }
            return true;
        }
    }
    if alt_only {
        let digit = tx.key_base().or_else(|| match &event.key {
            Key::Command(c) => Some(*c),
            Key::Text(s) if s.len() == 1 => s.chars().next(),
            _ => None,
        });
        if let Some(digit @ '1'..='9') = digit {
            app.select_workspace(digit as usize - '1' as usize);
            return true;
        }
    }
    let Some(action) = crate::settings::rebind::chat_binding(&app.keybindings, event, tx) else { return app.git_refresh_shortcut(event); };
    if app.agent_instance() && matches!(action, "togglefiletree" | "toggleneoismnotes" | "togglegitdiffpanel" | "createworkspaceterminaltab") { return true; }
    if app.picker.is_some() && action != "opencommandpalette" { return false; }
    match action {
        "selectnexttab" | "selectprevtab" => {
            app.step_tab(action == "selectnexttab");
            app.focus = Focus::Content;
        }
        "togglefiletree" | "toggleneoismnotes" => {
            app.tree.query.focused = false;
            app.notes.query.focused = false;
            app.conv_query.focused = false;
            app.close_prompt_picker();
            app.mobile_pairing.devices = false;
            app.tabs[app.active].draft.focused = false;
            app.toggle_tree(if action == "toggleneoismnotes" { Sidebar::Notes } else { Sidebar::Files });
        }
        "toggleconversations" => toggle_history(app),
        "togglegitdiffpanel" => app.toggle_git_panel(),
        "createtab" => app.new_workspace_from_strip(),
        "createworkspaceterminaltab" => new_terminal_tab(app),
        "openagent" => new_chat_tab(app),
        "opencommandpalette" => {
            if app.picker.as_ref().is_some_and(|picker| picker.mode == crate::palette::Mode::Commands) {
                app.picker = None;
            } else {
                app.close_prompt_picker();
                app.close_project_menu();
                app.mobile_composer_menu = false;
                app.open_picker(crate::palette::Mode::Commands);
            }
        }
        _ => return false,
    }
    true
}

pub(super) fn compact_width(width: f32) -> bool { width < 640.0 }

pub(crate) fn select_chat_from_history(app: &mut App) {
    app.minister_tip = None;
    app.minister_draft = None;
    super::studio::dismiss(app);
    app.neo_lights.open = false;
    app.neo_lights.rename = None;
    app.cancel_paired_neo();
    if compact_width(app.window[0]) { close_history(app); }
    else {
        app.conv_query.focused = false;
        app.focus = Focus::Content;
    }
}

pub(crate) fn new_chat(app: &mut App) {
    open_chat_draft(app, true);
}

pub(crate) fn new_chat_tab(app: &mut App) {
    open_chat_draft(app, false);
}

fn open_chat_draft(app: &mut App, reuse: bool) {
    app.minister_draft = None;
    super::studio::dismiss(app);
    app.neo_lights.open = false;
    app.neo_lights.rename = None;
    app.cancel_paired_neo();
    app.close_automations();
    if cfg!(target_os = "ios") { close_history(app); } else {
        app.mobile_pairing.devices = false;
        app.close_project_menu();
        app.conv_query.focused = false;
        app.tree.query.focused = false;
    }
    app.close_prompt_picker();
    let single = reuse && app.single_chat_view();
    let draft = app.tabs.iter().find(|tab| reuse && matches!(tab.kind, TabKind::Agent { session: None })
        && (!single || tab.pending_prompt.is_none())).map(|tab| tab.id);
    if let Some(id) = draft {
        app.select_tab(id);
        if single { app.leave_chat_view(); }
    } else if reuse { app.open_chat_with_draft(None); }
    else { app.open_tab(TabKind::Agent { session: None }); }
    app.tabs[app.active].draft.focused = false;
    app.focus = Focus::Content;
}

pub(crate) fn open_settings(app: &mut App) {
    app.cancel_paired_neo();
    app.mobile_pairing.devices = false;
    app.close_project_menu();
    app.conv_query.focused = false;
    app.notes.query.focused = false;
    app.mobile_composer_menu = false;
    app.close_prompt_picker();
    app.tabs[app.active].draft.focused = false;
    app.open_settings();
}

pub(super) fn on_key(app: &mut App, event: &KeyEvent, tx: &mut Tx) -> bool {
    if event.key == Key::Escape && app.modal.is_none() && app.mobile_pairing.return_settings.is_some() {
        super::pairing::back(app);
        return true;
    }
    if app.image_preview_key(event, tx) { return true; }
    if app.modal.is_none() && app.picker.is_none() && app.theme_key(event) { return true; }
    if app.capture_binding(event, tx) { return true; }
    if app.modal.is_none() && crate::keys::zoom_shortcut(app, event, tx) { return true; }
    if super::pairing::device_key(app, event) { return true; }
    if event.key == Key::Escape && app.mobile_pairing.compute.menu.take().is_some() { return true; }
    if app.reading_copy() && app.settings.is_none() && app.modal.is_none() && app.focus != Focus::Sidebar {
        if event.key == Key::Escape { app.close_copy(); }
        return true;
    }
    if app.settings.is_some() && app.modal.is_none() && app.composer.picker.is_some() {
        return app.picker_key(event, tx);
    }
    if event.key == Key::Escape && app.modal.is_none() {
        if let Some(s) = app.settings.as_mut() && s.chrome_dropdown.take().is_some() { return true; }
        if let Some(s) = app.settings.as_mut() && !s.category_search.text.is_empty() {
            s.category_search = rune::TextEdit::new("");
            return true;
        }
        if app.settings.is_some() { crate::settings::mobile_back(app); return true; }
        if app.mobile_pairing.adding || app.mobile_pairing.instance { super::pairing::back(app); return true; }
        if app.mobile_pairing.devices { app.mobile_pairing.devices = false; return true; }
        if app.minister_tip.take().is_some() { return true; }
        if app.minister_draft.is_some() {
            if app.neo_lights.customizing.is_some() { super::studio::dismiss(app); }
            else { app.close_minister_studio(); }
            return true;
        }
        if app.neo_lights.open && app.neo_lights.rename.take().is_some() { return true; }
        if app.neo_lights.open && app.neo_lights.customizing.is_some() {
            super::studio::dismiss(app);
            return true;
        }
    }
    if app.mobile_composer_menu && event.key == Key::Escape {
        app.mobile_composer_menu = false;
        return true;
    }
    if app.sidebar.is_some() && !app.active_tree().is_some_and(|tree| tree.query.focused)
        && (app.focus == Focus::Sidebar || (compact_width(app.window[0]) && matches!(app.active_tab().kind, TabKind::Agent { .. })))
        && event.key == Key::Escape && app.picker.is_none()
        && app.project_menu.is_none() && app.project_add.is_none() && app.browser.is_none()
        && app.form.is_none() && app.modal.is_none() && app.context.is_none() && app.prompt.is_none() {
        close_history(app);
        return true;
    }
    if !cfg!(target_os = "ios") || matches!(app.focus, Focus::Content | Focus::Sidebar) {
        return crate::keys::on_key(app, event, tx);
    }
    false
}