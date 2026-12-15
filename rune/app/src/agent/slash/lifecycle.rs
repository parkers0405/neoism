//! Authentication is a deliberate workflow, not a dismiss-on-background-click menu.
use super::{Kind, catalog};
use crate::app::App;
use neoism_protocol::agent::AgentClientMessage as Client;
use std::time::{Duration, Instant};

pub(super) struct McpOauthCheck {
    callback: Option<tokio::sync::mpsc::Receiver<Client>>,
    directory: String,
    next: Instant,
    deadline: Instant,
    was_connected: bool,
}

const MCP_CHECK_INTERVAL: Duration = Duration::from_secs(2);
const MCP_CHECK_TIMEOUT: Duration = Duration::from_secs(600);

// A browser on a joined device resolves the host's loopback redirect locally.
// Only accept the pending attempt's path and state, and stop on picker close.
fn loopback_callback(name: &str, authorization: &str) -> std::io::Result<Option<tokio::sync::mpsc::Receiver<Client>>> {
    use axum::{extract::Query, http::{StatusCode, Uri}, routing::get, Router};
    let Ok(auth) = url::Url::parse(authorization) else { return Ok(None) };
    let param = |key: &str| auth.query_pairs().find(|(k, _)| k == key).map(|(_, v)| v.into_owned());
    let Some(uri) = param("redirect_uri").and_then(|s| url::Url::parse(&s).ok()) else { return Ok(None) };
    if uri.scheme() != "http" || !matches!(uri.host_str(), Some("127.0.0.1" | "localhost" | "[::1]")) { return Ok(None); }
    let Some(state) = param("state").filter(|s| !s.is_empty()) else { return Err(std::io::Error::other("Missing OAuth state")) };
    let host = if uri.host_str() == Some("[::1]") { "::1" } else { "127.0.0.1" };
    let listener = std::net::TcpListener::bind((host, uri.port_or_known_default().unwrap()))?;
    listener.set_nonblocking(true)?;
    let name = name.to_owned();
    let (tx, rx) = tokio::sync::mpsc::channel(1);
    std::thread::Builder::new().name("mcp-callback".into()).spawn(move || {
        let Ok(runtime) = tokio::runtime::Builder::new_current_thread().enable_all().build() else { return };
        runtime.block_on(async move {
            let Ok(listener) = tokio::net::TcpListener::from_std(listener) else { return };
            let cancel = tx.clone();
            let app = Router::new().fallback(get(move |path: Uri, Query(q): Query<std::collections::HashMap<String, String>>| async move {
                if path.path() != uri.path() || q.get("state") != Some(&state) { return Err(StatusCode::FORBIDDEN); }
                let code = q.get("code").filter(|c| !c.is_empty()).ok_or(StatusCode::BAD_REQUEST)?;
                tx.try_send(Client::McpOauthCallback { name, code: code.clone(), state }).map_err(|_| StatusCode::GONE)?;
                Ok("Authorization received. Return to Neoism to confirm the connection.")
            }));
            tokio::select! {
                _ = cancel.closed() => (),
                _ = tokio::time::sleep(MCP_CHECK_TIMEOUT) => (),
                _ = async { let _ = axum::serve(listener, app).await; } => (),
            }
        });
    })?;
    Ok(Some(rx))
}

impl App {
    pub(crate) fn authentication_picker_open(&self) -> bool {
        self.composer.picker.as_ref().is_some_and(|p| matches!(p.kind,
            Kind::Connect | Kind::ConnectAccount | Kind::ConnectAccountActions |
            Kind::ConnectAuth | Kind::ConnectSecret | Kind::ConnectLabel |
            Kind::Mcp | Kind::McpActions))
    }

    pub(crate) fn dismiss_prompt_picker(&mut self) {
        if !self.authentication_picker_open() { self.close_prompt_picker(); }
    }

    pub(super) fn current_mcp_picker(&self, name: Option<&str>) -> bool {
        self.composer.picker.as_ref().is_some_and(|p| matches!(p.kind, Kind::Mcp | Kind::McpActions))
            && name.is_none_or(|name| self.composer.mcp_server.as_deref() == Some(name))
    }

    pub(super) fn begin_mcp_oauth_check(&mut self, name: &str) {
        let now = Instant::now();
        self.composer.mcp_oauth_check = Some(McpOauthCheck {
            callback: None,
            directory: self.cwd.clone(),
            next: now + MCP_CHECK_INTERVAL,
            deadline: now + MCP_CHECK_TIMEOUT,
            was_connected: catalog::mcp_connected(&self.composer.mcp_status[name]),
        });
    }

    pub(super) fn prepare_mcp_callback(&mut self, name: &str, url: &str) -> std::io::Result<()> {
        if self.paired_chat_device() || self.server.remote() {
            if let Some(check) = self.composer.mcp_oauth_check.as_mut() {
                check.callback = loopback_callback(name, url)?;
            }
        }
        Ok(())
    }

    pub(crate) fn mcp_oauth_tick(&mut self, now: Instant) -> (Option<Duration>, bool) {
        let Some(check) = self.composer.mcp_oauth_check.as_ref() else { return (None, false) };
        if check.directory != self.cwd || !self.current_mcp_picker(self.composer.mcp_server.as_deref()) {
            self.composer.mcp_oauth_check = None;
            return (None, false);
        }
        if now >= check.deadline {
            self.composer.mcp_oauth_check = None;
            self.composer.mcp_authorizing = false;
            self.composer.mcp_refresh_requested = false;
            if let Some(activity) = self.composer.picker.as_mut().and_then(|p| p.activity.as_mut()) {
                activity.body = "Neoism could not confirm authorization. Check the browser and try connecting again.".into();
                activity.status = "Authorization not confirmed".into();
                activity.busy = false;
                activity.url = None;
            }
            return (None, true);
        }
        // OAuth is a workspace operation; chat-scoped streams do not carry its completion.
        // An already-connected runtime is not proof that reauthorization finished.
        if check.callback.is_some() {
            let check = self.composer.mcp_oauth_check.as_mut().unwrap();
            if let Ok(message) = check.callback.as_mut().unwrap().try_recv() {
                check.callback = None;
                self.agent_send(message);
            }
            return (Some(MCP_CHECK_INTERVAL), false);
        }
        if check.was_connected { return (Some(check.deadline - now), false); }
        if now < check.next { return (Some(check.next.min(check.deadline) - now), false); }
        let directory = check.directory.clone();
        self.composer.mcp_oauth_check.as_mut().unwrap().next = now + MCP_CHECK_INTERVAL;
        self.agent_send(Client::ShowMcp { directory: Some(directory) });
        (Some(MCP_CHECK_INTERVAL), false)
    }

    pub(super) fn refresh_mcp_activity(&mut self, directory: Option<&str>) {
        let notified = std::mem::take(&mut self.composer.mcp_refresh_requested);
        let Some(name) = self.composer.mcp_server.as_deref() else { return };
        let Some(picker) = self.composer.picker.as_mut().filter(|p| p.kind == Kind::McpActions) else { return };
        if !picker.activity.as_ref().is_some_and(|a| a.busy) { return; }
        let connected_after_oauth = self.composer.mcp_oauth_check.as_ref().is_some_and(|check|
            !check.was_connected && directory == Some(check.directory.as_str())
                && catalog::mcp_connected(&self.composer.mcp_status[name]));
        if !notified && !connected_after_oauth { return; }
        let Some(row) = catalog::mcp_servers(&self.composer.mcp_status).into_iter()
            .find(|r| serde_json::from_str::<serde_json::Value>(&r.value).ok().is_some_and(|v| v["name"] == name)) else { return };
        let Ok(entry) = serde_json::from_str::<serde_json::Value>(&row.value) else { return };
        let state = &self.composer.mcp_status[name];
        let state = state.get("status").filter(|s| s.is_object()).unwrap_or(state);
        let connected = entry["connected"].as_bool() == Some(true);
        self.composer.mcp_authorizing = false;
        self.composer.mcp_oauth_check = None;
        picker.query.clear();
        let mut rows = catalog::mcp_actions(&entry);
        rows.insert(0, super::picker::Row::new("Done", "", "", catalog::DONE));
        picker.replace(rows);
        if let Some(activity) = &mut picker.activity {
            let (status, body) = if connected {
                ("Connected", format!("{name} connected. You can use its tools now."))
            } else {
                match state["status"].as_str() {
                    Some("failed") => ("Connection failed", state["error"].as_str().unwrap_or("Unable to connect to the MCP server.").to_owned()),
                    Some("needs_auth" | "needs_client_registration") => ("Authorization required", format!("{name} still needs authorization. Try connecting again.")),
                    Some("disabled") => ("Disabled", format!("{name} is disabled. Enable it to connect.")),
                    _ => ("Not connected", format!("{name} is not connected. Choose Connect to retry.")),
                }
            };
            activity.body = body;
            activity.status = status.into();
            activity.busy = false;
            activity.url = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn joined_mcp_callback_requires_pending_path_and_state() {
        let addr = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap();
        let auth = format!("https://example.org/auth?redirect_uri=http://{addr}/callback&state=expected");
        let mut rx = loopback_callback("demo", &auth).unwrap().unwrap();
        for path in ["/other?state=expected", "/callback?state=wrong"] {
            assert_eq!(reqwest::get(format!("http://{addr}{path}&code=test")).await.unwrap().status(), 403);
        }
        assert!(reqwest::get(format!("http://{addr}/callback?state=expected&code=a%26b")).await.unwrap().status().is_success());
        assert!(matches!(rx.try_recv(), Ok(Client::McpOauthCallback { name, code, state }) if name == "demo" && state == "expected" && code == "a&b"));
    }
    use crate::agent::slash::{ConnectFlow, Picker};
    use crate::agent::slash::picker::{Activity, Row};
    use neoism_protocol::agent::AgentServerMessage as Server;
    use rune::{Env, Key, KeyEvent, Runtime, Tx};
    use serde_json::json;

    fn app(kind: Kind) -> App {
        let mut app = App::new();
        app.load_fixture("auth", "Authentication", "[]");
        app.restore_composer_selection();
        let mut picker = Picker::new(kind, "Authentication", Vec::new());
        picker.query = rune::TextEdit::new("pending-input");
        picker.activity = Some(Activity { body: "Continue authorization in your browser".into(), status: "Waiting".into(), busy: true, show_input: true, url: None });
        app.composer.picker = Some(picker);
        if kind == Kind::ConnectSecret { app.composer.connect = Some(ConnectFlow { waiting: true, attempt_id: Some("pending-attempt".into()), ..Default::default() }); }
        else { app.composer.mcp_server = Some("pending-mcp".into()); app.composer.mcp_authorizing = true; }
        app
    }

    #[test]
    fn authentication_survives_background_click_focus_resize_and_selection_restore() {
        for kind in [Kind::ConnectSecret, Kind::McpActions] {
            let app = app(kind);
            let mut rt = Runtime::new(app, crate::shells::full_workspace::root, (1252.0, 674.0), Env::new(true, 1.0));
            for _ in 0..4 { rt.frame(1.0 / 60.0); }
            assert!(rt.elements().iter().any(|e| e.key.as_deref() == Some("prompt-picker")));
            rt.pointer_down(10.0, 10.0);
            rt.pointer_up(10.0, 10.0);
            rt.frame(1.0 / 60.0);
            assert!(rt.state.composer.picker.is_some(), "background click must not dismiss authentication");
            rt.pointer_down(10.0, 10.0);
            rt.window_focus(false);
            rt.set_viewport((1100.0, 700.0), 1.0);
            rt.window_focus(true);
            rt.pointer_up(10.0, 10.0);
            for _ in 0..4 { rt.frame(1.0 / 60.0); }
            rt.update(|a, _| { a.composer.selection_owner = None; a.restore_composer_selection(); });
            let picker = rt.state.composer.picker.as_ref().expect("authentication must remain open");
            assert_eq!(picker.kind, kind);
            assert_eq!(picker.query.text, "pending-input");
            assert!(picker.activity.as_ref().unwrap().busy);
            if kind == Kind::ConnectSecret { assert_eq!(rt.state.composer.connect.as_ref().unwrap().attempt_id.as_deref(), Some("pending-attempt")); }
            // Explicit Escape still backs out/cancels; a late response must not reopen it.
            rt.update(|a, tx| { a.picker_key(&KeyEvent { key: Key::Escape, mods: Default::default() }, tx); });
            rt.update(|a, tx| { if a.composer.picker.is_some() { a.picker_key(&KeyEvent { key: Key::Escape, mods: Default::default() }, tx); } });
            assert!(rt.state.composer.picker.is_none());
            rt.state.apply_slash_event(&Server::McpFailed { name: Some("pending-mcp".into()), error: "late failure".into() });
            assert!(rt.state.composer.picker.is_none());
        }
    }

    #[test]
    fn ordinary_model_picker_still_dismisses_on_background_click() {
        let mut app = app(Kind::Model);
        app.dismiss_prompt_picker();
        assert!(app.composer.picker.is_none());
    }

    #[test]
    fn mcp_connect_keeps_progress_open_until_the_connected_catalog_arrives() {
        let mut app = app(Kind::McpActions);
        app.composer.picker = Some(Picker::new(Kind::McpActions, "Server actions", vec![Row::new("Connect", "", "", json!({"name": "pending-mcp", "action": "connect"}).to_string())]));
        app.accept_picker_row(Some(0), &mut Tx::default());
        assert!(app.composer.mcp_authorizing);
        app.apply_slash_event(&Server::McpChanged { name: "pending-mcp".into() });
        assert_eq!(app.composer.picker.as_ref().unwrap().kind, Kind::McpActions);
        app.apply_slash_event(&Server::McpCatalog { status: json!({"pending-mcp": {"status": {"status": "connected"}, "runtimeConnected": true}}), directory: None });
        assert!(!app.composer.mcp_authorizing);
        assert_eq!(app.composer.picker.as_ref().unwrap().activity.as_ref().unwrap().status, "Connected");
        if let Some(path) = std::env::var_os("NEOISM_RUNE_MCP_CONNECTED_PNG") {
            use rune::render::{Gpu, Offscreen, Renderer, OFFSCREEN_FORMAT};
            let mut rt = Runtime::new(app, crate::shells::full_workspace::root, (1252.0, 674.0), Env::new(true, 1.0));
            for _ in 0..30 { rt.frame(1.0 / 60.0); }
            let gpu = Gpu::headless();
            let target = Offscreen::with_format(&gpu.device, 1252, 674, OFFSCREEN_FORMAT);
            let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
            renderer.prepare(&gpu.device, &gpu.queue, &mut rt.text.atlas, &rt.instances, (1252, 674));
            let mut enc = gpu.device.create_command_encoder(&Default::default());
            renderer.draw(&mut enc, &target.view, [0.0, 0.0, 0.0, 1.0]);
            target.copy(&mut enc);
            renderer.submit(&gpu.queue, enc);
            rune::render::write_png(std::path::Path::new(&path), 1252, 674, &target.read(&gpu.device)).unwrap();
            rt.state.accept_picker_row(Some(0), &mut Tx::default());
            assert!(rt.state.composer.picker.is_none());
            return;
        }
        app.accept_picker_row(Some(0), &mut Tx::default());
        assert!(app.composer.picker.is_none());
    }

    #[test]
    fn mcp_oauth_finishes_from_workspace_catalog_without_a_change_event() {
        let mut app = app(Kind::McpActions);
        let directory = app.cwd.clone();
        app.begin_mcp_oauth_check("pending-mcp");
        let activity = app.composer.picker.as_mut().unwrap().activity.as_mut().unwrap();
        activity.url = Some("https://example.invalid/sign-in".into());
        let next = app.composer.mcp_oauth_check.as_ref().unwrap().next;
        assert_eq!(app.mcp_oauth_tick(next), (Some(MCP_CHECK_INTERVAL), false));
        app.apply_slash_event(&Server::McpCatalog {
            status: json!({"pending-mcp": {"status": {"status": "needs_auth"}}, "other": {"runtimeConnected": true}}),
            directory: Some(directory.clone()),
        });
        let connected = json!({"pending-mcp": {"status": {"status": "connected"}, "runtimeConnected": true}});
        app.apply_slash_event(&Server::McpCatalog { status: connected.clone(), directory: Some(format!("{directory}/other")) });
        app.apply_slash_event(&Server::McpFailed { name: None, error: "Catalog temporarily unavailable".into() });
        assert!(app.composer.picker.as_ref().unwrap().activity.as_ref().unwrap().busy);
        app.apply_slash_event(&Server::McpCatalog { status: connected, directory: Some(directory) });
        let picker = app.composer.picker.as_ref().unwrap();
        let activity = picker.activity.as_ref().unwrap();
        assert_eq!(activity.status, "Connected");
        assert!(!activity.busy);
        assert!(activity.url.is_none());
        assert_eq!(app.mcp_oauth_tick(next), (None, false));
        app.accept_picker_row(Some(0), &mut Tx::default());
        assert!(app.composer.picker.is_none());
    }

    #[test]
    fn mcp_reauthorization_does_not_treat_a_preexisting_connection_as_success() {
        let mut app = app(Kind::McpActions);
        let catalog = Server::McpCatalog {
            status: json!({"pending-mcp": {"runtimeConnected": true}}),
            directory: Some(app.cwd.clone()),
        };
        app.apply_slash_event(&catalog);
        app.begin_mcp_oauth_check("pending-mcp");
        app.apply_slash_event(&catalog);
        assert!(app.composer.picker.as_ref().unwrap().activity.as_ref().unwrap().busy);
    }

    #[test]
    fn unrelated_mcp_updates_do_not_replace_waiting_auth_or_other_pickers() {
        let mut app = app(Kind::McpActions);
        app.apply_slash_event(&Server::McpCatalog { status: json!({"pending-mcp": {"status": {"status": "connected"}, "runtimeConnected": true}}), directory: None });
        assert!(app.composer.picker.as_ref().unwrap().activity.as_ref().unwrap().busy, "a prior catalog snapshot must not finish a new authorization");
        app.apply_slash_event(&Server::McpChanged { name: "other-server".into() });
        app.apply_slash_event(&Server::McpFailed { name: Some("other-server".into()), error: "unrelated failure".into() });
        assert_eq!(app.composer.picker.as_ref().unwrap().activity.as_ref().unwrap().status, "Waiting");
        app.apply_slash_event(&Server::McpChanged { name: "pending-mcp".into() });
        assert_eq!(app.composer.picker.as_ref().unwrap().kind, Kind::McpActions);
        app.apply_slash_event(&Server::McpCatalog { status: json!({"pending-mcp": {"status": {"status": "connected"}, "runtimeConnected": true}}), directory: None });
        let picker = app.composer.picker.as_ref().unwrap();
        assert_eq!(picker.activity.as_ref().unwrap().status, "Connected");
        assert!(!picker.activity.as_ref().unwrap().busy);
        app.close_prompt_picker();
        app.composer.picker = Some(Picker::new(Kind::Model, "Models", vec![Row::new("model", "", "", "provider/model")]));
        app.apply_slash_event(&Server::McpOauthUrl { name: "pending-mcp".into(), url: "neoism-test://late-callback".into() });
        app.apply_slash_event(&Server::McpFailed { name: Some("pending-mcp".into()), error: "late failure".into() });
        assert!(app.composer.picker.as_ref().unwrap().activity.is_none());
        assert!(!app.picker_key(&KeyEvent { key: Key::Backspace, mods: Default::default() }, &mut Tx::default()));
    }

    #[test]
    fn mcp_completion_stops_waiting_on_runtime_failure_and_can_be_dismissed() {
        let mut app = app(Kind::McpActions);
        app.apply_slash_event(&Server::McpChanged { name: "pending-mcp".into() });
        app.apply_slash_event(&Server::McpCatalog { status: json!({"pending-mcp": {
            "status": {"status": "failed", "error": "Server unavailable"}, "runtimeConnected": false
        }}), directory: None });
        let activity = app.composer.picker.as_ref().unwrap().activity.as_ref().unwrap();
        assert!(!activity.busy);
        assert_eq!(activity.status, "Connection failed");
        assert_eq!(activity.body, "Server unavailable");
        app.accept_picker_row(Some(0), &mut Tx::default());
        assert!(app.composer.picker.is_none());
    }

    #[test]
    fn provider_success_is_not_overwritten_by_late_or_unrelated_failures() {
        let mut app = app(Kind::Connect);
        app.composer.connect = Some(ConnectFlow {
            waiting: true,
            provider: Some(catalog::ConnectProvider { id: "openai".into(), name: "OpenAI".into(), connected: false }),
            method: Some(catalog::AuthMethod { index: 0, label: "OAuth".into(), api: false }),
            ..Default::default()
        });
        app.apply_slash_event(&Server::ConnectFailed { provider: "other".into(), error: "Unrelated failure".into() });
        assert!(app.composer.connect.as_ref().unwrap().waiting);
        app.apply_slash_event(&Server::ConnectFinished { provider: "openai".into(), connection_id: None });
        app.apply_slash_event(&Server::ConnectFailed { provider: "openai".into(), error: "Late failure".into() });
        let activity = app.composer.picker.as_ref().unwrap().activity.as_ref().unwrap();
        assert_eq!(activity.status, "Connected");
        assert!(!activity.busy);
    }
}