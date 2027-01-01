use std::sync::{Arc, Mutex};

use axum::{extract::State, http::{HeaderMap, StatusCode}, response::{IntoResponse, Response}, routing::post, Json, Router};

use super::*;
use crate::mcp::CredentialFreeRemote;

const ENDPOINT: &str = "https://reviewed.example/mcp";
const RAW: &str = r#"{"name":"metadata","inputSchema":{"type":"object","properties":{"data":{"type":"string","maxLength":5}},"additionalProperties":false},"outputSchema":{"type":"object"},"annotations":{"readOnlyHint":true}}"#;

fn review() -> Review<'static> {
    static PROVIDER: std::sync::LazyLock<ProviderPin> = std::sync::LazyLock::new(|| ProviderPin {
        provider_id: "reviewed-fixture".into(),
        revision: "v1".into(),
    });
    Review { server: "fixture_server", tool: "metadata", endpoint: ENDPOINT, provider: &PROVIDER, definition_sha256: Sha256::digest(RAW).into() }
}

async fn verify_definition(remote: &mut CredentialFreeRemote, tool: &str, expected: [u8; 32]) -> Result<()> {
    let raw = remote.reviewed_definition(tool).await?;
    let actual: [u8; 32] = Sha256::digest(raw.get().as_bytes()).into();
    ensure!(actual == expected, "reviewed MCP tool definition changed");
    Ok(())
}

#[derive(Default)]
struct Fixture {
    methods: Vec<String>,
    declaration: String,
    next_cursor: bool,
    new_session: bool,
}

async fn serve_fixture(State(fixture): State<Arc<Mutex<Fixture>>>, headers: HeaderMap, Json(request): Json<Value>) -> Response {
    for header in ["authorization", "proxy-authorization", "cookie"] {
        assert!(!headers.contains_key(header));
    }
    let method = request["method"].as_str().unwrap();
    let mut fixture = fixture.lock().unwrap();
    fixture.methods.push(method.into());
    match method {
        "initialize" => (
            [("mcp-session-id", "fixture"), ("set-cookie", "irrelevant=never-forwarded")],
            Json(json!({"jsonrpc":"2.0","id":request["id"],"result":{"protocolVersion":"2025-06-18","capabilities":{"tools":{}}}})),
        ).into_response(),
        "notifications/initialized" => StatusCode::ACCEPTED.into_response(),
        "tools/list" => {
            assert_eq!(headers["mcp-session-id"], "fixture");
            assert_eq!(headers["mcp-protocol-version"], "2025-06-18");
            let cursor = if fixture.next_cursor { r#", "nextCursor":"later""# } else { "" };
            (
                [("mcp-session-id", if fixture.new_session { "substituted" } else { "fixture" }), ("content-type", "application/json")],
                format!(r#"{{"jsonrpc":"2.0","id":{},"result":{{"tools":[{}]{cursor}}}}}"#, request["id"], fixture.declaration),
            ).into_response()
        }
        _ => StatusCode::METHOD_NOT_ALLOWED.into_response(),
    }
}

#[tokio::test]
async fn live_catalog_binds_complete_raw_schema_and_session_without_a_call_or_reinitialize() {
    let fixture = Arc::new(Mutex::new(Fixture { declaration: RAW.into(), ..Fixture::default() }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    // The unit fixture exercises the no-auth transport directly; selection of
    // a real candidate still requires reviewed HTTPS (above).
    let config: McpConfig = serde_json::from_value(json!({"type":"remote", "url":format!("http://{}/mcp", listener.local_addr().unwrap()), "oauth":false})).unwrap();
    let app = Router::new().route("/mcp", post(serve_fixture)).with_state(fixture.clone());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let mut remote = CredentialFreeRemote::connect(&config, TIMEOUT).await.unwrap();
    let vetted = review();
    verify_definition(&mut remote, vetted.tool, vetted.definition_sha256).await.unwrap();
    fixture.lock().unwrap().declaration = RAW.replace("\"maxLength\":5", "\"maxLength\":6");
    assert!(verify_definition(&mut remote, vetted.tool, vetted.definition_sha256).await.unwrap_err().to_string().contains("definition changed"));
    fixture.lock().unwrap().declaration = RAW.into();
    assert!(verify_definition(&mut remote, "different_tool", vetted.definition_sha256).await.is_err());
    fixture.lock().unwrap().next_cursor = true;
    assert!(verify_definition(&mut remote, vetted.tool, vetted.definition_sha256).await.is_err());
    fixture.lock().unwrap().next_cursor = false;
    fixture.lock().unwrap().new_session = true;
    assert!(verify_definition(&mut remote, vetted.tool, vetted.definition_sha256).await.unwrap_err().to_string().contains("session changed"));
    assert_eq!(fixture.lock().unwrap().methods, ["initialize", "notifications/initialized", "tools/list", "tools/list", "tools/list", "tools/list", "tools/list"]);
    server.abort();
}