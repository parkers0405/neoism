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