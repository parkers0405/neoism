//! UIKit owns the glass and hit testing; Rune owns the control row and the chat actions.
use super::{
    navigation::{new_chat, toggle_history},
    view::{HEADER_BUTTON, HEADER_HEIGHT, HEADER_INSET},
};
use crate::app::{App, Sidebar};
use std::{cell::{Cell, RefCell}, ffi::c_void};

unsafe extern "C" {
    fn neoism_mobile_header_attach(view: *mut c_void, press: extern "C" fn(bool), size: f32, inset: f32, top: f32);
    fn neoism_mobile_header_update(visible: bool, history_open: bool, dark: bool, profile: bool) -> bool;
    fn neoism_mobile_profile_frame(x: f32, y: f32, width: f32, height: f32);
}

thread_local! {
    static WAKE: RefCell<Option<rune::Waker>> = const { RefCell::new(None) };
    static ACTION: Cell<Option<bool>> = const { Cell::new(None) };
}

pub(super) fn attach(window: &rune::WindowHandle) {
    let _ = window.with_raw_handle(|handle| {
        if let rune::raw_window_handle::RawWindowHandle::UiKit(handle) = handle.as_raw() {
            // SAFETY: this is the live Rune UIKit view on the UI thread.
            unsafe { crate::link_dispatch::attach(handle.ui_view.as_ptr()); }
            // SAFETY: on_window runs on the UI thread and UIKit retains its own subviews.
            unsafe { neoism_mobile_header_attach(handle.ui_view.as_ptr(), press, HEADER_BUTTON,
                HEADER_INSET, (HEADER_HEIGHT - HEADER_BUTTON) / 2.0); }
        }
    });
}

pub(super) fn place_profile([x, y, w, h]: [f32; 4]) {
    // SAFETY: layout callbacks run on the UI thread, in the host view's points.
    unsafe { neoism_mobile_profile_frame(x, y, w, h); }
}

pub(super) fn update(app: &App, history_open: bool, profile: bool) -> bool {
    // SAFETY: iOS views are committed on the main thread, as are the UIKit actions.
    let active = unsafe { neoism_mobile_header_update(native_header_visible(app), history_open,
        crate::ui::theme::is_dark(app.pal.bg), profile) };
    if active { WAKE.with(|wake| *wake.borrow_mut() = app.waker.clone()); }
    active
}

extern "C" fn press(new_chat: bool) {
    ACTION.set(Some(new_chat));
    WAKE.with(|wake| {
        if let Some(wake) = wake.borrow().as_ref() { wake(); }
    });
}

pub(super) fn poll(app: &mut App) -> bool {
    let Some(start_chat) = ACTION.take() else { return false };
    if !native_header_visible(app) { return false; }
    if start_chat {
        if app.sidebar == Some(Sidebar::Conversations) { return false; }
        new_chat(app);
    } else {
        toggle_history(app);
    }
    true
}

fn native_header_visible(app: &App) -> bool {
    app.settings.is_none() && !app.mobile_pairing.gate && !app.mobile_pairing.adding
        // Keep Rune's overlay drawing order and let its scrims receive the first tap.
        && app.modal.is_none() && app.attach.preview.is_none() && !app.attach.pdf.is_open() && app.picker.is_none()
        && app.browser.is_none() && app.form.is_none() && app.prompt.is_none()
        && app.project_add.is_none() && app.project_menu.is_none() && app.context.is_none()
        && app.composer.picker.is_none() && !app.mobile_composer_menu && !app.has_prompt()
        && app.server.progress().is_none()
}