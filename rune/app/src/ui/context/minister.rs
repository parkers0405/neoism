//! A private draft for the captured conversation. Rendering never rolls an avatar or writes metadata.
use super::{App, Command, Prompt, Target, TextEdit};
use neoism_protocol::agent::{Minister, NeoLook};
use std::time::{Duration, Instant};

// Cabinet sends snapshots, not request IDs. Keep one outstanding write per
// chat, independently of whether the editor is still mounted.
pub(crate) struct MinisterSave {
    link: Option<(u32, u64)>,
    directory: String,
    baseline: Option<Minister>,
    error: Option<&'static str>,
    deadline: Instant,
    sent: Minister,
    latest: Minister,
}

pub(crate) struct Draft {
    // A sidebar menu can target a different chat without selecting it.
    owner_tab: u64,
    link: Option<(u32, u64)>,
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

    fn new(app: &App, session: String, directory: String, title: &str, original: Option<Minister>) -> Self {
        let link = app.catalog.cabinet_link;
        let Minister { name, responsibility, avatar } = app.catalog.minister_saves.get(&session)
            .filter(|p| p.link == link && p.directory == directory && p.baseline == original)
            .map(|p| p.latest.clone()).or_else(|| original.clone()).unwrap_or_else(|| Self::suggestion(title));
        let mut name = TextEdit::new(&name);
        name.anchor = 0;
        Self { owner_tab: app.active_tab().id, link, session, directory, name, responsibility: TextEdit::new(&responsibility), avatar, original }
    }

    pub(crate) fn appointing(&self) -> bool { self.original.is_none() }

    pub(crate) fn conflict(&self, app: &App) -> bool {
        app.minister(&self.session) != self.original.as_ref()
            || app.catalog.cabinet.items.iter().any(|e| e.session_id == self.session && e.directory != self.directory)
    }

    pub(crate) fn save_error(&self, app: &App) -> Option<&'static str> {
        if self.conflict(app) { return Some("The host profile changed. Close and reopen to review it before editing."); }
        app.catalog.minister_saves.get(&self.session)?.error
    }

    pub(crate) fn saving(&self, app: &App) -> bool {
        app.catalog.minister_saves.get(&self.session).is_some_and(|p| p.error.is_none())
    }

    pub(crate) fn value(&self) -> Minister {
        Minister { name: self.name.text.trim().into(), responsibility: self.responsibility.text.trim().into(), avatar: self.avatar }
    }
}

impl App {
    pub(crate) fn minister_studio(&self) -> Option<&Draft> {
        let draft = self.minister_draft.as_ref()?;
        let id = draft.session.as_str();
        (self.cabinet_enabled() && self.can_manage_cabinet()
            && self.active_tab().id == draft.owner_tab && self.catalog.cabinet_link == draft.link
            && self.threads.iter().find(|t| t.session_id == id).is_some_and(|t| t.directory.as_ref() == Some(&draft.directory))
            && ((!draft.conflict(self) && (!draft.appointing() || self.can_promote(id)))
                || self.catalog.minister_saves.contains_key(id))).then_some(draft)
    }

    pub(super) fn open_minister_studio(&mut self, session: &str, appoint: bool) {
        if !self.can_manage_cabinet() || !self.cabinet_enabled() { return; }
        let current = self.minister(session).cloned();
        if appoint != current.is_none() || (appoint && !self.can_promote(session)) { return; }
        let Some(thread) = self.threads.iter().find(|t| t.session_id == session) else { return };
        let Some(directory) = thread.directory.clone() else { return };
        if self.catalog.minister_saves.get(session).is_some_and(|p|
            p.link != self.catalog.cabinet_link || p.directory != directory || p.baseline != current) {
            self.catalog.minister_saves.remove(session);
        }
        let draft = Draft::new(self, session.into(), directory, &thread.title, current);
        if crate::shells::chat_first::drawer_covers_chat(self)
            && (cfg!(target_os = "ios") || matches!(self.active_tab().kind, crate::tabs::TabKind::Agent { .. })) {
            crate::shells::chat_first::close_history(self);
        }
        self.tabs[self.active].draft.focused = false;
        self.minister_draft = Some(draft);
    }

    pub(crate) fn close_minister_studio(&mut self) {
        if let Some(d) = self.minister_draft.take() && d.conflict(self) {
            self.catalog.minister_saves.remove(&d.session);
        }
        self.neo_lights.customizing = None;
        self.neo_lights.colour_edit = None;
    }

    pub(crate) fn autosave_minister(&mut self) {
        if self.minister_studio().is_some_and(|d| d.appointing() && !self.catalog.minister_saves.contains_key(&d.session)) { return; }
        self.save_minister_studio();
    }

    pub(crate) fn save_minister_studio(&mut self) {
        let Some(d) = self.minister_studio() else { return };
        if d.conflict(self) || (d.appointing() && !self.can_promote(&d.session)) { return; }
        let value = d.value();
        if !value.valid() { return; }
        let id = d.session.clone();
        let (link, directory, baseline) = (d.link, d.directory.clone(), d.original.clone());
        if let Some(pending) = self.catalog.minister_saves.get_mut(&id) {
            pending.latest = value;
            return;
        }
        if Some(&value) == baseline.as_ref() { return; }
        self.catalog.minister_saves.insert(id.clone(), MinisterSave { link, directory, baseline,
            sent: value.clone(), latest: value.clone(), error: None, deadline: Instant::now() + Duration::from_secs(15) });
        self.catalog.cabinet_error = None;
        self.set_minister(&id, Some(value));
    }

    pub(crate) fn retry_minister(&mut self) {
        let Some(d) = self.minister_studio() else { return };
        if d.conflict(self) || d.save_error(self).is_none() || !d.value().valid() { return; }
        let id = d.session.clone();
        self.catalog.minister_saves.remove(&id);
        self.save_minister_studio();
    }

    pub(crate) fn poll_minister_saves(&mut self, tx: &mut rune::Tx, now: Instant) -> bool {
        let mut changed = false;
        for pending in self.catalog.minister_saves.values_mut().filter(|p| p.error.is_none()) {
            if now >= pending.deadline {
                pending.error = Some("Save not confirmed. Check the local host and retry.");
                changed = true;
            } else { tx.wake_after(pending.deadline - now); }
        }
        changed
    }

    pub(crate) fn minister_save_failed(&mut self, error: &'static str) {
        self.catalog.cabinet_error = Some(error);
        // An error has no session ID. Never guess which write to replay.
        for p in self.catalog.minister_saves.values_mut() { p.error = Some(error); }
    }

    pub(crate) fn reconcile_minister_saves(&mut self) {
        for (id, mut pending) in std::mem::take(&mut self.catalog.minister_saves) {
            let Some(thread) = self.threads.iter().find(|t| t.session_id == id) else { continue };
            if pending.link != self.catalog.cabinet_link || !self.can_manage_cabinet() || !self.cabinet_enabled()
                || thread.directory.as_ref() != Some(&pending.directory) { continue; }
            let current = self.minister(&id);
            if current.is_some_and(|m| m == &pending.sent || (pending.sent.responsibility.is_empty()
                && m.name == pending.sent.name && m.avatar == pending.sent.avatar
                && m.responsibility == thread.title.trim().chars().filter(|c| !c.is_control()).take(240).collect::<String>())) {
                let confirmed = current.cloned();
                // Advance only the comparison baseline. Replacing the TextEdits
                // here would lose selection, focus and any newer keystrokes.
                if let Some(d) = &mut self.minister_draft && d.session == id && d.link == pending.link
                    && d.directory == pending.directory && d.original == pending.baseline {
                    d.original = confirmed.clone();
                }
                if pending.latest == pending.sent { continue; }
                pending.baseline = confirmed;
                pending.error = None;
                pending.deadline = Instant::now() + Duration::from_secs(15);
                pending.sent = pending.latest.clone();
                self.set_minister(&id, Some(pending.sent.clone()));
            } else if current != pending.baseline.as_ref() || (current.is_none() && !self.can_promote(&id)) {
                // Keep the text available for review but never replay it over a replacement.
                if !self.minister_draft.as_ref().is_some_and(|d| d.session == id) { continue; }
                pending.error = Some("Profile changed on the host. Review your edits before retrying.");
            }
            self.catalog.minister_saves.insert(id, pending);
        }
        if self.minister_draft.is_some() && self.minister_studio().is_none() { self.close_minister_studio(); }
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
    fn minister_submission_requires_the_captured_target_and_exact_echo() {
        use neoism_protocol::agent::AgentServerMessage::Cabinet;
        for change in ["directory", "link", "remote", "external", "agent"] {
            let mut app = fixture();
            labels(&mut app);
            app.run_context(2);
            app.agent_sent.borrow_mut().clear();
            match change {
                "directory" => app.threads[1].directory = Some("/moved".into()),
                "link" => app.catalog.cabinet_link = Some((9, 1)),
                "remote" => app.server.link.current = Some(crate::servers::Selection::default()),
                "external" => app.threads[1].external_provider = Some("codex".into()),
                _ => app.threads[1].agent = Some("plan".into()),
            }
            app.save_minister_studio();
            assert!(app.agent_sent.borrow().is_empty(), "{change}");
        }
        let mut app = fixture();
        labels(&mut app);
        app.run_context(2);
        app.agent_sent.borrow_mut().clear();
        editing(&mut app).name.replace_text("  ");
        app.save_minister_studio();
        assert!(app.agent_sent.borrow().is_empty());
        editing(&mut app).name.replace_text("Review");
        let submitted = editing(&mut app).value();
        app.save_minister_studio();
        let mut snapshot = app.catalog.cabinet.clone();
        snapshot.items.push(CabinetEntry { session_id: "build".into(), directory: "/wrong".into(), minister: submitted.clone() });
        app.apply_agent(Cabinet(snapshot.clone()));
        assert!(app.minister("build").is_none());
        assert!(app.minister_studio().unwrap().conflict(&app));
        snapshot.items[0].directory = "/example".into();
        snapshot.items[0].minister.name = "External edit".into();
        app.apply_agent(Cabinet(snapshot.clone()));
        assert!(app.minister_studio().unwrap().conflict(&app));
        assert_eq!(editing(&mut app).value(), submitted);
        app.retry_minister();
        assert_eq!(app.agent_sent.borrow().len(), 1);
        snapshot.items[0].minister = submitted;
        app.apply_agent(Cabinet(snapshot));
        assert!(!app.minister_studio().unwrap().appointing());
        editing(&mut app).name.replace_text("Updated");
        app.autosave_minister();
        editing(&mut app).name.replace_text("Latest");
        app.autosave_minister();
        editing(&mut app).name.replace_text("");
        app.autosave_minister();
        app.close_minister_studio();
        let mut echo = app.catalog.cabinet.clone();
        echo.items[0].minister.name = "Updated".into();
        app.apply_agent(Cabinet(echo));
        assert_eq!(app.agent_sent.borrow().len(), 3);
        assert!(app.agent_sent.borrow().last().unwrap().contains("Latest"));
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
        app.autosave_minister();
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