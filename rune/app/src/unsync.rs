//! Local desktop rollback. No inbound event can select the updater branch.
use crate::{app::App, config, ui::modal::{Action, Modal}};
use std::{fs::{self, File}, io, path::Path, sync::mpsc, time::Duration};

const MARKER: &str = "all-devices.pending";

pub(crate) fn mark_pending(root: &Path) -> io::Result<()> {
    let path = root.join(MARKER);
    match File::create_new(&path) {
        Ok(file) => file.sync_all()?,
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists && path.symlink_metadata()?.is_file() => (),
        Err(e) => return Err(e),
    }
    #[cfg(unix)]
    File::open(root)?.sync_all()?;
    Ok(())
}

fn enrollment(root: &Path) -> io::Result<bool> {
    for name in [MARKER, "all-devices.restoring"] {
        match root.join(name).symlink_metadata() {
            Ok(_) => return Ok(true),
            Err(e) if e.kind() == io::ErrorKind::NotFound => (),
            Err(e) => return Err(e),
        }
    }
    let path = root.join("config.json");
    let raw = match fs::read_to_string(&path) {
        Ok(raw) => raw,
        Err(e) if e.kind() == io::ErrorKind::NotFound && !path.is_symlink() => return Ok(false),
        Err(e) => return Err(e),
    };
    let value: serde_json::Value = serde_json::from_str(&config::strip_trailing_commas(&config::strip_comments(&raw)))?;
    match value["agent"].get("all-devices") {
        None => Ok(false),
        Some(v) => v.as_bool().ok_or_else(|| io::Error::other("Invalid agent.all-devices setting")),
    }
}

pub(crate) fn enrolled() -> Result<bool, String> {
    enrollment(&config::dir()).map_err(|e| format!("Cannot verify All Devices status: {e}"))
}

pub(crate) fn restore() -> Result<File, String> {
    let root = config::dir();
    fs::create_dir_all(&root).map_err(|e| e.to_string())?;
    let lock = File::options().write(true).create(true).truncate(false).open(root.join("unsync.lock"))
        .map_err(|e| format!("Cannot lock local restore: {e}"))?;
    lock.try_lock().map_err(|_| "Unsync already in progress. Wait for it to finish.")?;
    config::update_at(&root, &[("agent.all-devices", false.into())])
        .map_err(|e| format!("Could not pause All Devices: {e}"))?;
    if let Err(reason) = crate::daemon::unsync_local().and_then(|_| verify_restored()) {
        // Lost acknowledgement, even after the remote end of this local socket
        // removed the file, is not authorization to update on a later retry.
        mark_pending(&root).map_err(|e| format!("{reason}. Could not retain restore marker: {e}"))?;
        return Err(reason);
    }
    Ok(lock)
}

pub(crate) fn verify_restored() -> Result<(), String> {
    if enrolled()? || config::read()["agent"]["all-devices"] != false {
        return Err("Restore is incomplete. Keep All Devices off and retry Unsync.".into());
    }
    Ok(())
}

pub(crate) fn has_edits(tabs: &[crate::tabs::Tab], navigation: &crate::tabs::ChatNavigation,
    attachments: &crate::agent::attach::Attachments, buffers: &std::collections::HashMap<String, crate::editor::Buffer>) -> bool {
    buffers.values().any(|b| b.dirty() || b.saving.is_some() || b.recovered.is_some())
        || tabs.iter().any(|t| !t.draft.text.is_empty() || !t.pastes.is_empty())
        || attachments.pending.values().any(|files| !files.is_empty())
        || navigation.drafts.values().any(|d| !d.edit.text.is_empty() || !d.attachments.is_empty() || !d.pastes.is_empty())
}

pub(crate) enum Pending {
    Restore { stable: bool, reply: mpsc::Receiver<Result<File, String>> },
    Update(mpsc::Receiver<Result<i32, String>>),
}

impl App {
    fn unsaved_before_restart(&self) -> bool {
        has_edits(&self.tabs, &self.chat_navigation, &self.attach, &self.buffers)
            || self.workspaces.iter().filter_map(|w| w.state.as_ref()).any(|w| w.unsaved_before_restart())
    }

    pub(crate) fn confirm_device_unsync(&mut self) {
        if cfg!(target_os = "ios") || self.unsync.is_some() { return; }
        self.modal = Some(Modal::unsync(Action::UnsyncOnly, Action::UnsyncStable));
    }

    pub(crate) fn begin_unsync(&mut self, stable: bool) {
        if cfg!(target_os = "ios") || self.unsync.is_some() { return; }
        if stable && self.unsaved_before_restart() {
            self.modal = Some(Modal::notice("Save your work first", "Save edits and drafts before returning to stable, or choose Unsync only to stay on nightly."));
            return;
        }
        self.checkpoint_identity_draft();
        self.save_session(true);
        let (send, reply) = mpsc::channel();
        match std::thread::Builder::new().name("local-unsync".into()).spawn(move || { let _ = send.send(restore()); }) {
            Ok(_) => self.unsync = Some(Pending::Restore { stable, reply }),
            Err(e) => self.modal = Some(Modal::notice("Could not start Unsync", &e.to_string())),
        }
    }

    pub(crate) fn poll_unsync(&mut self, tx: &mut rune::Tx) -> bool {
        let Some(pending) = &self.unsync else { return false };
        tx.wake_after(Duration::from_millis(100));
        match pending {
            Pending::Restore { stable, reply } => {
                let stable = *stable;
                let result = match reply.try_recv() {
                    Ok(result) => result,
                    Err(mpsc::TryRecvError::Empty) => return false,
                    Err(_) => Err("Restore interrupted. Retry Unsync.".into()),
                };
                self.unsync = None;
                let config = config::read();
                if config.is_object() { self.configure_devices(&config); }
                let lock = match result {
                    Err(reason) => {
                        self.modal = Some(Modal::notice("Unsync did not finish", &reason));
                        return true;
                    }
                    Ok(lock) => lock,
                };
                self.mobile_pairing.copies = Default::default();
                self.mobile_pairing.leader = None;
                self.mobile_pairing.leader_loaded = false;
                if let Some(settings) = &mut self.settings { settings.values = config.clone(); }
                let local: Vec<_> = self.device_sources().filter(|s| s.selection.is_none()).map(|s| s.id.to_owned()).collect();
                for id in local {
                    self.with_workspace(&id, |a| {
                        a.apply_config_reply(0, &serde_json::json!({"Config":{"value":config}}));
                        a.reset_catalog_requests();
                        a.refresh_catalog();
                        a.agent_resync(false);
                    });
                }
                if !stable {
                    self.modal = Some(Modal::notice("This computer is unsynced", "Local restore finished. You’re still on nightly."));
                } else if self.unsaved_before_restart() {
                    self.modal = Some(Modal::notice("Unsynced. Update paused", "Save your work, then run neoism update --force."));
                } else {
                    self.save_session(true);
                    let (send, reply) = mpsc::channel();
                    match std::thread::Builder::new().name("stable-update".into()).spawn(move || {
                        let _guard = lock;
                        let _ = send.send(crate::cli::stable_after_restore(&["update".into()]));
                    }) {
                        Ok(_) => self.unsync = Some(Pending::Update(reply)),
                        Err(e) => self.modal = Some(Modal::notice("Could not start stable update", &e.to_string())),
                    }
                }
            }
            Pending::Update(reply) => {
                self.modal = Some(match reply.try_recv() {
                    Err(mpsc::TryRecvError::Empty) => return false,
                    Ok(Ok(0)) if self.unsaved_before_restart() => Modal::notice("Stable update staged", "Save the new edits and quit Neoism to allow the updater to finish."),
                    Ok(Ok(0)) => {
                        // The staged helper waits for its invoking process to exit.
                        self.quit_requested = true;
                        Modal::notice("Stable update handed off", "The updater will finish the installation and restart Neoism.")
                    }
                    Ok(Err(e)) => Modal::notice("Stable update failed", &e),
                    Ok(Ok(code)) => Modal::notice("Stable update failed", &format!("Updater exited with code {code}. Retry with neoism update --force.")),
                    Err(_) => Modal::notice("Stable update interrupted", "Check your version before retrying."),
                });
                self.unsync = None;
            }
        }
        true
    }
}