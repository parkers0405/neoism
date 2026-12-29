//! A private draft for the captured conversation. Rendering never rolls an avatar or writes metadata.
use super::{App, Command, Prompt, Target, TextEdit};
use neoism_protocol::agent::{Minister, NeoLook};

pub(crate) struct Draft {
    // A sidebar menu can target a different chat without selecting it.
    owner_tab: u64,
    session: String,
    directory: String,
    original: Option<Minister>,
    pub(crate) name: TextEdit,
    pub(crate) responsibility: TextEdit,
    pub(crate) avatar: u32,
}

impl Draft {
    pub(crate) fn suggestion(title: &str) -> Minister {
        const NAMES: &[&str] = &["Clover", "Milo", "Piper", "Basil", "Sunny", "Juno", "Maple", "Kit",
            "Robin", "Juniper", "Nico", "Olive", "Sage", "Wren", "Poppy", "Finn"];
        let seed = uuid::Uuid::new_v4().as_u128();
        let names: Vec<_> = NAMES.iter().copied().filter(|name| !name.eq_ignore_ascii_case(title.trim())).collect();
        let avatars: Vec<_> = NeoLook::minister_avatar_choices().collect();
        Minister {
            name: names[seed as usize % names.len()].into(),
            avatar: avatars[(seed >> 64) as usize % avatars.len()],
            responsibility: title.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(240).collect(),
        }
    }

    fn new(owner_tab: u64, session: String, directory: String, title: &str, original: Option<Minister>) -> Self {
        let Minister { name, responsibility, avatar } = original.clone().unwrap_or_else(|| Self::suggestion(title));
        let role = if responsibility.trim().is_empty() {
            title.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(240).collect()
        } else { responsibility };
        let mut name = TextEdit::new(&name);
        name.anchor = 0;
        Self { owner_tab, session, directory, name, responsibility: TextEdit::new(&role), avatar, original }
    }

    pub(crate) fn appointing(&self) -> bool { self.original.is_none() }

    pub(crate) fn value(&self) -> Minister {
        Minister { name: self.name.text.trim().into(), responsibility: self.responsibility.text.trim().into(), avatar: self.avatar }
    }
}

impl App {
    pub(crate) fn minister_studio(&self) -> Option<&Draft> {
        let draft = self.minister_draft.as_ref()?;
        let id = draft.session.as_str();
        (self.cabinet_enabled() && self.can_manage_cabinet()
            && self.active_tab().id == draft.owner_tab
            && self.threads.iter().any(|t| t.session_id == id && t.directory.as_ref() == Some(&draft.directory))
            && self.minister(id) == draft.original.as_ref()
            && (!draft.appointing() || self.can_promote(id))).then_some(draft)
    }

    pub(super) fn open_minister_studio(&mut self, session: &str, appoint: bool) {
        if !self.can_manage_cabinet() || !self.cabinet_enabled() { return; }
        let current = self.minister(session).cloned();
        if appoint != current.is_none() || (appoint && !self.can_promote(session)) { return; }
        let Some(thread) = self.threads.iter().find(|t| t.session_id == session) else { return };
        let Some(directory) = thread.directory.clone() else { return };
        let draft = Draft::new(self.active_tab().id, session.into(), directory, &thread.title, current);
        if crate::shells::chat_first::drawer_covers_chat(self)
            && (cfg!(target_os = "ios") || matches!(self.active_tab().kind, crate::tabs::TabKind::Agent { .. })) {
            crate::shells::chat_first::close_history(self);
        }
        self.tabs[self.active].draft.focused = false;
        self.minister_draft = Some(draft);
    }

    pub(crate) fn save_minister_studio(&mut self) {
        let Some(draft) = self.minister_studio() else { return };
        let value = draft.value();
        if !value.valid() { return; }
        let draft = self.minister_draft.take().unwrap();
        if draft.original.as_ref() != Some(&value) { self.set_minister(&draft.session, Some(value)); }
    }
}

pub(super) fn removal(app: &App, target: Target) -> Option<Prompt> {
    let Target::Chat { session, title, .. } = &target else { return None };
    if !app.can_manage_cabinet() { return None; }
    let current = app.minister(session)?.clone();
    let body = format!("Remove {} from the Cabinet? The chat and its history will stay in place.", current.name);
    Some(Prompt { title: Command::RemoveMinister.label(&target).into(), body, meta: title.clone(),
        accept: "Remove", input: None, minister: Some(current), target, command: Command::RemoveMinister })
}

#[cfg(test)]
fn editing(app: &mut App) -> &mut Draft { app.minister_draft.as_mut().unwrap() }

#[cfg(test)]
mod tests {
    use super::*;
    use neoism_protocol::agent::CabinetEntry;

    fn fixture() -> App {
        let mut app = App::new_surface("/example".into());
        app.load_fixture("newer", "Another chat", "[]");
        app.load_fixture("build", "Original title", "[]");
        app.threads[0].updated_at = 200;
        app.threads[1].updated_at = 100;
        app.threads[1].agent = Some("build".into());
        app.catalog.cabinet.enabled = true;
        app
    }

    fn appoint_fixture(app: &mut App) {
        let directory = app.threads[1].directory.clone().unwrap();
        app.catalog.cabinet.items.push(CabinetEntry { session_id: "build".into(), directory,
            minister: Minister { name: "Juniper".into(), responsibility: "Shipping".into(), avatar: 50 } });
    }

    fn labels(app: &mut App) -> Vec<String> {
        app.open_chat_context("build", [0.0; 2]);
        let menu = app.context.as_ref().unwrap();
        menu.items.iter().map(|c| c.label(&menu.target).to_owned()).collect()
    }

    #[test]
    fn cabinet_menu_labels_and_captured_drafts() {
        let mut app = fixture();
        let threads = app.threads.clone();
        app.catalog.cabinet.enabled = false;
        assert_eq!(labels(&mut app), ["Pin Chat", "Rename Chat", "Delete Chat"]);
        app.catalog.cabinet.enabled = true;
        assert_eq!(labels(&mut app), ["Pin Chat", "Rename Chat", "Appoint Minister", "Delete Chat"]);
        app.run_context(2);
        let avatar = editing(&mut app).avatar;
        assert_eq!(editing(&mut app).value().responsibility, "Original title");
        assert!(NeoLook::minister_avatar_choices().any(|id| id == avatar));
        editing(&mut app).name.replace_text("   ");
        app.save_minister_studio();
        assert_eq!(editing(&mut app).avatar, avatar);
        app.minister_draft = None;
        assert!(app.minister("build").is_none());
        appoint_fixture(&mut app);
        assert_eq!(labels(&mut app), ["Pin Chat", "Rename Chat", "Edit Minister", "Remove from Cabinet", "Delete Chat"]);
        app.run_context(2);
        assert_eq!(editing(&mut app).value(), app.catalog.cabinet.items[0].minister);
        assert_eq!(editing(&mut app).value().responsibility, "Shipping");
        editing(&mut app).avatar = 0;
        editing(&mut app).responsibility.replace_text("Review");
        app.minister_draft = None;
        assert_eq!(app.minister("build").unwrap().avatar, 50);
        labels(&mut app);
        app.run_context(3);
        assert_eq!(app.prompt.as_ref().unwrap().title, "Remove from Cabinet");
        assert!(app.minister("build").is_some());
        assert_eq!(app.threads, threads);
    }

    #[test]
    fn minister_accept_sends_only_profile_updates_without_touching_recents() {
        let mut app = fixture();
        let threads = app.threads.clone();
        app.agent_sent.borrow_mut().clear();
        labels(&mut app);
        app.run_context(2);
        let chosen = editing(&mut app).avatar;
        editing(&mut app).name.replace_text(" Juniper ");
        editing(&mut app).responsibility.replace_text("Shipping");
        let first = editing(&mut app).value();
        assert_eq!(first.avatar, chosen);
        app.save_minister_studio();
        appoint_fixture(&mut app);
        labels(&mut app);
        app.run_context(2);
        editing(&mut app).avatar = 31;
        editing(&mut app).responsibility.replace_text("Review");
        let second = editing(&mut app).value();
        app.save_minister_studio();
        labels(&mut app);
        app.run_context(3);
        app.accept_prompt();
        let expected = [Some(first), Some(second), None].map(|minister| {
            serde_json::to_string(&neoism_protocol::agent::AgentClientMessage::SetMinister {
                session_id: "build".into(), directory: "/example".into(), minister,
            }).unwrap()
        });
        assert_eq!(app.agent_sent.borrow().as_slice(), &expected);
        assert_eq!(app.threads, threads);
    }

    #[test]
    fn minister_role_hover_only_scrolls_overflow_and_resets_on_exit() {
        for (reduced, role, scrolls) in [(false, "Build", false), (true, &"Release checks ".repeat(8)[..], false),
            (false, &"Release checks ".repeat(8)[..], true)] {
            let mut app = fixture();
            appoint_fixture(&mut app);
            app.neo_lights.reduced = reduced;
            app.tools.icons.load(&rune::ImageCache::new(std::sync::Arc::new(|| {})));
            app.catalog.cabinet.items[0].minister.responsibility = role.into();
            let fonts = rune::text::TextSystem::new(crate::FONTS, (crate::ui::fonts::CHAT_SLOT, crate::ui::fonts::MONO));
            let mut rt = rune::Runtime::with_text(app, |a, _| crate::agent::sidebar::conversations(a), (280.0, 800.0), rune::Env::default(), fonts);
            for _ in 0..15 { rt.frame(0.016); }
            let (x, y) = rt.find("thread:build").unwrap();
            let mark = rt.presented("thread-mark:build").unwrap().0;
            let subtitle = rt.presented("title:minister-role:build").unwrap().0;
            rt.pointer_move(x, y);
            rt.frame(0.016);
            rt.update(|a, _| {
                assert_eq!(a.marquee_tick(0.0).0.is_some(), scrolls, "hover at {x}, {y} for {role}");
                a.marquee_tick(5.0);
            });
            for _ in 0..15 { rt.frame(0.016); }
            assert_eq!(rt.find("title-run:minister-role:build").is_some(), scrolls, "{role}, reduced={reduced}");
            assert_eq!(rt.presented("thread-mark:build").unwrap().0, mark);
            if scrolls { assert_eq!(rt.presented("title-run:minister-role:build").unwrap().0, subtitle); }
            assert!(rt.find("title-run:thread:build").is_none());
            rt.pointer_move(275.0, 780.0);
            for _ in 0..15 { rt.frame(0.016); }
            assert!(rt.find("title-run:minister-role:build").is_none());
            assert!(rt.find("title:minister-role:build").is_some());
        }
    }

    #[test]
    fn minister_sidebar_preserves_order_and_collapses_blank_roles() {
        for width in [340.0, 960.0] {
            let mut app = fixture();
            let order = |a: &App| a.conversation_order().into_iter().map(|t| t.session_id.clone()).collect::<Vec<_>>();
            let before = order(&app);
            appoint_fixture(&mut app);
            app.tools.icons.load(&rune::ImageCache::new(std::sync::Arc::new(|| {})));
            let mut rt = rune::Runtime::new(app, |a, _| crate::agent::sidebar::conversations(a), (width, 800.0), rune::Env::default());
            let mut position = None;
            for (enabled, role) in [(false, "Shipping"), (true, " "), (true, "Shipping")] {
                rt.update(|a, _| {
                    a.catalog.cabinet.enabled = enabled;
                    a.catalog.cabinet.items[0].minister.responsibility = role.into();
                });
                for _ in 0..30 { rt.frame(0.016); }
                let bounds = rt.presented("thread:build").unwrap().0;
                let has_role = enabled && !role.trim().is_empty();
                let mark = rt.presented("thread-mark:build").unwrap().0;
                let line = rt.presented(if has_role { "title:minister-role:build" } else { "title:thread:build" }).unwrap().0;
                let center_y = |r: [f32; 4]| r[1] + r[3] * 0.5;
                assert!((center_y(mark) - center_y(line)).abs() <= 0.5);
                assert!(line[0] + line[2] <= mark[0]);
                assert!((bounds[0] + bounds[2] - mark[0] - mark[2] - 12.0 * rt.state.ty.scale()).abs() <= 0.5);
                let compact = *position.get_or_insert(bounds);
                if has_role {
                    assert_eq!(bounds[..3], compact[..3]);
                    assert!(bounds[3] > compact[3] && bounds[3] <= compact[3] + 20.0);
                } else { assert_eq!(compact, bounds); }
                let elements = rt.elements();
                assert_eq!(order(&rt.state), before);
                assert!(elements.iter().any(|e| e.key.as_deref() == Some("thread:build")));
                assert_eq!(elements.iter().any(|e| e.key.as_deref() == Some("minister-avatar:build")), enabled);
                assert_eq!(elements.iter().any(|e| e.text.as_deref() == Some("Juniper")), enabled);
                assert_eq!(elements.iter().any(|e| e.key.as_deref() == Some("title:minister-role:build")), has_role);
                assert_eq!(elements.iter().any(|e| e.text.as_deref() == Some("Original title")), !enabled);
            }
        }
    }
}