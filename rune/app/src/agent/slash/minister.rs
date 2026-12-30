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

#[cfg(test)]
mod tests {
    use super::*;
    use neoism_protocol::agent::{AgentClientMessage, CabinetEntry, NeoLook};
    use rune::{Cx, Env, Key, KeyEvent, Runtime, TouchPhase, Tx};

    fn fixture() -> App {
        let mut app = App::new_surface("/example".into());
        app.load_fixture("build", "Ship   the release", "[]");
        app.catalog.cabinet.enabled = true;
        app.agent_sent.borrow_mut().clear();
        app
    }

    fn preview(app: &App) -> Minister {
        let picker = app.composer.picker.as_ref().unwrap();
        picker.appointment.as_ref().unwrap().value(picker)
    }

    fn key(key: Key) -> KeyEvent { KeyEvent { key, mods: Default::default() } }

    #[test]
    fn slash_discovery_keyboard_cancel_and_typed_submit() {
        let mut app = fixture();
        let mut tx = Tx::default();
        app.tabs[app.active].draft.replace_text("/minist");
        app.composer_changed();
        let row = app.composer.picker.as_ref().unwrap().selected_row().unwrap();
        assert_eq!(row.value, "/minister");
        assert!(row.description.contains("Appoint"));
        assert!(app.agent_composer_key(&key(Key::Enter), &mut tx));
        assert!(app.active_tab().draft.text.is_empty());
        assert_eq!(preview(&app).responsibility, "Ship the release");
        let initial = preview(&app);
        assert_eq!(initial.name, "Minister of General Affairs");
        app.open_minister_picker();
        assert_eq!(preview(&app), initial);
        assert!(app.picker_key(&key(Key::Escape), &mut tx));
        assert!(app.composer.picker.is_none());
        app.tabs[app.active].draft.replace_text("/minister ");
        assert!(app.submit_command(&mut tx));
        assert!(preview(&app).valid());
        assert!(app.agent_sent.borrow().is_empty());
    }

    #[test]
    fn native_form_above_input_edits_both_fields_and_appoints_once() {
        for width in [320.0, 540.0, 730.0] {
            let mut app = fixture();
            let threads = app.threads.clone();
            app.window = [width + 24.0, 660.0];
            app.rects.insert(format!("composer-card:{}", app.active_tab().id), [12.0, 540.0, width, 96.0]);
            app.tabs[app.active].draft.replace_text("keep this");
            app.tabs[app.active].pastes.insert("paste".into(), "saved".into());
            let tab = app.active_tab().id;
            app.attach.pending.insert(tab, vec![crate::agent::attach::Attached {
                token: "attachment".into(), name: "notes.txt".into(), mime: "text/plain".into(), bytes: b"notes"[..].into(),
            }]);
            app.open_mobile_commands();
            let i = app.composer.picker.as_ref().unwrap().rows().iter().position(|r| r.value == "/minister").unwrap();
            app.accept_picker_row(Some(i), &mut Tx::default());
            let initial = preview(&app);
            assert_ne!(initial.name, initial.responsibility);
            let mut rt = Runtime::new(app, |a: &App, _: &mut Cx<App>| {
                el().w_full().h_full().child(super::super::picker_card(a, [0.0; 4]))
            }, (width + 24.0, 660.0), Env::new(true, 1.0));
            let settle = |rt: &mut Runtime<App>| for _ in 0..30 { rt.frame(1.0 / 60.0); };
            settle(&mut rt);
            let [x,y,w,h] = rt.elements().iter().find(|e| e.key.as_deref() == Some("minister-picker")).unwrap().rect;
            assert!((x - 12.0).abs() < 1.0 && (width - w).abs() < 1.0 && (540.0 - y - h).abs() < 12.0 && y + h < 540.0);
            assert_eq!(initial, preview(&rt.state));
            assert!(NeoLook::minister_avatar_choices().any(|id| id == initial.avatar));
            for key in ["minister-avatar", "minister-reroll", "minister-slash-preview", "minister-Fast", "minister-Blink"] {
                assert!(rt.find(key).is_none());
            }
            let tap = |rt: &mut Runtime<App>, field: &str, time: f64| {
                let (x, y) = rt.find(field).unwrap();
                rt.touch(1, TouchPhase::Started, x, y, time);
                rt.touch(1, TouchPhase::Ended, x, y, time + 0.1);
                settle(rt);
            };
            let press = |rt: &mut Runtime<App>, k| { rt.key(key(k)); settle(rt); };
            press(&mut rt, Key::Text(" Avery ".into()));
            assert_eq!(preview(&rt.state).name, "Avery");
            press(&mut rt, Key::Tab);
            press(&mut rt, Key::Text(" Review ".into()));
            assert_eq!(preview(&rt.state).responsibility, "Review");
            tap(&mut rt, "minister-name", 1.0);
            press(&mut rt, Key::End);
            press(&mut rt, Key::Text("Lee ".into()));
            tap(&mut rt, "minister-description", 2.0);
            press(&mut rt, Key::End);
            press(&mut rt, Key::Text("changes ".into()));
            let value = Minister { name: "Avery Lee".into(), responsibility: "Review changes".into(), avatar: initial.avatar };
            assert_eq!(preview(&rt.state), value);
            if width < 400.0 {
                tap(&mut rt, "minister-appoint", 3.0);
            } else if width < 600.0 {
                let (x, y) = rt.find("minister-appoint").unwrap();
                rt.pointer_down(x, y);
                rt.pointer_up(x, y);
                settle(&mut rt);
            } else { press(&mut rt, Key::Enter); }
            assert!(rt.state.composer.picker.is_none());
            rt.state.appoint_from_picker();
            let expected = AgentClientMessage::SetMinister { session_id: "build".into(), directory: "/example".into(), minister: Some(value) };
            assert_eq!(rt.state.agent_sent.borrow().as_slice(), &[serde_json::to_string(&expected).unwrap()]);
            assert!(rt.state.minister_draft.is_none());
            rt.update(|a, _| a.open_minister_picker());
            settle(&mut rt);
            press(&mut rt, Key::Tab);
            press(&mut rt, Key::Escape);
            assert!(rt.state.composer.picker.is_none());
            assert_eq!(rt.state.agent_sent.borrow().len(), 1);
            assert_eq!(rt.state.active_tab().draft.text, "keep this");
            assert_eq!(rt.state.active_tab().pastes["paste"], "saved");
            assert_eq!(rt.state.attach.pending[&tab][0].name, "notes.txt");
            assert_eq!(threads, rt.state.threads);
        }
    }

    #[test]
    fn validation_blocks_invalid_submissions_and_counts_trimmed_characters() {
        let mut app = fixture();
        app.open_minister_picker();
        for (name, description) in [("   ".into(), String::new()), ("x".repeat(49), String::new()),
            ("N".into(), "x".repeat(241)), ("N".into(), "bad\nline".into())] {
            let picker = app.composer.picker.as_mut().unwrap();
            picker.query.replace_text(&name);
            picker.appointment.as_mut().unwrap().description.replace_text(&description);
            app.appoint_from_picker();
            assert!(app.agent_sent.borrow().is_empty());
        }
        let picker = app.composer.picker.as_mut().unwrap();
        picker.query.replace_text(&format!(" {} ", "é".repeat(48)));
        picker.appointment.as_mut().unwrap().description.replace_text(&format!(" {} ", "é".repeat(240)));
        app.appoint_from_picker();
        assert_eq!(app.agent_sent.borrow().len(), 1);
    }

    #[test]
    fn unavailable_paired_appointed_and_stale_targets_never_write() {
        let changes: [fn(&mut App); 6] = [
            |a| a.catalog.cabinet.governors.push(CabinetEntry { session_id: "build".into(), directory: "/example".into(), minister: preview(a) }),
            |a| a.catalog.cabinet.enabled = false,
            |a| a.server.link.current = Some(crate::servers::Selection::default()),
            |a| a.catalog.cabinet.items.push(CabinetEntry { session_id: "build".into(), directory: "/example".into(), minister: preview(a) }),
            |a| a.threads[0].directory = Some("/different".into()),
            |a| a.tabs[a.active].id += 1,
        ];
        for (index, change) in changes.into_iter().enumerate() {
            let mut app = fixture();
            app.open_minister_picker();
            change(&mut app);
            app.appoint_from_picker();
            assert!(app.composer.picker.is_none());
            if index < 3 {
                app.open_minister_picker();
                assert!(app.composer.picker.is_none());
            }
            assert!(app.agent_sent.borrow().is_empty());
        }
    }
}