use crate::app::App;
use crate::ui::{feather::{self, Icon}, neo::*, theme::rgb};
use rune::{El, col, el, row, text};

fn update(app: &mut App, change: impl FnOnce(&mut Look)) {
    if app.paired_chat_device() || app.neo_lights.follows_host() {
        let mut look = app.neo_lights.look;
        change(&mut look);
        return app.save_device_neo_look(Some(look));
    }
    change(&mut app.neo_lights.look);
    if let Err(err) = app.neo_lights.save() { eprintln!("Cannot save Neo avatar: {err}"); }
}

fn save_name(app: &mut App) {
    if app.paired_chat_device() || app.neo_lights.follows_host() { return; }
    let state = &mut app.neo_lights;
    let Some(edit) = &state.rename else { return; };
    let name = edit.text.trim();
    if name.is_empty() || name.chars().any(char::is_control) { return; }
    let old = std::mem::replace(&mut state.name, name.to_owned());
    if let Err(err) = state.save() {
        state.name = old;
        eprintln!("Cannot save display name: {err}");
    } else {
        state.rename = None;
    }
}

fn label(app: &App, name: &str, active: bool) -> El {
    text(name.to_owned()).font(app.ty.sans(10.0, if active { 600.0 } else { 450.0 }))
        .color(rgb(if active { app.pal.fg } else { app.pal.muted })).truncate()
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

fn options(app: &App, group: &str, names: &[&str], selected: usize, set: fn(&mut Look, usize)) -> El {
    let columns = if names.len() % 4 == 0 { 4 } else { 3 };
    let mut grid = col().w_full().gap(1.0).py(1.0).fill(rgb(app.pal.border));
    for (r, chunk) in names.chunks(columns).enumerate() {
        let mut line = row().w_full().gap(1.0);
        for (j, &name) in chunk.iter().enumerate() {
            let i = r * columns + j;
            let mut look = app.neo_lights.look;
            set(&mut look, i);
            line = line.child(cell(app, name, selected == i, (columns == 4).then(|| portrait(app, 42.0, look, false)))
                .on_press(move |a: &mut App| update(a, |v| set(v, i))));
        }
        grid = grid.child(line);
    }
    col().w_full().child(row().w_full().h(36.0).px(14.0).center_y().justify_between()
        .child(label(app, group, false)).child(label(app, names[selected], true))).child(grid)
}

pub(super) fn panel(app: &App, width: f32) -> El {
    let p = app.pal;
    let state = &app.neo_lights;
    let look = state.look;
    let short = app.window[1] < 660.0;
    let mut body = col().key("neo-look").w_full().grow(1.0).min_h(0.0).shrink()
        .scroll(rune::ScrollSpec { stick_bottom: false }).pb(24.0)
        .child(options(app,"Shape",&SHAPES,look.shape,|v,i| v.shape=i))
            .child(options(app,"Colour",&COLORS.map(|c| c.0),look.color,|v,i| v.color=i))
            .child(options(app,"Face",&FACES,look.face,|v,i| v.face=i))
            .child(options(app,"Speed",&SPEEDS,look.speed,|v,i| v.speed=i));
    for (name,on) in [("Follow cursor",look.follow),("Blink",look.blink)] {
        body = body.child(row().label(name).w_full().h(48.0).px(14.0).center_y().justify_between().hover(rgb(p.hover)).cursor(rune::Cursor::Pointer)
            .child(label(app,name,true)).child(row().w(42.0).h(24.0).radius(12.0).fill(rgb(if on {p.blue} else {p.dim}))
                .child(el().absolute(if on {21.0} else {3.0},3.0).w(18.0).h(18.0).radius(9.0).fill(rune::Color::WHITE)))
            .on_press(move |a: &mut App| update(a, |v| if name=="Blink" {v.blink=!v.blink} else {v.follow=!v.follow})));
    }
    if state.reduced { body = body.child(label(app,"Reduced motion is on",false)); }
    let font = app.ty.sans(14.0,600.0);
    let paired = app.paired_chat_device() || state.follows_host();
    let name = if paired {
        row().w_full().h(44.0).center().gap(12.0)
            .child(text(state.name.clone()).font(font).color(rgb(p.fg)).truncate().shrink())
            .children(app.device_neo_look().is_some().then(|| row().key("neo-use-host").h(44.0).center()
                .cursor(rune::Cursor::Pointer).child(text("Use host look").font(font).color(rgb(p.blue)))
                .on_press(|a: &mut App| a.save_device_neo_look(None))))
    } else if let Some(edit) = &state.rename {
        row().grow(1.0).shrink().center_y().child(rune::text_input(edit,font).key("neo-name-input").label("Display name")
            .single_line().grow(1.0).shrink().color(rgb(p.fg)).caret(rgb(p.fg),crate::ui::cursor::selection(app))
            .on_edit(|a: &mut App| a.neo_lights.rename.as_mut().expect("editing name"))
            .on_submit(|a: &mut App, _| save_name(a)))
            .child(row().key("neo-save-name").label("Save name").w(44.0).h(44.0).center().cursor(rune::Cursor::Pointer)
                .child(feather::view(app,Icon::Check,20.0,if edit.text.trim().is_empty() { p.dim } else { p.blue })).on_press(save_name))
    } else {
        row().key("neo-rename").label("Rename assistant").grow(1.0).shrink().h(44.0).center().gap(8.0).cursor(rune::Cursor::Pointer)
            .child(el().w(16.0))
            .child(text(state.name.clone()).font(font).color(rgb(p.fg)).truncate().shrink())
            .child(feather::view(app,Icon::Edit,16.0,p.muted)).on_press(|a: &mut App| {
                a.tabs[a.active].draft.focused = false;
                let mut edit = rune::TextEdit::new(&a.neo_lights.name);
                edit.focused = true;
                edit.anchor = 0;
                edit.focus = edit.text.len();
                a.neo_lights.rename = Some(edit);
            })
    };
    col().key("neo-studio").w(width).h_full().fill(rgb(p.bg)).border(1.0,rgb(p.border))
        .child(row().w_full().h(50.0).px(12.0).center_y()
            .children(paired.then(|| text("Appearance on this device").font(font).color(rgb(p.fg)).truncate().shrink()))
            .child(el().grow(1.0))
            .child(row().key("neo-close").label(if state.rename.is_some() { "Cancel rename" } else { "Close studio" }).center().w(44.0).h(44.0).cursor(rune::Cursor::Pointer)
                .child(feather::view(app,Icon::Close,18.0,p.fg)).on_press(|a: &mut App| {
                    if a.neo_lights.rename.take().is_none() { a.neo_lights.open=false; }
                })))
        .child(col().w_full().h(if short {114.0} else {174.0}).center().gap(8.0)
            .child(avatar(app,if short {62.0} else {118.0},app.activity.is_some()).key("neo-preview").on_layout(|a: &mut App, rect| {a.rects.insert("neo-preview".into(),rect);}))
            .child(row().w_full().h(44.0).px(16.0).center().child(name)))
        .child(body)
}