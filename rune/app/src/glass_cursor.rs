//! macOS optical cursor: UI-thread targets and native Metal pre-present encoding.
use crate::app::App;

#[cfg(target_os = "macos")]
unsafe extern "C" {
    fn neoism_glass_attach(view: *mut std::ffi::c_void);
    fn neoism_glass_update(quad: *const f32, velocity: *const f32, clip: *const f32, enabled: bool, placed: bool, visible: bool) -> bool;
    fn neoism_glass_reduce_motion() -> bool;
    fn neoism_glass_encode(buffer: *mut std::ffi::c_void, texture: *mut std::ffi::c_void, scale: f64);
    fn neoism_glass_animating() -> bool;
}

#[cfg(target_os = "macos")]
pub fn attach(window: &rune::WindowHandle) {
    let _ = window.with_raw_handle(|handle| {
        if let rune::raw_window_handle::RawWindowHandle::AppKit(handle) = handle.as_raw() {
            // SAFETY: Rune owns this live NSView. Swift initializes target state on the UI thread;
            // the per-view hook borrows Metal objects only for encoding, with explicit GPU lifetimes.
            unsafe { neoism_glass_attach(handle.ns_view.as_ptr()); }
            unsafe { rune::native_frame::install(handle.ns_view.as_ptr() as usize, neoism_glass_encode); }
        }
    });
}

pub fn animating() -> bool {
    #[cfg(target_os = "macos")]
    { unsafe { neoism_glass_animating() } }
    #[cfg(not(target_os = "macos"))]
    { false }
}

pub fn reduce_motion() -> bool {
    #[cfg(target_os = "macos")]
    { unsafe { neoism_glass_reduce_motion() } }
    #[cfg(target_os = "ios")]
    {
        #[link(name = "UIKit", kind = "framework")]
        unsafe extern "C" { fn UIAccessibilityIsReduceMotionEnabled() -> bool; }
        unsafe { UIAccessibilityIsReduceMotionEnabled() }
    }
    #[cfg(not(any(target_os = "macos", target_os = "ios")))]
    { false }
}

pub fn update(app: &mut App, target: Option<[f32; 4]>) -> bool {
    #[cfg(target_os = "macos")]
    {
        let clip = app.cursor_clip().unwrap_or([0.0, 0.0, app.window[0], app.window[1]]);
        // A final native pass cannot sit between Rune draw calls. Preserve popup occlusion
        // by using Rune's ordinary cursor whenever an underlying caret has popups over it.
        let enabled = app.cursor.liquid_glass && crate::ui::motion::glass_cursor_allowed(app);
        // The original four independent corner springs own geometry for BOTH renderers.
        // carry() already transported every corner; Swift must not spring or scroll it again.
        let quad = app.cursor.trail.quad();
        let velocity = app.cursor.trail.velocity();
        let active = unsafe { neoism_glass_update(quad.as_ptr().cast(), velocity.as_ptr(), clip.as_ptr(),
            enabled, target.is_some(), app.cursor.visible) };
        app.cursor.set_native_glass(active)
    }
    #[cfg(not(target_os = "macos"))]
    { let _ = target; app.cursor.set_native_glass(false) }
}