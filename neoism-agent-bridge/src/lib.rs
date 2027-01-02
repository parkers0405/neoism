//! Direct HTTP/SSE transport for the v2 agent protocol.

use neoism_protocol::agent::*;
use parking_lot::Mutex;
use serde_json::{json, Value};
use std::{collections::HashMap, sync::Arc, time::Duration};
use tokio::{
    sync::mpsc::UnboundedReceiver,
    task::{JoinHandle, JoinSet},
};

// Compile the same protocol implementation without linking the daemon or
// including its service startup, filesystem, or credential implementations.
#[path = "../../neoism-workspace-daemon/src/agent/dispatcher.rs"]
mod dispatcher;
#[path = "../../neoism-workspace-daemon/src/agent/error.rs"]
mod error;
#[path = "../../neoism-workspace-daemon/src/agent/events.rs"]
mod events;
#[path = "../../neoism-workspace-daemon/src/agent/goal_requests.rs"]
mod goals;
#[path = "../../neoism-workspace-daemon/src/agent/handlers.rs"]
mod handlers;
#[path = "../../neoism-workspace-daemon/src/agent/admission.rs"]
mod admission;
use admission::{local_request_slot, loopback_agent};
#[path = "../../neoism-workspace-daemon/src/agent/http.rs"]
mod http;
#[path = "../../neoism-workspace-daemon/src/agent/reply_queue.rs"]
mod reply_queue;
#[path = "../../neoism-workspace-daemon/src/agent/subagent_picker.rs"]
mod subagent_picker;
use error::emit_error;
use events::*;
use handlers::*;
use http::*;
use reply_queue::AgentReplySender;
include!("../../neoism-workspace-daemon/src/agent/session.rs");

const AGENT_READ_TIMEOUT: Duration = Duration::from_secs(30);
const AGENT_MUTATION_TIMEOUT: Duration = Duration::from_secs(120);

#[derive(Default)]
struct SessionHost {
    tasks: Mutex<JoinSet<()>>,
    preferences: Mutex<Preferences>,
}

#[derive(Default)]
struct Preferences {
    hints: Option<bool>,
    sidebar: Option<bool>,
    choices: HashMap<Option<String>, (Option<String>, Option<String>)>,
}

fn apply_preferences(inner: &AgentInner, directory: &Option<String>, value: &mut Value) {
    if !value.is_object() {
        return;
    }
    let prefs = inner.host.preferences.lock();
    if let Some(visible) = prefs.hints {
        value["input-hints"] = json!(visible);
    }
    if let Some(visible) = prefs.sidebar {
        value["sidebar"] = json!(visible);
    }
    if let Some((model, thinking)) = prefs.choices.get(directory) {
        for (key, choice) in [("model", model), ("variant", thinking)] {
            if let Some(choice) = choice {
                if value[key].as_str().is_none_or(|s| s.trim().is_empty()) {
                    value[key] = json!(choice);
                }
            }
        }
    }
}

impl AgentInner {
    async fn event_response(&self, url: &str) -> reqwest::Result<reqwest::Response> {
        let _slot = local_request_slot(&self.agent_server, "v2/events", true).await;
        self.authorize_agent_request(self.agent_http.get(url)).send().await
    }

    fn authorize_agent_path(
        &self,
        _: &str,
        request: reqwest::RequestBuilder,
    ) -> reqwest::RequestBuilder {
        match &self.agent_server_token {
            Some(token) => request.bearer_auth(token),
            None => request,
        }
    }

    // A direct HTTP client cannot attest the server's opt-in or checkout.
    async fn compute_project(&self, _: &str) -> Option<(Option<String>, Option<String>)> {
        None
    }

    fn permits_cabinet(&self, _: bool) -> bool {
        false
    }
}

async fn wait_for_local_agent_server(_: &AgentInner) -> Result<(), String> {
    Ok(())
}

impl AgentSession {
    fn spawn_request(
        &self,
        future: impl std::future::Future<Output = ()> + Send + 'static,
    ) {
        let mut tasks = self.inner.host.tasks.lock();
        while tasks.try_join_next().is_some() {}
        tasks.spawn(future);
    }

    fn send_message(&self, _: String, _: Vec<Attachment>) {
        self.unsupported();
    }
    fn cancel(&self) {
        self.unsupported();
    }
    fn new_thread(&self) {
        self.unsupported();
    }
    fn unsupported(&self) {
        emit_error(&self.inner.tx, "Direct provider messages require the legacy daemon proxy; use v2 session actions");
    }
}

mod chat_image {
    use super::*;
    pub(super) async fn handle(
        inner: Arc<AgentInner>,
        session_id: String,
        source: String,
        _: bool,
        _: bool,
    ) {
        let _ = inner.tx.send(AgentServerMessage::ChatImage {
            session_id,
            source,
            bytes: Vec::new(),
            preview: false,
        });
    }
}

// The daemon writes these UI preferences locally. v2 config PATCH replaces
// an entire document, so it is not a safe substitute for a preference write.
async fn handle_set_input_help_visible(inner: Arc<AgentInner>, visible: bool) {
    inner.host.preferences.lock().hints = Some(visible);
}

async fn handle_set_sidebar_visible(inner: Arc<AgentInner>, visible: bool) {
    inner.host.preferences.lock().sidebar = Some(visible);
}

async fn handle_persist_config_choice(
    inner: Arc<AgentInner>,
    directory: Option<String>,
    model: Option<String>,
    thinking: Option<String>,
) {
    let mut prefs = inner.host.preferences.lock();
    let (saved_model, saved_thinking) = prefs.choices.entry(directory).or_default();
    for (saved, value) in [(saved_model, model), (saved_thinking, thinking)] {
        if saved.is_none() {
            *saved = value.filter(|s| !s.trim().is_empty());
        }
    }
}

struct Connection(AgentSession);

impl Drop for Connection {
    fn drop(&mut self) {
        let inner = &self.0.inner;
        inner.host.tasks.lock().abort_all();
        for (_, task) in inner.stream_handles.lock().drain() {
            task.abort();
        }
        for (_, task) in inner.inflight.lock().drain() {
            task.abort();
        }
    }
}

fn default_directory(request: &mut AgentClientMessage, default: &str) {
    use AgentClientMessage::*;
    let directory = match request {
        CreateThread { directory, .. }
        | SearchThreads { directory, .. }
        | ListThreads { directory, .. }
        | ListModelCatalog { directory, .. }
        | GetConfigDefaults { directory }
        | PersistConfigChoice { directory, .. }
        | ListAgents { directory }
        | ListSkills { directory }
        | ShowMcp { directory }
        | McpOauthAuthorize { directory, .. }
        | McpSetEnabled { directory, .. }
        | McpConnect { directory, .. }
        | McpDisconnect { directory, .. }
        | McpRemoveAuth { directory, .. }
        | ConnectListProviders { directory, .. } => directory,
        _ => return,
    };
    if directory.is_none() && !default.is_empty() {
        *directory = Some(default.to_owned());
    }
}

/// Serve one connection until all request senders are dropped or this future
/// is cancelled. Pass the HTTP(S) server root (without `/v2`) and raw bearer
/// token. Empty token means anonymous. The callback should return promptly.
pub async fn run(
    base: String,
    token: String,
    directory: String,
    mut requests: UnboundedReceiver<AgentClientMessage>,
    reply: impl Fn(AgentServerMessage) + Send + Sync + 'static,
) {
    let Some(url) = reqwest::Url::parse(&base).ok().filter(|url| {
        matches!(url.scheme(), "http" | "https")
            && url.has_host()
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none()
    }) else {
        reply(AgentServerMessage::Error {
            message: "Invalid agent HTTP(S) base URL".into(),
        });
        return;
    };
    let mut builder = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(5))
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy();
    if loopback_agent(&base) {
        builder = builder.pool_max_idle_per_host(4).pool_idle_timeout(Duration::from_secs(5));
    }
    let Ok(client) = builder.build()
    else {
        reply(AgentServerMessage::Error {
            message: "Could not initialize agent HTTP client".into(),
        });
        return;
    };
    let (tx, mut replies) = reply_queue::channel();
    let connection = Connection(AgentSession::connect(
        SessionHost::default(),
        tx,
        client,
        url.as_str().trim_end_matches('/').to_owned(),
        (!token.is_empty()).then_some(token),
    ));
    let session = &connection.0;
    loop {
        tokio::select! {
            message = replies.recv() => match message {
                Some(message) => reply(message),
                None => return,
            },
            request = requests.recv() => {
                let Some(mut request) = request else { return };
                default_directory(&mut request, &directory);
                match request {
                    AgentClientMessage::GetSubagentModels { .. }
                    | AgentClientMessage::GetSubagentDefault { .. }
                    | AgentClientMessage::SetSubagentDefault { .. } => {
                        let picker = session.clone();
                        let path = directory.clone();
                        let tx = session.inner.tx.clone();
                        session.spawn_request(async move {
                            let _ = tx.send(subagent_picker::run(picker, request, path.as_ref()).await);
                        });
                    }
                    _ => dispatcher::dispatch(session, request),
                }
            }
        }
    }
}