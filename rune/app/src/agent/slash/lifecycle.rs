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
}