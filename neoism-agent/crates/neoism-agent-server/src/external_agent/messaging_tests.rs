use super::*;

async fn open_state() -> (tempfile::TempDir, AppState) {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join(".agent")).unwrap();
    std::fs::write(dir.path().join(".agent/agent.json"), r#"{"dangerouslySkipPermissions":false}"#).unwrap();
    let state = AppState::open_database(dir.path().join("agent.db")).await.unwrap();
    (dir, state)
}

async fn session(state: &AppState, directory: &str, permission: Value) -> SessionInfo {
    let value: SessionInfo = serde_json::from_value(json!({
        "id": Id::ascending(IdKind::Session), "slug": "acp-messaging", "projectId": "test",
        "directory": directory, "title": "ACP messaging", "version": "1",
        "time": {"created": 1, "updated": 1}, "permission": permission,
    }))
    .unwrap();
    state.inner.store.insert_session(&value).await.unwrap();
    value
}

async fn bridge(state: &AppState, session: &SessionInfo, cancel: Arc<AtomicBool>) -> AcpMessagingBridge {
    AcpMessagingBridge::start(state, session.id.clone(), Id::ascending(IdKind::Message), cancel)
        .await
        .unwrap()
}

fn rpc(id: u64, method: &str, params: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params})
}

async fn post(bridge: &AcpMessagingBridge, auth: Option<&str>, origin: Option<&str>, body: &Value) -> reqwest::Response {
    let mut request = reqwest::Client::new().post(&bridge.url).header("content-type", "application/json");
    if let Some(auth) = auth {
        request = request.header("authorization", auth);
    }
    if let Some(origin) = origin {
        request = request.header("origin", origin);
    }
    request.body(body.to_string()).send().await.unwrap()
}

#[test]
fn input_allowlist_blocks_configure_owner_ids_and_oversized_fields() {
    let input = sanitize_input;
    assert!(input(&json!({"action":"configure","enabled":true})).unwrap_err().contains("user-only"));
    assert!(input(&json!({"action":"send","message":"hi","session_id":"ses_other"})).is_err());
    assert!(input(&json!({"action":"list","sender":"ses_other"})).is_err());
    assert!(input(&json!({"action":"exec","command":"ls"})).is_err());
    assert!(input(&json!("send")).is_err());
    assert!(input(&json!({"action":"send","message":"x".repeat(MAX_MESSAGE_BYTES + 1)})).is_err());
    assert!(input(&json!({"action":"send","message":" "})).is_err());
    assert!(input(&json!({"action":"send","message":"hi","idempotency_key":"k".repeat(MAX_KEY_BYTES + 1)})).is_err());
    assert!(input(&json!({"action":"send","message":"hi","wake":"yes"})).is_err());
    assert!(input(&json!({"action":"send","message":"hi","request_reply":"yes"})).is_err());
    assert!(input(&json!({"action":"read","limit":51})).is_err());
    assert!(input(&json!({"action":"read","after":7})).is_err());
    assert_eq!(
        input(&json!({"action":"send","message":"hi","target":"ses_1","wake":false,"request_reply":true,"idempotency_key":"k"})).unwrap(),
        json!({"action":"send","message":"hi","target":"ses_1","wake":false,"request_reply":true,"idempotency_key":"k"})
    );
    assert_eq!(input(&json!({"action":"read","after":"msg_1","limit":5})).unwrap(), json!({"action":"read","after":"msg_1","limit":5}));
    assert_eq!(input(&json!({"action":"list"})).unwrap(), json!({"action":"list"}));
}

#[tokio::test]
async fn transport_prefers_negotiated_http_then_node_stdio_then_reports_limitation() {
    let (dir, state) = open_state().await;
    let owner = session(&state, dir.path().to_str().unwrap(), json!([])).await;
    let bridge = bridge(&state, &owner, Arc::new(AtomicBool::new(false))).await;
    let http = bridge
        .acp_mcp_servers(&json!({"agentCapabilities":{"mcpCapabilities":{"http":true}}}), Some("/usr/bin/node"))
        .unwrap();
    assert_eq!(http[0]["type"], "http");
    assert_eq!(http[0]["url"], bridge.url);
    assert_eq!(http[0]["headers"][0]["value"], bridge.authorization);
    let stdio = bridge.acp_mcp_servers(&json!({"agentCapabilities":{}}), Some("/usr/bin/node")).unwrap();
    assert_eq!(stdio[0]["command"], "/usr/bin/node");
    assert!(stdio[0].get("type").is_none());
    // The credential travels only through env, never argv.
    assert!(!stdio[0]["args"].to_string().contains(&bridge.authorization));
    assert!(stdio[0]["env"].to_string().contains(&bridge.authorization));
    assert!(bridge.acp_mcp_servers(&json!({}), None).unwrap_err().contains("MCP"));
    drop(bridge);
    state.shutdown().await.unwrap();
}

#[tokio::test]
async fn loopback_server_enforces_auth_host_origin_and_exposes_only_session_message() {
    let (dir, state) = open_state().await;
    let owner = session(&state, dir.path().to_str().unwrap(),
        json!([{"permission":"session_message","pattern":"*","action":"allow"}])).await;
    let bridge = bridge(&state, &owner, Arc::new(AtomicBool::new(false))).await;
    let auth = bridge.authorization.clone();
    let list = rpc(1, "tools/list", json!({}));
    assert_eq!(post(&bridge, None, None, &list).await.status(), 401);
    assert_eq!(post(&bridge, Some("Bearer wrong"), None, &list).await.status(), 401);
    assert_eq!(post(&bridge, Some(&auth), Some("http://evil.example"), &list).await.status(), 403);
    let wrong_host = reqwest::Client::new().post(&bridge.url).header("host", "evil.example")
        .header("content-type", "application/json").header("authorization", &auth)
        .body(list.to_string()).send().await.unwrap();
    assert_eq!(wrong_host.status(), 403);
    let huge = json!({"jsonrpc":"2.0","id":1,"method":"ping","params":{"pad":"x".repeat(MAX_BODY_BYTES)}});
    assert_eq!(post(&bridge, Some(&auth), None, &huge).await.status(), 413);

    let init: Value = post(&bridge, Some(&auth), None, &rpc(1, "initialize", json!({"protocolVersion":"2025-03-26"})))
        .await.json().await.unwrap();
    assert_eq!(init["result"]["protocolVersion"], "2025-03-26");
    let notified = post(&bridge, Some(&auth), None, &json!({"jsonrpc":"2.0","method":"notifications/initialized"})).await;
    assert_eq!(notified.status(), 202);
    let tools: Value = post(&bridge, Some(&auth), None, &list).await.json().await.unwrap();
    let tools = tools["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 1);
    assert_eq!(tools[0]["name"], TOOL_NAME);

    let other: Value = post(&bridge, Some(&auth), None, &rpc(2, "tools/call", json!({"name":"bash","arguments":{"command":"ls"}})))
        .await.json().await.unwrap();
    assert_eq!(other["error"]["code"], -32602);
    let configure: Value = post(&bridge, Some(&auth), None,
        &rpc(3, "tools/call", json!({"name":TOOL_NAME,"arguments":{"action":"configure","enabled":true}})))
        .await.json().await.unwrap();
    assert_eq!(configure["result"]["isError"], true);
    assert!(!state.inner.store.get_session(owner.id.as_str()).await.unwrap().unwrap().extra.contains_key("sessionMessaging"));
    let listed: Value = post(&bridge, Some(&auth), None,
        &rpc(4, "tools/call", json!({"name":TOOL_NAME,"arguments":{"action":"list"}})))
        .await.json().await.unwrap();
    assert_eq!(listed["result"]["isError"], false, "{listed}");
    // The backend's serialized JSON is returned whole and unprefixed.
    let listed: Value = serde_json::from_str(listed["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(listed["session_id"], owner.id.as_str());

    let url = bridge.url.clone();
    drop(bridge);
    tokio::time::sleep(Duration::from_millis(100)).await;
    let after = reqwest::Client::new().post(&url).header("content-type", "application/json")
        .header("authorization", &auth).body(list.to_string()).send().await;
    assert!(after.is_err() || after.unwrap().status() == 503, "bridge must not outlive its run");
    state.shutdown().await.unwrap();
}

#[tokio::test]
async fn ask_policy_prompts_instead_of_auto_allowing_and_cancels_with_the_run() {
    let (dir, state) = open_state().await;
    let owner = session(&state, dir.path().to_str().unwrap(), json!([])).await;
    let cancel = Arc::new(AtomicBool::new(false));
    let bridge = bridge(&state, &owner, cancel.clone()).await;
    let auth = bridge.authorization.clone();
    let url = bridge.url.clone();
    let call = tokio::spawn(async move {
        reqwest::Client::new().post(&url).header("content-type", "application/json").header("authorization", auth)
            .body(rpc(1, "tools/call", json!({"name":TOOL_NAME,"arguments":{"action":"list"}})).to_string())
            .send().await.unwrap().json::<Value>().await.unwrap()
    });
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while state.inner.permissions.read().await.is_empty() {
        assert!(tokio::time::Instant::now() < deadline, "Ask must surface a permission prompt");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(!call.is_finished(), "Ask must not be auto-allowed");
    cancel.store(true, Ordering::SeqCst);
    let reply = tokio::time::timeout(Duration::from_secs(5), call).await.unwrap().unwrap();
    assert_eq!(reply["result"]["isError"], true, "{reply}");
    drop(bridge);
    state.shutdown().await.unwrap();
}

#[tokio::test]
async fn denied_policy_returns_tool_error() {
    let (dir, state) = open_state().await;
    let owner = session(&state, dir.path().to_str().unwrap(),
        json!([{"permission":"session_message","pattern":"*","action":"deny"}])).await;
    let bridge = bridge(&state, &owner, Arc::new(AtomicBool::new(false))).await;
    let auth = bridge.authorization.clone();
    let reply: Value = post(&bridge, Some(&auth), None,
        &rpc(1, "tools/call", json!({"name":TOOL_NAME,"arguments":{"action":"read"}})))
        .await.json().await.unwrap();
    assert_eq!(reply["result"]["isError"], true);
    assert!(reply["result"]["content"][0]["text"].as_str().unwrap().contains("denied"), "{reply}");
    assert!(state.inner.permissions.read().await.is_empty());
    drop(bridge);
    state.shutdown().await.unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn stdio_shim_forwards_to_the_loopback_server() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let Ok(node) = which_node() else { return };
    let (dir, state) = open_state().await;
    let owner = session(&state, dir.path().to_str().unwrap(), json!([])).await;
    let bridge = bridge(&state, &owner, Arc::new(AtomicBool::new(false))).await;
    let servers = bridge.acp_mcp_servers(&json!({}), Some(&node)).unwrap();
    let mut command = tokio::process::Command::new(&node);
    command.args(servers[0]["args"].as_array().unwrap().iter().map(|arg| arg.as_str().unwrap()));
    for env in servers[0]["env"].as_array().unwrap() {
        command.env(env["name"].as_str().unwrap(), env["value"].as_str().unwrap());
    }
    let mut child = command.stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped())
        .kill_on_drop(true).spawn().unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    stdin.write_all(format!("{}\n", rpc(7, "tools/list", json!({}))).as_bytes()).await.unwrap();
    let line = tokio::time::timeout(Duration::from_secs(10), lines.next_line()).await.unwrap().unwrap().unwrap();
    let reply: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(reply["id"], 7);
    assert_eq!(reply["result"]["tools"][0]["name"], TOOL_NAME);
    drop(stdin);
    let _ = child.wait().await;
    drop(bridge);
    state.shutdown().await.unwrap();
}

#[cfg(unix)]
fn which_node() -> Result<String, ()> {
    let output = std::process::Command::new("/bin/sh").args(["-c", "command -v node"]).output().map_err(|_| ())?;
    let path = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if path.is_empty() { Err(()) } else { Ok(path) }
}

#[cfg(unix)]
#[tokio::test]
async fn session_setup_retries_without_rejected_mcp_and_keeps_plain_setup() {
    let init_reply = json!({"jsonrpc":"2.0","id":1,"result":{"protocolVersion":1,"agentCapabilities":{}}}).to_string();
    let rejected = r#"{"jsonrpc":"2.0","id":2,"error":{"code":-32602,"message":"unsupported mcpServers"}}"#;
    let accepted = r#"{"jsonrpc":"2.0","id":3,"result":{"sessionId":"fresh"}}"#;
    // The retry must not carry MCP servers.
    let script = format!(
        "read line; printf '%s\\n' '{init_reply}'; read line; printf '%s\\n' '{rejected}'; read line; \
         case \"$line\" in *neoism*) exit 3;; esac; printf '%s\\n' '{accepted}'; read line"
    );
    let (client, _events) = AcpClient::spawn(
        AcpServerConfig::new("mock", "Mock", "/bin/sh", std::env::temp_dir()).args(["-c", &script]),
    )
    .unwrap();
    let cancel = Arc::new(AtomicBool::new(false));
    let init = super::super::acp_run::initialize_acp_client(&client, ExternalRuntime::Kiro, cancel.clone())
        .await
        .unwrap();
    let (response, attached) = super::super::acp_run::setup_acp_session_with_mcp(
        &client, &init, "/tmp", None, ExternalRuntime::Kiro, cancel,
        vec![json!({"name":"neoism","command":"node","args":[],"env":[]})],
    )
    .await
    .unwrap();
    assert_eq!(response["sessionId"], "fresh");
    assert!(!attached);
}
