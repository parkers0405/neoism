//! Root Neo identity and transport only; its presentation belongs to the shell.
use crate::{app::App, daemon::{self, Target}};
use serde_json::Value;
use tokio::sync::oneshot;

#[derive(Default)]
pub(crate) struct State {
    target: Option<Target>,
    id: Option<String>,
    pending: Option<oneshot::Receiver<Result<Value, String>>>,
    workspace: String,
}

pub(crate) fn session_is_neo(session: &Value) -> bool {
    ["agent", "mode", "sessionRole"].iter().any(|key| session[*key].as_str() == Some("neo"))
}

impl App {
    /// Whether the active conversation is Neo. Identity comes from agent/mode, never title.
    pub fn is_neo(&self) -> bool {
        matches!(&self.active_tab().kind, crate::tabs::TabKind::Agent { session: Some(id) } if self.is_neo_session(id))
    }

    pub(crate) fn is_neo_session(&self, id: &str) -> bool {
        self.sessions.get(id).and_then(|s| s.selection.as_ref()).is_some_and(|s| s.agent == "neo")
            || self.neo.id.as_deref() == Some(id)
    }

    /// Open/resume the server's persistent root assistant; repeated clicks are single-flight.
    pub fn open_neo(&mut self) {
        let Some(daemon) = &self.daemon else { return self.neo_error("Connect to the local daemon before opening Neo.".into()); };
        let target = daemon.http_target();
        if self.neo.target != target { self.neo = State { target: target.clone(), ..Default::default() }; }
        if let Some(id) = self.neo.id.clone() {
            self.open_neo_session(&id);
            return;
        }
        if self.neo.pending.is_some() {
            // A second click after switching local workspaces is still the same request,
            // but its eventual navigation belongs to the workspace just clicked.
            self.neo.workspace = self.workspace_id.clone();
            return;
        }
        let base = match daemon::root_agent_http_endpoint(target.as_ref()) {
            Ok(base) => base,
            Err(error) => return self.neo_error(error),
        };
        let (send, receive) = oneshot::channel();
        let wake = self.waker.clone();
        match std::thread::Builder::new().name("rune-neo".into()).spawn(move || {
            let result = tokio::runtime::Builder::new_current_thread().enable_all().build()
                .map_err(|_| "Could not start the Neo client".to_owned()).and_then(|runtime| runtime.block_on(async {
                    let (mut url, token) = base;
                    url.path_segments_mut().map_err(|_| "Invalid daemon address")?.pop_if_empty().extend(["v2", "neo", "session"]);
                    let client = reqwest::Client::builder().timeout(std::time::Duration::from_secs(30))
                        .redirect(reqwest::redirect::Policy::none()).build().map_err(|e| e.to_string())?;
                    let request = client.post(url);
                    let request = match token { Some(token) => request.bearer_auth(token), None => request };
                    let response = request.send().await.map_err(|e| e.to_string())?;
                    if !response.status().is_success() { return Err(format!("Neo could not be opened ({})", response.status())); }
                    response.json::<Value>().await.map_err(|e| e.to_string())
                }));
            if send.send(result).is_ok() && let Some(wake) = wake { wake(); }
        }) {
            Ok(_) => { self.neo.pending = Some(receive); self.neo.workspace = self.workspace_id.clone(); }
            Err(_) => self.neo_error("Could not start the Neo worker".into()),
        }
    }

    pub(crate) fn poll_neo(&mut self) -> bool {
        let Some(pending) = &mut self.neo.pending else { return false; };
        let result = match pending.try_recv() {
            Ok(result) => result,
            Err(oneshot::error::TryRecvError::Empty) => return false,
            Err(oneshot::error::TryRecvError::Closed) => Err("The Neo worker stopped unexpectedly".into()),
        };
        self.neo.pending = None;
        if self.daemon.as_ref().and_then(|d| d.http_target()) != self.neo.target { self.neo = State::default(); return false; }
        match result {
            Ok(session) if session_is_neo(&session) => {
                if let Some(id) = session["id"].as_str().filter(|id| !id.is_empty()) {
                    self.neo.id = Some(id.to_owned());
                    if self.workspace_id == self.neo.workspace { self.open_neo_session(id); }
                } else { self.neo_error("Neo returned no session ID".into()); }
            }
            Ok(_) => self.neo_error("The daemon returned a non-Neo session".into()),
            Err(error) => self.neo_error(error),
        }
        true
    }

    fn open_neo_session(&mut self, id: &str) {
        self.hide_neo_session(id);
        let selection = self.sessions.entry(id.to_owned()).or_default().selection.get_or_insert_with(Default::default);
        selection.agent = "neo".into();
        self.open_conversation(id);
        self.restore_composer_selection();
    }

    fn neo_error(&mut self, error: String) {
        self.modal = Some(crate::ui::modal::Modal::notice("Cannot open Neo", &error));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn neo_connection_commands_open_local_pickers_without_sending_prompts() {
        use crate::agent::slash::Kind;
        use neoism_protocol::agent::AgentClientMessage as Client;
        let mut app = App::new();
        app.chat_first = true;
        app.open_neo_session("root-neo");
        for (command, kind) in [("/connect", Kind::Connect), ("/mcp", Kind::Mcp)] {
            app.agent_sent.borrow_mut().clear();
            app.tabs[app.active].draft.text = command.into();
            assert!(app.submit_command(&mut rune::Tx::default()));
            assert_eq!(app.composer.picker.as_ref().unwrap().kind, kind);
            let sent = app.agent_sent.borrow();
            assert_eq!(sent.len(), 1);
            assert!(matches!(serde_json::from_str::<Client>(&sent[0]).unwrap(),
                Client::ConnectListProviders { .. } | Client::ShowMcp { .. }));
        }
    }
    #[test]
    fn typing_hands_off_to_first_visible_reply_during_streaming() {
        let mut app = App::new();
        app.neo_lights.reduced = false;
        app.load_fixture("root-neo", "Neo", r#"[
            {"id":"q","kind":"User","role":"User","text":"Hello"},
            {"id":"a","kind":"Assistant","role":"Assistant","text":"Hi","usage":{"input":2717,"output":0,"total":2717}}
        ]"#);
        app.neo.id = Some("root-neo".into());
        let session = app.sessions.get_mut("root-neo").unwrap();
        session.context_limit = Some(1_000_000);
        session.streaming = true;
        let reply = session.messages.pop().unwrap();
        assert!(app.tick_activity().0);
        for i in 0..60 { app.tick_neo_lights(i as f64 / 60.0, true); }
        app.sessions.get_mut("root-neo").unwrap().messages.push(reply);
        assert!(!app.tick_activity().0);
        app.tick_neo_lights(1.0, false);
        assert_eq!(app.neo_lights.arriving.as_deref(), Some("a"));
        assert_eq!(app.context_label().as_deref(), Some("2717 (<1%)"));
    }
    #[test]
    fn neo_uses_default_until_a_session_model_is_selected() {
        let mut app = App::new();
        app.update_default_model(Some("local/one"));
        app.open_neo_session("root-neo");
        assert_eq!(app.composer.selection.model, "local/one");
        assert_ne!(app.model, "Select model");
        app.composer.selection.model = "local/two".into();
        app.update_default_model(Some("local/three"));
        assert_eq!(app.composer.selection.model, "local/two");
    }
    #[test]
    fn identity_is_metadata_not_title_or_delegation() {
        for key in ["agent", "mode", "sessionRole"] { assert!(session_is_neo(&serde_json::json!({(key): "neo"}))); }
        assert!(!session_is_neo(&serde_json::json!({"title":"Neo", "neoSessionId":"parent"})));
    }

    #[test]
    fn root_endpoint_retains_daemon_origin_but_never_a_workspace_scope() {
        let target = Target { url: "ws://127.0.0.1:9878/proxy/session".into(), auth_token: Some("operator".into()), pairing_token: None };
        let (url, token) = daemon::root_agent_http_endpoint(Some(&target)).unwrap();
        assert_eq!(url.as_str(), "http://127.0.0.1:9878/proxy/agent/system");
        assert_eq!(token.as_deref(), Some("operator"));
        assert!(url.query().is_none());
        assert!(!url.path().contains("workspaces"));
    }

    #[test]
    fn reopening_reuses_the_tab_and_posts_neo_despite_a_stale_composer_mode() {
        let mut app = App::new();
        app.neo.id = Some("root-neo".into());
        app.open_neo_session("root-neo");
        let tab = app.active_tab().id;
        let count = app.tabs.len();
        app.open_neo_session("root-neo");
        assert_eq!(app.tabs.len(), count);
        assert_eq!(app.active_tab().id, tab);
        assert!(app.is_neo());
        assert_eq!(app.tab_title(app.active_tab()), "Neo");
        app.composer.selection.agent = "plan".into();
        app.submit_prompt("root-neo", "Hello".into());
        assert!(app.agent_sent.borrow().iter().filter_map(|s| serde_json::from_str::<neoism_protocol::agent::AgentClientMessage>(s).ok())
            .any(|m| matches!(m, neoism_protocol::agent::AgentClientMessage::SubmitPrompt { mode: Some(mode), .. } if mode == "neo")));
        assert!(app.threads.iter().all(|t| t.session_id != "root-neo"));
    }

    #[test]
    fn fixtures_can_select_neo_using_session_agent_mode() {
        let mut app = App::new();
        app.load_fixture("fixture", "Not an identity", "[]");
        app.sessions.get_mut("fixture").unwrap().selection.get_or_insert_with(Default::default).agent = "neo".into();
        assert!(app.is_neo());
        assert_eq!(app.tab_title(app.active_tab()), "Neo");
    }
}