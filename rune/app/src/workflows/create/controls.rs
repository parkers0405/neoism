use super::*;
use time::{Date,OffsetDateTime};

#[derive(Clone,Copy,PartialEq,Debug)]
pub(super) enum Menu { Action, Destination, Chats }

#[derive(Clone)]
pub(super) struct Options {
    pub menu: Option<Menu>,
    pub session: Option<String>,
    pub original_session: Option<String>,
    pub existing: bool,
    pub locked: bool,
    pub search: TextEdit,
    pub month: Date,
    pub previous: Option<Box<Draft>>,
}

impl Default for Options {
    fn default() -> Self {
        let today = OffsetDateTime::now_utc().date();
        Self { menu:None, session:None, original_session:None, existing:false, locked:false,
            search:TextEdit::default(), month:today.next_day().unwrap_or(today), previous:None }
    }
}

pub(super) fn select(app: &App, label: &str, value: &str, menu: Menu) -> El {
    let (p,s) = (app.pal,app.ty.scale());
    col().grow(1.0).shrink().min_w(0.0).gap(5.0*s)
        .child(text(label).font(app.ty.sans(12.0,550.0)).color(rgb(p.dim)))
        .child(row().w_full().key(format!("select:{menu:?}")).label(label).role("button").h(38.0*s).px(10.0*s).gap(6.0*s)
            .center_y().radius(7.0*s).fill(rgb(p.surface)).hover(rgb(p.hover)).cursor(rune::Cursor::Pointer)
            .child(text(value).font(app.ty.chat_sized(14.0)).color(rgb(p.fg)).truncate().grow(1.0).shrink().min_w(0.0))
            .child(text("⌄").font(app.ty.chat_sized(15.0)).color(rgb(p.dim)))
            .on_press(move |a: &mut App| {
                let o = &mut edit(a).options;
                o.menu = (o.menu != Some(menu)).then_some(menu);
                o.search.focused = o.menu == Some(Menu::Chats);
            }))
}

fn option(app: &App, label: &str, active: bool) -> El {
    let (p,s) = (app.pal,app.ty.scale());
    row().label(label).h(29.0*s).px(8.0*s).center_y().radius(5.0*s).cursor(rune::Cursor::Pointer)
        .fill(if active {rgb(p.blue).alpha(0.14)} else {Color::TRANSPARENT}).hover(rgb(p.hover))
        .child(text(label).font(app.ty.chat_sized(13.0)).color(rgb(if active {p.blue} else {p.fg})).truncate().grow(1.0).shrink())
}

fn popover(app: &App) -> El {
    let s = app.ty.scale();
    col().w_full().padding(5.0*s).gap(2.0*s).radius(8.0*s).border(1.0,rgb(app.pal.border)).fill(rgb(app.pal.bg))
}

pub(super) fn action(app: &App, d: &Draft) -> El {
    col().child(select(app,"Action",d.action,Menu::Action).grow(0.0).w_full())
}

const DESTINATIONS: [&str; 2] = ["New conversation", "Existing conversation"];

pub(super) fn conversation(app: &App, d: &Draft) -> El {
    let o = &d.options;
    let body = col().w_full().gap(6.0*app.ty.scale()).child(select(app,"Conversation",DESTINATIONS[o.existing as usize],Menu::Destination).grow(0.0).w_full());
    if !o.existing { return body; }
    let title = app.threads.iter().find(|t| Some(&t.session_id)==o.session.as_ref()).map(|t|t.title.as_str())
        .or(o.session.as_deref()).unwrap_or("Choose a conversation");
    body.child(select(app,"Chat",title,Menu::Chats).w_full().grow(0.0))
}

pub(crate) fn automation_menu(app: &App) -> Option<El> {
    let d = app.workflows.as_ref()?.draft.as_ref()?;
    let o = &d.options;
    let kind = o.menu?;
    let s = app.ty.scale();
    let (width, align) = match kind {
        Menu::Action => (142.0, rune::Align::End),
        Menu::Destination => (220.0, rune::Align::Start),
        Menu::Chats => (400.0, rune::Align::Start),
    };
    let menu = if kind == Menu::Action {
        let mut choices = popover(app);
        for action in ["Prompt","Shell","Code"] {
            choices = choices.child(option(app,action,d.action==action).w_full().key(format!("action:{action}"))
                .on_press(move |a: &mut App| {
                    let d = edit(a);
                    d.action = action;
                    d.options.menu = None;
                    if action != "Prompt" && d.frequency == "event" { d.frequency = "daily"; }
                }));
        }
        choices
    } else if kind == Menu::Destination {
        let mut menu = popover(app);
        for (label,existing) in DESTINATIONS.into_iter().zip([false,true]) {
            menu = menu.child(option(app,label,existing==o.existing).key(label).w_full().on_press(move |a: &mut App| {
                let o = &mut edit(a).options;
                o.existing = existing;
                o.menu = existing.then_some(Menu::Chats);
                o.search = TextEdit::default();
                o.search.focused = existing;
            }));
        }
        menu
    } else { chats(app, o) };
    Some(menu.key("automation-menu").w((width*s).min(app.window[0]-16.0))
        .shadow(5.0*s, 16.0*s, Color::BLACK.alpha(0.35))
        .anchored_fit(format!("select:{kind:?}"), rune::Side::Bottom, align, 4.0*s)
        .modal(true, |a: &mut App| { if let Some(panel) = &mut a.workflows { panel.dismiss_options(); } })
        .on_key(App::workflows_key))
}

fn chats(app: &App, o: &Options) -> El {
    let s = app.ty.scale();
    let query = rune::text_input(&o.search,app.ty.chat_sized(13.0)).key("chat-search").w_full().color(rgb(app.pal.fg))
        .placeholder("Search recent chats",rgb(app.pal.muted)).caret(rgb(app.pal.fg),crate::ui::cursor::selection(app))
        .on_edit(|a: &mut App| match a.workflows.as_mut().and_then(|p|p.draft.as_mut()) {
            Some(d) => &mut d.options.search, None => &mut a.dismissed_picker_query,
        }).on_input_key(|a: &mut App,e,tx| a.workflows_key(e,tx));
    let needle = o.search.text.trim().to_lowercase();
    let mut chats: Vec<_> = app.threads.iter().filter(|t| {
        t.directory.as_deref().map_or(!app.conversations_dashboard(), |dir| std::path::Path::new(dir)==std::path::Path::new(&app.cwd))
            && t.title.to_lowercase().contains(&needle)
    }).collect();
    chats.sort_by_key(|t| std::cmp::Reverse(t.updated_at));
    let mut list = col().key("recent-chats").w_full().h((chats.len().clamp(1,5) as f32)*29.0*s).scroll(ScrollSpec{stick_bottom:false});
    if chats.is_empty() { list = list.child(text("No matching chats in this workspace").font(app.ty.chat_sized(12.0)).color(rgb(app.pal.dim))); }
    for t in chats {
        let id = t.session_id.clone();
        list = list.child(option(app,if t.title.is_empty() {"Untitled"} else {&t.title},Some(&id)==o.session.as_ref())
            .key(format!("chat-choice:{id}")).w_full().gap(6.0*s)
            .child(text(crate::agent::sidebar::ago(t.updated_at)).font(app.ty.chat_sized(11.0)).color(rgb(app.pal.dim)))
            .on_press(move |a: &mut App| { let o = &mut edit(a).options; o.session=Some(id.clone()); o.menu=None; o.search.focused=false; }));
    }
    popover(app).child(col().w_full().padding(7.0*s).radius(5.0*s).fill(rgb(app.pal.surface)).child(query)).child(list)
}

pub(super) fn calendar(app: &App, d: &Draft) -> El {
    let (s,p) = (app.ty.scale(),app.pal);
    let first = d.options.month.replace_day(1).unwrap();
    let offset = first.weekday().number_days_from_monday() as i32;
    let days = first.month().length(first.year()) as i32;
    let mut grid = popover(app).child(row().w_full().center_y()
        .child(option(app,"‹",false).label("Previous month").on_press(move |a: &mut App| if let Some(date)=first.previous_day() { edit(a).options.month=date; }))
        .child(el().grow(1.0).center().child(text(format!("{} {}",first.month(),first.year())).font(app.ty.sans(14.0,600.0)).color(rgb(p.fg))))
        .child(option(app,"›",false).label("Next month").on_press(move |a: &mut App| if let Some(date)=first.checked_add(time::Duration::days(days.into())) { edit(a).options.month=date; })));
    let mut labels = row().w_full();
    for label in DAYS { labels=labels.child(el().grow(1.0).w(0.0).h(21.0*s).center().child(text(label).font(app.ty.chat_sized(11.0)).color(rgb(p.muted)))); }
    grid=grid.child(labels);
    for week in 0..(offset+days+6)/7 {
        let mut line = row().w_full();
        for col in 0..7 {
            let day = week*7+col-offset+1;
            let mut cell = el().w(0.0).grow(1.0).h(27.0*s).center().radius(6.0*s);
            if (1..=days).contains(&day) {
                let date = first.replace_day(day as u8).unwrap().to_string();
                let selected = d.date.text == date;
                cell=cell.key(format!("calendar:{date}")).label(date.clone()).cursor(rune::Cursor::Pointer)
                    .fill(if selected {rgb(p.blue)} else {Color::TRANSPARENT}).hover(rgb(p.hover))
                    .child(text(day.to_string()).font(app.ty.chat_sized(12.0)).color(rgb(if selected {p.bg} else {p.fg})))
                    .on_press(move |a: &mut App| { let d=edit(a); d.date=TextEdit::new(&date); d.options.menu=None; });
            }
            line=line.child(cell);
        }
        grid=grid.child(line);
    }
    grid
}
