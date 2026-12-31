use std::sync::{Arc, Mutex};

use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::{routing::post, Json, Router};

use super::*;

type Seen = Arc<Mutex<Vec<(Value, HeaderMap)>>>;

async fn fixture(
    State((status, seen)): State<(StatusCode, Seen)>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    seen.lock().unwrap().push((body.clone(), headers));
    match body["method"].as_str().unwrap() {
        "initialize" => (
            [
                (SESSION_ID, "fixture-session"),
                ("set-cookie", "unwanted=secret; Path=/"),
            ],
            Json(json!({
                "jsonrpc": "2.0", "id": body["id"],
                "result": {"protocolVersion": STREAMABLE_HTTP_VERSION, "capabilities": {"tools": {}}}
            })),
        )
            .into_response(),
        "notifications/initialized" => StatusCode::ACCEPTED.into_response(),
        "tools/call" if status.is_success() => (
            [("content-type", "text/event-stream")],
            format!(
                "data: {}\n\n",
                json!({"jsonrpc": "2.0", "id": body["id"], "result": {"content": []}})
            ),
        )
            .into_response(),
        "tools/call" => (status, [("location", "/trap")]).into_response(),
        method => panic!("unexpected method {method}"),
    }
}

#[tokio::test]
async fn dedicated_session_never_resends_or_follows_redirects() {
    for status in [
        StatusCode::OK,
        StatusCode::NOT_FOUND,
        StatusCode::TEMPORARY_REDIRECT,
    ] {
        let seen = Seen::default();
        let app = Router::new()
            .route("/mcp", post(fixture))
            // A 307 preserves POST. Record it as another call if followed.
            .route("/trap", post(fixture))
            .with_state((status, seen.clone()));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}/mcp", listener.local_addr().unwrap());
        let server =
            tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let config = serde_json::from_value(json!({
            "type": "remote", "url": endpoint, "oauth": false
        }))
        .unwrap();
        let mut client = CredentialFreeRemote::connect(&config, Duration::from_secs(3))
            .await
            .unwrap();
        let result = client.call_tool_once("fixture", Map::new()).await;
        server.abort();
        if status.is_success() {
            assert_eq!(result.unwrap(), json!({"content": []}));
        } else {
            assert!(result.unwrap_err().to_string().contains(status.as_str()));
        }

        let seen = seen.lock().unwrap();
        let methods: Vec<_> = seen
            .iter()
            .map(|(body, _)| body["method"].as_str().unwrap())
            .collect();
        assert_eq!(
            methods,
            ["initialize", "notifications/initialized", "tools/call"]
        );
        assert!(!seen[0].1.contains_key(SESSION_ID));
        for (_, headers) in &seen[1..] {
            assert_eq!(headers[SESSION_ID], "fixture-session");
            assert_eq!(headers[PROTOCOL_VERSION], STREAMABLE_HTTP_VERSION);
        }
        for (_, headers) in seen.iter() {
            for name in ["authorization", "proxy-authorization", "cookie"] {
                assert!(!headers.contains_key(name), "unexpected {name}");
            }
        }
    }
}
