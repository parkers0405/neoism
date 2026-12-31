//! Workspace workflow catalog and inspection over the daemon's Agent v2 HTTP proxy.
use crate::{app::App, daemon, ui::theme::rgb};
use rune::{Color, El, Key, KeyEvent, ScrollSpec, TextEdit, Tx, col, el, row, text};
use serde::Deserialize;
use std::time::Duration;
use tokio::sync::oneshot;
mod dashboard;
mod automations;
mod create;
pub(crate) use create::{automation_menu, schedule_modal};
pub(crate) use automations::{page, sidebar};

const PLUGIN: &str = "dev.neoism.workflows";
const LIST: &str = "workflow-list";
const MAX_BODY: usize = 8 * 1024 * 1024;

#[derive(Default, Deserialize)]
struct Catalog {
    workflows: Vec<Workflow>,
    diagnostics: Vec<Diagnostic>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Diagnostic {
    source_path: String,
    message: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Workflow {
    #[serde(skip)]
    project: Option<String>,
    #[serde(skip)]
    last: Option<RunSummary>,
    definition: Definition,
    source_path: String,
    active: bool,
    source_hash: Option<String>,
    source_origin: Option<String>,
    can_edit: Option<bool>,
    #[serde(default)]
    can_activate: bool,
    #[serde(rename = "activationID")]
    activation_id: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Operation { Activate, Delete, History, Pause, Run, Source, Update }

impl Operation {
    pub(crate) fn label(self) -> &'static str {
        match self { Self::Activate => "Activate", Self::Delete => "Delete", Self::History => "History", Self::Pause => "Pause", Self::Run => "Run now", Self::Source => "Open source", Self::Update => "Edit" }
    }
}

#[derive(Clone, PartialEq, Eq, serde::Serialize)]
struct Command { operation: Operation, id: String, revision: String, source: String, origin: Option<String>, #[serde(skip)] project: Option<String> }

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RunSummary { id: String, status: String, created: u64, finished_at: Option<u64> }

impl RunSummary {
    fn summary(&self) -> String {
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_millis();
        let minutes = now.saturating_sub(self.created as u128) / 60_000;
        let age = match minutes { 0 => "just now".into(), 1..=59 => format!("{minutes}m ago"), 60..=1439 => format!("{}h ago", minutes / 60), _ => format!("{}d ago", minutes / 1440) };
        format!("{} · {age}", self.status)
    }
}

enum Reply { Catalog(Catalog), History(String, Vec<RunSummary>), Activated(String, String), Paused(String), Accepted(String), Source(String), Drafted(String), Deleted(Command) }

#[derive(Deserialize)]
struct Definition {
    conversation: Option<serde_json::Value>,
    id: String,
    name: String,
    prompt: String,
    directory: Option<String>,
    agent: Option<String>,
    skill: Option<String>,
    model: Option<Model>,
    schedule: Schedule,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Model { provider_id: String, id: String }

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Schedule {
    frequency: String,
    #[serde(default = "default_interval")]
    interval: u32,
    timezone: String,
    cron: Option<String>,
    at: Option<String>,
    date: Option<String>,
    time: Option<String>,
    weekdays: Option<Vec<String>>,
    month_day: Option<u32>,
    minute: Option<u32>,
}

fn default_interval() -> u32 { 1 }

impl Schedule {
    fn label(&self) -> String {
        let mut parts = vec![if self.interval > 1 {
            format!("{} (every {})", self.frequency, self.interval)
        } else { self.frequency.clone() }];
        parts.extend([&self.cron, &self.at, &self.date, &self.time].into_iter().flatten().cloned());
        if let Some(days) = &self.weekdays { if !days.is_empty() { parts.push(days.join(", ")); } }
        if let Some(day) = self.month_day { parts.push(format!("day {day}")); }
        if let Some(minute) = self.minute { parts.push(format!("minute {minute:02}")); }
        parts.push(self.timezone.clone());
        parts.join(" · ")
    }
}

impl Workflow {
    fn versioned(&self) -> bool {
        self.source_hash.as_deref().is_some_and(|hash| !hash.trim().is_empty())
    }

    // local-prompt updates require the source origin as well as the revision.
    fn editable(&self) -> bool {
        self.can_edit != Some(false)
            && self.project.as_ref().is_none_or(|root| std::path::Path::new(&self.source_path).starts_with(root))
            && self.versioned() && !self.source_path.trim().is_empty()
            && self.source_origin.as_deref().is_some_and(|origin| !origin.trim().is_empty())
            && create::supports_schedule(&self.definition.schedule)
    }

    fn status(&self) -> &'static str {
        if !self.editable() { return "Read-only"; }
        if self.active { "Active" }
        else if self.activation_id.is_some() { "Paused" }
        else { "Inactive" }
    }
}

async fn fetch_catalog(base: (url::Url, Option<String>)) -> Result<Catalog, String> {
    match fetch(base, None).await? { Reply::Catalog(catalog) => Ok(catalog), _ => unreachable!() }
}

async fn fetch(base: (url::Url, Option<String>), command: Option<Command>) -> Result<Reply, String> {
    request(base, command, None).await
}

async fn request(base: (url::Url, Option<String>), command: Option<Command>, draft: Option<serde_json::Value>) -> Result<Reply, String> {
    let project = command.as_ref().and_then(|c| c.project.clone());
    scoped_request(base, project.as_deref(), command, draft).await
}

async fn scoped_request(base: (url::Url, Option<String>), project: Option<&str>, command: Option<Command>, draft: Option<serde_json::Value>) -> Result<Reply, String> {
        let (mut url, token) = base;
        if !matches!(url.host_str(), Some("127.0.0.1" | "[::1]" | "localhost")) {
            return Err("Workflows are available only on the local daemon.".into());
        }
        let mut path = url.path_segments_mut().map_err(|_| "Invalid workflow endpoint")?;
        let endpoint = match (project.is_some(), command.is_some() || draft.is_some()) {
            (true, true) => "local-project-prompt", (true, false) => "local-project-catalog",
            (false, true) => "local-prompt", (false, false) => "local-catalog",
        };
        path.extend(["v2", "plugins", PLUGIN, endpoint]);
        drop(path);
        let client = reqwest::Client::builder().no_proxy().redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(125)).build().map_err(|_| "Could not start the workflow client")?;
        let mut request = if let Some(definition) = &draft {
            let mut payload = match &command {
                Some(cmd) if cmd.operation == Operation::Update && definition["id"] == cmd.id => serde_json::to_value(cmd).map_err(|_| "Invalid workflow update")?,
                Some(_) => return Err("Invalid workflow update".into()),
                None => serde_json::json!({"operation":"draft"}),
            };
            payload["definition"] = definition.clone();
            client.post(url).header("content-type", "application/json").body(payload.to_string())
        } else if let Some(command) = &command {
            client.post(url).header("content-type", "application/json").body(serde_json::to_vec(command).map_err(|_| "Invalid workflow request")?)
        } else { client.get(url) };
        if let Some(root) = project { request = request.header("x-neoism-workflow-project", root); }
        if let Some(token) = token { request = request.bearer_auth(token); }
        let mut response = request.header("accept", "application/json").send().await
            .map_err(|e| if e.is_timeout() { "Workflow request timed out." } else { "Could not reach the daemon's workflow API." })?;
        let status = response.status();
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|_| "Could not read the workflow response.")? {
            if chunk.len() > MAX_BODY - body.len() { return Err("The workflow response is too large.".into()); }
            body.extend_from_slice(&chunk);
        }
        if !status.is_success() {
            let parsed = serde_json::from_slice::<serde_json::Value>(&body).ok();
            if status == reqwest::StatusCode::FORBIDDEN
                && parsed.as_ref().and_then(|v| v["code"].as_str()) == Some("auth.hosted_route_forbidden")
            {
                return Err("403: This Agent does not allow workflows through the workspace daemon. The workspace proxy needs backend support for Workflow access.".into());
            }
            let message = parsed.as_ref().and_then(|v| v["message"].as_str().or_else(|| v["error"]["message"].as_str()))
                .or_else(|| std::str::from_utf8(&body).ok().filter(|s| !s.trim_start().starts_with(['<', '{'])))
                .filter(|s| !s.trim().is_empty())
                .unwrap_or(if status.as_u16() == 404 { "Workspace or Workflows API not available" } else { "Workflow request rejected" });
            return Err(format!("{}: {}", status.as_u16(), message.trim().chars().take(350).collect::<String>()));
        }
        let invalid = || "Invalid response from the Workflows API.".to_owned();
        if let Some(definition) = draft {
            let value: serde_json::Value = serde_json::from_slice(&body).map_err(|_| invalid())?;
            return value["id"].as_str().filter(|id| definition["id"] == *id).map(|id| Reply::Drafted(id.into())).ok_or_else(invalid);
        }
        let Some(command) = command else { return serde_json::from_slice(&body).map(Reply::Catalog).map_err(|_| invalid()); };
        let value: serde_json::Value = serde_json::from_slice(&body).map_err(|_| invalid())?;
        match command.operation {
            Operation::Delete if value["deleted"] == true && value["id"] == command.id => Ok(Reply::Deleted(command)),
            Operation::Activate if value["active"] == true => value["activationID"].as_str().map(|id| Reply::Activated(command.id, id.into())).ok_or_else(invalid),
            Operation::History => serde_json::from_value(value["runs"].clone()).map(|runs| Reply::History(command.id, runs)).map_err(|_| invalid()),
            Operation::Pause if value["active"] == false => Ok(Reply::Paused(command.id)),
            Operation::Run => value["runID"].as_str().map(|id| Reply::Accepted(id.to_owned())).ok_or_else(invalid),
            Operation::Source => value["path"].as_str().map(|path| Reply::Source(path.to_owned())).ok_or_else(invalid),
            _ => Err(invalid()),
        }
}

pub struct Panel {
    forward_detail: bool,
    forward_draft: Option<Box<create::Draft>>,
    new_draft: Option<Box<create::Draft>>,
    hover: Option<usize>,
    edit_from_list: bool,
    draft: Option<create::Draft>,
    last_runs: Option<oneshot::Receiver<Vec<(usize, RunSummary)>>>,
    all: bool,
    inspecting: bool,
    workspace: String,
    root: String,
    pub query: TextEdit,
    catalog: Option<Catalog>,
    selected: usize,
    pending: Option<oneshot::Receiver<Result<Reply, String>>>,
    mutation_pending: bool,
    confirmation: Option<Command>,
    history: Option<(String, Vec<RunSummary>)>,
    notice: Option<String>,
    error: Option<String>,
}

impl Panel {
    pub(crate) fn has_page_step(&self, forward: bool) -> bool {
        if forward { self.forward_detail || self.forward_draft.is_some() } else { self.inspecting || self.draft.is_some() }
    }

    pub(crate) fn mutation_pending(&self) -> bool { self.mutation_pending }

    pub(crate) fn can_step(&self, forward: bool) -> bool {
        !self.mutation_pending && (!forward || self.forward_detail || self.forward_draft.is_some())
    }

    pub(crate) fn step_inside(&mut self, forward: bool) -> bool {
        if !self.can_step(forward) { return false; }
        if forward {
            if self.forward_detail {
                self.forward_detail = false;
                self.inspecting = true;
            } else {
                self.inspecting = self.inspecting || self.edit_from_list;
                self.draft = self.forward_draft.take().map(|d| *d);
            }
        } else if let Some(draft) = self.draft.take() {
            self.forward_draft = Some(Box::new(draft));
            if self.edit_from_list { self.inspecting = false; }
        } else if self.inspecting {
            self.inspecting = false;
            self.forward_detail = true;
        } else { return false; }
        true
    }

    fn new(app: &App) -> Self {
        Self { forward_detail: false, forward_draft: None, new_draft: None, hover: None, edit_from_list: false, draft: None, last_runs: None, all: app.conversations_dashboard(), inspecting: false,
            workspace: app.workspace_id.clone(), root: app.cwd.clone(), query: TextEdit::default(),
            catalog: None, selected: 0, pending: None, mutation_pending: false, confirmation: None, history: None, notice: None, error: None }
    }

    fn matching(&self) -> Vec<&Workflow> {
        let query = self.query.text.trim().to_lowercase();
        self.catalog.iter().flat_map(|c| &c.workflows).filter(|w| {
            query.is_empty() || w.definition.name.to_lowercase().contains(&query) || w.definition.id.to_lowercase().contains(&query)
        }).collect()
    }

    fn apply(&mut self, reply: Result<Catalog, String>) {
        match reply {
            Ok(catalog) => {
                let previous = self.matching().get(self.selected).map(|w| (w.project.clone(), w.definition.id.clone()));
                self.catalog = Some(catalog);
                self.selected = self.matching().iter().position(|w| previous.as_ref().is_some_and(|(project,id)| project == &w.project && id == &w.definition.id)).unwrap_or(0);
            }
            Err(error) => self.error = Some(error),
        }
    }

    fn command(&self, operation: Operation) -> Option<Command> {
        let matching = self.matching();
        let workflow = matching.get(self.selected)?;
        if matches!(operation, Operation::Update | Operation::Delete) {
            if !workflow.editable() || (workflow.project.is_some() && !self.all) { return None; }
        } else if workflow.project.is_some() || !workflow.versioned() { return None; }
        Some(Command { operation, id: workflow.definition.id.clone(), revision: format!("sha256:{}", workflow.source_hash.as_deref()?), source: workflow.source_path.clone(), origin: workflow.source_origin.clone(), project: workflow.project.clone() })
    }
}

impl App {
    pub fn open_workflows(&mut self) {
        self.page_forward = Default::default();
        let mut panel = Panel::new(self);
        if !self.server.remote() && let Some(old) = self.automation_cache.take()
            && old.workspace == panel.workspace && old.root == panel.root && old.all == panel.all {
            panel.catalog = old.catalog;
        }
        self.workflows = Some(panel);
        self.workflow_request();
    }

    fn workflow_request(&mut self) {
        self.workflow_send(None);
    }

    fn workflow_send(&mut self, command: Option<Command>) {
        self.workflow_submit(command, None);
    }

    fn workflow_submit(&mut self, command: Option<Command>, draft: Option<serde_json::Value>) {
        self.submit_to_panel(false, command, draft);
    }

    fn submit_to_panel(&mut self, parked: bool, command: Option<Command>, draft: Option<serde_json::Value>) {
        let target = if parked { self.chat_navigation.automations.as_deref() } else { self.workflows.as_ref() };
        let all = target.is_some_and(|p| p.all) && command.is_none() && draft.is_none();
        let roots = if all && !self.server.remote() {
            self.project_rows().into_iter().filter_map(|r| r.value.strip_prefix("project:").map(str::to_owned))
                .filter(|path| path != &self.cwd).collect()
        } else { Vec::new() };
        let Some(panel) = (if parked { self.chat_navigation.automations.as_deref_mut() } else { self.workflows.as_mut() }) else { return };
        if panel.pending.is_some() || panel.workspace != self.workspace_id || panel.root != self.cwd { return; }
        panel.error = None;
        panel.notice = None;
        if self.server.remote() {
            panel.error = Some("Workflows are available only on the local daemon.".into());
            return;
        }
        let Some(daemon) = self.daemon.as_ref().filter(|_| self.workspace_ready && self.pending_cd.is_none()) else {
            panel.error = Some("Workspace connection is not ready. Refresh after it connects.".into());
            return;
        };
        let target = daemon.http_target();
        let workspace = panel.workspace.clone();
        let wake = self.waker.clone();
        let mutation = draft.is_some() || command.as_ref().is_some_and(|command| matches!(command.operation, Operation::Activate | Operation::Delete | Operation::Pause | Operation::Run));
        let (mut send, receive) = oneshot::channel();
        let (mut summaries, last_runs) = oneshot::channel();
        if command.is_none() && !mutation { panel.last_runs = Some(last_runs); }
        match std::thread::Builder::new().name("rune-workflows".into()).spawn(move || {
            let mut history = None;
            let result = daemon::agent_http_endpoint(target.as_ref(), &workspace).and_then(|base| {
                let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().map_err(|_| "Could not start the workflow client")?;
                runtime.block_on(async {
                    if mutation { return request(base, command, draft).await; }
                    tokio::select! {
                        result = async {
                            if command.is_some() { return fetch(base, command).await; }
                            let mut catalog = match fetch_catalog(base.clone()).await {
                                Ok(catalog) => catalog,
                                Err(message) if !roots.is_empty() => Catalog {
                                    workflows: vec![], diagnostics: vec![Diagnostic { source_path: "Current workspace".into(), message }],
                                },
                                Err(message) => return Err(message),
                            };
                            history = Some((base.clone(), automations::history_commands(&catalog)));
                            dashboard::append(&mut catalog, roots, base).await;
                            Ok(Reply::Catalog(catalog))
                        } => result,
                        () = send.closed() => Err("Workflow request cancelled.".into()),
                    }
                })
            });
            if send.send(result).is_err() { return; }
            if let Some(wake) = &wake { wake(); }
            if let Some((base, commands)) = history && !commands.is_empty()
                && let Ok(runtime) = tokio::runtime::Builder::new_current_thread().enable_all().build() {
                runtime.block_on(async {
                    tokio::select! {
                        runs = automations::last_runs(commands, base) => {
                            if summaries.send(runs).is_ok() && let Some(wake) = wake { wake(); }
                        }
                        () = summaries.closed() => {}
                    }
                });
            }
        }) {
            Ok(_) => { panel.pending = Some(receive); panel.mutation_pending = mutation; },
            Err(_) => panel.error = Some("Could not start the workflow worker.".into()),
        }
    }

    pub fn poll_workflows(&mut self) -> bool {
        if let Some(panel) = &self.workflows {
            if !self.chat_chrome.show_automations && !panel.mutation_pending {
                if self.active_tab().kind == crate::tabs::TabKind::Automations {
                    if panel.draft.is_some() || panel.forward_draft.is_some() { return false; }
                    self.close_tab(self.active);
                    return true;
                }
                self.workflows = None;
                return true;
            }
            if self.pending_cd.is_none() && self.workspace_ready && panel.workspace == self.workspace_id
                && (panel.root != self.cwd || panel.all != self.conversations_dashboard()) {
                self.open_workflows();
                return true;
            }
        }
        // A split can keep the catalog or a pending save visible while another
        // tab owns input. Drain the same receiver without taking keyboard focus.
        let parked = self.workflows.is_none();
        let Some(panel) = self.workflows.as_mut().or(self.chat_navigation.automations.as_deref_mut()) else { return false };
        if panel.workspace != self.workspace_id || panel.root != self.cwd {
            if parked { return false; }
            self.workflows = None;
            return true;
        }
        let Some(pending) = &mut panel.pending else {
            let Some(rx) = &mut panel.last_runs else { return false };
            match rx.try_recv() {
                Ok(rows) => {
                    panel.last_runs = None;
                    if let Some(catalog) = &mut panel.catalog {
                        for (i, run) in rows { catalog.workflows[i].last = Some(run); }
                    }
                    return true;
                }
                Err(oneshot::error::TryRecvError::Closed) => panel.last_runs = None,
                Err(_) => {}
            }
            return false;
        };
        let reply = match pending.try_recv() {
            Ok(reply) => reply,
            Err(oneshot::error::TryRecvError::Empty) => return false,
            Err(oneshot::error::TryRecvError::Closed) => Err("The workflow worker stopped unexpectedly.".into()),
        };
        panel.pending = None;
        let mutation = std::mem::take(&mut panel.mutation_pending);
        match reply {
            Ok(Reply::Deleted(command)) => {
                panel.last_runs = None;
                if let Some(catalog) = &mut panel.catalog {
                    catalog.workflows.retain(|w| w.project != command.project || w.source_path != command.source);
                }
                panel.draft = None;
                panel.inspecting = false;
                panel.edit_from_list = false;
                panel.history = None;
                panel.selected = 0;
                self.submit_to_panel(parked, None, None);
                if let Some(panel) = self.workflows.as_mut().or(self.chat_navigation.automations.as_deref_mut()) {
                    panel.notice = Some(format!("Deleted {}. Run history kept.", command.id));
                }
            }
            Ok(Reply::Drafted(id)) => {
                let direct = panel.draft.as_ref().is_some_and(|draft| draft.operator_only());
                panel.draft = None;
                if panel.inspecting {
                    panel.last_runs = None;
                    panel.catalog = None;
                    panel.selected = 0;
                    panel.inspecting = false;
                    panel.edit_from_list = false;
                }
                self.submit_to_panel(parked, None, None);
                if let Some(panel) = self.workflows.as_mut().or(self.chat_navigation.automations.as_deref_mut()) { panel.notice = Some(if direct {
                    format!("Saved .neoism/workflows/{id}.md for operator review. Not active.")
                } else { format!("Saved {id} as a paused automation.") }); }
            }
            Ok(Reply::Catalog(catalog)) => {
                panel.history = None;
                panel.apply(Ok(catalog));
            }
            Ok(Reply::History(id, runs)) => panel.history = Some((id, runs)),
            Ok(Reply::Activated(id, activation)) => {
                if let Some(workflow) = panel.catalog.as_mut().and_then(|c| c.workflows.iter_mut().find(|w| w.definition.id == id)) {
                    workflow.active = true;
                    workflow.activation_id = Some(activation);
                }
                panel.notice = Some("Workflow activated for this source revision".into());
            }
            Ok(Reply::Paused(id)) => {
                if let Some(workflow) = panel.catalog.as_mut().and_then(|c| c.workflows.iter_mut().find(|w| w.definition.id == id)) { workflow.active = false; }
                panel.notice = Some("Workflow paused".into());
            }
            Ok(Reply::Accepted(id)) => panel.notice = Some(format!("Run accepted · {id}")),
            Ok(Reply::Source(path)) => {
                if !path.is_empty() && std::path::Path::new(&path).components().all(|p| matches!(p, std::path::Component::Normal(_))) {
                    if parked {
                        panel.notice = Some(format!("Source: {path}"));
                        return true;
                    }
                    self.workflows = None;
                    self.open_file(&path, None);
                } else { panel.error = Some("Invalid workspace source path".into()); }
            }
            Err(error) => panel.error = Some(if mutation && panel.draft.is_none() { format!("{error} Check History before retrying.") } else { error }),
        }
        true
    }

    fn close_workflows(&mut self) {
        if self.workflows.as_ref().is_some_and(|panel| panel.mutation_pending) { return; }
        if let Some(mut panel) = self.workflows.take() && panel.catalog.is_some() {
            panel.pending = None;
            panel.last_runs = None;
            panel.history = None;
            panel.draft = None;
            self.automation_cache = Some(panel);
        }
    }

    pub(crate) fn run_automation_action(&mut self, root: &str, source: &str, revision: &str, op: Operation) {
        let Some(panel) = &self.workflows else { return };
        if panel.inspecting && panel.root == root && self.cwd == root && self.pending_cd.is_none()
            && panel.command(op).is_some_and(|cmd| cmd.source == source && cmd.revision == revision) {
            self.workflow_operation(op);
        }
    }

    fn workflow_operation(&mut self, operation: Operation) {
        if operation == Operation::Delete { return; } // Only the editor confirmation can delete.
        let Some(panel) = self.workflows.as_mut().filter(|panel| panel.pending.is_none() && panel.draft.is_none()) else { return };
        let Some(command) = panel.command(operation) else { return };
        if operation == Operation::Update {
            if !panel.inspecting || self.server.remote() || self.pending_cd.is_some()
                || panel.workspace != self.workspace_id || panel.root != self.cwd { return; }
            panel.forward_draft = None;
            panel.forward_detail = false;
            panel.draft = create::Draft::existing(&panel.matching()[panel.selected].definition, command);
            panel.error = panel.draft.is_none().then(|| "This schedule cannot be edited here.".into());
            panel.notice = None;
            return;
        }
        if !matches!(operation, Operation::Activate | Operation::Pause | Operation::Run) { self.workflow_send(Some(command)); return; }
        let label = operation.label();
        let name = panel.matching()[panel.selected].definition.name.clone();
        let effect = match operation {
            Operation::Activate => "Enables the schedule for this exact prompt revision. A source change requires confirmation again.",
            Operation::Pause => "Stops future scheduled runs. Already-started runs are unaffected.",
            _ => "Runs this exact prompt revision once without enabling a schedule.",
        };
        panel.confirmation = Some(command);
        use crate::ui::modal::{Action, Button, Modal};
        self.modal = Some(Modal { title: format!("{label}: {name}?"), body: effect.into(), selected: 0,
            buttons: vec![Button { label: "Cancel".into(), key: "Esc".into(), action: Action::Close },
                Button { label: label.into(), key: String::new(), action: Action::Workflow(operation) }] });
    }

    pub fn confirm_workflow_operation(&mut self, operation: Operation) {
        let Some(panel) = self.workflows.as_mut() else { return };
        let Some(command) = panel.confirmation.take().filter(|c| c.operation == operation) else { return };
        if self.server.remote() || self.pending_cd.is_some() || panel.workspace != self.workspace_id
            || panel.root != self.cwd || panel.pending.is_some() || panel.command(operation).as_ref() != Some(&command)
            || (operation == Operation::Delete && panel.draft.as_ref().and_then(|d| d.original.as_ref()) != panel.command(Operation::Update).as_ref()) {
            panel.error = Some("Automation changed. Reopen it before continuing.".into());
            return;
        }
        self.workflow_send(Some(command));
    }

    pub fn workflows_key(&mut self, event: &KeyEvent, tx: &mut Tx) -> bool {
        if event.mods.ctrl || event.mods.alt || event.mods.logo || event.mods.cmd { return false; }
        let Some(panel) = &mut self.workflows else { return false };
        if panel.draft.is_some() {
            if event.key == Key::Escape && panel.dismiss_options() { return true; }
            if event.key == Key::Escape { self.cancel_automation(); return true; }
            return false;
        }
        match event.key {
            Key::Escape if panel.inspecting => { panel.step_inside(false); }
            Key::Enter if !panel.inspecting => { let index = panel.selected; self.open_automation_row(index); }
            Key::Escape if self.tabs[self.active].kind == crate::tabs::TabKind::Automations => self.close_tab(self.active),
            Key::Escape => self.close_workflows(),
            Key::Up | Key::Down if !panel.inspecting => {
                let count = panel.matching().len();
                panel.selected = if event.key == Key::Up { panel.selected.saturating_sub(1) }
                    else { (panel.selected + 1).min(count.saturating_sub(1)) };
                if count > 0 { tx.scroll_into_view(format!("workflow-row:{}", panel.selected)); }
            }
            _ => return false,
        }
        true
    }
}

fn button(app: &App, label: &'static str, enabled: bool, press: impl Fn(&mut App) + 'static) -> El {
    let (p, s) = (app.pal, app.ty.scale());
    let button = el().key(format!("workflow-button:{label}")).h(28.0 * s).px(9.0 * s).center().radius(6.0 * s).fill(rgb(p.surface))
        .child(text(label).font(app.ty.sans(12.0, 500.0)).color(rgb(if enabled { p.fg } else { p.muted })));
    if enabled { button.hover(rgb(p.hover)).cursor(rune::Cursor::Pointer).on_press(press) } else { button }
}

fn display_source<'a>(root: &str, source: &'a str) -> &'a str {
    std::path::Path::new(source).strip_prefix(root).ok()
        .and_then(std::path::Path::to_str).filter(|path| !path.is_empty()).unwrap_or(source)
}

pub fn view(app: &App) -> El {
    let Some(panel) = &app.workflows else { return el() };
    let (p, s) = (app.pal, app.ty.scale());
    let width = (820.0 * s).min((app.window[0] - 24.0).max(1.0));
    let height = (434.0 * s).min((app.window[1] - 36.0).max(1.0));
    let busy = panel.pending.is_some();
    let matching = panel.matching();
    let caption = |value: String| text(value).font(app.ty.chat_sized(12.0)).color(rgb(p.dim)).wrap().w_full();
    let header = row().w_full().px(14.0 * s).py(10.0 * s).gap(8.0 * s).center_y()
        .border_sides([0.0, 0.0, 1.0, 0.0], rgb(p.border))
        .child(col().grow(1.0).shrink().min_w(0.0).gap(2.0 * s)
            .child(text("Workflows").font(app.ty.sans(16.0, 600.0)).color(rgb(p.fg)))
            .child(text(panel.root.clone()).font(app.ty.sized(11.0)).color(rgb(p.dim)).truncate()))
        .child(button(app, "Refresh", !busy, App::workflow_request))
        .child(button(app, "Close", !panel.mutation_pending, App::close_workflows));

    let filter = rune::text_input(&panel.query, app.ty.chat_sized(13.0)).key("workflow-filter").autofocus()
        .placeholder("Filter workflows…", rgb(p.dim)).color(rgb(p.fg)).w_full()
        .on_edit(|a: &mut App| &mut a.workflows.as_mut().expect("workflow panel open").query)
        .on_input_change(|a: &mut App, tx: &mut Tx| {
            if let Some(panel) = &mut a.workflows { panel.selected = 0; }
            tx.scroll_to(LIST, 0.0, 0.0);
        })
        .on_input_key(|a: &mut App, e, tx| {
            if a.modal.is_some() { return crate::ui::modal::keys(a, e, tx); }
            a.workflows_key(e, tx)
        });
    let mut list = col().key(LIST).w_full().grow(1.0).shrink().min_h(0.0).padding(6.0 * s).gap(3.0 * s)
        .scroll(ScrollSpec { stick_bottom: false });
    if let Some(catalog) = &panel.catalog {
        if matching.is_empty() {
            let label = if catalog.workflows.is_empty() { "No workflows in this workspace" } else { "No matching workflows" };
            list = list.child(caption(label.into()).padding(5.0 * s));
        }
        for (i, w) in matching.iter().enumerate() {
            list = list.child(col().key(format!("workflow-row:{i}")).w_full().h(42.0 * s).px(9.0 * s).justify_center().radius(6.0 * s)
                .fill(if i == panel.selected { rgb(p.hover) } else { Color::TRANSPARENT })
                .hover(rgb(p.hover)).cursor(rune::Cursor::Pointer)
                .child(text(w.definition.name.clone()).font(app.ty.sans(13.0, 600.0)).color(rgb(p.fg)).truncate())
                .child(text(w.status()).font(app.ty.chat_sized(11.0)).color(rgb(if w.active { p.green } else { p.dim })))
                .on_press(move |a: &mut App| { if let Some(panel) = &mut a.workflows { panel.selected = i; } }));
        }
        for d in &catalog.diagnostics {
            list = list.child(col().w_full().min_w(0.0).padding(5.0 * s)
                .child(text(display_source(&panel.root, &d.source_path)).font(app.ty.chat_sized(12.0)).color(rgb(p.yellow)).truncate())
                .child(caption(d.message.clone()).color(rgb(p.yellow))));
        }
    }
    let left = col().w((290.0 * s).min(width * 0.38)).h_full().border_sides([0.0, 1.0, 0.0, 0.0], rgb(p.border))
        .child(row().mx(8.0 * s).mt(8.0 * s).h(30.0 * s).px(8.0 * s).center_y().radius(6.0 * s).fill(rgb(p.surface)).child(filter))
        .child(list);

    let detail = detail(app, panel);
    let (message, color) = match (busy, &panel.error) {
        (true, _) => ("Loading workflows…".into(), p.dim),
        (_, Some(message)) => (message.clone(), p.red),
        _ => (panel.notice.clone().unwrap_or_else(|| "Workspace prompt workflows   ·   ↑↓ Inspect   ·   Esc Close".into()), p.dim),
    };
    let card = col().key("workflows-panel").w(width).h(height).radius(12.0 * s).clip_rounded(12.0 * s)
        .fill(rgb(p.bg)).border(1.0, rgb(p.border)).preserve_focus_on_press(true).on_press(|_: &mut App| {})
        .child(header)
        .child(row().w_full().grow(1.0).shrink().min_h(0.0).child(left).child(detail))
        .child(col().w_full().px(14.0 * s).py(7.0 * s).border_sides([1.0, 0.0, 0.0, 0.0], rgb(p.border))
            .child(caption(message).color(rgb(color))));
    let card = if app.modal.is_none() && app.attach.preview.is_none() {
        card.modal(true, App::close_workflows).on_key(App::workflows_key)
    } else { card.disabled(true) };
    col().key("workflows-scrim").pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0)).center()
        .fill(Color::BLACK.alpha(0.35)).on_press(|a: &mut App| a.close_workflows()).child(card)
}

fn detail(app: &App, panel: &Panel) -> El {
    let (p, s) = (app.pal, app.ty.scale());
    let busy = panel.pending.is_some();
    let matching = panel.matching();
    let caption = |value: String| text(value).font(app.ty.chat_sized(12.0)).color(rgb(p.dim)).wrap().w_full();
    let mut detail = col().grow(1.0).shrink().min_h(0.0).min_w(0.0).padding(12.0 * s);
    if let Some(w) = matching.get(panel.selected) {
        let d = &w.definition;
        let mut title = row().w_full().center_y().child(text(d.name.clone()).font(app.ty.sans(17.0, 600.0)).color(rgb(p.fg)).wrap().grow(1.0).shrink().min_w(0.0));
        if let Some(command) = panel.command(Operation::Source) {
            let mut actions = Vec::new();
            if w.editable() && !app.server.remote() { actions.push(Operation::Update); }
            actions.push(Operation::Source);
            if w.active && w.activation_id.is_some() { actions.push(Operation::Pause); }
            else if w.can_activate && w.source_origin.is_some() { actions.push(Operation::Activate); }
            if d.directory.is_none() && d.skill.is_none() { actions.push(Operation::Run); }
            title = title.child(el().key("automation-more").label("Automation actions").role("button")
                .w(32.0*s).h(26.0*s).radius(6.0*s).center().hover(rgb(p.hover)).cursor(rune::Cursor::Pointer)
                .child(text("•••").font(app.ty.sans(14.0,600.0)).color(rgb(p.dim)))
                .on_layout(|a: &mut App, rect| { a.rects.insert("automation-more".into(), rect); })
                .on_press(move |a: &mut App| a.automation_menu(command.source.clone(), command.revision.clone(), actions.clone())).disabled(busy));
        }
        let mut info = col().key(format!("workflow-detail:{}", d.id)).w_full().grow(1.0).shrink().min_h(0.0).gap(8.0 * s)
            .padding(12.0 * s).radius(8.0 * s).border(1.0, rgb(p.border)).scroll(ScrollSpec { stick_bottom: false })
            .child(title)
            .child(caption(format!("{} · {}", d.id, w.status())))
            .child(caption(format!("Schedule   {}", d.schedule.label())))
            .child(caption(format!("Source   {}", display_source(w.project.as_deref().unwrap_or(&panel.root), &w.source_path))))
            .child(caption(format!("Directory   {}", d.directory.as_deref().or(w.project.as_deref()).unwrap_or("Workspace root"))));
        if let Some(root) = &w.project {
            info = info.child(caption(format!("Open {root} to run or view history.")));
        }
        if let Some(agent) = &d.agent { info = info.child(caption(format!("Agent   {agent}"))); }
        if let Some(id) = d.conversation.as_ref().filter(|v| v["mode"] != "new").and_then(|v| v["sessionId"].as_str()) {
            let title = app.threads.iter().find(|t| t.session_id == id).map_or(id, |t| t.title.as_str());
            info = info.child(caption(format!("Conversation   {title}")));
        }
        if let Some(skill) = &d.skill { info = info.child(caption(format!("Skill   {skill}"))); }
        if let Some(model) = &d.model { info = info.child(caption(format!("Model   {}/{}", model.provider_id, model.id))); }
        info = info.child(col().w_full().gap(4.0 * s).pt(8.0 * s).border_sides([1.0, 0.0, 0.0, 0.0], rgb(p.border))
            .child(text("Prompt").font(app.ty.sans(12.0, 600.0)).color(rgb(p.dim)))
            .child(crate::ui::markdown_field::rendered(app, "workflow-detail", &d.prompt)));
        if let Some((_, runs)) = panel.history.as_ref().filter(|(id, _)| id == &d.id) {
            info = info.child(caption("Run history".into()));
            if runs.is_empty() { info = info.child(caption("No runs recorded.".into())); }
            for run in runs {
                let duration = run.finished_at.and_then(|end| end.checked_sub(run.created))
                    .map(|ms| format!(" · {:.1}s", ms as f64 / 1000.0)).unwrap_or_default();
                info = info.child(caption(format!("{}{duration}\n{}", run.summary(), run.id)));
            }
        }
        detail = detail.child(info);
    } else {
        detail = detail.child(caption(if panel.catalog.is_some() { "Select a workflow to inspect it." } else { "Workflow details will appear here." }.into()));
    }
    detail
}

const FIXTURE: &str = r#"{
    "workflows": [
    {"definition":{"id":"daily-summary","name":"Daily summary","agent":"build","prompt":"Summarize yesterday’s **changes** and draft a short handoff for the team.\n- Include `git log` highlights.\n- Do not modify files.","schedule":{"frequency":"daily","interval":1,"time":"09:00","timezone":"America/New_York"}},"active":true,"activationID":"daily-summary-activation","sourcePath":".neoism/workflows/daily-summary.md","sourceHash":"fixture-daily","sourceOrigin":"fixture-origin"},
        {"definition":{"id":"weekly-review","name":"Weekly review","prompt":"Summarize this week’s merged changes and list follow-ups.","schedule":{"frequency":"weekly","interval":1,"weekdays":["fri"],"time":"14:30","timezone":"UTC"}},"active":false,"activationID":"weekly-review-activation","sourcePath":".neoism/workflows/weekly-review.md"}
    ], "diagnostics": []
}"#;

pub fn scene(app: &mut App) {
    let mut panel = Panel::new(app);
    panel.apply(Ok(serde_json::from_str(FIXTURE).expect("workflow scene")));
    let catalog = panel.catalog.as_mut().unwrap();
    for (id, name, frequency, interval) in [("issue-triage", "Issue triage", "event", 1), ("build-check", "Build check", "hourly", 2)] {
        catalog.workflows.push(serde_json::from_value(serde_json::json!({
            "definition": {"id": id, "name": name, "prompt": "Review changes and summarize any issues.",
                "schedule": {"frequency": frequency, "interval": interval, "timezone": "UTC"}},
            "sourcePath": format!(".neoism/workflows/{id}.md"), "active": false
        })).unwrap());
    }
    if !cfg!(target_os = "ios") {
        app.chat_navigation.automations = Some(Box::new(panel));
        app.open_management_tab(crate::tabs::TabKind::Automations);
    } else { app.workflows = Some(panel); }
}

pub fn detail_scene(app: &mut App) {
    app.inspect_automation(0);
    if let Some(panel) = &mut app.workflows {
        panel.error = None;
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_millis() as u64;
        panel.history = Some(("daily-summary".into(), vec![RunSummary {
            id: "daily-summary-001".into(), status: "Completed".into(), created: now-300_000, finished_at: Some(now-287_500),
        }]));
    }
}

pub fn design_scene(app: &mut App, layout: u8) {
    app.draft_automation();
    app.workflows.as_mut().unwrap().draft.as_mut().unwrap().preview(layout);
}

pub fn edit_scene(app: &mut App) {
    app.open_automation_row(0);
}

pub fn delete_scene(app: &mut App) {
    edit_scene(app);
    app.ask_delete_automation();
}

pub fn project_scene(app: &mut App) {
    app.conv_all = true;
    let panel = app.workflows.as_mut().unwrap();
    panel.all = true;
    let row = &mut panel.catalog.as_mut().unwrap().workflows[1];
    row.project = Some("/projects/Field Notes".into());
    row.source_path = "/projects/Field Notes/.agent/workflow/review.md".into();
    row.source_hash = Some("weekly-content".into());
    row.source_origin = Some("weekly-file".into());
    row.definition.schedule.time = Some("2:30:15 PM".into());
    app.open_automation_row(1);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(not(target_os = "ios"))]
    #[test]
    fn parked_automation_reply_preserves_skills_input() {
        let mut app = App::new_surface(String::new());
        scene(&mut app);
        let (send, receive) = oneshot::channel();
        let panel = app.workflows.as_mut().unwrap();
        panel.pending = Some(receive);
        panel.mutation_pending = true;
        app.open_management_tab(crate::tabs::TabKind::Skills);
        app.new_skill();
        assert!(send.send(Ok(Reply::Paused("daily-summary".into()))).is_ok());
        assert!(app.poll_workflows());
        assert!(app.workflows.is_none());
        assert!(app.skills_page().unwrap().skill_form.is_some());
        let panel = app.chat_navigation.automations.as_deref().unwrap();
        assert!(!panel.mutation_pending && panel.pending.is_none());
        assert!(!panel.catalog.as_ref().unwrap().workflows[0].active);
    }

    #[test]
    fn inspect_other_project_in_place() {
        let mut app = App::new_surface(String::new());
        scene(&mut app);
        let cwd = app.cwd.clone();
        let panel = app.workflows.as_mut().unwrap();
        panel.catalog.as_mut().unwrap().workflows[1].project = Some("/projects/other".into());
        panel.history = Some(("weekly-review".into(), vec![]));
        app.inspect_automation(1);
        assert_eq!(app.cwd, cwd);
        assert!(app.pending_cd.is_none());
        let panel = app.workflows.as_ref().unwrap();
        assert!(panel.inspecting && panel.selected == 1);
        assert!(panel.history.is_none() && panel.pending.is_none());
        assert!(panel.command(Operation::Run).is_none());
    }

    #[tokio::test]
    #[cfg(unix)]
    async fn project_click_during_refresh_and_scoped_delete() {
        use tokio::{io::{AsyncReadExt, AsyncWriteExt}, net::TcpListener};
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap().join("Field Notes");
        let source = root.join(".agent/workflow/different.md");
        std::fs::create_dir_all(source.parent().unwrap()).unwrap();
        let root = root.to_str().unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = (url::Url::parse(&format!("http://{}/agent/workspaces/studio", listener.local_addr().unwrap())).unwrap(), Some("synthetic".to_owned()));
        let server = async {
            for endpoint in ["GET local-project-catalog", "POST local-project-prompt"] {
                let (method, route) = endpoint.split_once(' ').unwrap();
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut headers = Vec::new();
                while !headers.ends_with(b"\r\n\r\n") { headers.push(stream.read_u8().await.unwrap()); }
                let headers = String::from_utf8(headers).unwrap();
                assert!(headers.starts_with(&format!("{method} /agent/workspaces/studio/v2/plugins/{PLUGIN}/{route} HTTP/1.1")));
                assert!(headers.contains(&format!("x-neoism-workflow-project: {root}\r\n")));
                let reply = if method == "GET" {
                    serde_json::json!({"diagnostics":[],"workflows":[{"definition":{"name":"Project report","id":"daily-summary","prompt":"Review notes",
                        "schedule":{"frequency":"weekly","timezone":"local","weekdays":["Friday"],"time":"2:15:10 PM"}},
                        "active":false,"activationID":"paused","writable":false,"canEdit":true,"sourcePath":source,"sourceHash":"other","sourceOrigin":"project-file"}]})
                } else {
                    let len = headers.lines().find_map(|l| l.strip_prefix("content-length: ")?.parse().ok()).unwrap();
                    let mut body = vec![0;len];
                    stream.read_exact(&mut body).await.unwrap();
                    assert_eq!(serde_json::from_slice::<serde_json::Value>(&body).unwrap(), serde_json::json!({
                        "operation":"delete","id":"daily-summary","source":source,"revision":"sha256:other","origin":"project-file"}));
                    serde_json::json!({"id":"daily-summary","deleted":true})
                }.to_string();
                stream.write_all(format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{reply}",reply.len()).as_bytes()).await.unwrap();
            }
        };
        let client = async {
            let mut app = App::new_surface(String::new());
            app.window = [1050.0,720.0];
            app.chat_chrome.show_automations = true;
            app.conv_all = true;
            scene(&mut app);
            let cwd = app.cwd.clone();
            let panel = app.workflows.as_mut().unwrap();
            let catalog = panel.catalog.as_mut().unwrap();
            catalog.workflows.truncate(1);
            dashboard::append(catalog, vec![root.to_owned()], base.clone()).await;
            let (refresh, pending) = oneshot::channel();
            panel.pending = Some(pending);
            let mut rt = rune::Runtime::new(app, |a: &App, _: &mut rune::Cx<App>| col().w_full().h_full()
                .child(page(a, a.workflows.as_ref().unwrap(), 1050.0).w_full().h_full()).child(crate::ui::modal::view(a)),
                (1050.0,720.0), rune::Env::default());
            let click = |rt: &mut rune::Runtime<App>, key: &str| {
                for _ in 0..20 { rt.frame(0.016); }
                let (x,y) = rt.find(key).unwrap_or_else(|| panic!("Missing {key}"));
                rt.pointer_down(x,y);
                rt.pointer_up(x,y);
                rt.frame(0.016);
            };
            click(&mut rt, "workflow-row:1");
            assert!(refresh.is_closed() && rt.find("automation-input:Name").is_some());
            assert!(rt.find("automation-input:Prompt").is_some() && rt.find("automation-schedule").is_some());
            click(&mut rt, "automation-delete");
            let modal = rt.state.modal.as_ref().unwrap();
            assert!(modal.body.contains("Project report") && modal.body.contains(root));
            let command = rt.state.workflows.as_ref().unwrap().confirmation.clone().unwrap();
            // Change the pinned row after opening the dialog. Actual confirmation
            // must reject this before even attempting the offline connection.
            let row = &mut rt.state.workflows.as_mut().unwrap().catalog.as_mut().unwrap().workflows[1];
            row.source_hash = Some("replacement".into());
            for _ in 0..20 { rt.frame(0.016); }
            let [x,y,w,h] = rt.elements().iter().filter(|e| !e.exiting && e.text.as_deref() == Some("Delete"))
                .max_by(|a,b| a.rect[1].total_cmp(&b.rect[1])).unwrap().rect;
            rt.pointer_down(x+w/2.0,y+h/2.0);
            rt.pointer_up(x+w/2.0,y+h/2.0);
            rt.frame(0.016);
            let panel = rt.state.workflows.as_mut().unwrap();
            assert!(rt.state.modal.is_none() && panel.editing_draft() && panel.pending.is_none());
            assert!(panel.error.as_deref().unwrap().contains("changed"));
            panel.catalog.as_mut().unwrap().workflows[1].source_hash = Some("other".into());
            panel.error = None;
            let reply = request(base, Some(command), None).await;
            let (tx,rx) = oneshot::channel();
            let panel = rt.state.workflows.as_mut().unwrap();
            panel.pending = Some(rx);
            panel.mutation_pending = true;
            assert!(tx.send(reply).is_ok());
            assert!(rt.state.poll_workflows());
            let panel = rt.state.workflows.as_ref().unwrap();
            assert!(!panel.editing_draft() && !panel.inspecting);
            assert_eq!(panel.matching().len(),1);
            assert_eq!(panel.matching()[0].definition.name,"Daily summary");
            assert_eq!(rt.state.cwd,cwd);
            assert!(rt.state.pending_cd.is_none());
        };
        tokio::time::timeout(Duration::from_secs(5), async { tokio::join!(server,client) }).await.unwrap();
    }

    #[tokio::test]
    async fn workspace_proxy_contract() {
        use tokio::{io::{AsyncReadExt, AsyncWriteExt}, net::TcpListener};
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let target = daemon::Target {
            url: format!("ws://{}/prefix/session/?ignored=yes", listener.local_addr().unwrap()),
            auth_token: Some("master".into()), pairing_token: None,
        };
        let mut app = App::new();
        scene(&mut app);
        let panel = app.workflows.as_mut().unwrap();
        for (status, body) in [
            ("200 OK", FIXTURE),
            ("403 Forbidden", r#"{"code":"auth.hosted_route_forbidden","message":"This global credential or configuration route is unavailable in hosted mode"}"#),
        ] {
            let server = async {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut raw = Vec::new();
                while !raw.ends_with(b"\r\n\r\n") { raw.push(stream.read_u8().await.unwrap()); }
                let raw = String::from_utf8(raw).unwrap();
                assert_eq!(raw.lines().next().unwrap(), format!("GET /prefix/agent/workspaces/my%2Fworkspace/v2/plugins/{PLUGIN}/local-catalog HTTP/1.1"));
                assert!(raw.to_lowercase().contains("\r\nauthorization: bearer master\r\n"));
                assert!(!raw.to_lowercase().contains("x-neoism-directory:"));
                let response = format!("HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
                stream.write_all(response.as_bytes()).await.unwrap();
            };
            let base = daemon::agent_http_endpoint(Some(&target), "my/workspace").unwrap();
            let (_, reply) = tokio::time::timeout(Duration::from_secs(3), async { tokio::join!(server, fetch_catalog(base)) }).await.unwrap();
            panel.apply(reply);
            match status {
                "403 Forbidden" => assert!(panel.error.as_ref().unwrap().contains("does not allow workflows through the workspace daemon")),
                _ => assert_eq!(panel.matching().len(), 2),
            }
        }
    }

    #[test]
    fn palette_filter_inspect_and_dismiss() {
        use rune::{Cx, Env, Runtime};
        let mut app = App::new();
        app.window = [1000.0, 650.0];
        app.open_picker(crate::palette::Mode::Commands);
        let mut rt = Runtime::new(app, |a: &App, _: &mut Cx<App>| col().w_full().h_full()
            .child(crate::palette::view(a)).child(view(a)).child(crate::ui::context::menu_view(a)).child(crate::ui::modal::view(a)), (1000.0, 650.0), Env::new(true, 1.0));
        rt.on_key = Some(crate::keys::on_key);
        fn settle(rt: &mut Runtime<App>) { for _ in 0..30 { rt.frame(1.0 / 120.0); } }
        fn key(rt: &mut Runtime<App>, key: Key) {
            rt.key(KeyEvent { key, mods: Default::default() });
            settle(rt);
        }
        settle(&mut rt);
        key(&mut rt, Key::Text("workflows".into()));
        key(&mut rt, Key::Enter);
        assert!(rt.state.workflows.as_ref().unwrap().error.is_some(), "opening offline must be recoverable, not an empty catalog");
        rt.update(|a, _| scene(a));
        settle(&mut rt);
        key(&mut rt, Key::Down);
        assert!(rt.elements().iter().any(|e| e.key.as_deref() == Some("workflow-detail:weekly-review") && !e.exiting));
        key(&mut rt, Key::Text("daily".into()));
        assert_eq!(rt.state.workflows.as_ref().unwrap().matching().len(), 1);
        rt.update(|a, _| a.inspect_automation(0));
        settle(&mut rt);
        let (x, y) = rt.find("automation-more").unwrap();
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        settle(&mut rt);
        assert!(rt.state.context.is_some());
        let [x, y, w, h] = rt.elements().into_iter()
            .find(|e| !e.exiting && e.text.as_deref() == Some("Run now")).unwrap().rect;
        rt.pointer_down(x + w * 0.5, y + h * 0.5);
        rt.pointer_up(x + w * 0.5, y + h * 0.5);
        settle(&mut rt);
        assert!(rt.state.context.is_none());
        assert_eq!(rt.state.modal.as_ref().unwrap().selected, 0);
        assert_eq!(rt.state.workflows.as_ref().unwrap().confirmation.as_ref().unwrap().revision, "sha256:fixture-daily");
        key(&mut rt, Key::Escape);
        assert!(rt.state.workflows.as_ref().unwrap().pending.is_none());
        key(&mut rt, Key::Escape);
        assert!(!rt.state.workflows.as_ref().unwrap().inspecting);
        key(&mut rt, Key::Escape);
        assert!(rt.state.workflows.is_none());
    }
}