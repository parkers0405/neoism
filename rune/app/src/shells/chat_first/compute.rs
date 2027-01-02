use crate::{app::App, ui::{feather::{self, Icon}, theme::{glyph, rgb}}};
use rune::{El, col, el, row, text};

pub(crate) fn button(app: &App, width: f32) -> Option<El> {
    if !app.mobile_pairing.all { return None; }
    let p = app.pal;
    let devices = app.compute_choices();
    if devices.len() < 2 { return None; }
    let draft = app.active_session().is_none();
    let result = app.compute_result().filter(|_| draft && app.active_tab().draft.text.is_empty());
    let current = if let Some((target, _)) = result { target }
        else if draft { devices.first()? } else { devices.iter().find(|d| d.id() == app.workspace_id)? };
    let scale = app.ty.scale();
    let tight = draft && width < 315.0 * scale;
    let choose = result.is_none() && (draft || (app.is_neo() && app.can_relay_compute()));
    let (caption, label) = if result.is_some() {
        (format!("Open on {}", current.name), format!("Open chat on {}", current.name))
    } else if draft && !current.selected {
        ("Auto".into(), format!("Run on: Automatic ({})", current.name))
    } else {
        (current.name.clone(), format!("Run on: {}", current.name))
    };
    let mut control = row().key(if result.is_some() { "compute-open" } else { "compute-device" })
        .label(label.clone()).help(label).h(if draft { 36.0 } else { 30.0 }).center_y().gap(5.0).px(5.0)
        .child(feather::view(app, Icon::Monitor, (14.0 * scale).clamp(13.0, 18.0), p.dim));
    if tight {
        control = control.w(36.0).center();
    } else {
        let max_label = (width * if draft { 0.27 } else { 0.7 }).min(180.0 * scale);
        control = control.child(text(caption).font(app.ty.sans(12.5, 500.0)).max_w(max_label).truncate().color(rgb(p.dim)));
    }
    if !choose && result.is_none() { return Some(control); }
    control = control.role("button").cursor(rune::Cursor::Pointer).radius(6.0).hover(rgb(p.hover)).preserve_focus_on_press(true);
    if result.is_some() { return Some(control.on_press(App::open_compute_result)); }
    if !tight { control = control.child(feather::view(app, Icon::Down, 11.0, p.dim)); }
    let tab = app.active_tab().id;
    Some(control.on_layout(|a: &mut App, rect| { a.rects.insert("compute-device".into(), rect); })
        .on_press(move |a: &mut App| {
            a.select_tab(tab);
            a.close_prompt_picker();
            a.mobile_composer_menu = false;
            a.mobile_pairing.compute.menu = Some((a.workspace_id.clone(), tab));
        }))
}

pub(super) fn menu(app: &App) -> El {
    let p = app.pal;
    let Some([x,y,w,_]) = app.rects.get("compute-device").copied() else { return el() };
    let devices = app.compute_choices();
    let width = (240.0 * app.ty.scale()).min(app.window[0]-16.0);
    let left = (x + w * 0.5 - width * 0.5).clamp(8.0, (app.window[0]-width-8.0).max(8.0));
    let check = || text(glyph::CHECK).font(app.ty.icon_sized(12.0)).color(rgb(p.fg));
    let choice = || row().w_full().h(42.0).px(10.0).center_y().gap(10.0).radius(8.0).cursor(rune::Cursor::Pointer).hover(rgb(p.hover)).preserve_focus_on_press(true);
    let label = |title: String| text(title).font(app.ty.sans(13.0,500.0)).color(rgb(p.fg)).grow(1.0).shrink().min_w(0.0).truncate();
    let mut items = col().key("compute-menu").label("Run on").w(width).padding(5.0).radius(10.0).fill(rgb(p.surface)).border(1.0,rgb(p.border));
    let automatic = !devices.iter().any(|d| d.selected) && !app.is_neo();
    if !app.is_neo() {
        let host = devices.first().filter(|_| automatic);
        items = items.child(choice().key("compute-auto").label("Run on: Automatic")
            .child(text("Automatic").font(app.ty.sans(13.0,500.0)).color(rgb(p.fg)))
            .child(el().grow(1.0))
            .children(host.map(|d| text(d.name.clone()).font(app.ty.sans(12.0,450.0)).color(rgb(p.dim)).truncate().shrink().min_w(0.0)))
            .children(automatic.then(check)).on_press(|a: &mut App| a.choose_compute(None)));
    }
    for (index, device) in devices.into_iter().enumerate() {
        if app.is_neo() && !device.local && device.id() != app.workspace_id { continue; }
        let selected = if app.is_neo() { device.id() == app.workspace_id } else { device.selected };
        items = items.child(choice().key(format!("compute-choice:{index}")).label(format!("Run on: {}", device.name)).help(device.name.clone())
            .child(feather::view(app, Icon::Monitor, 15.0, p.dim)).child(label(device.name.clone()))
            .children(selected.then(check)).on_press(move |a: &mut App| a.choose_compute(Some(&device))));
    }
    el().key("compute-dismiss").pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0)).preserve_focus_on_press(true)
        .on_press(|a: &mut App| a.mobile_pairing.compute.menu = None)
        .child(items.pin(Some(left), None, None, Some((app.window[1]-y+5.0).max(8.0))).max_h((y-12.0).max(44.0)).scroll(rune::ScrollSpec { stick_bottom: false }))
}