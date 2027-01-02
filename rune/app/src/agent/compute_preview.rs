//! Native headless scenes use the ordinary serializer and workspace queues, but
//! no live sockets. Replies are injected on the link that received the request.
use crate::{app::App, daemon::{Daemon, Family}};
use neoism_protocol::agent::{AgentClientMessage as Request, AgentServerMessage as Reply};

type Capture = Box<dyn Fn() -> Vec<(u64, Family, serde_json::Value, Option<String>)>>;
pub(crate) struct Peers {
    requests: Vec<(String, String, Capture)>,
    mode: &'static str,
}

impl App {
    pub(crate) fn init_compute_preview(&mut self, mode: &'static str) {
        if std::env::var_os("NEOISM_RUNE_OFFLINE").is_none() { return; }
        let mut peers = Peers { requests: Vec::new(), mode };
        let ids: Vec<_> = self.device_sources().map(|s| (s.id.to_owned(), s.name.to_owned())).collect();
        for (id, name) in ids {
            let (daemon, capture) = Daemon::capture_scoped_requests();
            if mode == "saved" && name != "Laptop" { continue; }
            self.with_workspace(&id, |a| {
                if mode == "unauthorized" && name == "Studio" && let Some(c) = &mut a.server.link.current {
                    c.auth_token = None;
                }
                if let Some(c) = &a.server.link.current {
                    daemon.preview_compute_target(crate::daemon::Target { url: c.endpoint.clone(), auth_token: c.auth_token.clone(), pairing_token: None });
                }
                a.daemon = Some(daemon);
                a.mobile_outbox.ready = true;
                if mode == "duplicate" && name == "Studio" {
                    let mut duplicate = a.threads.last().unwrap().clone();
                    duplicate.directory = Some("/other/site".into());
                    duplicate.session_id = "other-site".into();
                    a.threads.push(duplicate);
                }
                if matches!(mode, "offline" | "fallback") && name == "Studio" { a.connection = crate::app::Connection::Connecting; }
            });
            peers.requests.push((id, name, Box::new(capture)));
        }
        self.composer.selection.agent = "build".into();
        self.local_name = "Taylor".into();
        if matches!(mode, "phone" | "offline" | "fallback") {
            let preferred = self.device_sources().find(|s| s.name == if mode == "phone" { "Mini" } else { "Studio" }).map(|s| s.identity());
            self.mobile_pairing.compute.preferred = preferred;
        }
        if self.active_session().is_none() {
            self.tabs[self.active].project = Some(crate::tabs::DraftProject { host: super::task_state::host(self), path: Some(self.cwd.clone()) });
        }
        self.composer.selection.model = "openai/gpt-6.1-sol".into();
        self.composer.selection.connection_id = None;
        self.model = self.composer.selection.model.clone();
        self.tabs[self.active].selection = Some(self.composer.selection.clone());
        if let Some(sid) = self.active_session() && let Some(s) = self.sessions.get_mut(&sid) {
            s.selection = Some(self.composer.selection.clone());
        }
        self.mobile_pairing.compute.fixture = Some(peers);
    }

    pub(super) fn drive_compute_fixture(&mut self) -> bool {
        let Some(peers) = &self.mobile_pairing.compute.fixture else { return false };
        let mode = peers.mode;
        let mut events = Vec::new();
        for (id,name,requests) in &peers.requests {
            for (_, family, raw, _) in requests() {
                let Ok(request) = serde_json::from_value::<Request>(raw) else { continue };
                let reply = match request {
                    Request::GetComputeCapabilities { request_id, directory } => {
                        let allowed = (name == "Laptop" && !matches!(mode, "phone" | "fallback")) || (name == "Studio" && mode != "single") || (name == "Mini" && matches!(mode, "offline" | "phone" | "fallback"));
                        eprintln!("[compute] capabilities {name} directory={directory} compatible={allowed}");
                        Reply::ComputeCapabilities { request_id, directory, enabled: true, desktop: true, platform: "macos".into(),
                            git_repo_key: Some(format!("git:v1:{}", "a".repeat(64))), branch: Some("main".into()),
                            models: if allowed { vec!["openai/gpt-6.1-sol".into()] } else { vec![] } }
                    }
                    Request::CreateThread { directory, model, agent, .. } => {
                        eprintln!("[compute] create target={name} path={directory:?} model={model:?} visible_root={}", self.cwd);
                        Reply::ThreadCreated { session_id: "created-site".into(), title: None, model, agent,
                            directory: if mode == "reject" { Some("/wrong/site".into()) } else { directory } }
                    }
                    Request::SubmitPrompt { session_id, message_id, model, author, .. } => {
                        eprintln!("[compute] submit target={name} family={family:?} session={session_id} model={model:?} author={author:?} visible_root={} receipt=accepted", self.cwd);
                        Reply::MobilePromptReceipt { session_id, message_id, accepted: true, retryable: false, error: None }
                    }
                    _ => continue,
                };
                events.push((id.clone(), reply));
            }
        }
        let changed = !events.is_empty();
        for (id, reply) in events { self.with_workspace(&id, |a| { a.apply_agent(reply); }); }
        changed
    }
}