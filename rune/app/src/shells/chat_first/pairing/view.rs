//! Pairing form and device picker composition.

use super::super::view::{button, splash_width};
use super::{
    ask_forget, normalize_invite, open_systems, pair_device, pairing_wordmark, select_device,
    select_local_device,
};
use crate::app::{App, Connection};
use crate::ui::{ChildIf, feather::Icon, theme::rgb};
use rune::{El, col, el, row, text};

pub(in super::super) fn pairing_view(app: &App, width: f32, height: f32) -> El {
    let p = app.pal;
    let state = &app.mobile_pairing;
    let field = |edit: &rune::TextEdit, key, placeholder| rune::text_input(edit, app.ty.sans(15.0, 450.0))
        .key(key).label(placeholder).w_full().single_line().color(rgb(p.fg))
        .placeholder(placeholder, rgb(p.dim)).caret(rgb(p.fg), crate::ui::cursor::selection(app))
        .on_submit(|a: &mut App, _| pair_device(a));
    let surface = |child| row().w_full().h(48.0).px(14.0).center_y().radius(14.0)
        .fill(rgb(p.surface)).border(1.0, rgb(p.border)).child(child);
    let needs_password = if state.instance { true } else if crate::device_pair::is_device_link(&state.invite.text) {
        crate::device_pair::parse(&state.invite.text).is_ok_and(|invite| !invite.scan_only)
    } else { normalize_invite(&state.invite.text, "").is_ok_and(|invite| invite.token.is_none()) };
    let ready = !state.invite.text.trim().is_empty() && state.pending.is_none() && state.claim.is_none() && state.probe.is_none()
        && (!needs_password || !state.password.text.is_empty())
        && (!state.instance || (!state.instance_name.text.trim().is_empty() && !state.password.text.trim().is_empty()));
    let wordmark = crate::wordmark::view(app, &pairing_wordmark(app).expect("pairing view is visible"), splash_width(width));
    let tab = |key: &'static str, title: &'static str, instance: bool| {
        let selected = state.instance == instance;
        col().key(key).label(title).w(100.0).h(44.0).items_center()
            .child(el().h(41.0).center().child(text(title).font(app.ty.sans(18.0, 600.0)).color(rgb(if selected { p.fg } else { p.dim }))))
            .child_if(selected, || el().w(if instance { 78.0 } else { 66.0 }).h(3.0).radius(1.5).fill(rune::Color::WHITE))
            .on_press(move |a: &mut App| if !selected { super::change_form(a, instance) })
    };
    let form = col().w_full().max_w(450.0).px(26.0).gap(14.0).items_center()
        .child(row().key("pair-switch").w_full().justify_center().gap(24.0)
            .child(tab("pair-system", "System", false))
            .child(tab("pair-instance", "Instance", true)));
    let form = if state.instance {
        form
            .child(surface(field(&state.instance_name, "instance-name", "Name").on_edit(|a: &mut App| &mut a.mobile_pairing.instance_name).on_input_change(cancel_probe)))
            .child(surface(field(&state.invite, "instance-url", "Instance URL").on_edit(|a: &mut App| &mut a.mobile_pairing.invite).on_input_change(cancel_probe)))
            .child(surface(field(&state.password, "instance-password", "Password").secure().on_edit(|a: &mut App| &mut a.mobile_pairing.password).on_input_change(cancel_probe)))
            .child(pair_button(app, "instance-submit", if state.probe.is_some() { "Connecting…" } else { "Connect" }, ready).w_full()
                .on_press(move |a: &mut App| if ready { pair_device(a) }))
    } else {
        form
            .child(surface(field(&state.invite, "pair-invite", "Pairing link").secure().on_edit(|a: &mut App| &mut a.mobile_pairing.invite)))
            .child_if(needs_password, || {
                surface(field(&state.password, "pair-password", "Host password").secure().on_edit(|a: &mut App| &mut a.mobile_pairing.password))
            })
            .child(row().w_full().gap(8.0)
                .child_if(cfg!(any(target_os = "ios", target_os = "macos")), || pair_button(app, "pair-scan", if cfg!(target_os = "macos") { "Open QR image" } else { "Scan QR code" }, !ready).grow(1.0)
                    .on_press_tx(|a: &mut App, tx| {
                        a.mobile_pairing.invite.focused = false;
                        a.mobile_pairing.password.focused = false;
                        if a.mobile_pairing.pending.is_none() && a.mobile_pairing.claim.is_none() { crate::mobile_qr::scan(a, tx); }
                    }))
                .child(pair_button(app, "pair-submit", if state.pending.is_some() || state.claim.is_some() { "Pairing..." } else { "Pair device" }, ready).grow(1.0)
                    .on_press(move |a: &mut App| if ready { pair_device(a) })))
    };
    col().key("mobile-pair").w_full().h_full()
        .child(col().w_full().grow(1.0).shrink().min_h(0.0).items_center().scroll(rune::ScrollSpec { stick_bottom: false })
            .child(col().key("pair-content").w_full().min_h(height.max(0.0)).py(if state.adding { 56.0 } else { 20.0 })
                .justify_center().items_center().gap(22.0).child(wordmark).child(form)))
        .child_if(state.adding, || button(app, "pair-back", "Back", Icon::Close, false).absolute(12.0, 6.0)
            .on_press(super::back))
}

fn cancel_probe(app: &mut App, _: &mut rune::Tx) {
    app.mobile_pairing.probe = None;
}

fn pair_button(app: &App, key: &'static str, title: &'static str, primary: bool) -> El {
    let p = app.pal;
    el().key(key).label(title).h(46.0).px(12.0).radius(14.0).center()
        .fill(rgb(if primary { p.fg } else { p.surface })).border(1.0, rgb(p.border))
        .child(text(title).font(app.ty.sans(14.0, 600.0)).color(rgb(if primary { p.bg } else { p.fg })))
}

pub(crate) fn device_trigger(app: &App) -> El {
    let p = app.pal;
    let open = app.mobile_pairing.devices;
    let current = match app.server.link.current.as_ref() {
        Some(device) => Some(device.name.as_str()).filter(|name| !name.is_empty()),
        None => app.mobile_pairing.local_name.as_deref(),
    };
    let connected = matches!(app.connection, Connection::Connected) && app.workspace_ready
        && !app.server.link.verifying_reconnect;
    if cfg!(any(target_os = "ios", test)) && app.paired_chat_device() {
        thread_local! { static LAST: std::cell::Cell<Option<(u32, bool)>> = const { std::cell::Cell::new(None) }; }
        let link = app.daemon.as_ref().map_or(0, |d| d.link_number);
        if LAST.replace(Some((link, connected))) != Some((link, connected)) {
            crate::daemon::pair_trace(link, format_args!("selector green={connected}"));
        }
    }
    row().key("mobile-systems").label("Choose device").h(44.0).mx(12.0).mb(4.0).px(4.0).gap(8.0).radius(6.0).center_y()
        .hover(rgb(p.hover))
        .child(crate::ui::feather::view(app, Icon::Server, 15.0, p.dim))
        .child(text(if app.mobile_pairing.all { "All Devices".to_owned() }
            else { current.unwrap_or("Choose device").to_owned() }).font(app.ty.sans(13.0, 550.0)).color(rgb(p.fg)).grow(1.0).shrink().truncate())
        .child_if(current.is_some() && !app.mobile_pairing.all, || {
            let dot = el().w(6.0).h(6.0).radius(3.0).fill(rgb(if connected { p.green } else { p.muted }));
            #[cfg(test)]
            let dot = dot.key(if connected { "selector-green" } else { "selector-gray" });
            dot
        })
        .child(crate::ui::feather::view(app, if open { Icon::Up } else { Icon::Down }, 14.0, p.dim))
        .on_layout(|a: &mut App, r| { a.rects.insert("mobile-systems".into(), r); })
        .preserve_focus_on_press(!cfg!(target_os = "ios"))
        .on_press(|a: &mut App| open_systems(a, false))
}

pub(in super::super) fn device_picker(app: &App, top: f32, bottom: f32) -> El {
    let Some([x, y, w, h]) = app.rects.get("mobile-systems").copied() else { return el() };
    let p = app.pal;
    let below = y + h + 6.0;
    let list_h = (app.window[1] - bottom - below - 98.0).clamp(44.0, 224.0);
    let state = &app.mobile_pairing;
    let mirror = state.device_follow.scroll.clone();
    let fill = |index, selected| {
        if !cfg!(target_os = "ios") && state.device_keyboard_active() && state.device_focus == index { rgb(p.blue).alpha(0.16) }
        else if selected { rgb(p.fg).alpha(0.07) } else { rune::Color::TRANSPARENT }
    };
    let mut devices = col().key(super::DEVICE_LIST).w_full().max_h(list_h).shrink().scroll(rune::ScrollSpec { stick_bottom: false })
        .on_layout(|a: &mut App, r| { a.rects.insert(super::DEVICE_LIST.into(), r); })
        .on_scroll_offset(move |pos| mirror.set((pos.offset[1], pos.max[1], pos.viewport[1])));
    let offset = usize::from(state.enabled);
    if state.enabled {
        devices = devices.child(row().key("device-all").label("All Devices").w_full().h(44.0).px(10.0).gap(9.0).center_y()
            .radius(7.0).fill(fill(0, state.all)).hover(rgb(p.hover))
            .child(crate::ui::feather::view(app, Icon::Server, 15.0, if state.all { p.blue } else { p.dim }))
            .child(text("All Devices").font(app.ty.sans(13.0, 550.0)).color(rgb(p.fg)).grow(1.0))
            .child_if(state.all, || text(crate::ui::theme::glyph::CHECK).font(app.ty.icon_sized(12.0)).color(rgb(p.blue)))
            .on_press(|a: &mut App| a.filter_devices(true)));
    }
    if let Some(name) = app.mobile_pairing.local_name.as_ref() {
        let selected = !state.all && app.server.link.current.is_none();
        let local = row().key("device-local").grow(1.0).shrink().min_w(0.0).h(44.0).px(10.0).gap(9.0).center_y()
            .radius(7.0).fill(fill(offset, selected)).hover(rgb(p.hover))
            .child(crate::ui::feather::view(app, Icon::Server, 15.0, if selected { p.blue } else { p.dim }))
            .child(text(name.clone()).font(app.ty.sans(13.0, 550.0)).color(rgb(p.fg)).grow(1.0).shrink().truncate())
            .child_if(selected, || text(crate::ui::theme::glyph::CHECK).font(app.ty.icon_sized(12.0)).color(rgb(p.blue)))
            .on_press(select_local_device);
        devices = devices.child(row().w_full().h(44.0).gap(4.0).center_y().hover_group_focus().child(local)
            .child_if(!cfg!(target_os = "ios") && !app.server.remote(), || {
                let copying = app.device_invite.as_ref().is_some_and(crate::ui::phone_share::PendingInvite::copies_link) || app.pairing_copy.is_some();
                el().key("device-copy-local").label(if copying { "Generating pairing link" } else { "Copy pairing link" })
                    .help("Copy a one-time link granting full file and terminal access").w(36.0).h(36.0).radius(7.0).center().hover(rgb(p.hover))
                    .group_opacity(0.0, 1.0).press_scale(0.88).cursor(rune::Cursor::Pointer)
                    .child(crate::ui::feather::view(app, Icon::Copy, 16.0, if copying { p.dim } else { p.accent }))
                    .on_press(crate::ui::phone_share::copy_link)
            }));
    } else if app.mobile_pairing.saved.is_empty() {
        devices = devices.child(el().px(10.0).py(10.0).child(text("No paired devices").font(app.ty.sans(13.0, 450.0)).color(rgb(p.muted))));
    }
    for (i, device) in app.mobile_pairing.saved.iter().enumerate() {
        let selected = !state.all && app.server.link.current.as_ref().is_some_and(|s| s.endpoint == device.endpoint);
        let device = device.clone();
        let endpoint = device.endpoint.clone();
        let forget = el().key(format!("forget:{endpoint}")).label(format!("Forget {}", device.name)).w(44.0).h(44.0).center().radius(7.0).hover(rgb(p.hover))
            .child(crate::ui::feather::view(app, Icon::Trash, 16.0, p.dim)).on_press(move |a: &mut App| ask_forget(a, &endpoint));
        devices = devices.child(row().w_full().h(44.0).child(row().key(format!("device:{}", device.endpoint)).grow(1.0).shrink().h(44.0).px(10.0).gap(9.0).center_y()
            .radius(7.0).fill(fill(offset + i + usize::from(state.local_name.is_some()), selected)).hover(rgb(p.hover))
            .child(crate::ui::feather::view(app, Icon::Server, 15.0, if selected { p.blue } else { p.dim }))
            .child(text(device.name.clone()).font(app.ty.sans(13.0, 550.0)).color(rgb(p.fg)).grow(1.0).shrink().truncate())
            .child_if(selected, || text(crate::ui::theme::glyph::CHECK).font(app.ty.icon_sized(12.0)).color(rgb(p.blue)))
            .on_press(move |a: &mut App| select_device(a, device.clone()))).child(forget));
    }
    let panel = col().key("mobile-devices").absolute(x, below - top).w(w)
        .padding(6.0).radius(13.0).fill(rgb(p.bg)).border(1.0, rgb(p.fg).alpha(0.13))
        .shadow(8.0, 28.0, rune::Color::BLACK.alpha(0.45))
        .on_press(|_: &mut App| {})
        .child(row().w_full().h(32.0).px(10.0).center_y()
            .child(text("Devices").font(app.ty.sans(13.0, 600.0)).color(rgb(p.dim))))
        .child(el().h(1.0).mx(4.0).mb(4.0).fill(rgb(p.blue).alpha(0.75)))
        .child(devices)
        .child(row().key(super::PAIR_ROW).label("Pair").w_full().h(44.0).px(10.0).gap(9.0).center_y().radius(7.0).hover(rgb(p.hover))
            .fill(fill(state.pair_index(), false))
            .on_layout(|a: &mut App, r| { a.rects.insert(super::PAIR_ROW.into(), r); })
            .child(text("+").font(app.ty.sans(19.0, 500.0)).color(rgb(p.blue)))
            .child(text("Pair").font(app.ty.sans(13.0, 550.0)).color(rgb(p.fg)))
            .on_press(super::pair_another));
    el().key("mobile-devices-scrim").transition(rune::Transition::none()).pin(Some(0.0), Some(top), Some(0.0), Some(0.0))
        .preserve_focus_on_press(!cfg!(target_os = "ios"))
        .on_press(|a: &mut App| a.mobile_pairing.devices = false).child(panel)
}