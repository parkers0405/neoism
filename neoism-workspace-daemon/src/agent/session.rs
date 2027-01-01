/// Per-connection v2 state. Each transport supplies its own SessionHost.
#[derive(Clone)]
pub struct AgentSession {
    inner: Arc<AgentInner>,
}

pub(crate) struct AgentInner {
    cabinet_sync: tokio::sync::Mutex<()>,
    host: SessionHost,
    /// Outbound channel; cloned into the spawned task so it can
    /// stream events back without holding the session lock.
    tx: AgentReplySender,
    agent_http: reqwest::Client,
    agent_server: String,
    agent_server_token: Option<String>,
    /// Per-agent-server-session SSE forwarder handles. Inserted by
    /// `start_event_stream`, dropped on `stop_event_stream` /
    /// session-shutdown.
    stream_handles: Mutex<HashMap<String, events::Subscription>>,
    /// SwitchThread must not rebind a closed tab after a slow session lookup.
    pending_switches: Mutex<HashMap<String, Arc<()>>>,
    /// Orders status hydration against live evidence and overlapping polls.
    status_evidence: events::SessionStatusEvidence,
    /// Fences catalog list activity against events received during the read.
    activity_evidence: events::CatalogActivityEvidence,
    /// Per-session in-flight HTTP request handles (prompts, etc.).
    /// `CancelInflight` / `Cancel` aborts the matching entry so the
    /// request stops attempting retries.
    inflight: Mutex<HashMap<String, JoinHandle<()>>>,
}

impl AgentSession {
    fn connect(
        host: SessionHost,
        tx: AgentReplySender,
        agent_http: reqwest::Client,
        agent_server: String,
        agent_server_token: Option<String>,
    ) -> Self {
        Self {
            inner: Arc::new(AgentInner {
                host,
                tx,
                agent_http,
                agent_server,
                agent_server_token,
                cabinet_sync: Default::default(),
                stream_handles: Mutex::new(HashMap::new()),
                pending_switches: Default::default(),
                status_evidence: events::SessionStatusEvidence::default(),
                activity_evidence: events::CatalogActivityEvidence::default(),
                inflight: Mutex::new(HashMap::new()),
            }),
        }
    }
}

impl AgentInner {
    pub(crate) fn authorize_agent_request(
        &self,
        request: reqwest::RequestBuilder,
    ) -> reqwest::RequestBuilder {
        self.authorize_agent_path("", request)
    }
}