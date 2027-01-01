//! Shared compact search material. Backdrop blur is frosting, not optical refraction.
use crate::{app::App, ui::theme::rgb};
use rune::{El, Spring};

pub fn expanded(query: &str) -> bool { !query.trim().is_empty() }

pub fn top(app: &App) -> f32 {
    (60.0 + 80.0 * app.ty.scale()).min((app.window[1] - 140.0 * app.ty.scale()).max(8.0))
}

pub fn rows(app: &App, max: usize) -> usize {
    ((app.window[1] - top(app) - 76.0 * app.ty.scale()) / (32.0 * app.ty.scale()))
        .floor().max(1.0).min(max as f32) as usize
}

pub fn query(query: &str) -> &str {
    if query == "?" { "" } else { query.trim() }
}

/// Let Rune's field handle selection and character/word navigation before app shortcuts.
pub fn editing_key(event: &rune::KeyEvent) -> bool {
    matches!(event.key, rune::Key::Left | rune::Key::Right | rune::Key::Home | rune::Key::End
        | rune::Key::Backspace | rune::Key::Delete)
        || ['a', 'c', 'x', 'v', 'z'].into_iter().any(|key| event.is_command(key))
}

pub fn motion() -> Spring {
    if crate::glass_cursor::reduce_motion() || std::env::var("NEOISM_REDUCED_MOTION").as_deref() == Ok("1") {
        Spring::NONE
    } else { Spring::new(0.22, 0.0) }
}

pub fn surface(el: El, app: &App, expanded: bool) -> El {
    let opaque = reduced_transparency()
        || std::env::var("NEOISM_REDUCED_TRANSPARENCY").as_deref() == Ok("1")
        || std::env::var("NEOISM_INCREASED_CONTRAST").as_deref() == Ok("1");
    let s = app.ty.scale();
    let radius = if expanded { 16.0 } else { 28.0 } * s;
    el.motion(motion()).radius(radius).clip_rounded(radius)
        .backdrop_blur(if opaque { 0.0 } else { 12.0 * s })
        // Tint with the theme BACKGROUND, not its raised surface. Neoism Dark is black;
        // a raised gray fill washes out its glass even with a real blurred backdrop.
        .fill(rgb(app.pal.bg).alpha(if opaque { 1.0 } else { 0.90 }))
        .border(1.0, rgb(app.pal.dim).alpha(if opaque { 0.40 } else { 0.24 }))
}

#[cfg(not(target_os = "macos"))]
fn reduced_transparency() -> bool { false }

#[cfg(target_os = "macos")]
fn reduced_transparency() -> bool {
    use std::ffi::{c_char, c_void};
    // Read public AppKit accessibility properties without changing the concurrently owned
    // optical bridge. Only the UI thread may message NSWorkspace; tests fall back opaque.
    #[link(name = "objc")]
    unsafe extern "C" {
        fn objc_getClass(name: *const c_char) -> *mut c_void;
        fn sel_registerName(name: *const c_char) -> *mut c_void;
        fn objc_msgSend();
        fn pthread_main_np() -> std::ffi::c_int;
    }
    unsafe {
        if pthread_main_np() == 0 { return true; }
        let class = objc_getClass(c"NSWorkspace".as_ptr());
        if class.is_null() { return true; }
        let object: unsafe extern "C" fn(*mut c_void, *mut c_void) -> *mut c_void = std::mem::transmute(objc_msgSend as *const ());
        let boolean: unsafe extern "C" fn(*mut c_void, *mut c_void) -> bool = std::mem::transmute(objc_msgSend as *const ());
        let workspace = object(class, sel_registerName(c"sharedWorkspace".as_ptr()));
        workspace.is_null()
            || boolean(workspace, sel_registerName(c"accessibilityDisplayShouldReduceTransparency".as_ptr()))
            || boolean(workspace, sel_registerName(c"accessibilityDisplayShouldIncreaseContrast".as_ptr()))
    }
}