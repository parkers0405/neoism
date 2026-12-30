use crate::{app::{App, Connection}, daemon::Family, ui::modal::Modal};
use neoism_protocol::agent::{NeoAvatar, NeoProfileChange, NeoProfileUpdate, config_neo_avatar};
use std::time::{Duration, Instant};

#[derive(Default)]
pub(crate) struct Profile {
    pub(crate) local_edit: Option<Instant>,
    // While pairing, keep only the chosen identity, not a fallback's colours or finish mask.
    choice: Option<(crate::servers::Selection, Option<usize>, usize)>,
    preview: Option<super::Look>,
    session: Option<String>,
    pending: Option<(u64, Instant, Option<String>)>,
    failure: Option<String>,
}

impl Profile {
    pub(crate) fn preview(&self) -> Option<super::Look> { self.preview }
    pub(crate) fn ready(&self) -> bool { self.session.is_some() }
    pub(crate) fn saving(&self) -> bool { self.pending.is_some() }
    pub(crate) fn disconnect(&mut self) {
        self.preview = None;
        self.session = None;
        if self.pending.take().is_some() {
            self.failure = Some("Lost connection before the host confirmed the change. Check Neo after reconnecting.".into());
        }
    }
}

impl App {
    pub(crate) fn workspace_profile_device(&self) -> bool {
        self.server.link.current.as_ref().is_some_and(|s| crate::device_pair::is_session(&s.endpoint))
            && !self.paired_chat_device()
    }

    pub(crate) fn paired_profile_device(&self) -> bool {
        self.server.link.current.as_ref().is_some_and(|s| crate::device_pair::is_session(&s.endpoint))
    }

    pub(crate) fn choose_neo_identity(&mut self, clay: Option<usize>, shape: usize) {
        if self.paired_profile_device() && (!self.neo_profile.ready() || self.neo_profile.saving()
            || !self.workspace_ready || self.connection != Connection::Connected) {
            self.neo_profile.choice = self.server.link.current.clone().map(|host| (host, clay, shape));
            return;
        }
        self.neo_profile.choice = None;
        let mut look = self.neo_lights.look;
        look.clay = clay;
        if clay.is_none() { look.shape = shape; }
        if look != self.neo_lights.look { self.edit_neo_profile(NeoProfileChange::Look(look)); }
    }

    fn flush_neo_choice(&mut self) -> bool {
        if self.neo_profile.choice.is_none() || !self.neo_profile.ready() || self.neo_profile.saving()
            || !self.workspace_ready || self.connection != Connection::Connected { return false; }
        let Some((host, clay, shape)) = self.neo_profile.choice.take() else { return false };
        if self.server.link.current.as_ref() != Some(&host) { return false; }
        self.choose_neo_identity(clay, shape);
        true
    }

    pub(crate) fn receive_neo_profile(&mut self, session: String, avatar: NeoAvatar, request_id: u64, error: Option<String>) -> bool {
        if !self.paired_chat_device() || self.connection != Connection::Connected { return false; }
        self.accept_neo_profile(session, avatar, request_id, error)
    }

    pub(crate) fn accept_neo_profile(&mut self, session: String, avatar: NeoAvatar, request_id: u64, error: Option<String>) -> bool {
        if session.is_empty() || self.neo_profile.session.as_ref().is_some_and(|current| current != &session) { return false; }
        let profile = &mut self.neo_profile;
        if request_id == 0 {
            if error.is_none() { profile.session = Some(session); }
            else { profile.session = None; }
        } else {
            if profile.session.as_ref() != Some(&session) { return false; }
            let Some((_, _, name)) = profile.pending.take_if(|(id, _, _)| *id == request_id) else { return false; };
            if error.is_none() && profile.preview.is_some_and(|look| look != avatar.look) {
                profile.failure = Some("The host did not apply this avatar. Update Neoism on the paired desktop.".into());
            }
            profile.preview = None;
            if error.is_none() && name.is_some() && self.neo_lights.rename.as_ref().map(|edit| &edit.text) == name.as_ref() {
                self.neo_lights.rename = None;
            }
        }
        if let Some(error) = error { profile.failure = Some(error); }
        self.neo_lights.set_paired(Some(avatar));
        self.flush_neo_choice();
        true
    }

    pub(crate) fn poll_neo_profile(&mut self, tx: &mut rune::Tx) -> bool {
        let changed = self.flush_neo_choice();
        if let Some((_, deadline, _)) = self.neo_profile.pending {
            if let Some(wait) = deadline.checked_duration_since(Instant::now()) { tx.wake_after(wait); }
            else {
                self.neo_profile.pending = None;
                self.neo_profile.preview = None;
                self.neo_profile.failure = Some("The host did not confirm the change. Check the connection and review Neo before retrying.".into());
            }
        }
        if self.modal.is_none() && let Some(error) = self.neo_profile.failure.take() {
            self.modal = Some(Modal::notice("Neo profile update", &error));
            return true;
        }
        changed
    }

    pub(crate) fn edit_neo_profile(&mut self, change: NeoProfileChange) {
        if let Err(reason) = self.submit_neo_profile(change) {
            self.modal = Some(Modal::notice("Could not save Neo profile", reason));
        }
    }

    fn submit_neo_profile(&mut self, change: NeoProfileChange) -> Result<(), &'static str> {
        let expected = self.neo_lights.avatar();
        change.clone().apply(&mut expected.clone())?;
        if !self.paired_profile_device() {
            if cfg!(target_os = "ios") || self.neo_lights.follows_host() || self.server.link.current.is_some()
                || self.daemon.as_ref().is_some_and(|d| d.http_target().is_some()) { return Err("Reconnect to the paired host first."); }
            let rename = matches!(change, NeoProfileChange::Name(_));
            let avatar = config_neo_avatar(&crate::config::dir().join("config.json"), &crate::config::state_dir(), Some((&expected, change)))?;
            self.neo_profile.local_edit = Some(Instant::now());
            self.neo_lights.set_local(avatar);
            if rename { self.neo_lights.rename = None; }
            return Ok(());
        }
        let offline = "Reconnect to the paired host before editing Neo.";
        let daemon = self.daemon.as_ref().ok_or(offline)?;
        let selection = self.server.link.current.as_ref().ok_or(offline)?;
        if self.connection != Connection::Connected || !self.workspace_ready || !daemon.http_target().is_some_and(|t|
            t.url == selection.endpoint && t.auth_token.is_some() && t.auth_token == selection.auth_token) { return Err(offline); }
        let daemon = if self.workspace_profile_device() {
            self.personal_client().ok_or(offline)?.clone()
        } else { daemon.clone() };
        let session = self.neo_profile.session.clone().ok_or("Waiting for profile editing support. If this persists, update Neoism on the paired desktop.")?;
        if self.neo_profile.saving() { return Err("Wait for the host to confirm the previous change."); }
        let name = match &change { NeoProfileChange::Name(name) => Some(name.clone()), _ => None };
        self.neo_profile.preview = match &change { NeoProfileChange::Look(look) => Some(*look), _ => None };
        let message = serde_json::json!(NeoProfileUpdate { session, expected, change });
        let id = daemon.request(Family::NeoProfile, message, None);
        self.neo_profile.pending = Some((id, Instant::now() + Duration::from_secs(12), name));
        Ok(())
    }
}