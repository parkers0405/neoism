use crate::agent::slash::{Kind, Picker};
use crate::app::{App, Focus};
use crate::ui::{feather::{self, Icon}, theme::rgb};
use rune::{Color, Cursor, El, ScrollSpec, col, el, row, text};
mod form;
pub(crate) use form::Form;

pub(crate) fn add_button(app: &App, label: &'static str) -> El {
    let s = app.ty.scale();
    el().key(format!("add:{label}")).label(label).role("button").w(30.0*s).h(30.0*s).radius(7.0*s)
        .center().cursor(Cursor::Pointer).hover(rgb(app.pal.hover))
        .child(feather::view(app, Icon::Plus, 19.0, app.pal.fg))
}

impl App {
    pub(crate) fn open_managed_skill(&mut self, source: &str) {
        if let Some(path) = form::workspace_path(&self.cwd, source) {
            self.edit_skill(&path);
        } else if self.personal_skill(source) {
            self.edit_skill(source);
        }
    }

    pub(crate) fn skills_page(&self) -> Option<&Picker> {
        self.composer.picker.as_ref().filter(|p| p.skills_page)
    }

    pub(crate) fn load_skills_page(&mut self) {
        self.open_skill_picker(None);
        if let Some(picker) = &mut self.composer.picker { picker.skills_page = true; }
    }

    pub(crate) fn toggle_skills(&mut self) {
        if !cfg!(target_os = "ios") {
            if self.window[0] < 640.0 { super::close_history(self); }
            return self.open_management_tab(crate::tabs::TabKind::Skills);
        }
        if self.skills_page().is_some() { self.close_prompt_picker(); return; }
        self.close_automations();
        if self.workflows.is_some() { return; }
        self.conv_query.focused = false;
        if self.window[0] < 640.0 { super::close_history(self); }
        self.focus = Focus::Content;
        self.load_skills_page();
    }
}

pub(crate) fn sidebar_row(app: &App, title: &'static str, icon: Icon, active: bool) -> El {
    let (p, s) = (app.pal, app.ty.scale());
    row().label(title).mx(7.0*s).px(9.0*s).h(34.0*s).mb(4.0*s)
        .gap(10.0*s).center_y().radius(7.0*s).cursor(Cursor::Pointer)
        .fill(if active { rgb(p.hover) } else { Color::TRANSPARENT }).hover(rgb(p.hover))
        .child(feather::view(app, icon, 15.0, if active { p.fg } else { p.muted }))
        .child(text(title).font(app.ty.sans(14.0, 500.0)).color(rgb(if active { p.fg } else { p.dim })).grow(1.0))
}

pub(crate) fn sidebar(app: &App) -> El {
    let page = app.skills_page();
    sidebar_row(app, "Skills", Icon::Book, page.is_some())
        .key("sidebar-skills").on_press(App::toggle_skills)
}

pub(super) fn view(app: &App, picker: &Picker, width: f32) -> El {
    if let Some(form) = &picker.skill_form { return form.view(app, width); }
    let (p, s) = (app.pal, app.ty.scale());
    let field = app.pane_field(&picker.query);
    let query = rune::text_input(&field, app.ty.chat_sized(14.0)).key("prompt-picker-query")
        .caret(rgb(p.fg), crate::ui::cursor::selection(app)).placeholder("Search skills", rgb(p.muted))
        .color(rgb(p.fg)).grow(1.0).shrink().min_w(0.0)
        .on_edit(|a: &mut App| match &mut a.composer.picker {
            Some(picker) => &mut picker.query, None => &mut a.dismissed_picker_query,
        })
        .on_input_change(|a: &mut App, _| if let Some(picker) = &mut a.composer.picker {
            picker.set_query(&picker.query.text.clone());
        })
        .on_input_key(App::picker_key);
    let mut list = col().key("skills-list").grow(1.0).shrink().min_h(0.0).scroll(ScrollSpec { stick_bottom: false });
    if picker.rows().is_empty() {
        let message = if picker.loading { "Loading skills…" } else if picker.query.text.is_empty() { "No skills found in this workspace." } else { "No matching skills." };
        list = list.child(text(message).font(app.ty.chat_sized(14.0)).color(rgb(p.dim)).mt(20.0*s));
    }
    for (i, skill) in picker.rows().iter().enumerate() {
        let item = row().key(format!("skills-row:{i}")).label(skill.title.clone()).w_full().min_w(0.0).px(10.0*s).py(12.0*s)
            .center_y().gap(11.0*s).radius(7.0*s)
            .fill(if picker.selected == i && field.focused { rgb(p.hover) } else { Color::TRANSPARENT })
            .border_sides([1.0,0.0,0.0,0.0],rgb(p.border).alpha(0.55))
            .child(feather::view(app, Icon::Book, 16.0, p.dim))
            .child(col().grow(1.0).shrink().min_w(0.0).gap(3.0*s)
                .child(text(skill.title.clone()).font(app.ty.sans(15.0,600.0)).color(rgb(p.fg)).truncate())
                .child(text(skill.description.clone()).font(app.ty.chat_sized(13.0)).color(rgb(p.dim)).wrap().w_full()));
        list = list.child(if form::workspace_path(&app.cwd, &skill.footer).is_some() || app.personal_skill(&skill.footer) {
            item.cursor(Cursor::Pointer).hover(rgb(p.hover)).on_press_tx(move |a: &mut App, tx| a.accept_picker_row(Some(i), tx))
        } else {
            item.child(text("Read-only").font(app.ty.chat_sized(12.0)).color(rgb(p.dim)))
        });
    }
    col().key("skills-page").min_w(0.0).min_h(0.0).fill(rgb(p.bg)).px(if width < 560.0*s { 10.0*s } else { 20.0*s })
        .child(row().w_full().center_y().child(col().grow(1.0).shrink().min_w(0.0).py(14.0*s).gap(3.0*s)
            .child(text("Skills").font(app.ty.sans(18.0,600.0)).color(rgb(p.fg)))
            .child(text(app.workspace_name.clone()).font(app.ty.chat_sized(12.0)).color(rgb(p.dim)).wrap().w_full()))
            .child(add_button(app,"New Skill").on_press(App::new_skill)))
        .child(row().w_full().h(36.0*s).px(10.0*s).mb(12.0*s).gap(8.0*s).center_y().radius(7.0*s).fill(rgb(p.surface))
            .child(feather::view(app, Icon::Search, 15.0, p.muted)).child(query))
        .child(list)
}

pub(super) fn scene(app: &mut App) {
    use neoism_protocol::agent::{AgentServerMessage, SkillInfo};
    super::launch::fixture(app);
    super::open_history(app);
    app.chat_chrome.show_skills = true;
    app.chat_chrome.show_automations = true;
    app.toggle_skills();
    let skills = [("code-review", "Review changes for bugs, regressions, and missing tests."),
        ("release-notes", "Turn recent commits into release notes for users."),
        ("accessibility", "Check keyboard navigation, contrast, and screen reader labels."),
        ("test-plan", "Draft a focused test plan for the current change.")]
        .into_iter().map(|(name, description)| SkillInfo { name: name.into(), description: description.into(), path: Some(format!(".neoism/skills/{name}/SKILL.md")) }).collect();
    app.apply_slash_event(&AgentServerMessage::SkillCatalog { skills });
    debug_assert_eq!(app.skills_page().unwrap().kind, Kind::Skill);
}

pub(super) fn edit_scene(app: &mut App) {
    scene(app);
    app.new_skill();
    let form = app.composer.picker.as_mut().unwrap().skill_form.as_mut().unwrap();
    form.load(".neoism/skills/code-review/SKILL.md", "---
name: code-review
description: Review changes for bugs, regressions, and missing tests.
---
Inspect `git diff` and prioritize findings by **severity**.

- Include file paths and line numbers.
- Explain the impact and suggest a small fix.

## Verify the change

- Run the affected test suite.
- Flag missing tests for new behavior.

## Summarize

Lead with blockers and note any **untested paths**.

<!-- neoism:attachments -->
## Attachments
- [references/review-guide.md](references/review-guide.md) (1216 bytes)
<!-- /neoism:attachments -->
").unwrap();
}

pub(super) fn delete_scene(app: &mut App) {
    edit_scene(app);
    app.ask_delete_skill();
}