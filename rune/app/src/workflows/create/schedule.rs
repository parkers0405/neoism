use super::*;
use crate::ui::feather::{self, Icon};

impl Draft {
    pub(super) fn open_schedule(&mut self) {
        if self.options.previous.is_some() { return; }
        self.options.menu = None;
        self.options.previous = Some(Box::new(self.clone()));
    }

    fn summary(&self) -> String {
        let n = self.interval.text.trim();
        let repeat = |unit: &str| if n == "1" { format!("Every {unit}") } else { format!("Every {n} {unit}s") };
        let when = match self.frequency {
            "once" => {
                if let Some(at) = &self.timestamp { return at.text.clone(); }
                let date = &self.date.text;
                let month = date.get(5..7).and_then(|m| m.parse::<u8>().ok()).and_then(|m| time::Month::try_from(m).ok());
                if let (Some(month),Some(day),Some(year)) = (month,date.get(8..),date.get(..4)) { format!("{month} {day}, {year}") } else { date.clone() }
            }
            "weekly" => {
                let days = DAYS.into_iter().zip(self.weekdays).filter_map(|(day,on)| on.then_some(day)).collect::<Vec<_>>();
                format!("{} · {}",repeat("week"),days.join(", "))
            }
            "monthly" => format!("{} · day {}",repeat("month"),self.day.text),
            "hourly" => return format!("{} at :{:0>2} · {}",repeat("hour"),self.minute.text,self.timezone.text),
            "cron" => return format!("Cron · {} · {}",self.cron.text,self.timezone.text),
            "event" => return "When an event arrives".into(),
            _ => repeat("day"),
        };
        format!("{when} at {} · {}",self.time.text,self.timezone.text)
    }
}

pub(super) fn summary(app: &App, draft: &Draft) -> El {
    let (s,p) = (app.ty.scale(),app.pal);
    row().key("automation-schedule").label("Schedule").role("button").w_full().min_w(0.0).center_y().gap(8.0*s)
        .min_h(38.0*s).px(10.0*s).py(8.0*s).radius(7.0*s).fill(rgb(p.surface)).hover(rgb(p.hover)).cursor(rune::Cursor::Pointer)
        .child(feather::view(app,Icon::Clock,17.0,p.blue))
        .child(text(draft.summary()).font(app.ty.chat_sized(14.0)).color(rgb(p.fg)).grow(1.0).shrink().min_w(0.0).wrap().wrap_anywhere())
        .child(text("›").font(app.ty.chat_sized(18.0)).color(rgb(p.dim)))
        .on_press(|a: &mut App| edit(a).open_schedule())
}

fn cancel(app: &mut App) {
    if let Some(panel) = &mut app.workflows { panel.dismiss_options(); }
}

pub(crate) fn schedule_modal(app: &App) -> Option<El> {
    let d = app.workflows.as_ref()?.draft.as_ref()?;
    d.options.previous.as_ref()?;
    let (p,s) = (app.pal, app.ty.scale());
    let [width, height] = crate::ui::modal::available(app, 12.0);
    let w = width.min(520.0*s);
    let narrow = w < 430.0*s;
    let h = height.min(if narrow {610.0*s} else {450.0*s});
    let label = |value: &str| text(value).font(app.ty.chat_sized(12.0)).color(rgb(p.dim));
    let input = |name: &'static str, value: &TextEdit, get: fn(&mut Draft)->&mut TextEdit| {
        col().grow(1.0).shrink().min_w(0.0).gap(5.0*s).child(label(name))
            .child(col().w_full().padding(8.0*s).radius(6.0*s).fill(rgb(p.surface))
                .child(rune::text_input(value,app.ty.chat_sized(14.0)).w_full().key(format!("schedule-input:{name}"))
                    .label(name).color(rgb(p.fg)).caret(rgb(p.fg),crate::ui::cursor::selection(app))
                    .on_edit(move |a: &mut App| get(edit(a))).on_input_key(App::workflows_key)))
    };
    let pick = |name: &'static str, title: &str, selected: bool| {
        row().key(format!("automation-option:{name}")).label(title).h(29.0*s).px(8.0*s).center_y().radius(6.0*s)
            .hover(rgb(p.hover)).cursor(rune::Cursor::Pointer)
            .fill(if selected {rgb(p.blue).alpha(0.16)} else {Color::TRANSPARENT})
            .child(text(title).font(app.ty.sans(13.0,500.0)).color(rgb(if selected {p.blue} else {p.dim})))
    };
    let mut repeat = col().gap(2.0*s);
    let titles = ["Once","Hourly","Daily","Weekly","Monthly","Cron","Event"];
    for chunk in FREQUENCIES.chunks(if narrow {3} else {1}) {
        let mut line = row().w_full();
        for &freq in chunk {
            if freq=="event" && d.action!="Prompt" { continue; }
            let title = titles[FREQUENCIES.iter().position(|&v| v==freq).unwrap()];
            line = line.child(pick(freq,title,d.frequency==freq).grow(1.0).on_press(move |a: &mut App| edit(a).frequency=freq));
        }
        repeat = repeat.child(line);
    }
    let mut detail = col().gap(10.0*s).min_w(0.0);
    let mut time = true;
    match d.frequency {
        "once" => if let Some(at) = &d.timestamp {
            time = false;
            detail = detail.child(input("Timestamp",at,|d| d.timestamp.as_mut().unwrap()).grow(0.0).w_full());
        } else { detail = detail.child(controls::calendar(app,d)); },
        "event" => {
            time = false;
            detail = detail.child(label("Configure the MCP event binding separately after saving this prompt.").wrap().w_full());
        }
        "cron" => {
            time = false;
            detail = detail.child(input("Cron expression",&d.cron,|d| &mut d.cron).grow(0.0).w_full());
        }
        _ => {
            let unit = match d.frequency { "weekly"=>"Weeks", "hourly"=>"Hours", "monthly"=>"Months", _=>"Days" };
            let mut interval = row().w_full().gap(8.0*s).child(input(unit,&d.interval,|d| &mut d.interval));
            if d.frequency=="hourly" { interval=interval.child(input("At minute",&d.minute,|d| &mut d.minute)); time=false; }
            if d.frequency=="monthly" { interval=interval.child(input("Day of month",&d.day,|d| &mut d.day)); }
            detail=detail.child(label("Repeat every")).child(interval);
            if d.frequency=="weekly" {
                for chunk in DAYS.chunks(if narrow {4} else {7}) {
                    let mut line=row().w_full();
                    for &day in chunk {
                        let i=DAYS.iter().position(|&v|v==day).unwrap();
                        line=line.child(pick(day,day,d.weekdays[i]).grow(1.0).on_press(move |a: &mut App| {
                            let d=edit(a); d.weekdays[i]=!d.weekdays[i];
                        }));
                    }
                    detail=detail.child(line);
                }
            }
        }
    }
    if d.frequency!="event" {
        let mut timing=row().w_full().gap(10.0*s);
        if time { timing=timing.child(input("Time (24h)",&d.time,|d| &mut d.time)); }
        detail=detail.child(timing.child(input("Time zone",&d.timezone,|d| &mut d.timezone)));
        if time {
            let mut times=row().w_full();
            for t in ["09:00","12:00","15:00","18:00"] {
                times=times.child(pick(t,t,d.time.text==t).grow(1.0).on_press(move |a: &mut App| edit(a).time=TextEdit::new(t)));
            }
            detail=detail.child(times);
        }
    }
    let content = if narrow { col().child(repeat.w_full()).child(detail.w_full()) }
        else { row().child(repeat.w(107.0*s)).child(detail.grow(1.0).shrink()) };
    let card = col().key("schedule-dialog").w(w).h(h).padding(15.0*s).gap(10.0*s).radius(14.0*s)
        .fill(rgb(p.bg)).border(1.0,rgb(p.border)).on_press(|_: &mut App| {})
        .child(text("Schedule").font(app.ty.sans(17.0,600.0)).color(rgb(p.fg)))
        .child(col().key("schedule-scroll").w_full().grow(1.0).shrink().min_h(0.0).scroll(ScrollSpec{stick_bottom:false})
            .child(content.w_full().gap(12.0*s)))
        .child(row().w_full().center_y().gap(7.0*s)
            .child(label(&d.summary()).grow(1.0).shrink().truncate())
            .child(button(app,"Cancel",true,cancel).key("schedule-cancel"))
            .child(button(app,"Apply",true,|a| edit(a).options.previous=None).key("schedule-apply")))
        .modal(true,cancel).on_key(App::workflows_key);
    Some(crate::ui::modal::layer("schedule-backdrop")
        .fill(Color::BLACK.alpha(0.6)).on_press(cancel).child(card))
}