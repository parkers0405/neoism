use crate::{app::{App, Focus}, agent::slash::Picker, workflows::Panel};
use super::skills::Form;

#[derive(Default)]
pub(crate) struct PageForward {
    owner: Option<(String, String, u64)>,
    skills: Option<Box<Picker>>,
    skill: Option<Box<Form>>,
    automations: Option<Box<Panel>>,
}

impl App {
    fn owns_page_history(&self) -> bool {
        self.page_forward.owner.as_ref().is_some_and(|(workspace, root, tab)| {
            workspace == &self.workspace_id && root == &self.cwd && *tab == self.active_tab().id
        })
    }

    pub(super) fn page_arrow(&self, forward: bool) -> Option<bool> {
        if let Some(picker) = self.skills_page() {
            return Some(if forward { self.owns_page_history() && self.page_forward.skill.is_some() }
                else { picker.skill_form.as_ref().is_none_or(|form| !form.busy()) });
        }
        if let Some(panel) = &self.workflows { return Some(panel.can_step(forward)); }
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