//! A private draft for the captured conversation. Rendering never rolls an avatar or writes metadata.
use super::{App, CabinetRole, Command, Prompt, Target, TextEdit};
use neoism_protocol::agent::{Minister, NeoLook};
use std::time::{Duration, Instant};

// Cabinet sends snapshots, not request IDs. Keep one outstanding write per
// chat, independently of whether the editor is still mounted.
pub(crate) struct MinisterSave {
    pub(crate) role: CabinetRole,
    link: Option<(u32, u64)>,
    directory: String,
    baseline: Option<Minister>,
    error: Option<&'static str>,
    deadline: Instant,
    sent: Minister,
    latest: Minister,
}

impl MinisterSave {
    pub(crate) fn in_flight(&self) -> bool { self.error.is_none() }
}

pub(crate) struct Draft {
    pub(crate) role: CabinetRole,
    // A sidebar menu can target a different chat without selecting it.
    owner_tab: u64,
    link: Option<(u32, u64)>,
    session: String,
    directory: String,
    original: Option<Minister>,
    // Cabinet has no revision numbers. Remember superseded echoes only for this editor.
    previous: Vec<Minister>,
    pub(crate) name: TextEdit,
    pub(crate) responsibility: TextEdit,
    pub(crate) avatar: u32,
}

impl Draft {
    pub(crate) fn suggestion(role: CabinetRole, directory: &str, title: &str) -> Minister {
        let seed = uuid::Uuid::new_v4().as_u128();
        let avatars: Vec<_> = NeoLook::minister_avatar_choices().collect();
        Minister {
            name: match role {
                CabinetRole::Governor => Minister::governor_title(directory),
                CabinetRole::Minister => Minister::suggested_title(title),
            },
            avatar: avatars[(seed >> 64) as usize % avatars.len()],
            responsibility: title.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(240).collect(),
        }
    }

    fn new(app: &App, role: CabinetRole, session: String, directory: String, title: &str, original: Option<Minister>) -> Self {
        let link = app.catalog.cabinet_link;
        let Minister { name, responsibility, avatar } = app.catalog.minister_saves.get(&session)
            .filter(|p| p.link == link && p.directory == directory && p.baseline == original)
            .map(|p| p.latest.clone()).or_else(|| original.clone()).unwrap_or_else(|| Self::suggestion(role, &directory, title));
        let mut name = TextEdit::new(&name);
        name.anchor = 0;
        Self { role, owner_tab: app.active_tab().id, link, session, directory, name, responsibility: TextEdit::new(&responsibility), avatar, original, previous: Vec::new() }
    }

    pub(crate) fn appointing(&self) -> bool { self.original.is_none() }

    // TextEdit holds local typing. Only an explicit submit advances this value.
    fn submitted<'a>(&'a self, app: &'a App) -> Option<&'a Minister> {
        app.catalog.minister_saves.get(&self.session).map(|p| &p.latest).or(self.original.as_ref())
    }

    pub(crate) fn field_change(&self, app: &App, name: bool) -> Option<Minister> {
        if self.appointing() { return None; }
        let submitted = self.submitted(app)?;
        let (text, saved) = if name { (&self.name.text, &submitted.name) }
            else { (&self.responsibility.text, &submitted.responsibility) };
        if text.trim() == saved { return None; }
        let mut value = submitted.clone();
        if name { value.name = text.trim().into(); } else { value.responsibility = text.trim().into(); }
        Some(value)
    }

    pub(crate) fn conflict(&self, app: &App) -> bool {
        app.appointment(&self.session) != self.original.as_ref().map(|m| (self.role, m))
            || (self.appointing() && !app.can_appoint(&self.session, self.role))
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
        (self.cabinet_available() && self.can_manage_cabinet()
            && self.active_tab().id == draft.owner_tab && self.catalog.cabinet_link == draft.link
            && self.cabinet_target(id).is_some_and(|(_, dir)| dir == draft.directory)
            && ((!draft.appointing() && self.appointment(id).is_some_and(|a| a.0 == draft.role)) || self.can_appoint(id, draft.role) && draft.appointing()
                || self.catalog.minister_saves.contains_key(id))).then_some(draft)
    }

    pub(super) fn open_minister_studio(&mut self, session: &str, role: CabinetRole, appoint: bool) {
        if !self.can_manage_cabinet() || !self.cabinet_available() { return; }
        let current = self.appointment(session).filter(|a| a.0 == role).map(|a| a.1.clone());
        if appoint != current.is_none() || (appoint && !self.can_appoint(session, role)) { return; }
        let Some((title, directory)) = self.cabinet_target(session) else { return };
        let (title, directory) = (title.to_owned(), directory.to_owned());
        if self.catalog.minister_saves.get(session).is_some_and(|p|
            p.role != role || p.link != self.catalog.cabinet_link || p.directory != directory || p.baseline != current) {
            self.catalog.minister_saves.remove(session);
        }
        let draft = Draft::new(self, role, session.into(), directory, &title, current);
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

    pub(crate) fn cancel_minister_field(&mut self, name: bool) -> bool {
        let Some(d) = self.minister_studio() else { return false };
        if d.field_change(self, name).is_none() { return false; }
        let submitted = d.submitted(self).unwrap();
        let saved = if name { &submitted.name } else { &submitted.responsibility }.clone();
        let d = self.minister_draft.as_mut().unwrap();
        if name { d.name.replace_text(&saved); } else { d.responsibility.replace_text(&saved); }
        true
    }

    pub(crate) fn save_minister_field(&mut self, name: bool) {
        if let Some(value) = self.minister_studio().and_then(|d| d.field_change(self, name)) {
            self.submit_minister(value);
        }
    }

    pub(crate) fn save_minister_artwork(&mut self) {
        let Some(d) = self.minister_studio() else { return };
        let Some(mut value) = d.submitted(self).cloned() else { return };
        value.avatar = d.avatar;
        self.submit_minister(value);
    }

    pub(crate) fn save_minister_studio(&mut self) {
        let Some(d) = self.minister_studio() else { return };
        if d.appointing() && !d.saving(self) { self.submit_minister(d.value()); }
    }

    fn submit_minister(&mut self, value: Minister) {
        let Some(d) = self.minister_studio() else { return };
        if d.conflict(self) { return; }
        let role = d.role;
        if !value.valid() { return; }
        let id = d.session.clone();
        let (link, directory, baseline) = (d.link, d.directory.clone(), d.original.clone());
        if let Some(pending) = self.catalog.minister_saves.get_mut(&id) {
            pending.latest = value;
            return;
        }
        if Some(&value) == baseline.as_ref() { return; }
        self.catalog.minister_saves.insert(id.clone(), MinisterSave { role, link, directory, baseline,
            sent: value.clone(), latest: value.clone(), error: None, deadline: Instant::now() + Duration::from_secs(15) });
        self.catalog.cabinet_error = None;
        self.set_appointment(&id, role, Some(value));
    }

    pub(crate) fn retry_minister(&mut self) {
        let Some(d) = self.minister_studio() else { return };
        if d.conflict(self) || d.save_error(self).is_none() { return; }
        let value = if d.appointing() { d.value() } else { d.submitted(self).unwrap().clone() };
        if !value.valid() { return; }
        let id = d.session.clone();
        self.catalog.minister_saves.remove(&id);
        self.submit_minister(value);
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

    pub(crate) fn minister_rejected(&mut self, id: &str, directory: &str, error: &'static str) {
        if let Some(pending) = self.catalog.minister_saves.get_mut(id) {
            if pending.directory != directory || pending.link != self.catalog.cabinet_link { return; }
            pending.error = Some(error);
            if self.minister_studio().is_some_and(|d| d.session == id) { return; }
        }
        if self.modal.is_none() {
            self.modal = Some(crate::ui::modal::Modal::notice("Cabinet update failed", error));
        }
    }

    pub(crate) fn minister_save_failed(&mut self, error: &'static str) {
        self.catalog.cabinet_error = Some(error);
        // An error has no session ID. Never guess which write to replay.
        for p in self.catalog.minister_saves.values_mut() { p.error = Some(error); }
        if self.modal.is_none() && !self.minister_studio().is_some_and(|d| d.save_error(self).is_some()) {
            self.modal = Some(crate::ui::modal::Modal::notice("Cabinet update failed", error));
        }
    }

    pub(crate) fn reconcile_minister_saves(&mut self) {
        if let Some(d) = &self.minister_draft && d.link == self.catalog.cabinet_link
            && let Some(confirmed) = &d.original
            && let Some(entry) = match d.role {
                CabinetRole::Minister => &mut self.catalog.cabinet.items,
                CabinetRole::Governor => &mut self.catalog.cabinet.governors,
            }.iter_mut().find(|e| e.session_id == d.session && e.directory == d.directory)
            && d.previous.contains(&entry.minister)
            && !self.catalog.minister_saves.get(&d.session).is_some_and(|p| p.sent == entry.minister) {
            entry.minister = confirmed.clone();
        }
        for (id, mut pending) in std::mem::take(&mut self.catalog.minister_saves) {
            let Some((title, directory)) = self.cabinet_target(&id) else { continue };
            if pending.link != self.catalog.cabinet_link || !self.can_manage_cabinet() || !self.cabinet_available()
                || directory != pending.directory { continue; }
            let current = self.appointment(&id).filter(|a| a.0 == pending.role).map(|a| a.1);
            if current.is_some_and(|m| m == &pending.sent || (pending.sent.responsibility.is_empty()
                && m.name == pending.sent.name && m.avatar == pending.sent.avatar
                && m.responsibility == title.trim().chars().filter(|c| !c.is_control()).take(240).collect::<String>())) {
                let confirmed = current.cloned();
                // Advance only the comparison baseline. Replacing the TextEdits
                // here would lose selection, focus and any newer keystrokes.
                if let Some(d) = &mut self.minister_draft && d.session == id && d.link == pending.link && d.role == pending.role
                    && d.directory == pending.directory && d.original == pending.baseline {
                    if let Some(old) = d.original.take() {
                        if d.previous.len() == 8 { d.previous.remove(0); }
                        d.previous.push(old);
                    }
                    d.original = confirmed.clone();
                }
                if pending.latest == pending.sent { continue; }
                pending.baseline = confirmed;
                pending.error = None;
                pending.deadline = Instant::now() + Duration::from_secs(15);
                pending.sent = pending.latest.clone();
                self.set_appointment(&id, pending.role, Some(pending.sent.clone()));
            } else if current != pending.baseline.as_ref() || (current.is_none() && !self.can_appoint(&id, pending.role)) {
                // Keep the text available for review but never replay it over a replacement.
                if !self.minister_draft.as_ref().is_some_and(|d| d.session == id) { continue; }
                pending.error = Some("Profile changed on the host. Review your edits before retrying.");
            }
            self.catalog.minister_saves.insert(id, pending);
        }
        if self.minister_draft.is_some() && self.minister_studio().is_none() { self.close_minister_studio(); }
    }

}

pub(super) fn removal(app: &App, target: Target, role: CabinetRole) -> Option<Prompt> {
    let Target::Chat { session, title, link, directory, .. } = &target else { return None };
    if !app.can_manage_cabinet() || *link != app.catalog.cabinet_link
        || app.cabinet_target(session).map(|t| t.1) != directory.as_deref() { return None; }
    let current = app.appointment(session).filter(|a| a.0 == role)?.1.clone();
    let body = format!("Remove {} from the Cabinet? The chat and its history will stay in place.", current.name);
    let command = Command::RemoveProfile(role);
    Some(Prompt { title: command.label(&target).into(), body, meta: title.clone(),
        accept: "Remove", input: None, minister: Some(current), target, command })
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
    fn governor_appointment_is_confirmed_scoped_and_reversible() {
        use neoism_protocol::agent::{AgentClientMessage::SetGovernor, AgentServerMessage::Cabinet};
        let mut app = fixture();
        let active = app.active_tab().id;
        let threads = app.threads.clone();
        app.agent_sent.borrow_mut().clear();
        labels(&mut app);
        app.run_context(3);
        editing(&mut app).name.replace_text("Rowan");
        app.save_minister_artwork();
        assert!(app.agent_sent.borrow().is_empty());
        let first = editing(&mut app).value();
        app.save_minister_studio();
        assert!(app.cabinet_profile("build").is_none());
        assert!(!app.can_promote("build") && app.can_appoint("newer", CabinetRole::Governor));
        let mut catalog = app.catalog.cabinet.clone();
        catalog.governors.push(CabinetEntry { session_id: "build".into(), directory: "/example".into(), minister: first.clone() });
        app.apply_agent(Cabinet(catalog.clone()));
        assert_eq!(app.cabinet_profile("build"), Some(&first));
        assert!(app.minister("build").is_none() && app.catalog.cabinet.items.is_empty());
        assert!(app.can_promote("newer") && app.can_appoint("newer", CabinetRole::Governor));
        app.close_minister_studio();
        assert_eq!(labels(&mut app), ["Pin Chat", "Rename Chat", "Edit Governor", "Remove from Cabinet", "Delete Chat"]);
        app.run_context(2);
        editing(&mut app).name.replace_text("Ash");
        editing(&mut app).responsibility.replace_text("Draft");
        app.save_minister_field(true);
        let renamed = Minister { name: "Ash".into(), ..first.clone() };
        catalog.governors[0].minister = renamed.clone();
        app.apply_agent(Cabinet(catalog.clone()));
        app.save_minister_field(false);
        let described = editing(&mut app).value();
        catalog.governors[0].minister = described.clone();
        app.apply_agent(Cabinet(catalog.clone()));
        app.close_minister_studio();
        labels(&mut app);
        app.run_context(3);
        app.accept_prompt();
        assert_eq!(app.cabinet_profile("build"), Some(&described));
        catalog.governors.clear();
        app.apply_agent(Cabinet(catalog));
        assert!(app.can_promote("build") && app.can_appoint("newer", CabinetRole::Governor));
        assert_eq!(app.active_tab().id, active);
        assert_eq!(app.threads, threads);
        let expected = [Some(first), Some(renamed), Some(described), None].map(|governor| serde_json::to_string(&SetGovernor {
            session_id: "build".into(), directory: "/example".into(), governor,
        }).unwrap());
        assert_eq!(app.agent_sent.borrow().as_slice(), &expected);
    }

    #[test]
    fn child_cabinet_context_targets_child_not_parent() {
        use neoism_protocol::agent::{AgentServerMessage as M, AgentClientMessage as C};
        for index in 0..2 {
        let mut app = fixture();
        app.apply_agent(M::CatalogFamily { session_id: "build".into(), snapshot: serde_json::json!({
            "rootSessionId":"build", "familyRevision":1, "branches":[{"sessionId":"worker",
            "parentSessionId":"build", "status":"running", "title":"Hillside", "agent":"explore"}]
        }) });
        app.open_chat_context("worker", [0.0; 2]);
        assert_eq!(app.context.as_ref().unwrap().items.len(), 2);
        app.run_context(index);
        app.agent_sent.borrow_mut().clear();
        app.save_minister_studio();
        let sent = app.agent_sent.borrow();
        assert_eq!(sent.len(), 1);
        let (id, path) = match serde_json::from_str::<C>(&sent[0]).unwrap() {
            C::SetMinister {session_id, directory, minister:Some(_)} if index == 0 => (session_id,directory),
            C::SetGovernor {session_id, directory, governor:Some(_)} if index == 1 => (session_id,directory),
            _ => panic!("wrong Cabinet command"),
        };
        assert_eq!(id, "worker");
        assert_eq!(Some(&path), app.threads[1].directory.as_ref());
        }
    }

    #[test]
    fn cabinet_menu_labels_and_captured_drafts() {
        let mut app = fixture();
        let threads = app.threads.clone();
        app.catalog.cabinet.enabled = false;
        assert_eq!(labels(&mut app), ["Pin Chat", "Rename Chat", "Delete Chat"]);
        app.catalog.cabinet.enabled = true;
        assert_eq!(labels(&mut app), ["Pin Chat", "Rename Chat", "Appoint Minister", "Appoint Governor", "Delete Chat"]);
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
            assert_eq!(app.agent_sent.borrow().len(), usize::from(matches!(change, "external" | "agent")), "{change}");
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
        app.save_minister_field(true);
        editing(&mut app).name.replace_text("Latest");
        app.save_minister_field(true);
        editing(&mut app).name.replace_text("");
        app.save_minister_field(true);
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
        editing(&mut app).responsibility.replace_text("Review");
        let second = editing(&mut app).value();
        app.save_minister_field(false);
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
        let long = "Verify releases and report regressions. ".repeat(4);
        for (reduced, role, scrolls) in [(false, "Build", false), (true, long.as_str(), false), (false, long.as_str(), true)] {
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
            assert!(rt.elements().iter().any(|e| e.text.as_deref() == Some(role.trim())));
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
            assert_eq!(rt.state.catalog.cabinet.items[0].minister.responsibility, role);
        }
    }

    #[test]
    fn cabinet_defaults_use_captured_directory_and_never_rewrite_edits() {
        let mut app = fixture();
        app.threads[1].directory = Some("/projects/NeoISM///".into());
        app.threads[1].title = "Minister of Infrastructure".into();
        labels(&mut app);
        app.run_context(2);
        let suggested = editing(&mut app).value();
        assert_eq!(suggested.name, "Minister of Infrastructure");
        assert_eq!(suggested.responsibility, "Minister of Infrastructure");
        editing(&mut app).name.replace_text("My own name");
        app.save_minister_artwork();
        assert_eq!(editing(&mut app).value().name, "My own name");
        assert_eq!(editing(&mut app).avatar, suggested.avatar);
        app.close_minister_studio();
        labels(&mut app);
        app.run_context(3);
        let governor = editing(&mut app).value();
        assert_eq!(governor.name, "Governor of NeoISM");
        app.close_minister_studio();
        appoint_fixture(&mut app);
        for name in ["Juniper", "Minister of Piper"] {
            app.catalog.cabinet.items[0].minister.name = name.into();
            labels(&mut app);
            app.run_context(2);
            assert_eq!(editing(&mut app).value().name, name);
            app.close_minister_studio();
        }
        for (path, expected) in [("/", "Root"), (r"C:\", "C:"), (r"C:\Projects\MiXeD\", "MiXeD"), (r"\\host\Share\", "Share")] {
            assert_eq!(Minister::governor_title(path), format!("Governor of {expected}"));
        }
        assert_eq!(Minister::governor_title(&format!("/projects/{}", "界".repeat(60))).chars().count(), 48);
    }

    #[test]
    fn cabinet_sidebar_role_labels_preserve_descriptions() {
        use rune::render::{Gpu, Offscreen, Renderer, OFFSCREEN_FORMAT, write_png};
        let mut app = fixture();
        app.neo_lights.name = "Neo".into();
        app.neo_lights.look = NeoLook::from_minister_avatar(0x64_62c8ff).unwrap();
        let cache = rune::ImageCache::new(std::sync::Arc::new(|| {}));
        app.tools.icons.load(&cache);
        app.images = Some(cache);
        app.load_fixture("releases", "Plan releases", "[]");
        app.load_fixture("design", "Review mockups", "[]");
        app.conv_all = true;
        app.load_fixture("pin-a", "Desktop release checklist", "[]");
        app.load_fixture("pin-b", "Playtest notes", "[]");
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as u64;
        for (id, project, minutes) in [("pin-a", "Neoism", 1), ("pin-b", "Oob", 3)] {
            let thread = app.threads.iter_mut().find(|t| t.session_id == id).unwrap();
            thread.directory = Some(format!("/projects/{project}"));
            thread.updated_at = now - minutes * 60_000;
            thread.pinned = true;
        }
        for (id, project, office, responsibility, avatar, minutes) in [
            ("newer", "Neoism", None, "Oversees development and infrastructure", 5, 2),
            ("build", "Oob", None, "Oversees game development", 3, 5),
            ("releases", "Neoism", Some("Minister of Releases"), "Manages builds and publication", 12, 8),
            ("design", "Oob", Some("Minister of Design"), "Manages interface and visual design", 8, 12),
        ] {
            let directory = format!("/projects/{project}");
            let thread = app.threads.iter_mut().find(|t| t.session_id == id).unwrap();
            thread.directory = Some(directory.clone());
            thread.updated_at = now - minutes * 60_000;
            let name = office.map(Minister::suggested_title).unwrap_or_else(|| Minister::governor_title(&directory));
            let entries = if office.is_some() { &mut app.catalog.cabinet.items } else { &mut app.catalog.cabinet.governors };
            entries.push(CabinetEntry { session_id: id.into(), directory,
                minister: Minister { name, avatar, responsibility: responsibility.into() } });
        }
        let stored = app.catalog.cabinet.clone();
        let fonts = rune::text::TextSystem::new(crate::FONTS, (crate::ui::fonts::CHAT_SLOT, crate::ui::fonts::MONO));
        let mut rt = rune::Runtime::with_text(app, |a, _| crate::agent::sidebar::conversations(a)
            .w_full().h_full().fill(crate::ui::theme::rgb(a.pal.bg)), (356., 900.), rune::Env::new(true, 2.), fonts);
        for _ in 0..40 { rt.frame(0.016); }
        let visible = |label: &str| rt.elements().iter().any(|e| e.text.as_deref() == Some(label));
        for label in ["Neo", "Supreme Leader", "Governor of Neoism", "Oversees development and infrastructure",
            "Governor of Oob", "Oversees game development", "Minister of Releases", "Manages builds and publication",
            "Minister of Design", "Manages interface and visual design"] {
            assert!(visible(label), "missing {label}");
        }
        assert!(!visible("Plan releases"));
        let mut previous = 0.;
        for key in ["open-neo", "project:/projects/Neoism", "thread:newer", "thread:pin-a", "thread:releases",
            "project:/projects/Oob", "thread:build", "thread:pin-b", "thread:design"] {
            let [_, y, _, h] = rt.presented(key).unwrap_or_else(|| panic!("missing {key}")).0;
            assert!(y >= previous, "unexpected order at {key}");
            previous = y + h;
        }
        assert_eq!(rt.state.catalog.cabinet, stored);
        if let Some(path) = std::env::var_os("RUNE_SIDEBAR_CAPTURE") {
            let gpu = Gpu::headless();
            let target = Offscreen::with_format(&gpu.device, 712, 1800, OFFSCREEN_FORMAT);
            let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
            let mut capture = |rt: &mut rune::Runtime<App>, last: &str, path: &std::path::Path| {
                let top = rt.presented("open-neo").unwrap().0[1] - 6.;
                let [_, y, _, h] = rt.presented(last).unwrap().0;
                renderer.prepare(&gpu.device, &gpu.queue, &mut rt.text.atlas, &rt.instances, (712, 1800));
                renderer.upload_images(&gpu.device, &gpu.queue, &mut rt.images);
                let mut enc = gpu.device.create_command_encoder(&Default::default());
                renderer.draw(&mut enc, &target.view, [0., 0., 0., 1.]);
                target.copy(&mut enc);
                renderer.submit(&gpu.queue, enc);
                let pixels = target.read(&gpu.device);
                let (start, end) = ((top * 2.) as usize, ((y + h + 8.) * 2.) as usize);
                write_png(path, 712, (end-start) as u32, &pixels[start*712*4..end*712*4]).unwrap();
            };
            let path = std::path::Path::new(&path);
            capture(&mut rt, "thread:design", path);
            rt.update(|a, _| {
                a.conv_all = false;
                a.cwd = "/projects/Neoism".into();
                a.threads.retain(|t| t.directory.as_deref() == Some(&a.cwd));
            });
            for _ in 0..40 { rt.frame(0.016); }
            assert!(rt.find("project:/projects/Neoism").is_none() && rt.find("thread:build").is_none());
            let [governor, pin, minister] = ["thread:newer", "thread:pin-a", "thread:releases"].map(|key| rt.presented(key).unwrap().0[1]);
            assert!(governor < pin && pin < minister);
            capture(&mut rt, "thread:releases", &path.with_file_name("single-directory.png"));
        }
        rt.update(|a, _| {
            a.catalog.cabinet.governors[0].minister.responsibility = "Governor of Neoism".into();
            a.catalog.cabinet.items[0].minister.responsibility = "Minister of Releases".into();
        });
        for _ in 0..40 { rt.frame(0.016); }
        for label in ["Governor of Neoism", "Minister of Releases"] {
            assert_eq!(rt.elements().iter().filter(|e| e.text.as_deref() == Some(label)).count(), 1);
        }
        rt.update(|a, _| a.catalog.cabinet.items.clear());
        for _ in 0..40 { rt.frame(0.016); }
        assert!(rt.elements().iter().any(|e| e.text.as_deref() == Some("Plan releases")));
    }

    #[test]
    fn minister_sidebar_preserves_order_and_collapses_blank_descriptions() {
        for width in [340.0, 960.0] {
            let mut app = fixture();
            let order = |a: &App| a.conversation_order().into_iter().map(|t| t.session_id.clone()).collect::<Vec<_>>();
            let before = order(&app);
            appoint_fixture(&mut app);
            app.tools.icons.load(&rune::ImageCache::new(std::sync::Arc::new(|| {})));
            let mut rt = rune::Runtime::new(app, |a, _| crate::agent::sidebar::conversations(a), (width, 800.0), rune::Env::default());
            let mut position = None;
            for (enabled, role) in [(false, "Shipping"), (true, " "), (true, "Shipping"), (true, "Ship the new build before Friday.")] {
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