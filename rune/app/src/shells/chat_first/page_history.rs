use crate::{app::{App, Focus}, agent::slash::Picker, workflows::Panel};
use super::skills::Form;

// Project metadata can arrive after the click. The workspace and session IDs, unlike
// the directory, tab position or catalog row, identify both ends throughout hydration.
struct Visit {
    workspace: String,
    session: String,
}

pub(crate) struct BuildLink {
    neo: Visit,
    build: Visit,
}

#[derive(Default)]
pub(crate) struct PageForward {
    owner: Option<(String, String, u64)>,
    skills: Option<Box<Picker>>,
    skill: Option<Box<Form>>,
    automations: Option<Box<Panel>>,
}

impl App {
    pub(crate) fn discard_build_link(&mut self) {
        if self.build_link.take().is_some() && let Some(id) = self.chat_navigation.parked.take() {
            self.release_closed_agent(&id);
        }
    }

    pub(crate) fn open_linked_build(&mut self, target: &str) {
        if !super::desktop_chat(self) || !self.is_neo() { return self.open_conversation(target); }
        let Some(session) = self.active_session() else { return };
        if session == target { return; }
        self.discard_build_link();
        let neo = Visit { workspace: self.workspace_id.clone(), session };
        if let Some(index) = self.build_workspace(target) {
            self.select_workspace(index);
            self.open_conversation(target);
        } else {
            self.open_linked_chat(target);
        }
        let build = Visit { workspace: self.workspace_id.clone(), session: target.into() };
        self.build_link = Some(BuildLink { neo, build });
    }

    pub(super) fn linked_destination(&self, forward: bool) -> Option<(&str, usize)> {
        let link = self.build_link.as_ref()?;
        let (from, to) = if forward { (&link.neo, &link.build) } else { (&link.build, &link.neo) };
        if from.workspace != self.workspace_id || !matches!(&self.active_tab().kind,
            crate::tabs::TabKind::Agent { session: Some(id) } if id == &from.session) { return None; }
        Some((&to.session, self.workspace_index(&to.workspace)?))
    }

    pub(super) fn step_link(&mut self, forward: bool) {
        let Some((session, index)) = self.linked_destination(forward) else { return };
        let session = session.to_owned();
        let link = self.build_link.take();
        self.close_prompt_picker();
        if self.workspace_active == index {
            self.open_linked_chat(&session);
        } else {
            self.select_workspace(index);
            if self.workspace_active == index { self.open_conversation(&session); }
        }
        self.build_link = link;
        self.focus = Focus::Content;
    }

    fn owns_page_history(&self) -> bool {
        self.page_forward.owner.as_ref().is_some_and(|(workspace, root, tab)| {
            workspace == &self.workspace_id && root == &self.cwd && *tab == self.active_tab().id
        })
    }

    pub(super) fn page_arrow(&self, forward: bool) -> Option<bool> {
        if let Some(picker) = self.skills_page() {
            if self.active_tab().kind == crate::tabs::TabKind::Skills && picker.skill_form.is_none()
                && !(forward && self.owns_page_history() && self.page_forward.skill.is_some()) { return None; }
            return Some(if forward { self.owns_page_history() && self.page_forward.skill.is_some() }
                else { picker.skill_form.as_ref().is_none_or(|form| !form.busy()) });
        }
        if let Some(panel) = &self.workflows {
            if self.active_tab().kind == crate::tabs::TabKind::Automations && !panel.has_page_step(forward) { return None; }
            return Some(panel.can_step(forward));
        }
        if forward && self.owns_page_history() && self.composer.picker.is_none() {
            if self.page_forward.skills.is_some() && self.chat_chrome.show_skills { return Some(true); }
            if self.page_forward.automations.is_some() && self.chat_chrome.show_automations { return Some(true); }
        }
        None
    }

    pub(super) fn step_page(&mut self, forward: bool) {
        if self.page_arrow(forward) != Some(true) { return; }
        if !forward {
            self.page_forward.owner = Some((self.workspace_id.clone(),self.cwd.clone(),self.active_tab().id));
        }
        if self.skills_page().is_some() {
            let picker = self.composer.picker.as_mut().unwrap();
            if forward {
                picker.query.focused = false;
                picker.skill_form = self.page_forward.skill.take().map(|form| *form);
            } else if let Some(form) = picker.skill_form.take() {
                self.page_forward.skill = Some(Box::new(form));
            } else {
                self.page_forward.skills = self.composer.picker.take().map(Box::new);
                self.close_prompt_picker();
            }
        } else if let Some(panel) = &mut self.workflows {
            if !panel.step_inside(forward) {
                self.page_forward.automations = self.workflows.take().map(Box::new);
                self.tabs[self.active].draft.focused = true;
            }
        } else if forward {
            self.tabs[self.active].draft.focused = false;
            if let Some(picker) = self.page_forward.skills.take() {
                self.composer.picker = Some(*picker);
                if self.composer.picker.as_ref().is_some_and(|p| p.loading) { self.load_skills_page(); }
            } else if let Some(panel) = self.page_forward.automations.take() {
                self.workflows = Some(*panel);
            }
        }
        self.focus = Focus::Content;
    }
}