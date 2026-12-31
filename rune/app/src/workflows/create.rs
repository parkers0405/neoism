use super::*;
use crate::ui::markdown_field;
use serde_json::{Value, json};
mod controls;
mod schedule;
pub(crate) use schedule::schedule_modal;
pub(crate) use controls::automation_menu;
use controls::{Menu, Options};

const FREQUENCIES: [&str; 7] = ["once", "hourly", "daily", "weekly", "monthly", "cron", "event"];
const DAYS: [&str; 7] = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];

pub(super) fn supports_schedule(schedule: &Schedule) -> bool {
    FREQUENCIES.contains(&schedule.frequency.as_str())
}

#[derive(Clone)]
pub(super) struct Draft {
    options: Options,
    pub(super) original: Option<Command>,
    timestamp: Option<TextEdit>,
    name: TextEdit,
    prompt: TextEdit,
    prompt_vi: markdown_field::Vi,
    scroll: markdown_field::FormScroll,
    action: &'static str,
    shell: TextEdit,
    code: TextEdit,
    tools: TextEdit,
    frequency: &'static str,
    date: TextEdit,
    time: TextEdit,
    timezone: TextEdit,
    interval: TextEdit,
    minute: TextEdit,
    day: TextEdit,
    cron: TextEdit,
    weekdays: [bool; 7],
}

impl Draft {
    fn markdown(app: &mut App) -> Option<(&mut TextEdit, &mut markdown_field::Vi)> {
        let panel = app.workflows.as_mut()?;
        if panel.mutation_pending { return None; }
        let draft = panel.draft.as_mut()?;
        if draft.action != "Prompt" || !draft.prompt.focused { return None; }
        Some((&mut draft.prompt, &mut draft.prompt_vi))
    }

    pub(super) fn preview(&mut self,layout:u8) {
        self.name=TextEdit::new("Release review");
        self.prompt=TextEdit::new("Review the latest changes and summarize anything that could block the release.");
        self.frequency="once";
        self.date=TextEdit::new(&self.options.month.to_string());
        self.options.existing=true;
        self.options.session=Some("preview-history-3".into());
        if layout == 2 { self.open_schedule(); }
        if layout == 3 { self.options.menu = Some(Menu::Action); }
    }
    pub(super) fn operator_only(&self) -> bool { self.action != "Prompt" }
    pub(super) fn new() -> Self {
        let options = Options::default();
        let date = TextEdit::new(&options.month.to_string());
        Self { options, original: None, timestamp: None, name: TextEdit::default(), prompt: TextEdit::default(), frequency: "once",
            prompt_vi: Default::default(),
            scroll: Default::default(),
            action: "Prompt", shell: TextEdit::default(), code: TextEdit::default(), tools: TextEdit::default(),
            date, time: TextEdit::new("09:00"), timezone: TextEdit::new("UTC"),
            interval: TextEdit::new("1"), minute: TextEdit::new("0"), day: TextEdit::new("1"),
            cron: TextEdit::new("0 9 * * 1-5"), weekdays: [true, false, false, false, false, false, false] }
    }

    pub(super) fn existing(d: &Definition, original: Command) -> Option<Self> {
        let s = &d.schedule;
        let frequency = *FREQUENCIES.iter().find(|&&f| f == s.frequency)?;
        let mut draft = Self { original: Some(original), name: TextEdit::new(&d.name), prompt: TextEdit::new(&d.prompt), frequency,
            timestamp: s.at.as_deref().map(TextEdit::new), timezone: TextEdit::new(&s.timezone),
            interval: TextEdit::new(&s.interval.to_string()), minute: TextEdit::new(&s.minute.unwrap_or(0).to_string()),
            day: TextEdit::new(&s.month_day.unwrap_or(1).to_string()), ..Self::new() };
        draft.time = TextEdit::new(s.time.as_deref().unwrap_or("00:00"));
        if let Some(date) = &s.date {
            draft.date = TextEdit::new(date);
            if let [year,month,day] = date.split('-').collect::<Vec<_>>().as_slice()
                && let (Ok(year), Ok(month), Ok(day)) = (year.parse(), month.parse::<u8>(), day.parse())
                && let Ok(month) = month.try_into()
                && let Ok(date) = time::Date::from_calendar_date(year, month, day) {
                draft.options.month = date;
            }
        }
        draft.options.session = d.conversation.as_ref().filter(|v| v["mode"] != "new").and_then(|v| v["sessionId"].as_str()).map(str::to_owned);
        draft.options.existing = draft.options.session.is_some();
        draft.options.original_session = draft.options.session.clone();
        draft.options.locked = draft.original.as_ref().is_some_and(|c| c.project.is_some())
            || d.model.is_some() || d.agent.is_some() || d.directory.is_some();
        if let Some(cron) = &s.cron { draft.cron = TextEdit::new(cron); }
        if frequency == "weekly" {
            draft.weekdays = [false;7];
            for day in s.weekdays.as_ref()? {
                let index = DAYS.iter().position(|short| short.eq_ignore_ascii_case(day.get(..3).unwrap_or("")))?;
                draft.weekdays[index] = true;
            }
        }
        Some(draft)
    }

    fn definition(&self) -> Result<Value, &'static str> {
        let name = self.name.text.trim();
        if name.is_empty() { return Err("Enter a name."); }
        let id = name.split(|c: char| !c.is_ascii_alphanumeric()).filter(|s| !s.is_empty())
            .collect::<Vec<_>>().join("-").to_ascii_lowercase();
        let id = self.original.as_ref().map_or(id.as_str(), |cmd| cmd.id.as_str());
        if self.original.is_none() && (id.is_empty() || id.len() > 80) { return Err("Use a name containing 1 to 80 letters or numbers."); }
        let mut definition = json!({"id":id,"name":name,"prompt":""});
        match self.action {
            "Shell" => {
                if self.shell.text.trim().is_empty() { return Err("Enter a shell command."); }
                definition["action"] = json!({"kind":"shell", "command":self.shell.text});
            }
            "Code" => {
                if self.code.text.trim().is_empty() { return Err("Enter code for the automation."); }
                let tools = self.tools.text.split(',').map(str::trim).filter(|v| !v.is_empty()).collect::<Vec<_>>();
                definition["action"] = json!({"kind":"compose", "code":self.code.text, "toolIds":tools});
            }
            _ => {
                let prompt = &self.prompt.text;
                if prompt.trim().is_empty() { return Err("Enter a prompt for the agent."); }
                definition["prompt"] = json!(prompt);
            }
        }
        if self.action == "Prompt" && self.frequency != "event" {
            if self.options.existing {
                let id = self.options.session.as_deref().ok_or("Choose an existing conversation.")?;
                if self.options.original_session.as_deref() != Some(id) { definition["conversation"] = json!({"sessionId":id}); }
            } else if self.options.original_session.is_some() { definition["conversation"] = Value::Null; }
        } else if self.options.original_session.is_some() { definition["conversation"] = Value::Null; }
        if self.frequency == "event" {
            if self.action != "Prompt" { return Err("Events require a prompt."); }
            definition["schedule"] = json!({"frequency":"event"});
            return Ok(definition);
        }
        let zone = self.timezone.text.trim();
        if zone.is_empty() { return Err("Enter a time zone such as UTC."); }
        let mut schedule = json!({"frequency":self.frequency, "timezone":zone});
        if self.frequency == "once" && let Some(at) = &self.timestamp {
            schedule["at"] = json!(at.text.trim());
            definition["schedule"] = schedule;
            return Ok(definition);
        }
        if !matches!(self.frequency, "once" | "cron") {
            let interval = self.interval.text.trim().parse::<u32>().ok().filter(|v| *v > 0).ok_or("Interval must be a positive number.")?;
            schedule["interval"] = json!(interval);
        }
        if !matches!(self.frequency, "hourly" | "cron") {
            let time = self.time.text.trim();
            // The Agent also accepts seconds and 12-hour times. Keep its parser authoritative.
            if time.is_empty() { return Err("Enter a time like 09:30."); }
            schedule["time"] = json!(time);
        }
        match self.frequency {
            "weekly" => {
                let days: Vec<_> = DAYS.iter().zip(self.weekdays).filter(|(_,on)| *on).map(|(day,_)| day.to_lowercase()).collect();
                if days.is_empty() { return Err("Select at least one weekday."); }
                schedule["weekdays"] = json!(days);
            }
            "monthly" => schedule["monthDay"] = json!(self.day.text.trim().parse::<u8>().ok().filter(|v| (1..=31).contains(v)).ok_or("Use a day from 1 to 31.")?),
            "hourly" => schedule["minute"] = json!(self.minute.text.trim().parse::<u8>().ok().filter(|v| *v<60).ok_or("Use a minute from 0 to 59.")?),
            "once" => schedule["date"] = json!(self.date.text.trim()),
            "cron" => schedule["cron"] = json!(self.cron.text.trim()),
            _ => {}
        }
        definition["schedule"] = schedule;
        Ok(definition)
    }
}

impl Panel {
    pub(crate) fn markdown_cursor(&self) -> Option<markdown_field::Cursor<'_>> {
        let d = self.draft.as_ref()?;
        if self.mutation_pending || self.confirmation.is_some() || d.action != "Prompt"
            || d.options.menu.is_some() || d.options.previous.is_some() { return None; }
        d.prompt_vi.cursor(&d.prompt, "automation-fields")
    }

    pub(crate) fn reset_markdown_vi(&mut self) {
        if let Some(draft) = self.draft.as_mut() {
            draft.prompt_vi = Default::default();
            if let Some(previous) = draft.options.previous.as_mut() { previous.prompt_vi = Default::default(); }
        }
    }

    pub(super) fn dismiss_options(&mut self) -> bool {
        self.draft.as_mut().is_some_and(|d| {
            if let Some(previous) = d.options.previous.take() { *d = *previous; return true; }
            d.options.menu.take().is_some()
        })
    }
    pub(crate) fn editing_draft(&self) -> bool { self.draft.is_some() }
    pub(crate) fn draft_field(&mut self) -> Option<&mut TextEdit> {
        let d = self.draft.as_mut()?;
        if d.options.menu == Some(Menu::Chats) && d.options.search.focused { return Some(&mut d.options.search); }
        if d.timestamp.as_ref().is_some_and(|f| f.focused) { return d.timestamp.as_mut(); }
        [&mut d.name, &mut d.prompt, &mut d.shell, &mut d.code, &mut d.tools, &mut d.time, &mut d.date, &mut d.timezone, &mut d.interval,
            &mut d.minute, &mut d.day, &mut d.cron].into_iter().find(|f| f.focused)
    }
}

impl App {
    pub(super) fn ask_delete_automation(&mut self) {
        use crate::ui::modal::{Action, Button, Modal};
        let Some(panel) = &mut self.workflows else { return };
        if panel.pending.is_some() || self.server.remote() || self.pending_cd.is_some()
            || panel.workspace != self.workspace_id || panel.root != self.cwd { return; }
        let Some(original) = panel.draft.as_ref().and_then(|d| d.original.as_ref()) else { return };
        if panel.command(Operation::Update).as_ref() != Some(original) {
            panel.error = Some("Automation changed. Reopen it before deleting.".into());
            return;
        }
        let name = panel.matching()[panel.selected].definition.name.clone();
        let path = std::path::Path::new(original.project.as_deref().unwrap_or(&panel.root)).join(&original.source);
        panel.confirmation = panel.command(Operation::Delete);
        self.modal = Some(Modal { title: "Delete automation?".into(),
            body: format!("Permanently delete “{name}”?\n{}\n\nThis stops future scheduled runs. Run history is kept. This cannot be undone.", path.display()),
            selected: 0, buttons: vec![
                Button { label: "Cancel".into(), key: "Esc".into(), action: Action::Close },
                Button { label: "Delete".into(), key: String::new(), action: Action::Workflow(Operation::Delete) },
            ] });
    }

    pub(super) fn cancel_automation(&mut self) {
        if let Some(panel) = &mut self.workflows && !panel.mutation_pending {
            panel.confirmation = None;
            panel.draft = None;
            if std::mem::take(&mut panel.edit_from_list) { panel.inspecting = false; }
            panel.error = None;
        }
    }

    fn save_automation(&mut self) {
        let Some(panel) = &mut self.workflows else { return };
        let Some(draft) = &panel.draft else { return };
        if panel.pending.is_some() || panel.root != self.cwd || self.pending_cd.is_some()
            || panel.workspace != self.workspace_id || self.server.remote() { return; }
        if let Some(original) = &draft.original && panel.command(Operation::Update).as_ref() != Some(original) {
            panel.error = Some("Automation changed. Reopen it before saving.".into());
            return;
        }
        match draft.definition() {
            Ok(definition) => {
                let command = draft.original.clone();
                self.workflow_submit(command, Some(definition));
            }
            Err(message) => panel.error = Some(message.into()),
        }
    }
}

fn edit(app: &mut App) -> &mut Draft { app.workflows.as_mut().unwrap().draft.as_mut().unwrap() }

pub(super) fn view(app: &App, panel: &Panel, draft: &Draft, width: f32) -> El {
    let (p,s) = (app.pal,app.ty.scale());
    let narrow = width < 535.0*s;
    let editing = draft.original.is_some();
    let label = |value: &str| text(value).font(app.ty.sans(12.0,550.0)).color(rgb(p.dim));
    let field = |name: &'static str, hint: &'static str, value: &TextEdit, get: fn(&mut Draft)->&mut TextEdit| {
        let value = &*app.pane_field(value);
        let hint = if value.text.is_empty() { hint } else { "" };
        let input = rune::text_input(value, app.ty.chat_sized(14.0)).key(format!("automation-input:{name}"))
            .label(name).placeholder(hint, rgb(p.muted)).color(rgb(p.fg)).w_full()
            .caret(rgb(p.fg), crate::ui::cursor::selection(app))
            .on_edit(move |a: &mut App| match a.workflows.as_mut().and_then(|p| p.draft.as_mut()) {
                Some(d) => get(d), None => &mut a.dismissed_picker_query,
            })
            .on_input_key(move |a: &mut App,e,tx| {
                if name == "Prompt" && a.workflows.as_ref().and_then(|p| p.draft.as_ref())
                    .is_some_and(|d| d.options.menu.is_none() && d.options.previous.is_none())
                    && markdown_field::key(a, e, tx, Draft::markdown, App::save_automation) { return true; }
                a.workflows_key(e,tx)
            });
        if name == "Prompt" {
            return markdown_field::field(app, name, value, input, &draft.prompt_vi);
        }
        col().min_w(0.0).gap(5.0*s).grow(1.0).shrink().child(label(name))
            .child(col().w_full().padding(10.0*s).radius(7.0*s).fill(rgb(p.surface))
                .border(1.0, rgb(if value.focused {p.blue} else {p.border}))
                .child(if matches!(name,"Code" | "Command") { input.min_h(56.0*s) } else { input }))
    };
    let previous = draft.options.previous.as_deref().unwrap_or(draft);
    let body = match draft.action {
        "Shell" => field("Command", "Literal shell command", &draft.shell, |d| &mut d.shell),
        "Code" => field("Code", "Composition script", &draft.code, |d| &mut d.code),
        _ => field("Prompt", "What should the agent do?", &draft.prompt, |d| &mut d.prompt),
    };
    let mut fields = col().gap(12.0*s).min_w(0.0);
    let name = field("Name", "Daily summary", &draft.name, |d| &mut d.name);
    if !editing && !narrow {
        fields = fields.child(row().w_full().gap(12.0*s).child(name).child(controls::action(app,draft).w(118.0*s)));
    } else {
        fields = fields.child(name.w_full().grow(0.0));
    }
    fields = fields.child(col().w_full().min_w(0.0).gap(5.0*s)
        .child(label("Schedule")).child(schedule::summary(app,previous)));
    if narrow && !editing { fields = fields.child(controls::action(app,draft)); }
    fields = fields.child(body.w_full().grow(0.0));
    if draft.action == "Prompt" && draft.frequency != "event" && !draft.options.locked {
        fields = fields.child(controls::conversation(app,draft));
    }
    if draft.action == "Code" {
        fields = fields.child(field("Tool IDs", "Exact registry IDs, comma separated", &draft.tools, |d| &mut d.tools).w_full().grow(0.0));
    }
    if draft.action != "Prompt" {
        fields = fields.child(label("Saved as a workspace file. An operator must review and activate it outside this page.").wrap().w_full());
    }
    let sections = fields.w_full();
    let fields = draft.scroll.fields("automation-fields").py(10.0*s).child(sections);
    let saving = panel.mutation_pending;
    let enabled = panel.pending.is_none() && app.pending_cd.is_none() && !app.server.remote();
    let mut actions = row().center_y().gap(8.0*s);
    if editing {
        actions = actions.child(el().key("automation-delete").role("button").label("Delete")
            .h(28.0*s).px(9.0*s).center().radius(6.0*s).fill(rgb(p.red).alpha(0.12)).hover(rgb(p.red).alpha(0.2))
            .child(text("Delete").font(app.ty.sans(12.0,600.0)).color(rgb(p.red)))
            .cursor(rune::Cursor::Pointer).on_press(App::ask_delete_automation).disabled(!enabled));
    }
    let actions = actions.child(button(app,"Save",enabled,App::save_automation))
        .child(button(app,"Back",!saving,App::cancel_automation));
    let title = text(if editing { "Edit Automation" } else { "New Automation" }).font(app.ty.sans(18.0,600.0)).color(rgb(p.fg));
    let header = if narrow { col().gap(8.0*s).child(title).child(actions) }
        else { row().center_y().w_full().justify_between().child(title).child(actions) };
    let root = draft.original.as_ref().and_then(|c| c.project.as_deref()).unwrap_or(&panel.root);
    let mut page = col().key("automation-create").min_h(0.0).fill(rgb(p.bg)).padding(if narrow {10.0*s} else {20.0*s}).gap(6.0*s)
        .child(header).child(label(&format!("Workspace: {root}")).truncate()).child(fields.disabled(saving));
    if let Some(error) = &panel.error { page = page.child(label(error).color(rgb(p.red)).w_full().wrap()); }
    page.child(label(if saving {"Working…"} else if editing {"Saving pauses this automation."} else {"Activate separately after review."}).wrap().w_full())
}

#[test]
fn automation_row_edits_only_pinned_local_sources() {
    let mut app = App::new_surface(String::new());
    scene(&mut app);
    app.open_automation_row(0);
    let panel = app.workflows.as_mut().unwrap();
    assert!(panel.edit_from_list && panel.pending.is_none() && panel.confirmation.is_none());
    let draft = panel.draft.as_mut().unwrap();
    let body = "    code\n- Check **tests** and `café`.  ";
    draft.prompt = TextEdit::new(body);
    let original = draft.original.as_ref().unwrap();
    let saved = serde_json::from_value(draft.definition().unwrap()).unwrap();
    assert_eq!(Draft::existing(&saved, original.clone()).unwrap().prompt.text, body);
    assert_eq!(original.operation, Operation::Update);
    assert_eq!(original.revision, "sha256:fixture-daily");
    assert_eq!(original.origin.as_deref(), Some("fixture-origin"));
    assert_eq!(draft.definition().unwrap()["schedule"]["timezone"], "America/New_York");
    assert!(draft.options.locked);
    assert!(panel.step_inside(false) && !panel.inspecting);
    assert!(panel.step_inside(true) && panel.editing_draft());
    panel.catalog.as_mut().unwrap().workflows[0].source_hash = None;
    app.save_automation();
    let panel = app.workflows.as_ref().unwrap();
    assert!(panel.error.is_some() && panel.pending.is_none() && panel.editing_draft());
    app.cancel_automation();
    assert!(!app.workflows.as_ref().unwrap().inspecting);
    app.open_automation_row(0);
    let panel = app.workflows.as_mut().unwrap();
    assert!(panel.inspecting && !panel.editing_draft());
    let w = &mut panel.catalog.as_mut().unwrap().workflows[0];
    w.source_hash = Some("fixture-daily".into());
    w.source_origin = None;
    assert!(!w.editable());
    w.source_origin = Some("fixture-origin".into());
    w.project = Some("/projects/other".into());
    app.open_automation_row(0);
    let panel = app.workflows.as_ref().unwrap();
    assert!(panel.inspecting && !panel.editing_draft() && panel.pending.is_none());
}

#[test]
fn conversation_selection_is_scoped_to_prompt_and_reset_explicitly() {
    let mut draft = Draft::new();
    draft.name = TextEdit::new("Review");
    draft.prompt = TextEdit::new("Review commits");
    assert!(draft.definition().unwrap().get("conversation").is_none());
    draft.options.existing = true;
    assert!(draft.definition().is_err());
    draft.options.session = Some("chat-a".into());
    assert_eq!(draft.definition().unwrap()["conversation"], json!({"sessionId":"chat-a"}));
    draft.options.original_session = draft.options.session.clone();
    assert!(draft.definition().unwrap().get("conversation").is_none());
    draft.options.session = Some("chat-b".into());
    assert_eq!(draft.definition().unwrap()["conversation"], json!({"sessionId":"chat-b"}));
    draft.options.existing = false;
    assert_eq!(draft.definition().unwrap().get("conversation"), Some(&Value::Null));
}

#[test]
fn catalog_schedule_round_trips_and_read_only_wins() {
    let mut app = App::new_surface(String::new());
    scene(&mut app);
    for (schedule, field, expected) in [
        (json!({"frequency":"once","date":"2031-10-05","timezone":"UTC"}),"time",json!("00:00")),
        (json!({"frequency":"once","at":"2031-10-05T05:00:12+01:00","timezone":"UTC"}),"at",json!("2031-10-05T05:00:12+01:00")),
        (json!({"frequency":"weekly","weekdays":["Sunday"],"time":"5:12:42 PM","timezone":"local"}),"time",json!("5:12:42 PM")),
        (json!({"frequency":"monthly","monthDay":27,"timezone":"UTC"}),"monthDay",json!(27)),
        (json!({"frequency":"hourly","minute":55,"timezone":"UTC"}),"minute",json!(55)),
    ] {
        let row = &mut app.workflows.as_mut().unwrap().catalog.as_mut().unwrap().workflows[0];
        row.definition.schedule = serde_json::from_value(schedule).unwrap();
        app.open_automation_row(0);
        let draft = edit(&mut app);
        assert_eq!(draft.definition().unwrap()["schedule"][field], expected);
        app.cancel_automation();
    }
    app.workflows.as_mut().unwrap().catalog.as_mut().unwrap().workflows[0].can_edit = Some(false);
    app.open_automation_row(0);
    assert!(!app.workflows.as_ref().unwrap().editing_draft());
}

#[test]
fn schedule_switch_does_not_leak_previous_options() {
    let mut draft = Draft::new();
    draft.name = TextEdit::new("Weekly digest");
    draft.prompt = TextEdit::new("Summarize changes.");
    draft.frequency = "weekly";
    draft.weekdays = [false;7];
    assert!(draft.definition().is_err());
    draft.weekdays[4] = true;
    assert_eq!(draft.definition().unwrap()["schedule"]["weekdays"],json!(["fri"]));
    draft.frequency = "cron";
    let value = draft.definition().unwrap();
    assert_eq!(value["schedule"],json!({"frequency":"cron","cron":"0 9 * * 1-5","timezone":"UTC"}));
    assert!(value.get("active").is_none());
    draft.frequency = "event";
    assert_eq!(draft.definition().unwrap()["schedule"],json!({"frequency":"event"}));
    draft.action = "Shell";
    draft.shell = TextEdit::new("pwd");
    assert!(draft.definition().is_err());
    draft.frequency = "daily";
    let value = draft.definition().unwrap();
    assert_eq!(value["prompt"], "");
    assert_eq!(value["action"], json!({"kind":"shell","command":"pwd"}));
}

#[tokio::test]
async fn save_posts_only_a_paused_workspace_draft() {
    use tokio::{io::{AsyncReadExt, AsyncWriteExt}, net::TcpListener};
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let target = daemon::Target { url: format!("ws://{}/session", listener.local_addr().unwrap()),
        auth_token: Some("test".into()), pairing_token: None };
    let base = daemon::agent_http_endpoint(Some(&target), "studio").unwrap();
    let mut draft = Draft::new();
    draft.name = TextEdit::new("Daily digest");
    draft.prompt = TextEdit::new("Summarize recent changes.");
    for editing in [false, true] {
    if editing {
        let source: Definition = serde_json::from_value(draft.definition().unwrap()).unwrap();
        draft = Draft::existing(&source, Command { operation: Operation::Update, project: None, id: source.id.clone(),
            revision: "sha256:original".into(), source: "/studio/.neoism/workflows/daily-digest.md".into(), origin: Some("original-file".into()) }).unwrap();
        draft.name = TextEdit::new("Renamed digest");
    }
    let server = async {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut headers = vec![];
        while !headers.ends_with(b"\r\n\r\n") { headers.push(stream.read_u8().await.unwrap()); }
        let headers = String::from_utf8(headers).unwrap();
        assert_eq!(headers.lines().next().unwrap(), format!("POST /agent/workspaces/studio/v2/plugins/{PLUGIN}/local-prompt HTTP/1.1"));
        let length = headers.to_lowercase().lines().find_map(|line| line.strip_prefix("content-length: ")?.parse::<usize>().ok()).unwrap();
        let mut body = vec![0; length];
        stream.read_exact(&mut body).await.unwrap();
        let value: Value = serde_json::from_slice(&body).unwrap();
        if editing {
            assert_eq!(value["operation"], "update");
            assert_eq!(value["id"], "daily-digest");
            assert_eq!(value["definition"]["name"], "Renamed digest");
            assert_eq!(value["definition"]["prompt"], "Summarize recent changes.");
            assert_eq!(value["revision"], "sha256:original");
            assert_eq!(value["origin"], "original-file");
        } else { assert_eq!(value["operation"], "draft"); }
        assert_eq!(value["definition"]["id"], "daily-digest");
        assert!(value["definition"].get("active").is_none());
        let reply = r#"{"id":"daily-digest"}"#;
        stream.write_all(format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{reply}",reply.len()).as_bytes()).await.unwrap();
    };
    let save = request(base.clone(), draft.original.clone(), Some(draft.definition().unwrap()));
    let (_,reply) = tokio::time::timeout(Duration::from_secs(3), async {tokio::join!(server,save)}).await.unwrap();
    assert!(matches!(reply, Ok(Reply::Drafted(id)) if id=="daily-digest"));
    }
}