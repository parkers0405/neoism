//! Chat-first shell for desktop and phone, backed by the shared application state.

mod launch;
#[cfg(target_os = "ios")]
mod native_header;
mod navigation;
mod page_history;
pub(crate) use page_history::PageForward;
mod pairing;
mod preferences;
pub(crate) mod skills;
mod view;
mod studio;

#[cfg(test)]
mod tests;

pub use launch::run;
pub(crate) use navigation::{
    close_history, desktop_shortcut, new_chat, new_chat_tab, open_history, select_chat_from_history,
};
pub(crate) use pairing::{
    Pairing, accept_scanned_invite, device_trigger, forget_device, pairing_wordmark, poll_pairing,
    restore_device,
};
pub(crate) use preferences::{
    DEFAULT_FONT_SIZE, DesktopChrome, HeaderStyle, InputBarStyle, NeoPlacement, header_palette, save_zoom, theme_path,
};
pub(crate) use view::{composer_footer, welcome};