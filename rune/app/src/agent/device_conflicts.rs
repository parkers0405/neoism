//! Discovery is read-only. Only an exact host reply can put a badge on a project.
use crate::app::{App, Sidebar};
use neoism_protocol::agent::AgentClientMessage;
use std::{collections::HashMap, time::{Duration, Instant}};

#[derive(Default)]
pub(crate) struct Conflicts {
    next: Option<Instant>,
    cursor: usize,
    reports: HashMap<(String, String, String), String>,
}

impl Conflicts {
    pub(super) fn has(&self, group: &str) -> bool {
        self.reports.keys().any(|(_, repo, _)| group.strip_prefix("repo:") == Some(repo))
    }
}

impl App {
    pub(super) fn receive_device_conflict(&mut self, path: String, repo: String, conflict: bool, branch: Option<String>, detail: Option<String>) -> bool {
        if !self.mobile_pairing.all || repo.is_empty() { return false; }
        let key = (self.workspace_id.clone(), repo, path);
        if !conflict { return self.mobile_pairing.conflicts.reports.remove(&key).is_some(); }
        let Some(host) = self.device_name(self.server.link.current.as_ref()) else { return false };
        if !self.threads.iter().chain(self.catalog.summaries()).any(|t| t.directory.as_ref() == Some(&key.2)
            && t.git_repo_key.as_ref() == Some(&key.1)) { return false; }
        let detail = detail.as_deref().filter(|s| !s.is_empty()).unwrap_or("Compare the conflicting edits on this desktop before continuing.");
        let branch = branch.map_or(String::new(), |b| format!(" · {b}"));
        let report = format!("{host}{branch}\n{}\n{detail}", key.2);
        if self.mobile_pairing.conflicts.reports.get(&key) == Some(&report) { return false; }
        self.mobile_pairing.conflicts.reports.insert(key, report);
        true
    }

    pub(super) fn show_device_conflict(&mut self, group: &str) {
        let reports: Vec<_> = self.mobile_pairing.conflicts.reports.iter().filter_map(|((_, repo, _), detail)|
            (group.strip_prefix("repo:") == Some(repo)).then_some(detail.as_str())).collect();
        if !reports.is_empty() { self.modal = Some(crate::ui::modal::Modal::notice("Sync conflict", &reports.join("\n\n"))); }
    }

    pub(crate) fn device_history_tick(&mut self, tx: &mut rune::Tx) -> bool {
        if !self.mobile_pairing.all { return false; }
        let changed = self.poll_leader(tx) | self.poll_offices(tx) | self.journal_identity_draft(tx) | self.compute_tick(tx);
        if self.sidebar != Some(Sidebar::Conversations) { return changed; }
        let now = Instant::now();
        if let Some(next) = self.mobile_pairing.conflicts.next && next > now {
            tx.wake_after(next - now);
            return changed;
        }
        // Keep requests below the daemon's concurrent job limit. No new transport,
        // workspace registration or outbox entry is created to obtain a status.
        let mut paths = Vec::new();
        for (group, project) in self.device_groups() {
            let Some(repo) = group.strip_prefix("repo:git:v1:").filter(|hash| hash.len() == 64) else { continue };
            for (s, directory) in project.paths {
                if directory.is_empty() || s.daemon.is_none() { continue; }
                paths.push((s, directory, format!("git:v1:{repo}")));
            }
        }
        let start = self.mobile_pairing.conflicts.cursor;
        for (s, path, key) in paths.iter().skip(start).take(2) {
            let Some(daemon) = s.daemon else { continue };
            let request = AgentClientMessage::ProjectSync { directory: (*path).into(), git_repo_key: key.clone(), enabled: None };
            match (s.selection, daemon.http_target()) {
                (None, None) if !cfg!(target_os = "ios") => daemon.agent(&request),
                (Some(c), Some(target)) if c.endpoint == target.url && c.auth_token == target.auth_token
                    && crate::device_pair::is_session(&c.endpoint)
                    && (url::Url::parse(&c.endpoint).is_ok_and(|url| url.path() == crate::device_pair::SESSION)
                        || c.paired_workspace.as_ref().is_some_and(|root| !root.is_empty() && std::path::Path::new(path).starts_with(root))) => {
                    daemon.paired_prompt(crate::daemon::Family::Agent, target, request);
                }
                _ => {}
            }
        }
        let more = start + 2 < paths.len();
        let delay = Duration::from_secs(if more || paths.is_empty() { 3 } else { 30 });
        self.mobile_pairing.conflicts.cursor = if more { start + 2 } else { 0 };
        self.mobile_pairing.conflicts.next = Some(now + delay);
        tx.wake_after(delay);
        changed
    }
}