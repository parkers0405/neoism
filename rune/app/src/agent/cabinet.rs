use crate::app::App;
use neoism_protocol::agent::{AgentClientMessage, Minister};

impl App {
    pub(super) fn cabinet_link(&self) -> Option<(u32, u64)> {
        self.daemon.as_ref().map(|d| (d.link_number, d.target_epoch()))
    }

    pub(crate) fn cabinet_enabled(&self) -> bool {
        self.catalog.cabinet.enabled && self.catalog.cabinet_link == self.cabinet_link()
    }

    pub(crate) fn can_manage_cabinet(&self) -> bool {
        !cfg!(target_os = "ios") && self.server.link.current.is_none()
    }

    pub(crate) fn toggle_cabinet(&self) {
        if self.can_manage_cabinet() {
            self.send_agent(AgentClientMessage::SetCabinetEnabled { enabled: !self.cabinet_enabled() });
        }
    }

    pub(crate) fn minister(&self, id: &str) -> Option<&Minister> {
        if !self.cabinet_enabled() { return None; }
        let entry = self.catalog.cabinet.items.iter().find(|e| e.session_id == id)?;
        self.threads.iter().any(|t| t.session_id == id && t.directory.as_ref() == Some(&entry.directory))
            .then_some(&entry.minister)
    }

    pub(crate) fn can_promote(&self, id: &str) -> bool {
        // A partial thread summary can lack agent metadata. Only the host can
        // establish the stored Build agent, ownership and task parentage.
        self.cabinet_enabled() && self.can_manage_cabinet() && !self.catalog.cabinet.items.iter().any(|e| e.session_id == id)
            && !self.is_neo_session(id) && !self.families.is_child(id)
            && self.threads.iter().any(|t| t.session_id == id && t.external_provider.is_none()
                && t.agent.as_deref().is_none_or(|agent| agent == "build")
                && t.directory.as_deref().is_some_and(|dir| !dir.is_empty()))
    }

    pub(crate) fn set_minister(&mut self, id: &str, minister: Option<Minister>) {
        if !self.can_manage_cabinet() || minister.as_ref().is_some_and(|m| !m.valid()) { return; }
        if self.minister(id).is_none() && (minister.is_none() || !self.can_promote(id)) { return; }
        if let Some(directory) = self.threads.iter().find(|t| t.session_id == id).and_then(|t| t.directory.clone()) {
            if minister.is_none() { self.catalog.minister_saves.remove(id); }
            self.send_agent(AgentClientMessage::SetMinister { session_id: id.into(), directory, minister });
        }
    }
}