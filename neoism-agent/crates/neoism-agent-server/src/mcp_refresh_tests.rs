use super::*;
use axum::extract::Form;
use super::mcp_oauth::refresh_oauth_tokens;

#[derive(Clone)]
struct RefreshMock {
    mcp: RemoteMockState,
    accepted_token: Arc<StdMutex<String>>,
    rejection: Arc<StdMutex<AxumStatusCode>>,
    token_reply: Arc<StdMutex<(AxumStatusCode, Value)>>,
    grants: Arc<StdMutex<Vec<BTreeMap<String, String>>>>,
    grant_started: Arc<tokio::sync::Notify>,
    sse_tokens: Arc<StdMutex<Vec<String>>>,
    sse_enabled: Arc<AtomicBool>,
}

async fn authenticated_mcp(
    State(mock): State<RefreshMock>,
    headers: AxumHeaderMap,
    request: Json<Value>,
) -> axum::response::Response {
    let expected = format!("Bearer {}", mock.accepted_token.lock().unwrap());
    if header_string(&headers, "authorization").as_deref() != Some(&expected) {
        return (*mock.rejection.lock().unwrap(), Json(json!({"error": "invalid_token"})))
            .into_response();
    }
    remote_mcp_handler(State(mock.mcp), headers, request).await.into_response()
}

async fn token_endpoint(
    State(mock): State<RefreshMock>,
    Form(grant): Form<BTreeMap<String, String>>,
) -> impl IntoResponse {
    mock.grants.lock().unwrap().push(grant);
    mock.grant_started.notify_one();
    // Make concurrent refresh callers overlap without relying on wall-clock expiry.
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    let (status, body) = mock.token_reply.lock().unwrap().clone();
    (status, Json(body))
}

async fn authenticated_sse(
    State(mock): State<RefreshMock>,
    headers: AxumHeaderMap,
) -> axum::response::Response {
    if !mock.sse_enabled.load(Ordering::Relaxed) {
        return AxumStatusCode::METHOD_NOT_ALLOWED.into_response();
    }
    let token = header_string(&headers, "authorization").unwrap_or_default();
    mock.sse_tokens.lock().unwrap().push(token.clone());
    if token != format!("Bearer {}", mock.accepted_token.lock().unwrap()) {
        return AxumStatusCode::UNAUTHORIZED.into_response();
    }
    // Once authenticated, report no optional event stream so the listener stops.
    AxumStatusCode::METHOD_NOT_ALLOWED.into_response()
}

struct Fixture {
    root: std::path::PathBuf,
    url: String,
    oauth: McpOAuthConfig,
    store: McpAuthStore,
    state: AppState,
    mock: RefreshMock,
    server: tokio::task::JoinHandle<()>,
}

impl Fixture {
    async fn new() -> Self {
        let root = temp_dir("oauth-refresh");
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let url = format!("{base}/mcp");
        let oauth: McpOAuthConfig = serde_json::from_value(json!({
            "clientId": "client", "tokenUrl": format!("{base}/token")
        })).unwrap();
        let mock = RefreshMock {
            mcp: RemoteMockState::default(),
            accepted_token: Arc::new(StdMutex::new("original".into())),
            rejection: Arc::new(StdMutex::new(AxumStatusCode::UNAUTHORIZED)),
            token_reply: Arc::new(StdMutex::new((AxumStatusCode::OK, json!({
                "access_token": "rotated", "refresh_token": "rotated-refresh", "expires_in": 600
            })))),
            grants: Arc::default(),
            grant_started: Arc::default(),
            sse_tokens: Arc::default(),
            sse_enabled: Arc::default(),
        };
        let app = Router::new()
            .route("/mcp", post(authenticated_mcp).get(authenticated_sse))
            .route("/token", post(token_endpoint))
            .with_state(mock.clone());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap(); });
        fs::write(root.join(".agent/agent.json"), serde_json::to_vec(&json!({
            "mcp": {"remote": {"type": "remote", "url": url, "oauth": oauth, "timeout": 2000}}
        })).unwrap()).unwrap();
        let store = McpAuthStore::new(root.join("mcp-auth.json"));
        store.update_tokens("remote", &url, McpAuthTokens {
            access_token: "original".into(), refresh_token: Some("original-refresh".into()), expires_at: None,
        }).await.unwrap();
        let state = test_state(&root).await;
        Self { root, url, oauth, store, state, mock, server }
    }

    fn directory(&self) -> &str { self.root.to_str().unwrap() }

    async fn tokens(&self) -> McpAuthTokens {
        self.store.get_for_url("remote", &self.url).await.unwrap().unwrap().tokens.unwrap()
    }

    async fn expire(&self, expiry: u64) {
        let mut tokens = self.tokens().await;
        tokens.expires_at = Some(expiry);
        self.store.update_tokens("remote", &self.url, tokens).await.unwrap();
    }

    async fn connect(&self) -> McpStatus {
        connect(self.directory(), "remote", &self.store, self.state.clone()).await.unwrap()
    }

    async fn call(&self) -> anyhow::Result<McpToolCallResult> {
        call_tool(self.directory(), "remote", "echo", json!({}), &self.store, self.state.clone()).await
    }

    async fn close(self) {
        let _ = disconnect(&self.state, self.directory(), "remote").await;
        self.server.abort();
        let _ = self.server.await;
        let _ = fs::remove_dir_all(self.root);
    }
}

#[tokio::test]
async fn changed_project_oauth_config_is_used_by_live_transport() {
    let mut fixture = Fixture::new().await;
    assert!(matches!(fixture.connect().await, McpStatus::Connected));
    fixture.oauth.client_id = Some("replacement-client".into());
    fs::write(fixture.root.join(".agent/agent.json"), serde_json::to_vec(&json!({
        "mcp": {"remote": {"type": "remote", "url": fixture.url, "oauth": fixture.oauth, "timeout": 2000}}
    })).unwrap()).unwrap();
    assert!(matches!(fixture.connect().await, McpStatus::Connected));
    *fixture.mock.accepted_token.lock().unwrap() = "rotated".into();
    assert_eq!(tool_result_text(&fixture.call().await.unwrap()), "remote ok");
    assert_eq!(fixture.mock.grants.lock().unwrap()[0]["client_id"], "replacement-client");
    fixture.close().await;
}

#[tokio::test]
async fn project_local_oauth_refresh_survives_runtime_and_store_recreation() {
    let mut fixture = Fixture::new().await;
    assert!(matches!(fixture.connect().await, McpStatus::Connected));
    fixture.expire(1).await;
    assert!(disconnect(&fixture.state, fixture.directory(), "remote").await.unwrap());
    fixture.store = McpAuthStore::new(fixture.root.join("mcp-auth.json"));
    fixture.state = AppState::open_database(fixture.root.join("restarted-agent.db")).await.unwrap();
    *fixture.mock.accepted_token.lock().unwrap() = "rotated".into();
    assert!(matches!(fixture.connect().await, McpStatus::Connected));
    assert_eq!(tool_result_text(&fixture.call().await.unwrap()), "remote ok");
    assert_eq!(fixture.mock.grants.lock().unwrap().len(), 1);
    assert_eq!(fixture.tokens().await.refresh_token.as_deref(), Some("rotated-refresh"));
    // A changed URL under the same local name must never inherit the old grant.
    assert!(fixture.store.get_for_url("remote", "https://other.example/mcp").await.unwrap().is_none());
    fixture.close().await;
}

#[tokio::test]
async fn refresh_updates_connected_client_and_retains_unrotated_refresh_token() {
    let fixture = Fixture::new().await;
    assert!(matches!(fixture.connect().await, McpStatus::Connected));
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
    fixture.expire(now + 10).await;
    *fixture.mock.accepted_token.lock().unwrap() = "rotated".into();
    assert_eq!(tool_result_text(&fixture.call().await.unwrap()), "remote ok");
    assert_eq!(fixture.mock.grants.lock().unwrap().len(), 1);
    assert_eq!(fixture.tokens().await.refresh_token.as_deref(), Some("rotated-refresh"));

    fixture.expire(1).await;
    let catalog = catalog_with_state(fixture.directory(), &fixture.store, Some(&fixture.state)).await.unwrap();
    assert!(!matches!(catalog["remote"].status, McpStatus::NeedsAuth));
    assert_eq!(fixture.mock.grants.lock().unwrap().len(), 1, "catalog reads must remain passive");
    *fixture.mock.accepted_token.lock().unwrap() = "next".into();
    *fixture.mock.token_reply.lock().unwrap() = (AxumStatusCode::OK, json!({"access_token": "next", "expires_in": 600}));
    assert_eq!(tool_result_text(&fixture.call().await.unwrap()), "remote ok");
    assert_eq!(fixture.tokens().await.refresh_token.as_deref(), Some("rotated-refresh"));
    let grants = fixture.mock.grants.lock().unwrap().clone();
    assert_eq!(grants.len(), 2, "one refresh per expiry, not another after sending the stale token");
    assert_eq!(grants[1]["refresh_token"], "rotated-refresh");
    assert_eq!(fixture.mock.mcp.methods.lock().unwrap().iter().filter(|method| *method == "initialize").count(), 1,
        "token refresh must not discard the MCP session");
    fixture.close().await;
}

#[tokio::test]
async fn unknown_expiry_refreshes_on_connect_and_tool_unauthorized() {
    let fixture = Fixture::new().await;
    *fixture.mock.accepted_token.lock().unwrap() = "rotated".into();
    assert!(matches!(fixture.connect().await, McpStatus::Connected));
    *fixture.mock.accepted_token.lock().unwrap() = "next".into();
    *fixture.mock.token_reply.lock().unwrap() = (AxumStatusCode::OK, json!({"access_token": "next"}));
    assert_eq!(tool_result_text(&fixture.call().await.unwrap()), "remote ok");
    let grants = fixture.mock.grants.lock().unwrap().clone();
    assert_eq!(grants.len(), 2);
    assert_eq!(grants[0]["grant_type"], "refresh_token");
    assert_eq!(grants[0]["client_id"], "client");
    assert_eq!(grants[0]["refresh_token"], "original-refresh");
    assert_eq!(grants[1]["refresh_token"], "rotated-refresh");
    fixture.close().await;
}

#[tokio::test]
async fn concurrent_expiry_and_rejected_token_refresh_share_one_rotation() {
    let fixture = Fixture::new().await;
    fixture.expire(1).await;
    let other_store = McpAuthStore::new(fixture.root.join("mcp-auth.json"));
    let (a, b, c) = tokio::join!(
        refresh_oauth_tokens("remote", &fixture.url, &fixture.oauth, &fixture.store, None),
        refresh_oauth_tokens("remote", &fixture.url, &fixture.oauth, &other_store, None),
        refresh_oauth_tokens("remote", &fixture.url, &fixture.oauth, &fixture.store, Some("original")),
    );
    assert!(a.unwrap() && b.unwrap() && c.unwrap());
    assert_eq!(fixture.mock.grants.lock().unwrap().len(), 1);
    assert_eq!(fixture.tokens().await.access_token, "rotated");
    fixture.close().await;
}

#[tokio::test]
async fn cancelled_refresh_caller_still_persists_rotated_grant() {
    let fixture = Fixture::new().await;
    fixture.expire(1).await;
    let (store, url, oauth) = (fixture.store.clone(), fixture.url.clone(), fixture.oauth.clone());
    let caller = tokio::spawn(async move {
        refresh_oauth_tokens("remote", &url, &oauth, &store, None).await
    });
    fixture.mock.grant_started.notified().await;
    caller.abort();
    let _ = caller.await;
    // The next caller waits for the detached exchange, then reuses its result.
    assert!(refresh_oauth_tokens("remote", &fixture.url, &fixture.oauth, &fixture.store, None).await.unwrap());
    assert_eq!(fixture.mock.grants.lock().unwrap().len(), 1);
    assert_eq!(fixture.tokens().await.refresh_token.as_deref(), Some("rotated-refresh"));
    fixture.close().await;
}

#[tokio::test]
async fn sse_unauthorized_uses_shared_refresh_without_foreground_call() {
    let fixture = Fixture::new().await;
    fixture.mock.sse_enabled.store(true, Ordering::Relaxed);
    *fixture.mock.accepted_token.lock().unwrap() = "rotated".into();
    let client = Arc::new(mcp_transport::HttpJsonRpcClient::new(
        &fixture.url, None, None, std::time::Duration::from_secs(2), Some(Arc::new(|_| {})),
    ).unwrap().with_oauth("remote", &fixture.oauth, &fixture.store));
    client.spawn_sse_listener();
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            if fixture.mock.sse_tokens.lock().unwrap().len() == 2 { break; }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    }).await.unwrap();
    client.shutdown().await;
    assert_eq!(*fixture.mock.sse_tokens.lock().unwrap(), ["Bearer original", "Bearer rotated"]);
    assert_eq!(fixture.mock.grants.lock().unwrap().len(), 1);
    fixture.close().await;
}

#[tokio::test]
async fn proactive_refresh_outage_keeps_still_valid_access_token() {
    let fixture = Fixture::new().await;
    assert!(matches!(fixture.connect().await, McpStatus::Connected));
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
    fixture.expire(now + 20).await;
    let original = fixture.tokens().await;
    *fixture.mock.token_reply.lock().unwrap() = (AxumStatusCode::SERVICE_UNAVAILABLE, json!({"error": "temporarily_unavailable"}));
    assert_eq!(tool_result_text(&fixture.call().await.unwrap()), "remote ok");
    assert_eq!(fixture.tokens().await, original);
    assert_eq!(fixture.mock.grants.lock().unwrap().len(), 1, "proactive failures must back off while the token remains valid");
    fixture.close().await;
}

#[tokio::test]
async fn refresh_errors_preserve_credentials_and_can_recover() {
    let fixture = Fixture::new().await;
    fixture.expire(1).await;
    let original = fixture.tokens().await;
    for (status, body) in [
        (AxumStatusCode::BAD_REQUEST, json!({"error": "invalid_request"})),
        (AxumStatusCode::UNAUTHORIZED, json!({"error": "invalid_client"})),
        (AxumStatusCode::TOO_MANY_REQUESTS, json!({"error": "rate_limited"})),
        (AxumStatusCode::SERVICE_UNAVAILABLE, json!({"error": "temporarily_unavailable"})),
        (AxumStatusCode::OK, json!({"unexpected": "response"})),
    ] {
        *fixture.mock.token_reply.lock().unwrap() = (status, body);
        assert!(matches!(fixture.connect().await, McpStatus::Failed { .. }));
        assert_eq!(fixture.tokens().await, original);
    }
    *fixture.mock.token_reply.lock().unwrap() = (AxumStatusCode::OK, json!({"access_token": "original", "expires_in": 600}));
    assert!(matches!(fixture.connect().await, McpStatus::Connected));
    fixture.close().await;
}

#[tokio::test]
async fn forbidden_does_not_refresh_and_repeated_unauthorized_is_bounded() {
    let fixture = Fixture::new().await;
    *fixture.mock.accepted_token.lock().unwrap() = "never-accepted".into();
    *fixture.mock.rejection.lock().unwrap() = AxumStatusCode::FORBIDDEN;
    assert!(matches!(fixture.connect().await, McpStatus::Failed { .. }));
    assert!(fixture.mock.grants.lock().unwrap().is_empty());
    assert_eq!(fixture.tokens().await.access_token, "original");
    *fixture.mock.rejection.lock().unwrap() = AxumStatusCode::UNAUTHORIZED;
    assert!(matches!(fixture.connect().await, McpStatus::Failed { .. }));
    assert_eq!(fixture.mock.grants.lock().unwrap().len(), 1);
    assert_eq!(fixture.tokens().await.refresh_token.as_deref(), Some("rotated-refresh"));
    fixture.close().await;
}