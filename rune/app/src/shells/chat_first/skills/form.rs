use super::*;
use crate::daemon::{Daemon, Family};
use crate::ui::markdown_field;
use rune::{Key, TextEdit};
use serde_json::{Value, json};
use std::path::Path;
mod attachments;
mod personal;
#[cfg(test)]
mod tests;
use attachments::Attachments;

pub(super) fn workspace_path(root: &str, source: &str) -> Option<String> {
    let path = Path::new(source);
    // A Unix daemon can send a rooted path without a Windows drive prefix.
    let relative = if path.has_root() { path.strip_prefix(root).ok()? } else { path };
    let mut parts = relative.iter();
    let folder = parts.next()?.to_str()?;
    if !matches!(folder, ".neoism" | ".agent" | ".agents") || parts.next()? != "skills" { return None; }
    let name = parts.next()?.to_str()?;
    if name == ".." || name.contains(['\\', ':']) || parts.next()? != "SKILL.md" || parts.next().is_some() { return None; }
    Some(format!("{folder}/skills/{name}/SKILL.md"))
}

enum Step { Load, Check, Create, Reserve(usize), Copy(usize), Write, Delete }

#[derive(Default)]
pub(crate) struct Form {
    root: String,
    host: Option<String>,
    loaded_name: Option<String>,
    confirming: bool,
    delete_error: Option<String>,
    path: String,
    name: TextEdit,
    description: TextEdit,
    instructions: TextEdit,
    scroll: markdown_field::FormScroll,
    instructions_vi: markdown_field::Vi,
    files: Attachments,
    metadata: serde_yaml_ng::Mapping,
    original: Option<String>,
    pending: Option<(u64, Step)>,
    local_io: Option<personal::Job>,
    output: Vec<u8>,
    error: Option<String>,
}

impl Form {
    pub(crate) fn markdown_cursor(&self) -> Option<markdown_field::Cursor<'_>> {
        if self.busy() || self.confirming { return None; }
        self.instructions_vi.cursor(&self.instructions, "skill-fields")
    }

    pub(crate) fn reset_markdown_vi(&mut self) { self.instructions_vi = Default::default(); }

    fn markdown(app: &mut App) -> Option<(&mut TextEdit, &mut markdown_field::Vi)> {
        let form = app.composer.picker.as_mut()?.skill_form.as_mut()?;
        if form.busy() || !form.instructions.focused { return None; }
        Some((&mut form.instructions, &mut form.instructions_vi))
    }

    pub(crate) fn busy(&self) -> bool { self.pending.is_some() || self.local_io.is_some() || self.files.reading() }
    pub(crate) fn focused(&mut self) -> Option<&mut TextEdit> {
        [&mut self.name, &mut self.description, &mut self.instructions].into_iter().find(|e| e.focused)
    }

    pub(super) fn load(&mut self, path: &str, source: &str) -> Result<(), String> {
        let normalized = source.replace("\r\n", "\n");
        let (yaml, body) = normalized.strip_prefix("---\n").and_then(|s| s.split_once("\n---\n"))
            .ok_or("This skill has no editable YAML header.")?;
        let metadata: serde_yaml_ng::Mapping = serde_yaml_ng::from_str(yaml).map_err(|e| e.to_string())?;
        self.name = TextEdit::new(metadata.get("name").and_then(|v| v.as_str()).ok_or("Missing skill name.")?);
        self.loaded_name = Some(self.name.text.clone());
        self.description = TextEdit::new(metadata.get("description").and_then(|v| v.as_str()).unwrap_or_default());
        self.instructions = TextEdit::new(self.files.parse(body).trim_end_matches('\n'));
        self.reset_markdown_vi();
        self.metadata = metadata;
        self.original = Some(source.to_owned());
        self.path = path.into();
        Ok(())
    }

    fn prepare(&mut self) -> Result<(), String> {
        let name = self.name.text.trim();
        if name.is_empty() || self.description.text.trim().is_empty() || self.instructions.text.trim().is_empty() {
            return Err("Enter a name, description, and instructions.".into());
        }
        if self.original.is_none() {
            if name.len() > 80 || !name.as_bytes()[0].is_ascii_alphanumeric() || !name.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b,b'-'|b'_')) {
                return Err("Use a short skill name like code-review, without spaces or slashes.".into());
            }
            self.path = format!(".neoism/skills/{name}/SKILL.md");
        }
        self.metadata.insert("name".into(),name.into());
        self.metadata.insert("description".into(),self.description.text.trim().into());
        let yaml = serde_yaml_ng::to_string(&self.metadata).map_err(|e| e.to_string())?;
        self.output = format!("---\n{}---\n{}\n",yaml.trim_start_matches("---\n"),self.instructions.text.trim_end_matches('\n')).into_bytes();
        self.files.append_links(&mut self.output)?;
        Ok(())
    }

    fn send(&mut self, daemon: Option<&Daemon>, step: Step) {
        let Some(daemon) = daemon else {
            let error = Some("Connect to the workspace to manage skills.".into());
            if matches!(step, Step::Delete) { self.delete_error = error; } else { self.error = error; }
            return;
        };
        let message = match step {
            Step::Load | Step::Check => json!({"ReadFile":{"path":self.path}}),
            Step::Create => json!({"CreateFile":{"dir":self.path.trim_end_matches("/SKILL.md"),"name":"SKILL.md"}}),
            Step::Reserve(i) => {
                let path = self.attachment_path(i);
                let (dir,name) = path.rsplit_once('/').unwrap();
                json!({"CreateFile":{"dir":dir,"name":name}})
            }
            Step::Copy(i) => json!({"WriteFile":{"path":self.attachment_path(i),"bytes":self.files.items[i].bytes}}),
            Step::Write => json!({"WriteFile":{"path":self.path,"bytes":self.output}}),
            Step::Delete => json!({"DeleteSkill":{"path":self.path,"original":self.original}}),
        };
        if !matches!(step, Step::Delete) { self.error = None; }
        self.pending = Some((daemon.request(Family::Files,message,Some(self.root.clone())),step));
    }

    pub(super) fn view(&self, app: &App, width: f32) -> El {
        let (s,p) = (app.ty.scale(),app.pal);
        let editing = self.loaded_name.is_some() || (!self.path.is_empty() && self.output.is_empty());
        let busy = self.busy();
        let field = |label: &'static str, hint: &'static str, value: &TextEdit, get: fn(&mut Form)->&mut TextEdit| {
            let value = &*app.pane_field(value);
            let hint = if value.text.is_empty() { hint } else { "" };
            let input = rune::text_input(value,app.ty.chat_sized(14.0)).key(format!("skill-input:{label}"))
                .label(label).w_full().color(rgb(p.fg)).placeholder(hint,rgb(p.muted))
                .caret(rgb(p.fg),crate::ui::cursor::selection(app))
                .on_edit(move |a: &mut App| match a.composer.picker.as_mut().and_then(|p| p.skill_form.as_mut()) {
                    Some(form) => get(form), None => &mut a.dismissed_picker_query,
                })
                .on_input_key(move |a: &mut App,e,tx| {
                    if label == "Instructions" && markdown_field::key(a, e, tx, Form::markdown, App::save_skill) { return true; }
                    if e.key == Key::Escape { a.cancel_skill_form(); true } else { false }
                });
            if label == "Instructions" {
                return markdown_field::field(app, label, value, input, &self.instructions_vi);
            }
            col().w_full().gap(5.0*s)
                .child(text(label).font(app.ty.sans(12.0,550.0)).color(rgb(p.dim)))
                .child(col().w_full().padding(10.0*s).radius(7.0*s).fill(rgb(p.surface))
                    .border(1.0,rgb(if value.focused {p.blue} else {p.border}))
                    .child(input))
        };
        let button = |label: &'static str, press: fn(&mut App)| {
            let danger = matches!(label, "Delete" | "Delete skill");
            el().key(format!("skill-button:{label}")).label(label).role("button")
                .h(32.0*s).px(10.0*s).center().radius(6.0*s).cursor(Cursor::Pointer)
                .fill(if danger { rgb(p.red).alpha(0.14) } else { rgb(p.surface) })
                .hover(if danger { rgb(p.red).alpha(0.24) } else { rgb(p.hover) })
                .child(text(label).font(app.ty.sans(13.0,600.0)).color(rgb(if danger {p.red} else {p.fg}))).on_press(press)
        };
        let mut page = col().key("skill-form").min_h(0.0).fill(rgb(p.bg)).padding(if width < 535.0*s {10.0*s} else {20.0*s}).gap(6.0*s)
            .child(text(if editing { "Edit Skill" } else { "New Skill" }).font(app.ty.sans(18.0,600.0)).color(rgb(p.fg)))
            .child(text(if Path::new(&self.path).is_absolute() { format!("Personal skill: {}",self.path) } else { format!("Workspace: {}",self.root) }).font(app.ty.chat_sized(12.0)).color(rgb(p.dim)).truncate());
        let unavailable = editing && self.original.is_none();
        let mut fields = self.scroll.fields("skill-fields").gap(12.0*s).py(10.0*s);
        if !unavailable {
            fields = fields.child(field("Name","code-review",&self.name,|f| &mut f.name))
                .child(field("Description","When should the agent use this skill?",&self.description,|f| &mut f.description))
                .child(field("Instructions","Describe the steps in Markdown…",&self.instructions,|f| &mut f.instructions))
                .child(self.files.view(app));
        } else if busy { fields = fields.child(text("Loading skill…").font(app.ty.chat_sized(13.0)).color(rgb(p.dim))); }
        page = page.child(fields.disabled(busy || self.confirming));
        for error in self.error.iter().chain(&self.delete_error) {
            page = page.child(text(error.clone()).font(app.ty.chat_sized(12.0)).color(rgb(p.red)).wrap().w_full());
        }
        let compact = width < 310.0*s;
        let mut actions = (if compact { col() } else { row() }).w_full().pt(10.0*s).gap(8.0*s)
            .border_sides([1.0,0.0,0.0,0.0],rgb(p.border));
        let spacer = || if compact { el().h(0.0) } else { el().grow(1.0) };
        if let Some(name) = &self.loaded_name {
            if self.confirming {
                return page.child(text(format!("Delete “{name}”?" )).key("skill-delete-question").font(app.ty.sans(15.0,600.0)).color(rgb(p.fg)).wrap().w_full())
                    .child(text("Only SKILL.md will be removed. Other files will stay in the skill folder.").font(app.ty.chat_sized(13.0)).color(rgb(p.dim)).wrap().w_full())
                    .child(actions.child(spacer()).child(button("Cancel",App::cancel_skill_form))
                        .child(button("Delete skill",App::delete_skill)));
            }
            actions = actions.child(button("Delete",App::ask_delete_skill).disabled(busy));
        }
        page.child(actions
            .child(spacer()).child(button("Cancel",App::cancel_skill_form).disabled(self.saving()))
            .child(button(if editing {"Save changes"} else {"Create skill"},App::save_skill).disabled(busy || unavailable)))
    }
}

impl App {
    pub(crate) fn new_skill(&mut self) {
        self.page_forward = Default::default();
        if let Some(picker) = self.composer.picker.as_mut().filter(|p| p.skills_page) {
            picker.query.focused = false;
            picker.skill_form = Some(Form { root: self.cwd.clone(), host: self.server.link.current.as_ref().map(|s| s.id.clone()), ..Default::default() });
        }
    }

    pub(super) fn edit_skill(&mut self, path: &str) {
        self.new_skill();
        if let Some(form) = self.composer.picker.as_mut().and_then(|p| p.skill_form.as_mut()) {
            form.path = path.into();
            if Path::new(path).is_absolute() { form.start_personal_io(self.waker.clone(), Step::Load); }
            else { form.send(self.daemon.as_ref(), Step::Load); }
        }
    }

    pub(crate) fn cancel_skill_form(&mut self) {
        if let Some(picker) = self.composer.picker.as_mut() {
            if let Some(form) = &mut picker.skill_form && std::mem::take(&mut form.confirming) { return; }
            if picker.skill_form.as_ref().is_some_and(Form::saving) { return; }
            picker.skill_form = None;
            picker.query.focused = true;
        }
    }

    pub(super) fn ask_delete_skill(&mut self) {
        if let Some(form) = self.composer.picker.as_mut().and_then(|p| p.skill_form.as_mut())
            && !form.busy() && form.loaded_name.is_some() { form.confirming = true; }
    }

    fn delete_skill(&mut self) {
        let local = self.server.link.current.as_ref().is_none_or(|s| s.is_local());
        let Some(form) = self.composer.picker.as_mut().and_then(|p| p.skill_form.as_mut()) else { return };
        if !std::mem::take(&mut form.confirming) || form.busy() || form.loaded_name.is_none() || form.original.is_none() { return; }
        form.delete_error = None;
        if form.root != self.cwd || self.pending_cd.is_some() || form.host.as_deref() != self.server.link.current.as_ref().map(|s| s.id.as_str()) {
            form.delete_error = Some("Return to the original workspace to delete this skill.".into());
        } else if local && Path::new(&form.path).is_absolute() {
            form.start_personal_io(self.waker.clone(), Step::Delete);
        } else if workspace_path(&form.root, &form.path).as_ref() == Some(&form.path) {
            form.send(self.daemon.as_ref(), Step::Delete);
        } else {
            form.delete_error = Some("This skill is read-only.".into());
        }
    }

    fn save_skill(&mut self) {
        let local = self.server.link.current.as_ref().is_none_or(|s| s.is_local());
        let Some(form) = self.composer.picker.as_mut().and_then(|p| p.skill_form.as_mut()) else { return };
        if form.confirming || form.busy() || form.root != self.cwd || self.pending_cd.is_some() { return; }
        form.delete_error = None;
        let personal = Path::new(&form.path).is_absolute();
        if personal && (!local || form.original.is_none()) { return; }
        if let Err(error) = form.prepare() { form.error = Some(error); return; }
        if personal { form.start_personal_io(self.waker.clone(), Step::Write); return; }
        form.send(self.daemon.as_ref(), if form.original.is_some() { Step::Check } else { Step::Create });
    }

    pub(crate) fn skill_file_reply(&mut self, id: u64, message: &Value) -> bool {
        // A daemon reply can arrive after switching tabs. Finish the original request
        // without installing its picker over the newly focused editor.
        let parked = self.chat_navigation.skills.as_deref_mut().and_then(|p| p.skill_form.as_mut());
        let background = parked.as_ref().is_some_and(|f| f.pending.as_ref().is_some_and(|(request,_)| *request == id));
        let Some(form) = (if background { parked } else {
            self.composer.picker.as_mut().and_then(|p| p.skill_form.as_mut())
        }) else { return false };
        if !form.pending.as_ref().is_some_and(|(request,_)| *request == id) { return false; }
        let (_,step) = form.pending.take().unwrap();
        if self.cwd != form.root {
            if background { self.chat_navigation.skills = None; } else { self.cancel_skill_form(); }
            return true;
        }
        if matches!(step, Step::Delete) {
            if message["Deleted"]["path"] == form.path && message["Deleted"]["was_dir"] == false {
                if background { self.reload_parked_skills(); } else { self.load_skills_page(); }
            } else {
                form.delete_error = Some(message["Error"]["message"].as_str().unwrap_or("Unexpected deletion response.").into());
            }
            return true;
        }
        if let Some(error) = message["Error"]["message"].as_str() { form.error = Some(error.into()); return true; }
        match step {
            Step::Load | Step::Check if message["FileContent"]["path"] == form.path => {
                let Some(source) = serde_json::from_value::<Vec<u8>>(message["FileContent"]["bytes"].clone()).ok().and_then(|b| String::from_utf8(b).ok()) else {
                    form.error = Some("Expected a UTF-8 skill file.".into()); return true;
                };
                if matches!(step,Step::Load) { form.error = form.load(&form.path.clone(), &source).err(); }
                else if form.original.as_ref() != Some(&source) { form.error = Some("The skill changed on disk. Reopen it before saving.".into()); }
                else { form.copy_next(self.daemon.as_ref()); }
            }
            Step::Create if message["FileCreated"]["path"] == form.path => {
                form.original = Some(String::new());
                form.copy_next(self.daemon.as_ref());
            }
            Step::Reserve(i) if message["FileCreated"]["path"] == form.attachment_path(i) => {
                form.send(self.daemon.as_ref(),Step::Copy(i));
            }
            Step::Copy(i) if message["FileWritten"]["path"] == form.attachment_path(i) => {
                form.files.items[i].bytes = None;
                form.copy_next(self.daemon.as_ref());
            }
            Step::Write if message["FileWritten"]["path"] == form.path => {
                if background { self.reload_parked_skills(); } else { self.load_skills_page(); }
            }
            _ => form.error = Some("Unexpected workspace response.".into()),
        }
        true
    }
}

#[test]
fn edits_preserve_skill_metadata_and_stay_in_workspace() {
    let mut form = Form::default();
    let path = workspace_path("/repo", "/repo/.neoism/skills/review/SKILL.md").unwrap();
    assert!(workspace_path("/repo", "/other/.neoism/skills/review/SKILL.md").is_none());
    assert!(workspace_path("/repo", ".neoism/skills/../SKILL.md").is_none());
    form.load(&path,"---\nname: review\ndescription: Review changes\nlicense: MIT\n---\nRead the diff.").unwrap();
    let body = "## Review\n- Check **tests**.\n- Include `café`.";
    form.instructions = TextEdit::new(body);
    form.prepare().unwrap();
    let saved = String::from_utf8(form.output).unwrap();
    assert!(saved.contains("license: MIT"));
    let mut reopened = Form::default();
    reopened.load(&path, &saved).unwrap();
    assert_eq!(reopened.instructions.text, body);
}