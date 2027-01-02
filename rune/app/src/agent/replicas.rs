//! Read-only local daemon projections. Never put replica records into a live
//! Session or use the origin id as a connection selector.
use crate::{app::App, ui::theme::rgb, workspace::devices::Source};
use neoism_protocol::{agent::AgentClientMessage as Request, office_sync::{Entry, Record, Role}};
use neoism_protocol::all_devices::Feature;
use rune::{El, ScrollSpec, col, row, text};
use std::time::{Duration, Instant};

#[derive(Default)]
pub(crate) struct Copies {
    pub(crate) entries: Vec<Entry>,
    link: Option<(String, u32, u64)>,
    list: Option<u64>,
    next: Option<Instant>,
    pub(crate) reading: Option<Reading>,
    pub(crate) preview: bool,
}

pub(crate) struct Reading {
    personal: bool,
    id: String,
    origin: (String, u64),
    request: Option<u64>,
    records: Vec<Record>,
    more: bool,
    missing: bool,
}

fn local(s: Source<'_>) -> Option<(String, u32, u64)> {
    let d = s.daemon?;
    (s.selection.is_none() && d.http_target().is_none() && s.online && !cfg!(target_os = "ios"))
        .then(|| (s.id.into(), d.link_number, d.target_epoch()))
}

impl App {
    pub(crate) fn reading_copy(&self) -> bool {
        self.mobile_pairing.all && self.mobile_pairing.copies.reading.as_ref().is_some_and(|r|
            r.origin.0 == self.workspace_id && r.origin.1 == self.active_tab().id)
    }

    pub(crate) fn close_copy(&mut self) { self.mobile_pairing.copies.reading = None; }

    pub(super) fn poll_offices(&mut self, tx: &mut rune::Tx) -> bool {
        if cfg!(target_os = "ios") { return false; }
        let policy = &self.mobile_pairing.policy;
        if !policy.selected(Feature::History) && !policy.selected(Feature::Cabinet) { return false; }
        if self.mobile_pairing.copies.reading.is_some() && !self.reading_copy() { self.close_copy(); }
        if let Some(r) = &self.mobile_pairing.copies.reading && !r.personal {
            let origin = self.mobile_pairing.copies.entries.iter().find(|e| e.office.id() == r.id).map(|e| e.office.source_id());
            let live = self.device_sources().filter(|s| s.online).find_map(|s| {
                s.offices().chain(s.summaries()).find(|t| (origin.is_some() && t.source_id == origin)
                    || s.office_identity(&t.session_id, t.directory.as_deref().unwrap_or_default()).is_some_and(|(_, id)| id == r.id))
                    .map(|t| (s.id.to_owned(), t.session_id.clone()))
            });
            if let Some((workspace, session)) = live && self.select_chat_owner(&workspace) {
                self.close_copy();
                self.open_conversation(&session);
                return true;
            }
        }
        if self.mobile_pairing.copies.preview { return false; }
        let link = self.device_sources().find_map(local);
        let changed = link != self.mobile_pairing.copies.link;
        if changed { self.mobile_pairing.copies = Copies { link, ..Default::default() }; }
        let copies = &self.mobile_pairing.copies;
        if copies.link.is_none() || (copies.reading.is_none() && self.sidebar != Some(crate::app::Sidebar::Conversations)) { return changed; }
        let now = Instant::now();
        if let Some(next) = copies.next && next > now { tx.wake_after(next - now); return changed; }
        let request_id = uuid::Uuid::new_v4().as_u64_pair().0;
        if let Some(source) = self.device_sources().find(|s| local(*s) == copies.link) && let Some(d) = source.daemon {
            d.agent(&Request::ListOfficeReplicas { request_id });
        }
        let copies = &mut self.mobile_pairing.copies;
        copies.list = Some(request_id);
        copies.next = Some(now + Duration::from_secs(30));
        if let Some(r) = &mut copies.reading && r.request.take().is_some() { r.missing = true; }
        tx.wake_after(Duration::from_secs(30));
        changed
    }

    fn local_office_reply(&self) -> bool {
        let Some(d) = &self.daemon else { return false };
        self.mobile_pairing.all && !self.server.remote() && d.http_target().is_none() && self.mobile_pairing.copies.link.as_ref()
            .is_some_and(|(id, link, epoch)| *id == self.workspace_id && *link == d.link_number && *epoch == d.target_epoch())
    }

    pub(super) fn receive_copies(&mut self, request: u64, mut entries: Vec<Entry>) -> bool {
        if !self.local_office_reply() || self.mobile_pairing.copies.list != Some(request) { return false; }
        let policy = &self.mobile_pairing.policy;
        let copies = &mut self.mobile_pairing.copies;
        copies.list = None;
        let mut seen = std::collections::HashSet::new();
        entries.retain(|e| policy.allows_project(Feature::for_office(e.office.kind), &e.office.git_repo_key)
            && !e.office.revoked && !e.office.git_repo_key.is_empty() && !e.office.origin_id.is_empty()
            && !e.office.appointment_id.is_empty() && seen.insert(e.office.id()));
        if let Some(r) = &copies.reading && !r.personal && !entries.iter().any(|e| e.office.id() == r.id) { copies.reading = None; }
        let changed = copies.entries != entries;
        copies.entries = entries;
        changed
    }

    pub(super) fn open_copy(&mut self, id: String) {
        if !self.mobile_pairing.all || !self.mobile_pairing.copies.entries.iter().any(|e| e.office.id() == id) { return; }
        crate::shells::chat_first::select_chat_from_history(self);
        self.mobile_pairing.copies.reading = Some(Reading { id, personal: false, origin: (self.workspace_id.clone(), self.active_tab().id),
            records: Vec::new(), more: false, request: None, missing: false });
        self.read_office_page();
    }

    pub(crate) fn show_personal_snapshot(&mut self, snapshot: &serde_json::Value) -> bool {
        let Some(turns) = snapshot["turns"].as_array() else { return false };
        let records = turns.iter().filter_map(|t| Some(Record { message_id: t["id"].as_str()?.into(),
            text: t["text"].as_str()?.into(), role: if t["parent"].is_null() { Role::User } else { Role::Assistant },
            author: None, created_ms: t["created"].as_i64().unwrap_or_default(), updated_ms: 0, deleted: false })).collect();
        crate::shells::chat_first::select_chat_from_history(self);
        self.mobile_pairing.copies.reading = Some(Reading { id: String::new(), personal: true, records,
            origin: (self.workspace_id.clone(), self.active_tab().id), more: false, request: None, missing: false });
        true
    }

    fn read_office_page(&mut self) {
        let Some(r) = &self.mobile_pairing.copies.reading else { return };
        if r.request.is_some() { return; }
        let request_id = uuid::Uuid::new_v4().as_u64_pair().0;
        let office_id = r.id.clone();
        let before = r.records.first().map(|m| m.message_id.clone());
        if self.mobile_pairing.copies.preview {
            let reading = self.mobile_pairing.copies.reading.as_mut().unwrap();
            reading.records = ["What changed in the navigation?", "The mobile layout now keeps the project title on one line."].into_iter().enumerate()
                .map(|(n, body)| Record { message_id: n.to_string(), role: if n == 0 { Role::User } else { Role::Assistant },
                    author: None, text: body.into(), created_ms: 1, updated_ms: 1, deleted: false }).collect();
            return;
        }
        let Some(link) = &self.mobile_pairing.copies.link else { return };
        let Some(d) = self.device_sources().find(|s| local(*s).as_ref() == Some(link)).and_then(|s| s.daemon) else { return };
        d.agent(&Request::OfficeHistory { request_id, office_id, before });
        self.mobile_pairing.copies.reading.as_mut().unwrap().request = Some(request_id);
    }

    pub(super) fn office_page(&mut self, request: u64, id: String, records: Option<Vec<Record>>, more: bool) -> bool {
        if !self.local_office_reply() { return false; }
        let Some(r) = &mut self.mobile_pairing.copies.reading else { return false };
        if r.id != id || r.request != Some(request) { return false; }
        r.request = None;
        r.missing = records.is_none();
        if let Some(mut records) = records {
            let mut seen = std::collections::HashSet::new();
            records.append(&mut r.records);
            records.retain(|m| seen.insert(m.message_id.clone()));
            r.records = records;
            r.more = more;
        }
        true
    }
}

pub(crate) fn transcript(app: &App) -> El {
    let copies = &app.mobile_pairing.copies;
    let r = copies.reading.as_ref().unwrap();
    let p = app.pal;
    let name = if r.personal { "Neo".to_owned() } else if let Some(entry) = copies.entries.iter().find(|e| e.office.id() == r.id) {
        entry.office.profile.name.clone()
    } else { return col() };
    let mut list = col().key(format!("office-history:{}", r.id)).w_full().grow(1.0).shrink().padding(20.0).gap(14.0)
        .scroll(ScrollSpec { stick_bottom: true });
    if r.missing || r.more { list = list.child(text(if r.missing { "History unavailable. Retry" } else { "Earlier messages" })
        .font(app.ty.sans(13.0, 500.0)).color(rgb(p.blue)).on_press(App::read_office_page)); }
    if r.request.is_some() { list = list.child(text("Loading…").font(app.ty.sans(13.0, 450.0)).color(rgb(p.dim))); }
    for m in r.records.iter().filter(|m| !m.deleted) {
        let author = m.author.as_deref().unwrap_or(if m.role == Role::User { "You" } else { &name });
        list = list.child(col().w_full().gap(5.0)
            .child(text(author.to_owned()).font(app.ty.sans(13.0, 600.0)).color(rgb(p.dim)))
            .child(text(m.text.clone()).font(app.ty.chat_sized(15.0)).color(rgb(p.fg)).wrap()));
    }
    col().w_full().grow(1.0).shrink().child(row().w_full().center_y().padding(16.0).gap(10.0)
        .child(text(name.clone()).font(app.ty.sans(16.0, 600.0)).color(rgb(p.fg)).grow(1.0).truncate())
        .child(text("Offline · Read only").font(app.ty.sans(12.0, 450.0)).color(rgb(p.dim)))
        .child(text("Close").font(app.ty.sans(13.0, 500.0)).color(rgb(p.blue)).on_press(App::close_copy))).child(list)
}