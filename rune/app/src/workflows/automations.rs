use super::*;
use crate::ui::ChildIf;
use crate::ui::feather::{self, Icon};

// History is optional. A slow or unsupported endpoint must not hide the catalog.
pub(super) fn history_commands(catalog: &Catalog) -> Vec<(usize, Command)> {
    catalog.workflows.iter().enumerate().filter_map(|(i,w)| {
        let hash = w.source_hash.as_ref()?;
        Some((i, Command { operation: Operation::History, project: None, id: w.definition.id.clone(),
            revision: format!("sha256:{hash}"), source: w.source_path.clone(), origin: w.source_origin.clone() }))
    }).collect()
}

pub(super) async fn last_runs(commands: Vec<(usize, Command)>, base: (url::Url, Option<String>)) -> Vec<(usize, RunSummary)> {
    let mut rows = vec![];
    let _ = tokio::time::timeout(Duration::from_secs(2), async {
        for (i, cmd) in commands {
            if let Ok(Reply::History(_, runs)) = fetch(base.clone(), Some(cmd)).await
                && let Some(run) = runs.into_iter().max_by_key(|run| run.created) {
                rows.push((i, run));
            }
        }
    }).await;
    rows
}

impl App {
    pub(crate) fn close_automations(&mut self) {
        self.park_management_tab();
        self.page_forward = Default::default();
        if self.skills_page().is_some() { self.close_prompt_picker(); }
        self.close_workflows();
    }

    pub(crate) fn toggle_automations(&mut self) {
        if !cfg!(target_os = "ios") {
            if self.window[0] < 640.0 { crate::shells::chat_first::close_history(self); }
            return self.open_management_tab(crate::tabs::TabKind::Automations);
        }
        if self.workflows.is_some() { self.close_workflows(); return; }
        self.conv_query.focused = false;
        self.tabs[self.active].draft.focused = false;
        self.close_prompt_picker();
        self.focus = crate::app::Focus::Content;
        if self.window[0] < 640.0 { crate::shells::chat_first::close_history(self); }
        self.open_workflows();
    }

    pub(super) fn open_automation_row(&mut self, index: usize) {
        self.select_automation(index, true);
    }

    pub(crate) fn inspect_automation(&mut self, index: usize) {
        self.select_automation(index, false);
    }

    fn select_automation(&mut self, index: usize, prefer_edit: bool) {
        let Some(panel) = &mut self.workflows else { return };
        if panel.mutation_pending || panel.draft.is_some() || panel.workspace != self.workspace_id
            || panel.root != self.cwd || self.pending_cd.is_some() { return; }
        let Some(w) = panel.catalog.as_ref().and_then(|c| c.workflows.get(index)) else { return };
        let local = w.project.is_none() && !self.server.remote();
        // Pin the clicked revision even during refresh. Writes recheck it on the daemon.
        let edit = prefer_edit && !self.server.remote() && w.editable();
        if panel.pending.take().is_some() { panel.last_runs = None; }
        panel.hover = None;
        panel.confirmation = None;
        panel.forward_detail = false;
        if let Some(draft) = panel.forward_draft.take().filter(|d| d.original.is_none()) {
            panel.new_draft = Some(draft);
        }
        panel.history = None;
        panel.notice = None;
        panel.error = None;
        panel.selected = index;
        panel.edit_from_list = false;
        panel.inspecting = true;
        if edit {
            self.workflow_operation(Operation::Update);
            if let Some(panel) = &mut self.workflows {
                panel.edit_from_list = panel.draft.is_some();
                if !panel.edit_from_list { panel.error = Some("Could not open this automation. Refresh the catalog and try again.".into()); }
            }
            return;
        }
        if local { self.workflow_operation(Operation::History); }
    }

    pub(crate) fn draft_automation(&mut self) {
        if let Some(panel) = &mut self.workflows && !panel.mutation_pending && panel.draft.is_none() {
            panel.forward_detail = false;
            let previous = panel.forward_draft.take().filter(|d| d.original.is_none()).or_else(|| panel.new_draft.take());
            panel.edit_from_list = false;
            panel.draft = Some(previous.map_or_else(create::Draft::new, |draft| *draft));
            panel.error = None;
            panel.notice = None;
        }
    }
}

pub(crate) fn sidebar(app: &App) -> El {
    let active = app.workflows.is_some();
    crate::shells::chat_first::skills::sidebar_row(app, "Automations", Icon::Clock, active).key("sidebar-automations")
        .on_press(App::toggle_automations)
}

pub(crate) fn page(app: &App, panel: &Panel, width: f32) -> El {
    if let Some(draft) = &panel.draft { return create::view(app, panel, draft, width); }
    let (p, s) = (app.pal, app.ty.scale());
    let busy = panel.pending.is_some();
    let compact = width < 560.0*s;
    let caption = |label: &str| text(label).font(app.ty.chat_sized(12.0)).color(rgb(p.dim)).truncate();
    let scope = if panel.all { "All projects" } else { &app.workspace_name };
    let mut header = row().w_full().gap(8.0*s).center_y().py(14.0*s)
        .child(col().grow(1.0).shrink().min_w(0.0).gap(3.0*s)
            .child(text("Automations").font(app.ty.sans(18.0, 600.0)).color(rgb(p.fg)).truncate())
            .child(caption(scope)));
    if panel.inspecting {
        header = header.child(button(app, "Back", panel.can_step(false), |a| if let Some(w) = &mut a.workflows { w.step_inside(false); }));
    } else {
        header = header.child(button(app, "Refresh", !busy && !app.server.remote(), App::workflow_request))
            .child(crate::shells::chat_first::skills::add_button(app, "New Automation")
            .on_press(App::draft_automation).disabled(panel.mutation_pending || app.server.remote()));
    }
    let mut page = col().key("automations-page").fill(rgb(p.bg)).min_w(0.0).min_h(0.0).px(if compact { 8.0*s } else { 20.0*s })
        .child(header);
    if busy && panel.catalog.is_none() { page = page.child(caption("Loading…")); }
    if let Some(error) = &panel.error {
        page = page.child(text(error.clone()).font(app.ty.chat_sized(13.0)).color(rgb(p.red)).w_full().wrap())
            .child_if(panel.catalog.is_none(), || button(app, "Retry", !busy, App::workflow_request));
    } else if let Some(msg) = &panel.notice { page = page.child(caption(msg)); }
    if panel.inspecting { return page.child(detail(app, panel)); }
    let Some(catalog) = &panel.catalog else { return page };
    let available = (width - 92.0*s).max(0.0);
    let name = available * 0.41;
    let trigger = available * 0.34;
    if !compact && !catalog.workflows.is_empty() {
        page = page.child(row().w_full().px(10.0*s).h(30.0*s).center_y()
            .child(caption("Name").pl(26.0*s).w(name)).child(caption("Trigger").w(trigger)).child(caption("Last run")));
    }
    let mut list = col().key(LIST).grow(1.0).shrink().min_h(0.0).scroll(ScrollSpec { stick_bottom: false });
    if catalog.workflows.is_empty() && !busy {
        list = list.child(col().w_full().py(50.0*s).items_center().gap(8.0*s)
            .child(feather::view(app, Icon::Clock, 24.0, p.muted))
            .child(text("No automations yet").font(app.ty.sans(15.0, 600.0)).color(rgb(p.fg)))
            .child(caption("Create a schedule and save it paused.")));
    }
    for (i, w) in catalog.workflows.iter().enumerate() {
        let d = &w.definition;
        let icon = match d.schedule.frequency.as_str() {
            "event" => Icon::Bolt,
            "hourly" | "minutely" | "interval" => Icon::Refresh,
            _ if d.schedule.interval > 1 => Icon::Refresh,
            _ => Icon::Clock,
        };
        let schedule = d.schedule.label();
        let local = schedule.strip_suffix(&format!(" · {}", d.schedule.timezone)).unwrap_or(&schedule);
        let (kind, timing) = local.split_once(" · ").unwrap_or((local, ""));
        let project = w.project.as_deref().unwrap_or(&panel.root);
        let summary = if panel.all { project.rsplit('/').next().unwrap_or(project) } else { d.prompt.lines().next().unwrap_or("") };
        let status = w.status();
        let last = w.last.as_ref().map(RunSummary::summary).unwrap_or_else(|| "—".into());
        let mut item = row().key(format!("workflow-row:{i}")).label(d.name.clone()).w(0.0).grow(1.0).shrink().min_w(0.0).px(10.0*s)
            .h(if compact { 76.0*s } else { 62.0*s }).center_y().radius(7.0*s)
            .border_sides([1.0,0.0,0.0,0.0], rgb(p.border).alpha(0.55))
            .hover(rgb(p.hover)).cursor(rune::Cursor::Pointer)
            .child(feather::view(app, icon, 16.0, p.dim).mr(10.0*s))
            .child(col().w(if compact { (width-100.0*s).max(0.0) } else { name-26.0*s }).shrink().pr(14.0*s).gap(3.0*s).min_w(0.0)
                .child(text(d.name.clone()).font(app.ty.sans(15.0, 600.0)).color(rgb(p.fg)).truncate())
                .child(caption(summary)).child_if(compact, || caption(&format!("{schedule} · {status} · {last}"))))
            .on_press(move |a: &mut App| a.open_automation_row(i));
        if !compact {
            item = item.child(row().w(trigger).gap(8.0*s).pr(12.0*s).center_y()
                .child(el().px(9.0*s).py(3.0*s).radius(5.0*s).fill(rgb(p.hover)).child(caption(kind).color(rgb(p.fg))))
                .child(col().min_w(0.0).shrink().gap(2.0*s)
                    .child(text(timing).font(app.ty.sized(12.0)).color(rgb(p.fg)).truncate())
                    .child_if(d.schedule.frequency != "event", || caption(&d.schedule.timezone))))
                .child(col().gap(3.0*s).grow(1.0).shrink().child(text(last).font(app.ty.chat_sized(14.0)).color(rgb(p.fg)).truncate())
                    .child(caption(status).color(rgb(if w.active && w.editable() { p.green } else { p.dim }))));
        }
        let editable = w.editable() && !panel.mutation_pending && !app.server.remote() && app.pending_cd.is_none();
        list = list.child(row().key(format!("automation-hover:{i}")).w_full().center_y().hover(rgb(p.hover)).radius(7.0*s)
            .on_hover_change(move |a: &mut App, inside, _| {
                if let Some(p) = &mut a.workflows && (inside || p.hover == Some(i)) { p.hover = inside.then_some(i); }
            }).child(item).child_if(editable && panel.hover == Some(i), || {
                el().key(format!("edit-automation:{i}")).label(format!("Edit {}",d.name)).role("button")
                    .w(30.0*s).h(30.0*s).center().radius(6.0*s).hover(rgb(p.surface)).cursor(rune::Cursor::Pointer)
                    .child(feather::view(app,Icon::Edit,15.0,p.dim)).on_press(move |a: &mut App| a.open_automation_row(i))
            }).child_if(editable, || {
                el().key(format!("automation-details:{i}")).label(format!("Details and actions for {}", d.name)).role("button")
                    .w(32.0*s).h(32.0*s).center().radius(6.0*s).hover(rgb(p.surface)).cursor(rune::Cursor::Pointer)
                    .child(feather::view(app, Icon::More, 18.0, p.dim)).on_press(move |a: &mut App| a.inspect_automation(i))
            }));
    }
    for d in &catalog.diagnostics {
        list = list.child(text(format!("{}: {}", d.source_path, d.message)).font(app.ty.chat_sized(12.0)).color(rgb(p.yellow)).w_full().wrap());
    }
    page.child(list)
}