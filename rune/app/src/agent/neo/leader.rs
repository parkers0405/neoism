//! Only explicit personal grants participate. Probe without creating, then
//! compare-and-open exactly one session on the winning authenticated link.
use super::{App, Request, Duration, Instant, oneshot};
use neoism_protocol::all_devices::Feature;
use crate::workspace::devices::Source;
use sha2::{Digest, Sha256};

mod drafts;
pub(crate) use drafts::Journal;

#[derive(serde::Serialize, serde::Deserialize)]
pub(crate) struct Owner {
    identity: String,
    session: String,
    #[serde(default)]
    draft_origin: String,
    #[serde(skip)]
    workspace: String,
    #[serde(skip)]
    pub(crate) name: String,
    #[serde(skip)]
    pub(crate) look: neoism_protocol::agent::NeoLook,
}

#[derive(Default, serde::Deserialize)]
struct Answer { status: String, session_id: Option<String>, epoch: Option<u64>, snapshot: Option<serde_json::Value> }

struct Probe {
    workspace: String,
    identity: String,
    link: Option<(u32, u64)>,
    machine: Option<String>,
    request_id: u64,
    answer: Option<Answer>,
    receiver: Option<oneshot::Receiver<Answer>>,
}

pub(crate) struct Resolution {
    probes: Vec<Probe>,
    expected: Option<String>,
    deadline: Instant,
    origin: (String, u64),
    recovery: bool,
    navigate: bool,
    operation: Option<Operation>,
}

#[derive(Clone, Copy)]
enum Operation { Save, Replicate, Relay(u64), Verify(u64) }

#[derive(Default)]
pub(crate) struct Continuity {
    check: bool,
    moved: bool,
    retry: Option<Instant>,
    checkpoint: Option<Instant>,
    copy: Option<oneshot::Receiver<Answer>>,
}

fn pin_path() -> std::path::PathBuf { crate::config::state_dir().join("personal-neo.json") }

impl Owner {
    fn save(&self, previous: Option<&Owner>) -> std::io::Result<()> {
        if std::env::var_os("NEOISM_RUNE_OFFLINE").is_some() { return Ok(()); }
        let path = pin_path();
        let dir = path.parent().unwrap();
        std::fs::create_dir_all(dir)?;
        let lock = std::fs::File::options().create(true).truncate(false).write(true).open(path.with_extension("lock"))?;
        lock.try_lock().map_err(std::io::Error::from)?;
        if let Ok(data) = std::fs::read(&path) {
            let pin: Owner = serde_json::from_slice(&data)?;
            if pin.session != self.session || (pin.identity != self.identity && previous.is_none_or(|p| p.identity != pin.identity)) {
                return Err(std::io::Error::other("Personal owner changed in another window"));
            }
            if pin.identity == self.identity { return Ok(()); }
        } else if previous.is_some() { return Err(std::io::Error::other("Personal pin unavailable")); }
        let mut file = tempfile::NamedTempFile::new_in(dir)?;
        serde_json::to_writer(&mut file, self)?;
        file.as_file().sync_all()?;
        file.persist(path).map_err(|e| e.error)?;
        Ok(())
    }
}

impl Source<'_> {
    fn personal_scope(self) -> bool {
        match self.selection {
            None => !cfg!(target_os = "ios"),
            Some(c) => c.auth_token.as_ref().is_some_and(|token| !token.is_empty())
                && c.paired_workspace.is_none() && crate::device_pair::is_session(&c.endpoint)
                && url::Url::parse(&c.endpoint).is_ok_and(|u| u.path() == crate::device_pair::SESSION),
        }
    }

    // A local pin never stores an invitation or a bearer credential. The digest
    // is only a lookup key; the connected transport still authorizes every open.
    pub(crate) fn identity(self) -> String {
        let Some(c) = self.selection else { return "local".into() };
        let mut digest = Sha256::new();
        digest.update(c.endpoint.as_bytes());
        digest.update([0]);
        digest.update(c.auth_token.as_deref().unwrap_or_default().as_bytes());
        format!("{:x}", digest.finalize())
    }

    pub(crate) fn personal_ready(self) -> bool {
        if !self.online || !self.personal_scope() { return false; }
        let Some(daemon) = self.daemon else { return std::env::var_os("NEOISM_RUNE_OFFLINE").is_some(); };
        match (self.selection, daemon.http_target()) {
            (None, None) => true,
            (Some(c), Some(t)) => c.endpoint == t.url && c.auth_token == t.auth_token,
            _ => false,
        }
    }

    fn probe(self, expected: Option<String>, wake: Option<rune::Waker>) -> Option<Probe> {
        self.resolve(expected, None, wake)
    }

    fn resolve(self, expected: Option<String>, handoff: Option<(&'static str, String)>, wake: Option<rune::Waker>) -> Option<Probe> {
        if !self.personal_ready() { return None; }
        let request_id = uuid::Uuid::new_v4().as_u64_pair().0;
        let mut probe = Probe { workspace: self.id.into(), identity: self.identity(), machine: self.host_id.map(str::to_owned),
            link: self.daemon.map(|d| (d.link_number, d.target_epoch())), request_id, receiver: None, answer: None };
        if let Some(mode @ ("epoch" | "relay" | "saved")) = self.preview_resolution
            && std::env::var_os("NEOISM_RUNE_OFFLINE").is_some() && self.daemon.is_some_and(|d| d.link_number == 0) {
            let op = handoff.as_ref().map_or("verify", |(op, _)| *op);
            let (status, epoch) = match op {
                "replicate" | "saved" => ("copied", 4),
                "relay" if mode == "epoch" => ("ready", 6),
                _ => ("ready", 5),
            };
            eprintln!("[compute] personal {op} expected={expected:?} status={status} epoch={epoch}");
            probe.answer = Some(Answer { snapshot: (op == "saved").then(|| serde_json::json!({"id":expected,"turns":[
                {"id":"a", "parent":null,"text":"What changed in the navigation?"},
                {"id":"b", "parent":"a", "text":"The project title now stays on one line."}]})),
                session_id: expected, status: status.into(), epoch: Some(epoch) });
            return Some(probe);
        }
        let Some(daemon) = self.daemon else {
            // Isolated native scenes have no socket. Use their actual preloaded session.
            let id = self.personal_id.map(str::to_owned);
            let status = match (self.preview_resolution, expected.as_deref()) {
                (Some("moved"), _) => "moved",
                (Some("primary"), None) => "primary",
                (Some("busy"), _) => "busy",
                (_, Some(_)) if expected == id => "ready",
                (_, None) if id.is_some() => "existing",
                _ => "empty",
            };
            eprintln!("[personal fixture] {} expected={expected:?} response={status} id={id:?}", self.name);
            probe.answer = Some(Answer { status: status.into(), session_id: id, ..Default::default() });
            return Some(probe);
        };
        if let Some(c) = self.selection {
            if handoff.is_some() { return None; }
            let target = daemon.http_target().filter(|t| t.url == c.endpoint && t.auth_token == c.auth_token)?;
            daemon.paired_prompt(crate::daemon::Family::Agent, target, Request::ResolveNeo { request_id, expected });
        } else {
            let daemon = daemon.clone();
            let (tx, rx) = oneshot::channel();
            std::thread::Builder::new().name("rune-neo-resolve".into()).spawn(move || {
                let answer = tokio::runtime::Builder::new_current_thread().enable_all().build().ok().and_then(|runtime| runtime.block_on(async {
                    let (mut url, token) = daemon.neo_endpoint(None).ok()?;
                    url.path_segments_mut().ok()?.pop_if_empty().extend(["v2", "neo", "resolve"]);
                    let client = reqwest::Client::builder().timeout(Duration::from_secs(15)).redirect(reqwest::redirect::Policy::none()).build().ok()?;
                    let mut body = serde_json::json!({"expected":expected});
                    if let Some((op, source)) = handoff { body["handoff"] = serde_json::json!({"op":op, "source":source}); }
                    let request = client.post(url).json(&body);
                    let request = if let Some(token) = token { request.bearer_auth(token) } else { request };
                    request.send().await.ok()?.error_for_status().ok()?.json::<Answer>().await.ok()
                }));
                let _ = tx.send(answer.unwrap_or(Answer { status: "pending".into(), ..Default::default() }));
                if let Some(wake) = wake { wake(); }
            }).ok()?;
            probe.receiver = Some(rx);
        }
        Some(probe)
    }
}

impl Resolution {
    fn successor(&self, session: &str) -> Option<&Probe> {
        let mut owners = self.probes.iter().filter(|p| p.answer.as_ref().is_some_and(|a|
            a.status == "primary" && a.session_id.as_deref() == Some(session)));
        let first = owners.next()?;
        owners.next().is_none().then_some(first)
    }

    fn winner(&self) -> Option<(&Probe, String)> {
        let mut existing = Vec::new();
        let mut empty = Vec::new();
        for p in &self.probes {
            let a = p.answer.as_ref()?;
            match (a.status.as_str(), a.session_id.as_deref()) {
                ("existing" | "primary", Some(id)) if !id.is_empty() => existing.push((a.status != "primary", id, p)),
                ("empty", None) => empty.push(p),
                _ => return None,
            }
        }
        existing.sort_by_key(|(ordinary, id, _)| (*ordinary, *id));
        if let Some(&(ordinary, id, p)) = existing.first() {
            if existing.iter().skip(1).any(|(other, sid, _)| !*other || (*other == ordinary && *sid == id)) { return None; }
            return Some((p, id.into()));
        }
        let mut machines = std::collections::HashSet::new();
        if empty.len() > 1 && empty.iter().any(|p| p.machine.as_deref().is_none_or(|id| id.is_empty() || !machines.insert(id))) { return None; }
        Some((empty.into_iter().min_by_key(|p| &p.machine)?, String::new()))
    }
}

impl App {
    pub(crate) fn leader_source(&self) -> Option<Source<'_>> {
        if let Some(owner) = &self.mobile_pairing.leader {
            let parked = self.workspaces.iter().any(|entry| entry.id == owner.workspace);
            return self.device_sources().filter(|s| s.personal_scope() && s.identity() == owner.identity
                && (!parked || s.id == owner.workspace)
                && s.personal_id.is_none_or(|id| id == owner.session))
                .min_by_key(|s| (s.id != owner.workspace, !s.has_tab(&owner.session), !s.online));
        }
        self.device_sources().filter(|s| s.personal_scope()).min_by_key(|s| (
            !s.personal_id.is_some_and(|id| s.has_tab(id)), s.selection.is_some(), s.host, s.id,
        ))
    }

    pub(crate) fn preview_leader(&mut self, id: &str, pin: bool) {
        if std::env::var_os("NEOISM_RUNE_OFFLINE").is_none() { return; }
        self.neo.id = Some(id.into());
        if pin {
            let owner = self.device_sources().find(|s| s.id == self.workspace_id && s.personal_scope()).map(|s| Owner {
                identity: s.identity(), session: id.into(), draft_origin: s.identity(), workspace: s.id.into(), name: s.neo.into(), look: s.look,
            });
            self.mobile_pairing.leader = owner;
        }
    }

    fn load_pin(&mut self) {
        if self.mobile_pairing.leader_loaded { return; }
        self.mobile_pairing.leader_loaded = true;
        if std::env::var_os("NEOISM_RUNE_OFFLINE").is_some() { return; }
        let data = match std::fs::read(pin_path()) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return,
            result => result.unwrap_or_default(),
        };
        // Damaged or unreadable pins are not permission to create a new history.
        self.mobile_pairing.leader = Some(serde_json::from_slice::<Owner>(&data).ok()
            .filter(|pin| !pin.session.is_empty() && !pin.identity.is_empty()).unwrap_or_else(|| Owner {
            identity: String::new(), session: String::new(), draft_origin: String::new(), workspace: String::new(),
            name: "Neo".into(), look: Default::default(),
        }));
    }

    pub(super) fn request_leader(&mut self) {
        self.close_copy();
        self.load_pin();
        if let Some(r) = &mut self.mobile_pairing.resolution {
            r.navigate = true;
            r.origin = (self.workspace_id.clone(), self.tabs[self.active].id);
            return;
        }
        self.start_resolution(true);
    }

    fn start_resolution(&mut self, navigate: bool) {
        let expected = self.mobile_pairing.leader.as_ref().map(|o| o.session.clone());
        if expected.is_some() && (self.mobile_pairing.continuity.moved || !self.leader_source().is_some_and(Source::personal_ready)) {
            if !self.scan_successors(navigate) && navigate { crate::shells::chat_first::open_systems(self, false); }
            return;
        }
        let mut sources = Vec::<Source>::new();
        if expected.is_some() {
            if let Some(s) = self.leader_source() { sources.push(s); }
        } else {
            for s in self.device_sources().filter(|s| s.personal_scope()) {
                if let Some(prev) = sources.iter_mut().find(|p| p.host == s.host) {
                    if (!prev.online && s.online) || (!prev.personal_id.is_some_and(|id| prev.has_tab(id))
                        && s.personal_id.is_some_and(|id| s.has_tab(id))) { *prev = s; }
                } else { sources.push(s); }
            }
        }
        if sources.is_empty() || sources.iter().any(|s| !s.personal_ready()) {
            crate::shells::chat_first::open_systems(self, false);
            return;
        }
        let Some(probes) = sources.into_iter().map(|s| s.probe(expected.clone(), self.waker.clone())).collect::<Option<Vec<_>>>()
            else { return self.neo_error("Reconnect the personal device to resume Neo.".into()); };
        self.mobile_pairing.resolution = Some(Resolution { probes, expected, deadline: Instant::now() + Duration::from_secs(25),
            recovery: false, navigate, operation: None, origin: (self.workspace_id.clone(), self.active_tab().id) });
    }

    fn scan_successors(&mut self, navigate: bool) -> bool {
        let Some(owner) = &self.mobile_pairing.leader else { return false };
        if owner.session.is_empty() || owner.identity.is_empty() { return false; }
        let mut seen = std::collections::HashSet::new();
        let probes: Vec<_> = self.device_sources().filter(|s| s.personal_ready() && s.identity() != owner.identity && seen.insert(s.identity()))
            .filter_map(|s| s.probe(None, self.waker.clone())).collect();
        if probes.is_empty() { return navigate && self.read_saved_personal(); }
        self.mobile_pairing.resolution = Some(Resolution { probes, expected: None, recovery: true, navigate, operation: None,
            deadline: Instant::now() + Duration::from_secs(20), origin: (self.workspace_id.clone(), self.active_tab().id) });
        true
    }

    pub(crate) fn personal_link_changed(&mut self) {
        if !self.mobile_pairing.all { return; }
        let Some(o) = &self.mobile_pairing.leader else { return };
        if o.workspace == self.workspace_id || o.workspace.is_empty() {
            self.mobile_pairing.continuity.check = true;
            self.mobile_pairing.continuity.checkpoint = None;
            self.mobile_pairing.continuity.retry = None;
            self.mobile_pairing.resolution = None;
        }
    }

    fn checkpoint_owner(&mut self, tx: &mut rune::Tx) {
        if !self.mobile_pairing.policy.selected(Feature::History) { return; }
        if cfg!(target_os = "ios") || self.mobile_pairing.continuity.check || self.mobile_pairing.continuity.moved { return; }
        let Some(owner) = &self.mobile_pairing.leader else { return };
        if owner.identity == "local" || owner.workspace.is_empty() { return; }
        let now = Instant::now();
        if let Some(at) = self.mobile_pairing.continuity.checkpoint && at > now { tx.wake_after(at - now); return; }
        if !self.leader_source().is_some_and(|s| s.personal_ready() && s.selection.is_some()) { return; }
        let result = self.device_sources().find(|s| s.selection.is_none() && s.daemon.is_some() && s.personal_ready())
            .and_then(|s| s.resolve(Some(owner.session.clone()), Some(("replicate", owner.identity.clone())), None));
        let delay = Duration::from_secs(45);
        self.mobile_pairing.continuity.copy = result.and_then(|p| p.receiver);
        self.mobile_pairing.continuity.checkpoint = Some(now + delay);
        tx.wake_after(delay);
    }

    pub(crate) fn receive_neo_resolution(&mut self, request: u64, status: String, session_id: Option<String>) -> bool {
        let Some(resolution) = &mut self.mobile_pairing.resolution else { return false };
        let Some(probe) = resolution.probes.iter_mut().find(|p| p.workspace == self.workspace_id && p.request_id == request
            && p.link == self.daemon.as_ref().map(|d| (d.link_number, d.target_epoch())) && p.answer.is_none()) else { return false };
        probe.answer = Some(Answer { status, session_id, ..Default::default() });
        true
    }

    pub(crate) fn poll_leader(&mut self, tx: &mut rune::Tx) -> bool {
        self.load_pin();
        if self.mobile_pairing.resolution.is_none() && let Some(owner) = &self.mobile_pairing.leader {
            let active = self.is_neo() && self.active_session().as_deref() == Some(&owner.session)
                && (owner.workspace.is_empty() || self.workspace_id == owner.workspace);
            if self.mobile_pairing.continuity.check || owner.workspace.is_empty() || !self.workspaces.iter().any(|w| w.id == owner.workspace) {
                let now = Instant::now();
                if let Some(at) = self.mobile_pairing.continuity.retry && at > now { tx.wake_after(at-now); return false; }
                self.mobile_pairing.continuity.retry = Some(now + Duration::from_secs(20));
                self.start_resolution(false);
                if let Some(r) = &mut self.mobile_pairing.resolution { r.navigate = active; }
                tx.wake_after(Duration::from_secs(20));
            } else { self.checkpoint_owner(tx); }
        }
        let Some(mut resolution) = self.mobile_pairing.resolution.take() else { return false };
        if resolution.origin.0 != self.workspace_id || resolution.origin.1 != self.active_tab().id { resolution.navigate = false; }
        for p in &mut resolution.probes {
            if let Some(rx) = &mut p.receiver && let Ok(answer) = rx.try_recv() { p.answer = Some(answer); }
        }
        if resolution.probes.iter().any(|p| p.answer.is_none()) && Instant::now() < resolution.deadline {
            tx.wake_after(resolution.deadline.saturating_duration_since(Instant::now()));
            self.mobile_pairing.resolution = Some(resolution);
            return false;
        }
        let navigate = resolution.navigate;
        let allow_saved = resolution.recovery && resolution.operation.is_none();
        if !self.complete_resolution(resolution, tx) && navigate {
            if allow_saved && self.read_saved_personal() { return true; }
            self.neo_error("Personal Neo is pending. Reconnect the original personal devices and try again. No conversation was substituted.".into());
        }
        true
    }

    fn complete_resolution(&mut self, resolution: Resolution, tx: &mut rune::Tx) -> bool {
        let current = |p: &Probe| self.device_sources().find(|s| s.id == p.workspace && s.personal_ready()
            && s.identity() == p.identity && p.link == s.daemon.map(|d| (d.link_number, d.target_epoch())));
        if resolution.probes.iter().any(|p| current(p).is_none()) { return false; }
        if resolution.expected.is_none() {
            let choice = if resolution.recovery {
                self.mobile_pairing.leader.as_ref().and_then(|o| resolution.successor(&o.session).map(|p| (p, o.session.clone())))
            } else { resolution.winner() };
            let Some((winner, expected)) = choice else { return false };
            let Some(probe) = current(winner).and_then(|s| s.probe(Some(expected.clone()), self.waker.clone())) else { return false };
            self.mobile_pairing.resolution = Some(Resolution { probes: vec![probe], expected: Some(expected), ..resolution });
            tx.wake_after(Duration::ZERO);
            return true;
        }
        let Some(p) = resolution.probes.first() else { return false };
        if let Some(op) = resolution.operation {
            let Some(answer) = &p.answer else { return false };
            let Some(owner) = &self.mobile_pairing.leader else { return false };
            if answer.session_id.as_ref() != Some(&owner.session) || p.identity != "local" { return false; }
            match op {
                Operation::Save => {
                    if !self.mobile_pairing.policy.selected(Feature::History) { return false; }
                    let Some(snapshot) = answer.snapshot.as_ref().filter(|s| s["id"].as_str() == Some(&owner.session)) else { return false };
                    if !resolution.navigate || answer.status != "copied" { return false; }
                    return self.show_personal_snapshot(snapshot);
                }
                Operation::Replicate => {
                    let Some(epoch) = answer.epoch.filter(|_| answer.status == "copied") else { return false };
                    if !resolution.navigate || !self.can_relay_compute() { return false; }
                    return self.personal_operation(Operation::Relay(epoch), &p.workspace);
                }
                Operation::Relay(epoch) => {
                    if answer.status != "ready" || epoch.checked_add(1).is_none_or(|e| Some(e) != answer.epoch) { return false; }
                    self.mobile_pairing.continuity.moved = true;
                    self.mobile_pairing.continuity.check = true;
                    return self.personal_operation(Operation::Verify(epoch + 1), &p.workspace);
                }
                Operation::Verify(epoch) => if answer.epoch.is_some_and(|n| n != epoch) { return false; },
            }
        }
        if !resolution.recovery && let Some(o) = &self.mobile_pairing.leader && p.identity == o.identity
            && p.answer.as_ref().is_some_and(|a| a.status == "moved" && a.session_id.as_ref() == Some(&o.session)) {
            self.mobile_pairing.continuity.moved = true;
            self.mobile_pairing.continuity.check = true;
            self.mobile_pairing.continuity.retry = Some(Instant::now() + Duration::from_secs(20));
            tx.wake_after(Duration::ZERO);
            return self.scan_successors(resolution.navigate);
        }
        let Some(answer) = p.answer.as_ref().filter(|a| a.status == "ready") else { return false };
        let Some(id) = answer.session_id.as_deref().filter(|id| !id.is_empty()) else { return false };
        let Some(s) = current(p) else { return false };
        if resolution.expected.as_deref().is_some_and(|old| !old.is_empty() && old != id)
            || s.personal_id.is_some_and(|old| old != id) { return false; }
        let previous = self.mobile_pairing.leader.as_ref();
        if previous.is_some_and(|o| o.session != id || (!resolution.recovery && p.identity != o.identity)) { return false; }
        let draft_origin = previous.map_or_else(|| p.identity.clone(), |o| if o.draft_origin.is_empty() { o.identity.clone() } else { o.draft_origin.clone() });
        let owner = Owner { identity: p.identity.clone(), session: id.into(), workspace: p.workspace.clone(), draft_origin,
            name: s.neo.into(), look: s.look };
        if owner.save(previous).is_err() { return false; }
        let handoff = previous.is_some_and(|old| old.identity != owner.identity);
        if handoff { self.save_personal_before_handoff(); }
        self.mobile_pairing.continuity = Default::default();
        self.mobile_pairing.leader = Some(owner);
        if !resolution.navigate { return true; }
        self.close_copy();
        if !self.select_chat_owner(&p.workspace) { return false; }
        self.neo.target = self.daemon.as_ref().and_then(|d| d.http_target());
        self.neo.workspace = self.workspace_id.clone();
        self.neo.id = Some(id.into());
        self.open_neo_session(id);
        self.restore_identity_draft();
        if handoff { self.refresh_transcript(id); }
        tx.wake_after(Duration::ZERO);
        true
    }

    pub(crate) fn can_send_to_leader(&self) -> bool {
        !self.mobile_pairing.continuity.check && !self.mobile_pairing.continuity.moved && self.mobile_pairing.resolution.is_none()
            && self.mobile_pairing.leader.as_ref().is_some_and(|o| o.workspace == self.workspace_id
            && self.active_session().as_deref() == Some(&o.session))
            && self.leader_source().is_some_and(|s| s.personal_ready())
    }

    pub(crate) fn can_relay_compute(&self) -> bool {
        !cfg!(target_os = "ios") && self.can_send_to_leader() && self.server.remote()
            && self.composer.outbox.is_empty() && !self.mobile_outbox.awaiting_delivery() && self.active_session().is_some_and(|id| self.sessions.get(&id)
                .is_some_and(|s| !s.streaming && s.pending_prompts.is_empty() && s.queued_prompts == 0 && !s.compacting))
            && self.compute_choices().iter().any(|d| d.local)
    }

    pub(crate) fn request_compute_relay(&mut self, id: &str) {
        if self.can_relay_compute() { self.personal_operation(Operation::Replicate, id); }
    }

    fn read_saved_personal(&mut self) -> bool {
        let Some(id) = self.device_sources().find(|s| s.selection.is_none() && s.personal_ready()).map(|s| s.id.to_owned()) else { return false };
        self.personal_operation(Operation::Save, &id)
    }

    fn personal_operation(&mut self, op: Operation, id: &str) -> bool {
        if !matches!(op, Operation::Verify(_)) && !self.mobile_pairing.policy.selected(Feature::History) { return false; }
        let Some(o) = &self.mobile_pairing.leader else { return false };
        if cfg!(target_os = "ios") || o.identity == "local" || o.identity.is_empty() || o.session.is_empty() { return false; }
        let handoff = match op {
            Operation::Save => Some(("saved", o.identity.clone())),
            Operation::Replicate => Some(("replicate", o.identity.clone())),
            Operation::Relay(epoch) => Some(("relay", format!("{}:{epoch}", o.identity))),
            Operation::Verify(_) => None,
        };
        let expected = Some(o.session.clone());
        let probe = self.device_sources().find(|s| s.id == id && s.selection.is_none() && s.personal_ready() && s.daemon.is_some())
            .and_then(|s| s.resolve(expected.clone(), handoff, self.waker.clone()));
        let Some(probe) = probe else { return false };
        self.mobile_pairing.resolution = Some(Resolution { expected, probes: vec![probe], operation: Some(op), recovery: true,
            deadline: Instant::now() + Duration::from_secs(25), navigate: true, origin: (self.workspace_id.clone(), self.active_tab().id) });
        true
    }
}