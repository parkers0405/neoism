//! Chat-first shell for desktop and phone, backed by the shared application state.

mod launch;
#[cfg(target_os = "ios")]
mod native_header;
mod navigation;
mod page_history;
pub(crate) use page_history::{BuildLink, PageForward};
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
pub(crate) use view::{composer_footer, neo_welcome, splash_links, welcome};

pub(crate) fn desktop_chat(app: &crate::app::App) -> bool {
    app.chat_first && !cfg!(target_os = "ios") && !navigation::compact_width(app.window[0])
}

pub(crate) fn drawer_covers_chat(app: &crate::app::App) -> bool {
    app.sidebar.is_some() && navigation::compact_width(app.window[0])
}

pub(crate) fn neo_sidebar_entry(app: &crate::app::App, avatar: rune::El, name: rune::El) -> rune::El {
    use crate::ui::theme::rgb;
    let s = app.ty.scale();
    let selected = if app.is_neo() { rgb(app.pal.surface) } else { rune::Color::TRANSPARENT };
    let hover = rgb(app.pal.hover);
    if app.chat_first {
        use crate::agent::sidebar::{Status, status_mark};
        let status = Status::for_neo(app);
        let (inset, gap) = if desktop_chat(app) { (12.0, 8.0) } else { (10.0, 10.0) };
        rune::row().h(44.0 * s).center_y().pr(12.0 * s).radius(11.0 * s).fill(selected).hover(hover).child(
            rune::row().key("neo-pill").shrink().min_w(0.0).h_full().center_y().px(inset * s).gap(gap * s)
                .child(avatar).child(name))
            .child(rune::el().grow(1.0).min_w(6.0 * s).h_full().clip_rounded(0.0).instant_changes()
                .children(app.neo.greeting.caption(app)))
            .child(status_mark(app, status).key("neo-status"))
    } else {
        rune::row().h(44.0 * s).px(10.0 * s).gap(10.0 * s).center_y().radius(11.0 * s).fill(selected).hover(hover)
            .child(avatar).child(name)
    }
}