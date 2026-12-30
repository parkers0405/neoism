use crate::app::App;
use crate::ui::{feather::{self, Icon}, neo::*, theme::rgb};
use rune::{El, col, el, row, text};
use neoism_protocol::agent::NeoProfileChange;

fn update(app: &mut App, change: impl FnOnce(&mut Look)) {
    if let Some(draft) = &mut app.minister_draft {
        let Some(mut look) = Look::from_minister_avatar(draft.avatar) else { return };
        change(&mut look);
        if let Some(id) = look.to_minister_avatar() { draft.avatar = id; }
        app.save_minister_artwork();
        app.neo_lights.colour_edit = None;
        return;
    }
    if app.neo_profile.saving() { return; }
    let mut look = app.neo_lights.look;
    change(&mut look);
    app.neo_lights.colour_edit = None;
    if look != app.neo_lights.look { app.edit_neo_profile(NeoProfileChange::Look(look)); }
}

pub(super) fn dismiss(app: &mut App) {
    app.neo_lights.colour_edit = None;
    app.neo_lights.customizing = None;
}

fn target(look: Look) -> Option<&'static str> {
    match look.clay {
        None => Some(SHAPES[look.shape]),
        Some(0) => Some("Dough"),
        _ => None,
    }
}

fn save_name(app: &mut App) {
    let Some(edit) = &app.neo_lights.rename else { return; };
    if edit.text.trim().is_empty() || app.neo_profile.saving() { return; }
    app.edit_neo_profile(NeoProfileChange::Name(edit.text.clone()));
}

fn label(app: &App, name: &str, active: bool) -> El {
    text(name.to_owned()).font(app.ty.sans(10.0, if active { 600.0 } else { 450.0 }))
        .color(rgb(app.pal.fg).alpha(if active { 1.0 } else { 0.72 })).truncate()
}

fn cell(app: &App, name: &str, selected: bool, preview: Option<El>) -> El {
    let p = app.pal;
    let height = if preview.is_some() { 80.0 } else { 44.0 };
    let mut tile = col().key(format!("neo-option-{name}")).label(name.to_owned()).w(0.0).grow(1.0).h(height)
        .center().gap(5.0).cursor(rune::Cursor::Pointer).hover(rgb(p.hover))
        .fill(rgb(if selected { p.surface } else { p.bg }));
    if selected && preview.is_some() {
        tile = tile.child(el().absolute(6.0,6.0).w(14.0).h(14.0).radius(7.0).fill(rgb(p.fg)).center()
            .child(feather::view(app, Icon::Check, 10.0, p.bg)));
    }
    tile.children(preview).child(label(app, name, selected))
}

fn options(app: &App, group: &str, names: &[&str], selected: usize, set: impl Fn(&mut Look, usize) + Copy + 'static) -> El {
    let identity = matches!(group, "Shapes" | "Curios" | "People" | "Objects");
    let columns = if names.len() == 3 { 3 } else { 4 };
    let minister = app.minister_studio().is_some();
    let current = profile_look(app);
    let mut grid = col().w_full().gap(1.0).py(1.0).fill(rgb(app.pal.border));
    for (r, chunk) in names.chunks(columns).enumerate() {
        let mut line = row().w_full().gap(1.0);
        for (j, &name) in chunk.iter().enumerate() {
            let i = r * columns + j;
            let mut look = picker_look(current);
            set(&mut look, i);
            let sheet_target = if matches!(group, "Shapes" | "Curios") { target(look) } else { None };
            line = line.child(cell(app, name, selected == i, (group != "Speed").then(|| portrait(app, 42.0, look, false)))
                .on_press(move |a: &mut App| {
                    if minister {
                        if a.minister_studio().is_none() { return; }
                        update(a, |v| set(v, i));
                        if identity { a.neo_lights.customizing = sheet_target; }
                        return;
                    }
                    if identity {
                        a.neo_lights.colour_edit = None;
                        a.choose_neo_identity(look.clay, look.shape);
                    } else {
                        if a.neo_profile.saving() { return; }
                        update(a, |v| set(v, i));
                    }
                    a.neo_lights.rename = None;
                    a.neo_lights.customizing = sheet_target;
                }));
        }
        for _ in chunk.len()..columns { line = line.child(el().w(0.0).grow(1.0).fill(rgb(app.pal.bg))); }
        grid = grid.child(line);
    }
    col().w_full().child(row().w_full().h(36.0).px(14.0).center_y().justify_between()
        .child(label(app, group, false)).children(names.get(selected).map(|name| label(app, name, true)))).child(grid)
}

fn custom_rgb(value: &str) -> Option<[u8;3]> {
    let hex = value.trim();
    let hex = hex.strip_prefix('#').unwrap_or(hex);
    if hex.len()!=6 || !hex.bytes().all(|c| c.is_ascii_hexdigit()) { return None; }
    let [_,r,g,b] = u32::from_str_radix(hex,16).ok()?.to_be_bytes();
    Some([r,g,b])
}

fn save_rgb(app: &mut App) {
    if let Some(rgb) = app.neo_lights.colour_edit.as_ref().and_then(|e| custom_rgb(&e.text)) {
        update(app,|v| if v.clay.is_none() { v.shape_rgb=Some(rgb); } else { v.dough_rgb=Some(rgb); });
    }
}

fn body_colour(app: &App, look: Look) -> El {
    let p = app.pal;
    let font = app.ty.sans(13.0,550.0);
    let preset = if look.dough_color==0 { 0xebd3ab } else { COLORS[look.dough_color].1 };
    let color = if look.clay.is_none() { shape_colour(look) } else {
        look.dough_rgb.map(|[r,g,b]| u32::from_be_bytes([0,r,g,b])).unwrap_or(preset)
    };
    let line = row().w_full().h(44.0).px(16.0).center_y().gap(10.0);
    let chip = |c| el().w(22.0).h(22.0).radius(11.0).fill(rgb(c)).border(1.0,rgb(p.dim));
    if let Some(edit) = &app.neo_lights.colour_edit {
        let parsed = custom_rgb(&edit.text);
        line.child(chip(parsed.map(|[r,g,b]| u32::from_be_bytes([0,r,g,b])).unwrap_or(color)))
            .child(rune::text_input(edit,font).key("neo-hex").label("Hex colour #RRGGBB").single_line()
                .grow(1.0).shrink().color(rgb(p.fg)).caret(rgb(p.fg),crate::ui::cursor::selection(app))
                .on_edit(|a: &mut App| a.neo_lights.colour_edit.as_mut().expect("editing colour"))
                .on_submit(|a: &mut App,_| save_rgb(a)))
            .child(row().key("neo-apply-colour").label("Apply colour").w(64.0).h(44.0).center()
                .child(text(if parsed.is_some() { "Apply" } else { "#RRGGBB" }).font(font).color(rgb(if parsed.is_some() {p.blue} else {p.dim}))).on_press(save_rgb))
            .child(row().w(44.0).h(44.0).center().label("Cancel colour").child(feather::view(app,Icon::Close,16.0,p.fg))
                .on_press(|a: &mut App| a.neo_lights.colour_edit=None))
    } else {
        let hex = format!("#{color:06X}");
        line.key("neo-custom-colour").label("Custom body colour").cursor(rune::Cursor::Pointer)
            .child(chip(color)).child(text("Body colour").font(font).color(rgb(p.fg)).grow(1.0))
            .child(text(hex.clone()).font(font).color(rgb(p.dim))).child(feather::view(app,Icon::Edit,15.0,p.fg))
            .on_press(move |a: &mut App| {
                a.tabs[a.active].draft.focused=false;
                if let Some(draft) = &mut a.minister_draft {
                    draft.name.focused = false;
                    draft.responsibility.focused = false;
                } else { a.neo_lights.rename=None; }
                let mut edit=rune::TextEdit::new(&hex);
                edit.focused=true; edit.anchor=0; edit.focus=hex.len();
                a.neo_lights.colour_edit=Some(edit);
            })
    }
}

fn sheet(app: &App, look: Look, title: &'static str, short: bool) -> El {
    let p = app.pal;
    let mut controls = col().key("neo-sheet").w_full().radius(22.0).fill(rgb(p.surface))
        .border(1.0,rgb(p.border)).pb(if short { 6.0 } else { 21.0 })
        .child(row().key("neo-sheet-handle").w_full().h(20.0).center()
            .child(el().w(36.0).h(4.0).radius(2.0).fill(rgb(p.muted)))
            .on_drag(|a: &mut App, drag, _| {
                if drag.phase == rune::Phase::Up && !drag.cancelled() && drag.dy > 48.0 { dismiss(a); }
            }))
        .child(row().w_full().px(16.0).h(46.0).center_y().justify_between()
            .child(text(title).font(app.ty.sans(15.0,650.0)).color(rgb(p.fg)))
            .child(row().key("neo-done").label("Done").h(44.0).w(48.0).center().cursor(rune::Cursor::Pointer)
                .child(text("Done").font(app.ty.sans(13.0,600.0)).color(rgb(p.blue))).on_press(dismiss)));
    if look.clay.is_none() && (app.neo_lights.colour_edit.is_none() || !short) {
        controls = controls.child(shape_finishes(app,look,if short {70.0} else {104.0}));
    }
    controls.child(body_colour(app,look)).child(swatches(app,look))
}

fn shape_finishes(app: &App, look: Look, size: f32) -> El {
    let p = app.pal;
    let mut styles = row().w_full().px(15.0).gap(10.0).h(size+42.0);
    for (name,clay) in [("Textured",true),("Smooth",false)] {
        let active = look.clay_style() == clay;
        let mut preview = look;
        preview.set_clay_style(clay);
        styles = styles.child(col().key(format!("neo-style-{name}")).label(name)
        .w(0.0).grow(1.0).h(size+36.0).center().radius(16.0).cursor(rune::Cursor::Pointer)
        .fill(rgb(p.bg)).border(1.5,rgb(if active {p.fg} else {p.border}))
        .children(active.then(|| el().absolute(10.0,10.0).w(14.0).h(14.0).radius(7.0).fill(rgb(p.fg)).center()
            .child(feather::view(app,Icon::Check,10.0,p.bg))))
        .child(portrait(app,size,preview,false))
        .child(text(name).font(app.ty.sans(12.0,600.0)).color(rgb(if active {p.fg} else {p.dim})))
        .on_press(move |a: &mut App| {
            if !active { update(a,|v| v.set_clay_style(clay)); }
        }));
    }
    styles
}

fn swatches(app: &App, look: Look) -> El {
    let p = app.pal;
    let dough = look.clay.is_some();
    let custom = if dough { look.dough_rgb } else { look.shape_rgb };
    let selected = if dough { look.dough_color } else { look.color };
    let mut swatches = row().w_full().px(8.0).h(48.0);
    for (i,(name,color)) in COLORS.into_iter().enumerate() {
        let color = if dough && i == 0 { 0xebd3ab } else { color };
        let ring = if i == selected && custom.is_none() { rgb(p.fg) } else { rgb(p.surface) };
        swatches = swatches.child(row().key(format!("neo-colour-{name}")).label(name)
            .w(0.0).grow(1.0).h(44.0).center().cursor(rune::Cursor::Pointer)
            .child(row().w(32.0).h(32.0).radius(16.0).border(2.0,ring).center()
                .child(el().w(24.0).h(24.0).radius(12.0).fill(rgb(color))))
            .on_press(move |a: &mut App| update(a,|v| if dough { v.dough_color=i; v.dough_rgb=None; } else { v.color=i; v.shape_rgb=None; })));
    }
    swatches
}

fn profile_look(app: &App) -> Look {
    if let Some(draft) = app.minister_studio() {
        Look::from_minister_avatar(draft.avatar).unwrap_or_default()
    } else { app.neo_profile.preview().unwrap_or(app.neo_lights.look) }
}

pub(super) fn panel(app: &App, width: f32) -> El {
    let p = app.pal;
    let state = &app.neo_lights;
    let draft = app.minister_studio();
    let minister = draft.is_some();
    let look = profile_look(app);
    let short = app.window[1] < 660.0;
    let body = col().key("neo-look")
        .w_full().grow(1.0).min_h(0.0).shrink().scroll(rune::ScrollSpec { stick_bottom: false }).pb(24.0);
    let selected = if look.clay.is_none() { look.shape } else { usize::MAX };
    let body = if let Some(d) = draft {
        let field = |title: &'static str, key: &'static str, edit: &rune::TextEdit, name: bool| {
            col().w_full().px(14.0).gap(6.0).pb(10.0)
                .child(label(app, title, true))
                .child(row().w_full().h(44.0).px(10.0).center_y().radius(8.0).fill(rgb(p.surface))
                    .child(rune::text_input(edit, app.ty.sans(14.0, 450.0)).key(key)
                        .label(title).grow(1.0).shrink().min_w(0.0).single_line()
                        .color(rgb(p.fg)).caret(rgb(p.fg),crate::ui::cursor::selection(app))
                        .on_edit(move |a: &mut App| {
                            let draft = a.minister_draft.as_mut().unwrap();
                            if name { &mut draft.name } else { &mut draft.responsibility }
                        })
                        .on_input_key(move |a: &mut App, e: &rune::KeyEvent, _| {
                            e.key == rune::Key::Escape && a.cancel_minister_field(name)
                        })
                        .on_submit(move |a: &mut App, _| a.save_minister_field(name)))
                    .children(d.field_change(app, name).map(|value| {
                        let valid = value.valid() && !d.conflict(app);
                        row().key(format!("{key}-save")).label(format!("Save {title}"))
                            .w(44.0).h(44.0).center().cursor(rune::Cursor::Pointer)
                            .child(feather::view(app, Icon::Check, 20.0, if valid { p.blue } else { p.dim }))
                            .on_press_tx(move |a: &mut App, tx| {
                                if valid { a.save_minister_field(name); }
                                tx.focus(key, false);
                            })
                    })))
        };
        body.child(field("Name", "minister-name", &d.name, true))
            .child(field("Role description", "minister-responsibility", &d.responsibility, false))
    } else { body };
    let mut body = body.child(options(app,"Shapes",&SHAPES,selected,|v,i| {
        v.clay = None; v.shape = i;
    }));
    // Display order is independent of the stable IDs and dense atlas slots.
    for group in ["Curios","People","Objects"] {
        let choices = move || Look::CLAY_IDS.into_iter().zip(CLAY).filter(move |&(id,_)| Look::clay_group(id) == Some(group));
        let names = choices().map(|(_,name)| name).collect::<Vec<_>>();
        let selected = choices().position(|(id,_)| Some(id)==look.clay).unwrap_or(usize::MAX);
        body = body.child(options(app,group,&names,selected,move |v,i| v.clay=Some(choices().nth(i).unwrap().0)));
    }
    if !minister {
        body = body.child(options(app,"Face",&FACES,look.face,|v,i| v.face=i));
    }
    body = body.child(options(app,"Speed",&SPEEDS,look.speed,|v,i| v.speed=i));
    for (name,on) in [("Follow cursor",look.follow),("Blink",look.blink)] {
        body = body.child(row().key(format!("neo-toggle-{name}")).label(name).w_full().h(48.0).px(14.0).center_y().justify_between().hover(rgb(p.hover)).cursor(rune::Cursor::Pointer)
            .child(label(app,name,true)).child(row().w(42.0).h(24.0).radius(12.0).fill(rgb(if on {p.blue} else {p.dim}))
                .child(el().absolute(if on {21.0} else {3.0},3.0).w(18.0).h(18.0).radius(9.0).fill(rune::Color::WHITE)))
            .on_press(move |a: &mut App| update(a, |v| if name=="Blink" {v.blink=!v.blink} else {v.follow=!v.follow})));
    }
    if state.reduced { body = body.child(label(app,"Reduced motion is on",false)); }
    let font = app.ty.sans(14.0,600.0);
    let paired = !minister && (app.paired_profile_device() || state.follows_host());
    let rename = &state.rename;
    let name = || if let Some(edit) = rename {
        row().key("neo-name-editor").grow(1.0).shrink().center_y().child(rune::text_input(edit,font).key("neo-name-input").label("Display name")
            .single_line().h(44.0).grow(1.0).shrink().color(rgb(p.fg)).caret(rgb(p.fg),crate::ui::cursor::selection(app))
            .on_edit(|a: &mut App| a.neo_lights.rename.as_mut().expect("editing name"))
            .on_input_key(|a: &mut App, e: &rune::KeyEvent, _: &mut rune::Tx| {
                if e.key != rune::Key::Escape { return false; }
                a.neo_lights.rename = None;
                true
            })
            .on_submit(|a: &mut App, _| save_name(a)))
            .child(row().key("neo-save-name").label("Save name").w(44.0).h(44.0).center().cursor(rune::Cursor::Pointer)
                .child(feather::view(app,Icon::Check,20.0,if edit.text.trim().is_empty() { p.dim } else { p.blue })).on_press(save_name))
    } else {
        row().key("neo-rename").label("Rename assistant").grow(1.0).shrink().h(44.0).center().gap(8.0).cursor(rune::Cursor::Pointer)
            .child(el().w(16.0))
            .child(text(state.name.clone()).font(font).color(rgb(p.fg)).truncate().shrink())
            .child(feather::view(app,Icon::Edit,16.0,p.muted)).on_press(|a: &mut App| {
                if a.neo_lights.rename.is_some() { return; }
                a.focus = crate::app::Focus::Content;
                a.tabs[a.active].draft.focused = false;
                dismiss(a);
                let mut edit = rune::TextEdit::new(&a.neo_lights.name);
                edit.focused = true;
                edit.anchor = 0;
                edit.focus = edit.text.len();
                a.neo_lights.rename = Some(edit);
            })
    };
    let title = state.customizing.filter(|&name| Some(name)==target(look));
    let compact = title.is_some() || short;
    col().key("neo-studio").w(width).h_full().fill(rgb(p.bg)).border(1.0,rgb(p.border))
        .child((if compact {row().px(52.0)} else {col()}).w_full().h(if short {62.0} else if compact {98.0} else if minister {146.0} else {186.0}).center().gap(8.0)
            .child({
                let size = if short {48.0} else if compact {66.0} else {118.0};
                if minister { crate::ui::neo::minister_portrait(app, size, picker_look(look), "minister-studio-preview") }
                else if look != state.look { portrait(app,size,picker_look(look),false) }
                else { navigation_avatar(app,size,app.activity.is_some(),"neo-preview") }
            }.key("neo-preview"))
            // Replace the pencil row immediately: its outgoing hit target must not sit over the editor.
            .children((!minister).then(|| (if compact { row().w(if rename.is_some() {width-170.0} else {96.0}).shrink() } else { row().w_full().px(16.0) }).key("neo-name-slot").instant_changes().transition(rune::Transition::none()).h(44.0).center().child(name())))
            .children((paired && app.neo_profile.saving()).then(|| text("Saving...").absolute(12.0,16.0).font(font).color(rgb(p.fg))))
            .child(row().key("neo-close").label(if !minister && rename.is_some() { "Cancel rename" } else { "Close studio" }).center().w(44.0).h(44.0).cursor(rune::Cursor::Pointer)
                .absolute(width - 58.0, 3.0)
                .child(feather::view(app,Icon::Close,18.0,p.fg)).on_press(move |a: &mut App| {
                    dismiss(a);
                    if minister { a.close_minister_studio(); return; }
                    if a.neo_lights.rename.take().is_none() { a.neo_lights.open=false; }
                })))
        .child(body)
        .children(draft.and_then(|d| d.save_error(app).map(|error| (error, d))).map(|(error, d)| row().w_full().center_y().px(14.0).py(6.0).gap(8.0)
            .child(text(error).font(app.ty.sized(12.0)).color(rgb(p.red)).wrap().grow(1.0).shrink())
            .children((!d.conflict(app) && (!d.appointing() || d.value().valid())).then(|| row().key("minister-retry").h(44.0).center().cursor(rune::Cursor::Pointer)
                .child(text("Retry").font(font).color(rgb(p.blue))).on_press(App::retry_minister)))))
        .children(draft.filter(|d| d.appointing() && d.save_error(app).is_none()).map(|d| {
            let pending = d.saving(app);
            let valid = d.value().valid() && !pending;
            row().w_full().h(52.0).px(16.0).justify_between().center_y()
                .child(row().key("minister-cancel").h(44.0).center().cursor(rune::Cursor::Pointer)
                    .child(text(if pending { "Close" } else { "Cancel" }).font(font).color(rgb(p.dim))).on_press(App::close_minister_studio))
                .child(row().key("minister-save").h(44.0).center().cursor(rune::Cursor::Pointer)
                    .child(text(if pending { "Appointing..." } else if d.role == crate::agent::CabinetRole::Governor { "Appoint Governor" }
                        else { "Appoint Minister" }).font(font).color(rgb(if valid { p.blue } else { p.dim })))
                    .on_press(move |a: &mut App| if valid { a.save_minister_studio(); }))
        }))
        .children(title.map(|name| sheet(app,look,name,short)))
}

#[test]
fn minister_shape_autosaves_after_close() {
    profile_shape_autosave(false);
}

#[test]
fn governor_shape_autosaves_after_close() {
    profile_shape_autosave(true);
}

#[cfg(test)]
fn profile_shape_autosave(governor: bool) {
    use neoism_protocol::agent::AgentClientMessage;
    for size in [(1120., 900.), (320., 844.)] {
        let mut app = App::new_surface(String::new());
        super::launch::minister_chat(&mut app, false);
        if governor {
            app.catalog.cabinet.governors = std::mem::take(&mut app.catalog.cabinet.items);
        }
        let neo = app.neo_lights.look;
        let original = app.catalog.cabinet.clone();
        let fonts = rune::text::TextSystem::new(crate::FONTS, (crate::ui::fonts::CHAT_SLOT, crate::ui::fonts::MONO));
        let mut rt = rune::Runtime::with_text(app, super::root, size, rune::Env::default(), fonts);
        let mut time = 0.;
        let mut press = |rt: &mut rune::Runtime<App>, key: &str| {
            for _ in 0..18 { rt.frame(0.016); }
            let (x, y) = rt.find(key).unwrap_or_else(|| panic!("missing {key} at {size:?}"));
            if size.0 < 640. {
                time += 0.5;
                rt.touch(1, rune::TouchPhase::Started, x, y, time);
                rt.touch(1, rune::TouchPhase::Ended, x, y, time + 0.05);
            } else {
                rt.pointer_move(x, y);
                rt.pointer_down(x, y);
                rt.pointer_up(x, y);
            }
            rt.frame(0.016);
        };
        let sent = |app: &App| app.agent_sent.borrow().iter().filter_map(|raw| match serde_json::from_str(raw).ok()? {
            AgentClientMessage::SetMinister { minister: Some(m), .. } if !governor => Some(m.avatar),
            AgentClientMessage::SetGovernor { governor: Some(m), .. } if governor => Some(m.avatar),
            _ => None,
        }).collect::<Vec<_>>();
        {
            press(&mut rt, "minister-profile");
            rt.update(|_, tx| tx.scroll_to_instant("neo-look", 0., 0.));
            let old = profile_look(&rt.state);
            assert_eq!((old.clay, old.speed, old.follow, old.blink), (Some(5), 1, true, true));
            press(&mut rt, "neo-option-Cloud");
            assert!(profile_look(&rt.state).clay_style());
            press(&mut rt, "neo-style-Smooth");
            assert!(rt.find("neo-style-Textured").unwrap().0 < rt.find("neo-style-Smooth").unwrap().0);
            press(&mut rt, "neo-custom-colour");
            rt.state.neo_lights.colour_edit.as_mut().unwrap_or_else(|| panic!("colour edit {size:?}")).replace_text("#017FFF");
            press(&mut rt, "neo-apply-colour");
            press(&mut rt, "neo-done");
            rt.update(|_, tx| tx.scroll_to_instant("neo-look", 0., 4000.));
            press(&mut rt, "neo-option-Fast");
            press(&mut rt, "neo-toggle-Follow cursor");
            press(&mut rt, "neo-toggle-Blink");
            let preview = profile_look(&rt.state);
            assert_eq!((preview.speed, preview.follow, preview.blink), (2, false, false));
            assert_eq!((preview.shape, preview.clay_style(), shape_colour(preview)), (6, false, 0x017fff));
            assert_eq!(rt.state.catalog.cabinet, original);
            assert_eq!(sent(&rt.state).len(), 1);
            press(&mut rt, "neo-close");
            assert!(rt.state.minister_draft.is_none());
            assert_eq!(rt.state.neo_lights.look, neo);
            for i in 0..2 {
                let mut catalog = original.clone();
                let entries = if governor { &mut catalog.governors } else { &mut catalog.items };
                entries[0].minister.avatar = sent(&rt.state)[i];
                let reply = neoism_protocol::agent::AgentServerMessage::Cabinet(catalog);
                let bytes = serde_json::to_vec(&reply).unwrap();
                rt.state.apply_agent(serde_json::from_slice(&bytes).unwrap());
            }
            assert_eq!(sent(&rt.state)[1], preview.to_minister_avatar().unwrap());
            press(&mut rt, "minister-profile");
            assert_eq!(profile_look(&rt.state), preview);
            assert_eq!(rt.state.neo_lights.look, neo);
        }
    }
}