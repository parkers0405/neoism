use crate::app::App;
use neoism_protocol::agent::{AgentClientMessage, Minister};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CabinetRole { Minister, Governor }

impl App {
    pub(super) fn cabinet_link(&self) -> Option<(u32, u64)> {
        self.daemon.as_ref().map(|d| (d.link_number, d.target_epoch()))
    }

    // The wire flag indicates an authorized catalog, not a user preference.
    pub(crate) fn cabinet_available(&self) -> bool {
        self.catalog.cabinet.enabled && self.catalog.cabinet_link == self.cabinet_link()
    }

    pub(crate) fn can_manage_cabinet(&self) -> bool {
        !cfg!(target_os = "ios") && self.server.link.current.is_none()
    }

    pub(crate) fn cabinet_target(&self, id: &str) -> Option<(&str, &str)> {
        if let Some(t) = self.threads.iter().find(|t| t.session_id == id) {
            return Some((&t.title, t.directory.as_deref()?));
        }
        let root = self.families.root_of(id);
        let member = self.families.roster(root).iter().find(|m| m.id == id)?;
        let thread = self.threads.iter().find(|t| t.session_id == root)?;
        Some((&member.title, thread.directory.as_deref()?))
    }

    pub(crate) fn appointment(&self, id: &str) -> Option<(CabinetRole, &Minister)> {
        if !self.cabinet_available() { return None; }
        let catalog = &self.catalog.cabinet;
        let (role, entry) = catalog.items.iter().find(|e| e.session_id == id).map(|e| (CabinetRole::Minister, e))
            .or_else(|| catalog.governors.iter().find(|e| e.session_id == id).map(|e| (CabinetRole::Governor, e)))?;
        if role == CabinetRole::Governor && entry.directory.is_empty() { return None; }
        self.cabinet_target(id).is_some_and(|(_, dir)| dir == entry.directory)
            .then_some((role, &entry.minister))
    }

    pub(crate) fn cabinet_profile(&self, id: &str) -> Option<&Minister> {
        self.appointment(id).map(|(_, profile)| profile)
    }

    #[cfg(test)]
    pub(crate) fn minister(&self, id: &str) -> Option<&Minister> {
        self.appointment(id).filter(|(role, _)| *role == CabinetRole::Minister).map(|(_, m)| m)
    }

    pub(crate) fn can_promote(&self, id: &str) -> bool {
        self.can_appoint(id, CabinetRole::Minister)
    }

    pub(crate) fn can_appoint(&self, id: &str, role: CabinetRole) -> bool {
        // The host checks ownership. Work eligibility does not restrict titles.
        let catalog = &self.catalog.cabinet;
        self.cabinet_available() && self.can_manage_cabinet() && !catalog.items.iter().chain(&catalog.governors).any(|e| e.session_id == id)
            && !self.catalog.minister_saves.get(id).is_some_and(|p| p.role != role && p.in_flight())
            && !self.is_neo_session(id) && self.cabinet_target(id).is_some_and(|(_, dir)| !dir.is_empty())
    }

    pub(crate) fn set_appointment(&mut self, id: &str, role: CabinetRole, minister: Option<Minister>) {
        if !self.can_manage_cabinet() || minister.as_ref().is_some_and(|m| !m.valid()) { return; }
        if self.appointment(id).map(|a| a.0) != Some(role) && (minister.is_none() || !self.can_appoint(id, role)) { return; }
        if let Some((_, directory)) = self.cabinet_target(id) {
            let directory = directory.to_owned();
            if minister.is_none() { self.catalog.minister_saves.remove(id); }
            self.send_agent(match role {
                CabinetRole::Minister => AgentClientMessage::SetMinister { session_id: id.into(), directory, minister },
                CabinetRole::Governor => AgentClientMessage::SetGovernor { session_id: id.into(), directory, governor: minister },
            });
        }
    }
}