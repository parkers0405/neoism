//! Local, single-use Cabinet appointment. Never open or save the profile editor here.
use super::{Kind, Picker};
use crate::{app::App, ui::{context::MinisterDraft, theme::rgb}};
use neoism_protocol::agent::Minister;
use rune::{El, TextEdit, el, text};

pub(super) struct Appointment {
    tab: u64,
    session: String,
    directory: String,
    link: Option<(u32, u64)>,
    avatar: u32,
    pub(super) description: TextEdit,
}

impl Appointment {
    fn current(&self, app: &App) -> bool {
        app.active_tab().id == self.tab && app.active_session().as_ref() == Some(&self.session)
            && app.cabinet_link() == self.link && app.can_promote(&self.session)
            && app.threads.iter().find(|t| t.session_id == self.session)
                .is_some_and(|t| t.directory.as_ref() == Some(&self.directory))
    }

    fn value(&self, picker: &Picker) -> Minister {
        Minister { name: picker.query.text.trim().into(), responsibility: self.description.text.trim().into(), avatar: self.avatar }
    }
}

impl App {
    pub(super) fn open_minister_picker(&mut self) {
        if self.composer.picker.as_ref().is_some_and(|p| p.kind == Kind::Minister) { return; }
        let Some(session) = self.active_session().filter(|id| self.can_promote(id)) else { return };
        let Some(thread) = self.threads.iter().find(|t| t.session_id == session) else { return };
        let Some(directory) = thread.directory.clone() else { return };
        let Minister { name, responsibility, avatar } = MinisterDraft::suggestion(crate::agent::CabinetRole::Minister, &directory, &thread.title);
        let mut picker = Picker::new(Kind::Minister, "Appoint Minister", Vec::new());
        picker.query.replace_text(&name);
        picker.query.anchor = 0;
        picker.appointment = Some(Box::new(Appointment {
            tab: self.active_tab().id, session, directory, link: self.cabinet_link(), avatar,
            description: TextEdit::new(&responsibility),
        }));
        self.focus_picker(picker);
    }

    pub(crate) fn dismiss_stale_appointment(&mut self) -> bool {
        if self.composer.picker.as_ref().and_then(|p| p.appointment.as_ref()).is_some_and(|a| !a.current(self)) {
            self.composer.picker = None;
            return true;
        }
        false
    }

    pub(super) fn appoint_from_picker(&mut self) {
        if self.dismiss_stale_appointment() { return; }
        let Some(picker) = &self.composer.picker else { return };
        let Some(draft) = &picker.appointment else { return };
        let value = draft.value(picker);
        if !value.valid() { return; }
        let session = draft.session.clone();
        self.close_prompt_picker();
        self.set_appointment(&session, crate::agent::CabinetRole::Minister, Some(value));
    }
}

pub(super) fn view(app: &App, picker: &Picker, anchor: [f32; 4], top: f32) -> El {
    let Some(draft) = picker.appointment.as_ref().filter(|a| a.current(app)) else { return el() };
    let s = app.ty.scale();
    let p = app.pal;
    let w = (anchor[2] - 30.0 * s).max(1.0);
    let value = draft.value(picker);
    let valid = value.valid();
    let mut content = el().w(anchor[2] - 2.0 * s).h(194.0 * s);
    for (name, label, edit, limit, y) in [
        (true, "Name", &picker.query, 48, 0.0),
        (false, "Description", &draft.description, 240, 70.0),
    ] {
        let trimmed = edit.text.trim();
        let error = if name && trimmed.is_empty() { Some("Required".to_owned()) }
            else if trimmed.chars().count() > limit { Some(format!("Maximum {limit} characters")) }
            else if trimmed.chars().any(char::is_control) { Some("Use a single line".to_owned()) }
            else { None };
        let border = if error.is_some() { p.red } else if edit.focused { p.blue } else { p.border };
        let input = rune::text_input(edit, app.ty.sans(15.0, 400.0)).single_line().label(label)
            .key(if name { "minister-name" } else { "minister-description" })
            .w((w - 20.0 * s).max(1.0)).color(rgb(p.fg)).caret(rgb(p.fg), crate::ui::cursor::selection(app))
            .on_edit(move |a: &mut App| {
                if let Some(picker) = &mut a.composer.picker && let Some(draft) = &mut picker.appointment {
                    if name { &mut picker.query } else { &mut draft.description }
                } else { &mut a.dismissed_picker_query }
            })
            .on_input_key(|a: &mut App, e: &rune::KeyEvent, tx: &mut rune::Tx| a.picker_key(e, tx))
            .on_submit(|a: &mut App, _: &mut rune::Tx| a.appoint_from_picker());
        content = content.child(text(label).font(app.ty.small()).color(rgb(p.dim)).absolute(14.0 * s, y * s))
            .child(el().w(w).h(38.0 * s).radius(8.0 * s).fill(rgb(p.surface)).border(s, rgb(border))
                .child(input.absolute(10.0 * s, 9.0 * s)).absolute(14.0 * s, (y + 20.0) * s));
        if let Some(message) = error {
            content = content.child(text(message).font(app.ty.small()).color(rgb(p.red)).absolute(100.0 * s, y * s));
        }
    }
    let button = el().key("minister-appoint").w(94.0 * s).h(38.0 * s).center().radius(9.0 * s)
        .fill(rgb(if valid { p.blue } else { p.muted }))
        .child(text("Appoint").font(app.ty.sans(14.0, 600.0)).color(rgb(p.bg)));
    let button = if valid { button.on_press(App::appoint_from_picker).cursor(rune::Cursor::Pointer) } else { button };
    content = content.child(button.absolute(w - 80.0 * s, 142.0 * s));
    super::panel::view(app, anchor, top, "minister", picker.title.clone(), "", content)
}