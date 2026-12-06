use std::sync::{Arc, Mutex};

use axum::{
    extract::State,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::post,
    Json, Router,
};
use rand::{rngs::OsRng, RngCore};
use sha2::{Digest, Sha256};

use super::*;

const RAW: &str = r#"{"name":"metadata","inputSchema":{"type":"object","additionalProperties":false},"outputSchema":{"type":"object"}}"#;

struct Provider {
    methods: Vec<String>,
    session: usize,
    advertise: bool,
    identity: ProviderPin,
    raw_tool_name: &'static str,
    declaration: String,
    authority: [u8; 32],
    effects: usize,
    lose_reply: bool,
    operation: Option<(DetachedBinding, OperationReply)>,
}

impl Provider {
    fn new() -> Self {
        Self {
            methods: Vec::new(),
            session: 0,
            advertise: true,
            identity: ProviderPin {
                provider_id: "test.provider".into(),
                revision: "rev-1".into(),
            },
            raw_tool_name: "metadata",
            declaration: RAW.into(),
            authority: [0xa5; 32],
            effects: 0,
            lose_reply: false,
            operation: None,
        }
    }

    fn binding(&self) -> DetachedBinding {
        DetachedBinding {
            provider: self.identity.clone(),
            raw_tool_name: self.raw_tool_name.into(),
            definition_sha256: Sha256::digest(self.declaration.as_bytes()).into(),
            authority_sha256: self.authority,
        }
    }

    // Called with the same lock used to change policy, declarations, and the
    // handler revision. No unlocked lookup or standard MCP call follows this.
    fn conditional_call(&mut self, call: ConditionalCall) -> Option<&OperationReply> {
        if !self.advertise
            || call.binding != self.binding()
            || !call.arguments.is_empty()
            || self.operation.is_some()
        {
            return None;
        }
        let mut handle = [0; 32];
        OsRng.try_fill_bytes(&mut handle).ok()?;
        self.effects += 1;
        let reply = OperationReply {
            handle: OperationHandle(handle),
            result: json!({"content": []}),
        };
        Some(&self.operation.insert((call.binding, reply)).1)
    }

    // Lookup and both binding comparisons use the same lock as submission.
    // No effecting handler is reachable from here, including on a miss.
    fn conditional_reattach(
        &self,
        request: ConditionalReattach,
    ) -> Option<&OperationReply> {
        let (accepted, reply) = self.operation.as_ref()?;
        (self.advertise
            && reply.handle == request.handle
            && *accepted == request.binding
            && self.binding() == request.binding)
            .then_some(reply)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    jsonrpc: String,
    id: Option<u64>,
    method: String,
    params: Option<Box<RawValue>>,
}

async fn serve(
    State(provider): State<Arc<Mutex<Provider>>>,
    headers: HeaderMap,
    Json(request): Json<Request>,
) -> Response {
    for name in ["authorization", "proxy-authorization", "cookie"] {
        assert!(!headers.contains_key(name));
    }
    let method = request.method.as_str();
    if request.jsonrpc != "2.0"
        || request.id.is_none() != (method == "notifications/initialized")
    {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let mut provider = provider.lock().unwrap();
    provider.methods.push(method.into());
    if method != "initialize" {
        assert_eq!(
            headers[SESSION_ID].to_str().unwrap(),
            format!("reviewed-session-{}", provider.session)
        );
        assert_eq!(headers[PROTOCOL_VERSION], STREAMABLE_HTTP_VERSION);
    }
    let result = |value| Json(json!({"jsonrpc":"2.0", "id":request.id, "result":value}));
    match method {
        "initialize" => {
            provider.session += 1;
            let params: Value =
                serde_json::from_str(request.params.as_ref().unwrap().get()).unwrap();
            assert_eq!(
                params["capabilities"]["experimental"][ADMISSION_CAPABILITY],
                json!({})
            );
            let mut capabilities = json!({"tools": {}});
            if provider.advertise {
                capabilities["experimental"] =
                    json!({(ADMISSION_CAPABILITY): &provider.identity});
            }
            let initialized = json!({
                "protocolVersion": STREAMABLE_HTTP_VERSION,
                "capabilities": capabilities,
            });
            (
                [
                    (SESSION_ID, format!("reviewed-session-{}", provider.session)),
                    ("set-cookie", "irrelevant=not-forwarded".into()),
                ],
                result(initialized),
            )
                .into_response()
        }
        "notifications/initialized" => StatusCode::ACCEPTED.into_response(),
        "tools/list" => (
            [("content-type", "application/json")],
            format!(
                r#"{{"jsonrpc":"2.0","id":{},"result":{{"tools":[{}]}}}}"#,
                request.id.unwrap(),
                provider.declaration
            ),
        )
            .into_response(),
        ADMISSION_CALL => {
            let Some(call) = request
                .params
                .as_ref()
                .and_then(|params| serde_json::from_str(params.get()).ok())
            else {
                return StatusCode::BAD_REQUEST.into_response();
            };
            let lose_reply = provider.lose_reply;
            let Some(reply) = provider.conditional_call(call) else {
                return StatusCode::CONFLICT.into_response();
            };
            if lose_reply {
                // The effect happened, but no usable result reaches the client.
                return (StatusCode::TEMPORARY_REDIRECT, [("location", "/trap")])
                    .into_response();
            }
            result(json!(reply)).into_response()
        }
        ADMISSION_REATTACH => {
            let Some(lookup) = request
                .params
                .as_ref()
                .and_then(|params| serde_json::from_str(params.get()).ok())
            else {
                return StatusCode::BAD_REQUEST.into_response();
            };
            let Some(reply) = provider.conditional_reattach(lookup) else {
                return StatusCode::CONFLICT.into_response();
            };
            result(json!(reply)).into_response()
        }
        _ => StatusCode::METHOD_NOT_ALLOWED.into_response(),
    }
}

struct Fixture {
    provider: Arc<Mutex<Provider>>,
    config: McpConfig,
    expected: DetachedBinding,
    server: tokio::task::JoinHandle<()>,
}

impl Fixture {
    async fn start() -> Self {
        let provider = Provider::new();
        let expected = provider.binding(); // Copy the review before any live changes.
        let provider = Arc::new(Mutex::new(provider));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let config = serde_json::from_value(json!({
            "type": "remote", "url": format!("http://{}/mcp", listener.local_addr().unwrap()),
            "oauth": false,
        })).unwrap();
        let app = Router::new()
            .route("/mcp", post(serve))
            .route("/trap", post(serve))
            .with_state(provider.clone());
        let server =
            tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Self {
            provider,
            config,
            expected,
            server,
        }
    }

    async fn connect(&self) -> Result<DetachedRemote> {
        // Only the test fixture bypasses the HTTPS check; it runs on loopback.
        DetachedRemote::negotiate(
            &self.config,
            Duration::from_secs(3),
            self.expected.clone(),
        )
        .await
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.server.abort();
    }
}

async fn standard_providers_and_wrong_identity_or_revision_do_not_negotiate() {
    let changes: [fn(&mut Provider); 3] = [
        |p| p.advertise = false,
        |p| p.identity.provider_id = "other".into(),
        |p| p.identity.revision = "rev-2".into(),
    ];
    for change in changes {
        let fixture = Fixture::start().await;
        change(&mut fixture.provider.lock().unwrap());
        assert!(fixture.connect().await.is_err());
        let provider = fixture.provider.lock().unwrap();
        assert_eq!(provider.methods, ["initialize"]);
        assert_eq!(provider.effects, 0);
    }
}

async fn provider_refuses_each_binding_change_after_successful_negotiation_and_listing() {
    let changes: [fn(&mut Provider); 6] = [
        |p| p.advertise = false,
        |p| p.identity.provider_id = "other".into(),
        |p| p.identity.revision = "rev-2".into(),
        |p| p.raw_tool_name = "other",
        |p| {
            p.declaration = RAW.replace(
                "additionalProperties\":false",
                "additionalProperties\":true",
            )
        },
        |p| p.authority = [0; 32],
    ];
    for change in changes {
        let fixture = Fixture::start().await;
        let connection = fixture.connect().await.unwrap();
        change(&mut fixture.provider.lock().unwrap());
        let error = connection
            .invoke_once(Map::new())
            .await
            .err()
            .expect("must reject");
        assert!(error.to_string().contains("409"));
        let provider = fixture.provider.lock().unwrap();
        assert_eq!(provider.effects, 0);
        assert_eq!(
            provider.methods,
            [
                "initialize",
                "notifications/initialized",
                "tools/list",
                ADMISSION_CALL
            ]
        );
    }
}

async fn exact_binding_executes_once_even_if_reply_is_unusable() {
    for lose_reply in [false, true] {
        let fixture = Fixture::start().await;
        let connection = fixture.connect().await.unwrap();
        fixture.provider.lock().unwrap().lose_reply = lose_reply;
        let result = connection.invoke_once(Map::new()).await;
        if lose_reply {
            assert!(result
                .err()
                .expect("reply unusable")
                .to_string()
                .contains("307"));
        } else {
            assert_eq!(result.unwrap().1, json!({"content": []}));
        }
        let provider = fixture.provider.lock().unwrap();
        assert_eq!(provider.effects, 1);
        assert_eq!(
            provider.methods,
            [
                "initialize",
                "notifications/initialized",
                "tools/list",
                ADMISSION_CALL
            ]
        );
    }
}

async fn assert_reattach_rejected(
    fixture: &Fixture,
    accepted: &AcceptedOperation,
    error: &str,
) {
    let fresh = fixture.connect().await.unwrap();
    let rejected = fresh.reattach_once(accepted).await.unwrap_err();
    assert!(
        rejected.to_string().contains(error),
        "unexpected rejection: {rejected}"
    );
}

pub(super) async fn run_cooperative_reattach_cases() {
    let mut fixture = Fixture::start().await;
    let (mut accepted, original_result) = fixture
        .connect()
        .await
        .unwrap()
        .invoke_once(Map::new())
        .await
        .unwrap();

    let fresh = fixture.connect().await.unwrap();
    assert_eq!(
        fresh.remote.session_id.as_ref().unwrap(),
        "reviewed-session-2"
    );
    assert_eq!(
        fresh.reattach_once(&accepted).await.unwrap(),
        original_result
    );

    // A different opaque handle, with otherwise unchanged scope, is a miss.
    accepted.handle.0[0] ^= 1;
    assert_reattach_rejected(&fixture, &accepted, "409").await;
    accepted.handle.0[0] ^= 1;

    // A previously accepted scope can be revoked even when negotiation and
    // listing still match. No output may cross the changed authority.
    fixture.provider.lock().unwrap().authority = [0; 32];
    assert_reattach_rejected(&fixture, &accepted, "409").await;

    // Test-only fabrication: match current authority on both ends, but try to
    // look up a handle actually accepted for the old binding. Check the record.
    fixture.expected.authority_sha256 = [0; 32];
    assert_reattach_rejected(&fixture, &accepted, "scope changed").await;
    accepted.binding.authority_sha256 = [0; 32];
    assert_reattach_rejected(&fixture, &accepted, "409").await;

    let provider = fixture.provider.lock().unwrap();
    assert_eq!(provider.effects, 1);
    let (original_binding, original_reply) = provider.operation.as_ref().unwrap();
    assert!(original_reply.handle == accepted.handle);
    assert_ne!(original_binding, &accepted.binding);
    let operations: Vec<_> = provider
        .methods
        .iter()
        .map(String::as_str)
        .filter(|method| {
            !matches!(
                *method,
                "initialize" | "notifications/initialized" | "tools/list"
            )
        })
        .collect();
    assert_eq!(
        operations,
        [
            ADMISSION_CALL,
            ADMISSION_REATTACH,
            ADMISSION_REATTACH,
            ADMISSION_REATTACH,
            ADMISSION_REATTACH
        ]
    );
}

pub(super) async fn run_cooperative_admission_cases() {
    standard_providers_and_wrong_identity_or_revision_do_not_negotiate().await;
    provider_refuses_each_binding_change_after_successful_negotiation_and_listing().await;
    exact_binding_executes_once_even_if_reply_is_unusable().await;
}

#[tokio::test]
#[cfg(test)]
async fn cooperative_admission() {
    run_cooperative_admission_cases().await;
    run_cooperative_reattach_cases().await;
}
