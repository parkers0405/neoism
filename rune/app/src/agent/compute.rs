//! Compute is a property of a new turn, never of the Explorer or a display name.
use crate::{app::App, tabs::TabKind, workspace::devices::Source};
use super::slash::Selection;
use neoism_protocol::all_devices::Feature;
use neoism_protocol::agent::AgentClientMessage as Request;
use std::time::{Duration, Instant};

#[derive(Clone, PartialEq)]
struct Link {
    workspace: String,
    identity: String,
    number: u32,
    epoch: u64,
}

impl Link {
    fn of(s: Source<'_>) -> Option<Self> {
        let d = s.daemon?;
        if !s.personal_ready() { return None; }
        Some(Self { workspace: s.id.into(), identity: s.identity(), number: d.link_number, epoch: d.target_epoch() })
    }
}

struct Capability {
    link: Link,
    directory: String,
    request: Option<u64>,
    queried: Instant,
    confirmed: Option<Instant>,
    repo: Option<String>,
    branch: Option<String>,
    desktop: bool,
    models: Vec<String>,
}

#[derive(Clone)]
pub(crate) struct Device {
    link: Link,
    pub name: String,
    pub directory: String,
    pub local: bool,
    pub selected: bool,
}

impl Device {
    pub fn id(&self) -> &str { &self.link.workspace }
}

struct Pending {
    cancelled: bool,
    target: Device,
    origin: String,
    tab: u64,
    text: String,
    selection: Selection,
    attachments: Vec<String>,
    since: Instant,
}

#[derive(Default)]
pub(crate) struct Compute {
    caps: Vec<Capability>,
    next: Option<Instant>,
    explicit: Option<(String, u64, String)>,
    pub(super) preferred: Option<String>,
    pub menu: Option<(String, u64)>,
    pending: Option<Pending>,
    confirmed: Option<(Pending, String)>,
    completed: Option<(String, u64, Device, String)>,
    blocked: Vec<Link>,
    deliveries: Vec<Link>,
    pub fixture: Option<super::compute_preview::Peers>,
}

impl App {
    pub(crate) fn reset_compute_choices(&mut self) {
        // Keep receipts, deliveries and the draft. A late create confirmation
        // must be consumed by compute_created, not the normal new-chat path.
        let c = &mut self.mobile_pairing.compute;
        c.caps.clear();
        c.next = None;
        c.menu = None;
        if let Some(p) = c.pending.as_mut() { p.cancelled = true; }
        c.confirmed = None;
    }

    pub(crate) fn invalidate_compute(&mut self) {
        let c = &mut self.mobile_pairing.compute;
        c.caps.retain(|cap| cap.link.workspace != self.workspace_id);
        c.next = None;
        c.menu = None;
    }

    fn compute_directory(&self) -> Option<String> {
        if let Some(sid) = self.active_session() {
            return self.threads.iter().chain(self.catalog.summaries()).find(|t| t.session_id == sid)
                .and_then(|t| t.directory.clone()).or_else(|| self.is_neo().then(|| self.cwd.clone()));
        }
        self.new_chat_directory()
    }

    fn refresh_compute(&mut self, now: Instant) {
        let Some(path) = self.compute_directory() else { return };
        let Some(base) = self.device_sources().find(|s| s.id == self.workspace_id) else { return };
        let repo = base.summaries().find(|t| t.directory.as_ref() == Some(&path)).and_then(|t| t.git_repo_key.as_deref())
            .or_else(|| self.mobile_pairing.compute.caps.iter().find(|c| c.link.workspace == self.workspace_id && c.directory == path)?.repo.as_deref());
        if repo.is_some_and(|key| !self.mobile_pairing.policy.project_selected(Feature::Compute, key)) { return; }
        let mut queries = Vec::new();
        for source in self.device_sources() {
            let Some(link) = Link::of(source) else { continue };
            let directory = if source.id == self.workspace_id { path.clone() }
            else if self.is_neo() { source.cwd.to_owned() }
            else {
                let Some(repo) = repo.filter(|r| !r.is_empty()) else { continue };
                let mut paths = source.summaries().filter(|t| t.git_repo_key.as_deref() == Some(repo)).filter_map(|t| t.directory.as_deref());
                let Some(first) = paths.next() else { continue };
                if paths.any(|p| p != first) { continue; }
                first.to_owned()
            };
            if !crate::startup::absolute(&directory) { continue; }
            if self.mobile_pairing.compute.caps.iter().any(|c| c.link == link && c.directory == directory && now.duration_since(c.queried) < Duration::from_secs(15)) { continue; }
            let request_id = uuid::Uuid::new_v4().as_u64_pair().0;
            source.daemon.unwrap().agent(&Request::GetComputeCapabilities { request_id, directory: directory.clone() });
            queries.push((link, directory, request_id));
        }
        let c = &mut self.mobile_pairing.compute;
        c.caps.retain(|cap| cap.queried.elapsed() < Duration::from_secs(60));
        for (link, directory, request) in queries {
            if let Some(old) = c.caps.iter_mut().find(|cap| cap.link == link && cap.directory == directory) {
                old.request = Some(request);
                old.queried = now;
            } else {
                c.caps.push(Capability { link, directory, request: Some(request), queried: now, confirmed: None,
                    repo: None, branch: None, desktop: false, models: Vec::new() });
            }
        }
    }

    pub(super) fn received_capabilities(&mut self, request: u64, directory: String, enabled: bool, desktop: bool,
        branch: Option<String>, repo: Option<String>, models: Vec<String>) -> bool {
        let Some(d) = &self.daemon else { return false };
        let c = &mut self.mobile_pairing.compute;
        let Some(cap) = c.caps.iter_mut().find(|c| c.link.workspace == self.workspace_id && c.link.number == d.link_number
            && c.link.epoch == d.target_epoch() && c.directory == directory && c.request == Some(request)) else { return false };
        cap.request = None;
        cap.confirmed = enabled.then(Instant::now);
        cap.desktop = desktop;
        cap.repo = repo;
        cap.branch = branch;
        cap.models = models;
        c.next = None;
        true
    }

    pub(crate) fn compute_choices(&self) -> Vec<Device> {
        if !self.mobile_pairing.all || !self.mobile_pairing.policy.selected(Feature::Compute) || self.reading_copy() { return vec![]; }
        if self.is_neo() && !self.mobile_pairing.policy.selected(Feature::History) { return vec![]; }
        let c = &self.mobile_pairing.compute;
        let Some(directory) = self.compute_directory() else { return vec![] };
        let selection = &self.composer.selection;
        if selection.model.is_empty() { return vec![]; }
        let Some(base) = c.caps.iter().find(|c| c.link.workspace == self.workspace_id && c.directory == directory
            && c.confirmed.is_some_and(|at| at.elapsed() < Duration::from_secs(30))) else { return vec![] };
        if base.repo.as_ref().is_some_and(|key| !self.mobile_pairing.policy.project_selected(Feature::Compute, key)) { return vec![]; }
        if !self.device_sources().any(|s| Link::of(s).as_ref() == Some(&base.link)) { return vec![]; }
        let mut choices = Vec::<Device>::new();
        for s in self.device_sources() {
            let Some(link) = Link::of(s) else { continue };
            if choices.iter().any(|d| d.link.identity == link.identity) || c.blocked.contains(&link) { continue; }
            let current = link == base.link;
            if !current && (selection.connection_id.is_some() || s.creating()) { continue; }
            if !current && !self.is_neo() && base.repo.as_ref().is_some_and(|key| {
                let mut paths = s.summaries().filter(|t| t.git_repo_key.as_ref() == Some(key)).filter_map(|t| t.directory.as_deref());
                paths.next().is_none_or(|first| paths.any(|path| path != first))
            }) { continue; }
            let mut matching = c.caps.iter().filter(|cap| cap.link == link && cap.desktop
                && cap.confirmed.is_some_and(|at| at.elapsed() < Duration::from_secs(30))
                && (if current { cap.directory == directory } else if self.is_neo() { true } else {
                    base.repo.as_ref().is_some_and(|r| !r.is_empty()) && base.repo == cap.repo
                        && base.branch.is_some() && base.branch == cap.branch
                }) && cap.models.contains(&selection.model));
            let Some(cap) = matching.next() else { continue };
            if matching.next().is_some() { continue; }
            let selected = c.explicit.as_ref().is_some_and(|(w,t,id)| *w == self.workspace_id && *t == self.active_tab().id && *id == link.identity);
            choices.push(Device { link, name: s.name.into(), directory: cap.directory.clone(), local: s.selection.is_none(), selected });
        }
        choices.sort_by_key(|d| (!d.selected, !d.local, Some(&d.link.identity) != c.preferred.as_ref(), d.id() != self.workspace_id));
        choices
    }

    pub(crate) fn choose_compute(&mut self, target: Option<&Device>) {
        self.mobile_pairing.compute.menu = None;
        let Some(d) = target else { self.mobile_pairing.compute.explicit = None; return };
        if !self.compute_choices().iter().any(|v| v.link == d.link && v.directory == d.directory) { return; }
        if self.is_neo() {
            if d.local && d.id() != self.workspace_id { self.request_compute_relay(d.id()); }
            return;
        }
        if self.active_session().is_some() { return; }
        let tab = self.active_tab().id;
        let c = &mut self.mobile_pairing.compute;
        c.preferred = Some(d.link.identity.clone());
        c.explicit = Some((self.workspace_id.clone(), tab, d.link.identity.clone()));
    }

    pub(crate) fn compute_result(&self) -> Option<(&Device, &str)> {
        let (w, tab, target, sid) = self.mobile_pairing.compute.completed.as_ref()?;
        (*w == self.workspace_id && *tab == self.active_tab().id).then_some((target, sid))
    }

    pub(crate) fn open_compute_result(&mut self) {
        let Some((d, sid)) = self.compute_result() else { return };
        let (d, sid) = (d.clone(), sid.to_owned());
        if self.device_sources().any(|s| Link::of(s).as_ref() == Some(&d.link)) && self.select_chat_owner(d.id()) {
            self.mobile_pairing.compute.completed = None;
            self.open_conversation(&sid);
        }
    }

    // The source tab remains the editable draft until the exact target confirms creation.
    pub(crate) fn start_compute(&mut self, text: &str) -> bool {
        if !self.mobile_pairing.all || !matches!(self.active_tab().kind, TabKind::Agent { session: None }) || text.starts_with('/') { return false; }
        let c = &self.mobile_pairing.compute;
        if c.pending.is_some() || c.confirmed.is_some() { return true; }
        let explicit = c.explicit.as_ref().is_some_and(|(w,t,_)| *w == self.workspace_id && *t == self.active_tab().id);
        let choices = self.compute_choices();
        if explicit && !choices.first().is_some_and(|d| d.selected) {
            self.mobile_pairing.compute.explicit = None;
            self.modal = Some(crate::ui::modal::Modal::notice("Device unavailable", "Your draft is unchanged. Choose another device or send again using Automatic."));
            return true;
        }
        let Some(target) = choices.first().filter(|d| d.id() != self.workspace_id).cloned() else {
            if choices.first().is_some_and(|d| d.selected) { self.mobile_pairing.compute.explicit = None; }
            return false;
        };
        if self.composer.selection.agent == "neo" || self.active_tab().draft.pills().any(|(_, id)| id.starts_with("skill:")) {
            self.modal = Some(crate::ui::modal::Modal::notice("Host-specific draft", "Use the original device for this draft."));
            return true;
        }
        if !self.check_attachment_budget(self.active) { return true; }
        let selection = self.composer.selection.clone();
        let request = Request::CreateThread { title: None, directory: Some(target.directory.clone()),
            agent: (!selection.agent.is_empty()).then(|| selection.agent.clone()), model: Some(selection.model.clone()),
            thinking: (!selection.thinking.is_empty()).then(|| selection.thinking.clone()), external_provider: None, connection_id: None };
        if !self.park_compute_target(target.id()) || !self.device_sources().any(|s| Link::of(s).as_ref() == Some(&target.link)) { return true; }
        let tab = self.active_tab().id;
        let link = target.link.clone();
        let attachments = self.attach.pending.get(&tab).into_iter().flatten().map(|f| f.token.clone()).collect();
        self.mobile_pairing.compute.pending = Some(Pending { cancelled: false, target, origin: self.workspace_id.clone(), tab, text: text.into(), selection, attachments, since: Instant::now() });
        self.with_workspace(&link.workspace, |a| a.send_agent(request));
        true
    }

    pub(super) fn compute_created(&mut self, sid: &str, directory: Option<&str>, model: Option<&str>, agent: Option<&str>) -> bool {
        let Some(p) = self.mobile_pairing.compute.pending.as_ref().filter(|p| p.target.id() == self.workspace_id) else { return false };
        let valid = !p.cancelled && self.mobile_pairing.all && self.mobile_pairing.policy.selected(Feature::Compute)
            && !sid.is_empty() && !self.sessions.contains_key(sid)
            && directory == Some(p.target.directory.as_str()) && model.is_none_or(|m| m == p.selection.model)
            && agent.is_none_or(|a| p.selection.agent.is_empty() || a == p.selection.agent)
            && self.device_sources().any(|s| Link::of(s).as_ref() == Some(&p.target.link));
        if !valid {
            let c = &mut self.mobile_pairing.compute;
            c.blocked.push(c.pending.take().unwrap().target.link);
            c.explicit = None;
            self.modal = Some(crate::ui::modal::Modal::notice("Unexpected chat confirmation", "No prompt sent. Check the device, model and project before trying again."));
            return true;
        }
        let pending = self.mobile_pairing.compute.pending.take().unwrap();
        self.mobile_pairing.compute.confirmed = Some((pending, sid.to_owned()));
        true
    }

    fn finish_compute(&mut self, p: Pending, sid: String) {
        if !self.mobile_pairing.all || self.workspace_id != p.origin || self.active_tab().id != p.tab
            || !matches!(self.active_tab().kind, TabKind::Agent { session: None })
            || self.composer.selection != p.selection || self.expanded_composer_text(self.active).trim() != p.text
            || !self.attach.pending.get(&p.tab).into_iter().flatten().map(|f| &f.token).eq(p.attachments.iter())
            || !self.compute_choices().iter().any(|d| d.link == p.target.link && d.directory == p.target.directory) { return; }
        let files = self.attach.pending.remove(&p.tab).unwrap_or_default();
        self.prepare_composer_submit(self.active);
        self.tabs[self.active].draft.clear();
        self.tabs[self.active].pastes.clear();
        self.with_workspace(p.target.id(), |a| {
            let old = std::mem::replace(&mut a.composer.selection, p.selection.clone());
            let session = a.sessions.entry(sid.clone()).or_default();
            session.loaded = true;
            session.selection = Some(p.selection);
            a.send_agent(Request::ResumeStream { session_id: sid.clone() });
            a.submit_prompt_with_files(&sid, p.text, Some(files));
            a.composer.selection = old;
            a.refresh_threads();
        });
        if !self.mobile_pairing.compute.deliveries.contains(&p.target.link) {
            self.mobile_pairing.compute.deliveries.push(p.target.link.clone());
        }
        self.mobile_pairing.compute.completed = Some((p.origin, p.tab, p.target, sid));
        self.mobile_pairing.compute.explicit = None;
    }

    pub(crate) fn compute_tick(&mut self, tx: &mut rune::Tx) -> bool {
        if !self.mobile_pairing.all { return false; }
        if self.mobile_pairing.compute.menu.as_ref().is_some_and(|(w, t)| *w != self.workspace_id || *t != self.active_tab().id
            || self.compute_choices().len() < 2) { self.mobile_pairing.compute.menu = None; }
        let now = Instant::now();
        let mut changed = self.drive_compute_fixture();
        if let Some((p, sid)) = self.mobile_pairing.compute.confirmed.take() { self.finish_compute(p, sid); changed = true; }
        if let Some(p) = &self.mobile_pairing.compute.pending {
            if p.since.elapsed() >= Duration::from_secs(20) || !self.device_sources().any(|s| Link::of(s).as_ref() == Some(&p.target.link)) {
                let c = &mut self.mobile_pairing.compute;
                c.blocked.push(c.pending.take().unwrap().target.link);
                self.modal = Some(crate::ui::modal::Modal::notice("Device did not confirm", "No prompt sent. Your draft is unchanged."));
                changed = true;
            } else { tx.wake_after(Duration::from_secs(20).saturating_sub(p.since.elapsed())); }
        }
        let mut deliveries = std::mem::take(&mut self.mobile_pairing.compute.deliveries);
        deliveries.retain(|link| {
            if !self.workspaces.iter().any(|w| w.id == link.workspace) { return false; }
            if !self.device_sources().any(|s| Link::of(s).as_ref() == Some(link)) { return true; }
            let mut keep = false;
            let parked = self.workspace_id != link.workspace;
            self.with_workspace(&link.workspace, |a| {
                if parked { changed |= a.poll_mobile_outbox(tx, now); }
                keep = a.mobile_outbox.awaiting_delivery();
            });
            keep
        });
        self.mobile_pairing.compute.deliveries = deliveries;
        if self.mobile_pairing.compute.pending.is_some() && self.mobile_pairing.compute.fixture.is_some() {
            tx.wake_after(Duration::ZERO);
        }
        if !self.mobile_pairing.policy.selected(Feature::Compute) { return changed; }
        if self.mobile_pairing.compute.next.is_none_or(|at| at <= now) {
            self.refresh_compute(now);
            self.mobile_pairing.compute.next = Some(now + Duration::from_secs(5));
            changed = true;
        }
        if let Some(at) = self.mobile_pairing.compute.next { tx.wake_after(at.saturating_duration_since(now)); }
        changed
    }
}