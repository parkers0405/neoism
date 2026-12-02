//! Internal transport only. A successful catalog inspection is not a dispatch
//! permit. The HTTP client can reconnect and `tools/call` is name-addressed,
//! not conditional on a reviewed declaration.

use std::time::Duration;

use anyhow::{ensure, Context, Result};
use neoism_agent_core::{McpConfig, McpOAuthSetting};
use reqwest::header::{HeaderValue, ACCEPT, CONTENT_TYPE};
use reqwest::{Client, Response, Url};
use serde::Deserialize;
use serde_json::value::RawValue;
use serde_json::{json, Map, Value};
use tokio_stream::StreamExt;

use super::super::mcp_runtime::MCP_PROTOCOL_VERSION;
use super::{parse_http_rpc_events, MAX_MCP_RESPONSE_BYTES};

const SESSION_ID: &str = "mcp-session-id";
const PROTOCOL_VERSION: &str = "mcp-protocol-version";
const STREAMABLE_HTTP_VERSION: &str = "2025-06-18";
const MAX_REVIEWED_DEFINITION_BYTES: usize = 16 * 1024;

/// Fresh HTTP connection state with no dependency on the ordinary runtime,
/// OAuth store, hosted gateway overrides, or event listener.
pub(crate) struct CredentialFreeRemote {
    client: Client,
    endpoint: Url,
    session_id: Option<HeaderValue>,
    protocol_version: Option<&'static str>,
    next_id: u64,
}

impl CredentialFreeRemote {
    pub(crate) async fn connect(config: &McpConfig, timeout: Duration) -> Result<Self> {
        let endpoint = credential_free_endpoint(config)?;
        // No caller-supplied builder, default credentials, cookie store, or
        // client identity. In particular, never consult proxy environment settings.
        let client = Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .timeout(timeout)
            .build()
            .context("failed to build credential-free MCP client")?;
        let mut connection = Self {
            client,
            endpoint,
            session_id: None,
            protocol_version: None,
            next_id: 1,
        };
        let (response, id) = connection
            .request_once(
                "initialize",
                json!({
                    "protocolVersion": STREAMABLE_HTTP_VERSION,
                    "capabilities": {},
                    "clientInfo": {"name": "neoism-agent", "version": env!("CARGO_PKG_VERSION")}
                }),
            )
            .await?;
        let session_id = response.headers().get(SESSION_ID).cloned();
        let initialized = decode_response("initialize", id, response).await?;
        connection.protocol_version = match initialized["protocolVersion"].as_str() {
            Some(STREAMABLE_HTTP_VERSION) => Some(STREAMABLE_HTTP_VERSION),
            Some("2025-03-26") => Some("2025-03-26"),
            Some(MCP_PROTOCOL_VERSION) => Some(MCP_PROTOCOL_VERSION),
            _ => anyhow::bail!("unsupported credential-free MCP protocol version"),
        };
        if let Some(mut session_id) = session_id {
            ensure!(
                !session_id.is_empty()
                    && session_id.as_bytes().iter().all(u8::is_ascii_graphic),
                "invalid credential-free MCP session ID"
            );
            session_id.set_sensitive(true);
            connection.session_id = Some(session_id);
        }
        connection
            .post_once(
                "notifications/initialized",
                json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
            )
            .await?;
        Ok(connection)
    }

    /// Issue at most one `tools/call` POST. A failed response (including HTTP
    /// 404) does not establish that the tool did not run. Do not replay it.
    /// Only exercised in isolation; not a supported detached dispatch path.
    #[cfg(test)]
    pub(crate) async fn call_tool_once(
        &mut self,
        tool: &str,
        arguments: Map<String, Value>,
    ) -> Result<Value> {
        let (response, id) = self
            .request_once("tools/call", json!({"name": tool, "arguments": arguments}))
            .await?;
        decode_response("tools/call", id, response).await
    }

    /// Read the complete declaration without passing through the ordinary
    /// catalog, which normalizes names and drops definition fields. This
    /// prerequisite only supports a single-tool, non-paginated JSON catalog.
    /// An MCP session ID correlates these requests; it does NOT pin a socket or
    /// condition a subsequent call on this definition.
    pub(crate) async fn reviewed_definition(&mut self, tool: &str) -> Result<Box<RawValue>> {
        ensure!(
            self.session_id.is_some() && self.protocol_version == Some(STREAMABLE_HTTP_VERSION),
            "reviewed MCP requires a session and the supported protocol version"
        );
        let (response, id) = self.request_once("tools/list", json!({})).await?;
        ensure!(
            response.headers().get(CONTENT_TYPE).and_then(|head| head.to_str().ok())
                .is_some_and(|value| value.split(';').next().is_some_and(|mime| mime.trim().eq_ignore_ascii_case("application/json"))),
            "reviewed MCP requires a JSON catalog response"
        );
        checked_definition(&bounded_body(response).await?, id, tool)
    }

    async fn request_once(
        &mut self,
        method: &str,
        params: Value,
    ) -> Result<(Response, u64)> {
        let id = self.next_id;
        self.next_id = id.checked_add(1).context("MCP request IDs exhausted")?;
        let response = self
            .post_once(
                method,
                json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}),
            )
            .await?;
        Ok((response, id))
    }

    async fn post_once(&self, method: &str, body: Value) -> Result<Response> {
        let mut request = self
            .client
            .post(self.endpoint.clone())
            .header(ACCEPT, "application/json, text/event-stream")
            .json(&body);
        if let Some(session_id) = &self.session_id {
            request = request.header(SESSION_ID, session_id.clone());
        }
        if let Some(version) = self.protocol_version {
            request = request.header(PROTOCOL_VERSION, version);
        }
        let response = request
            .send()
            .await
            .map_err(|error| error.without_url())
            .with_context(|| format!("credential-free MCP {method} send failed"))?;
        ensure!(
            response.status().is_success(),
            "credential-free MCP {method} returned HTTP {}",
            response.status()
        );
        let returned_sessions = response.headers().get_all(SESSION_ID);
        let mut session_ids = returned_sessions.iter();
        if let Some(returned) = session_ids.next() {
            ensure!(
                session_ids.next().is_none()
                    && self.session_id.as_ref().is_none_or(|current| current == returned),
                "credential-free MCP session changed"
            );
        }
        Ok(response)
    }
}

fn credential_free_endpoint(config: &McpConfig) -> Result<Url> {
    let McpConfig::Remote {
        url,
        enabled,
        headers: None,
        oauth: Some(McpOAuthSetting::Disabled(false)),
        ..
    } = config
    else {
        anyhow::bail!("credential-free MCP requires a remote config with oauth: false and no headers");
    };
    ensure!(*enabled != Some(false), "remote MCP is disabled");
    let endpoint = Url::parse(url).context("invalid credential-free MCP URL")?;
    ensure!(
        matches!(endpoint.scheme(), "http" | "https")
            && endpoint.host_str().is_some()
            && endpoint.username().is_empty()
            && endpoint.password().is_none()
            && endpoint.query().is_none()
            && endpoint.fragment().is_none(),
        "credential-free MCP requires an HTTP(S) endpoint without userinfo, query or fragment"
    );
    Ok(endpoint)
}

async fn bounded_body(response: Response) -> Result<Vec<u8>> {
    ensure!(
        response
            .content_length()
            .is_none_or(|len| len <= MAX_MCP_RESPONSE_BYTES as u64),
        "credential-free MCP response exceeds its byte limit"
    );
    let mut body = Vec::new();
    let mut chunks = response.bytes_stream();
    while let Some(chunk) = chunks.next().await {
        let chunk = chunk.map_err(|error| error.without_url())?;
        ensure!(
            chunk.len() <= MAX_MCP_RESPONSE_BYTES - body.len(),
            "credential-free MCP response exceeds its byte limit"
        );
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

fn checked_definition(body: &[u8], id: u64, tool: &str) -> Result<Box<RawValue>> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Reply {
        jsonrpc: String,
        id: u64,
        result: Catalog,
    }
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Catalog {
        tools: [Box<RawValue>; 1],
    }
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Definition {
        name: String,
        input_schema: Map<String, Value>,
    }
    let reply: Reply = serde_json::from_slice(body)
        .map_err(|_| anyhow::anyhow!("invalid or unsupported reviewed MCP catalog"))?;
    ensure!(reply.id == id && reply.jsonrpc == "2.0", "mismatched reviewed MCP catalog reply");
    let [raw] = reply.result.tools;
    ensure!(raw.get().len() <= MAX_REVIEWED_DEFINITION_BYTES, "reviewed MCP definition is too large");
    let definition: Definition = serde_json::from_str(raw.get())
        .map_err(|_| anyhow::anyhow!("invalid reviewed MCP definition"))?;
    ensure!(
        definition.name == tool && definition.input_schema.get("type").and_then(Value::as_str) == Some("object"),
        "reviewed MCP tool name or input schema is invalid"
    );
    Ok(raw)
}

async fn decode_response(method: &str, id: u64, response: Response) -> Result<Value> {
    let content_type = response.headers().get(CONTENT_TYPE).cloned();
    let body = bounded_body(response).await?;
    // Reuse only the response parser, never the ordinary request path. Ignore
    // incidental notifications; they cannot refresh shared catalogs or dispatch work.
    let reply = parse_http_rpc_events(
        method,
        content_type.as_ref().and_then(|value| value.to_str().ok()),
        std::str::from_utf8(&body)
            .context("credential-free MCP response is not UTF-8")?,
    )?
    .response
    .context("missing credential-free MCP reply")?;
    ensure!(
        reply.id == Some(id),
        "mismatched credential-free MCP reply ID"
    );
    if let Some(error) = reply.error {
        anyhow::bail!(
            "credential-free MCP {method} failed with RPC code {}",
            error.code
        );
    }
    reply.result.context("missing credential-free MCP result")
}

#[cfg(test)]
#[path = "credential_free_tests.rs"]
mod tests;
