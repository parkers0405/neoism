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

pub(crate) fn desktop_chat(app: &crate::app::App) -> bool {
    app.chat_first && !cfg!(target_os = "ios") && !navigation::compact_width(app.window[0])
}

pub(crate) fn neo_sidebar_entry(app: &crate::app::App, avatar: rune::El, name: rune::El) -> rune::El {
    use crate::ui::theme::rgb;
    let s = app.ty.scale();
    let selected = if app.is_neo() { rgb(app.pal.surface) } else { rune::Color::TRANSPARENT };
    let hover = rgb(app.pal.hover);
    if desktop_chat(app) {
        use crate::agent::sidebar::{Status, status_mark};
        let status = Status::for_neo(app);
        let radius = 22.0 * s;
        rune::row().center_y().hover_group_focus().pr(12.0 * s).child(
            rune::row().key("neo-pill").shrink().min_w(0.0).h(2.0 * radius).radius(radius).fill(selected).center_y().px(12.0 * s).gap(8.0 * s)
                .child(rune::el().absolute(0.0, 0.0).w_full().h_full().radius(radius).fill(hover).group_opacity(0.0, 1.0))
                .child(avatar).child(name))
            .child(rune::el().grow(1.0).min_w(6.0 * s))
            .child(status_mark(app, status).key("neo-status"))
    } else {
        rune::row().h(44.0 * s).px(10.0 * s).gap(10.0 * s).center_y().radius(11.0 * s).fill(selected).hover(hover)
            .child(avatar).child(name)
    }
}