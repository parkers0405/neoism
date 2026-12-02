// Internal transport only. A successful catalog inspection is not a dispatch
// permit. The HTTP client can reconnect and `tools/call` is name-addressed,
// not conditional on a reviewed declaration.

use std::time::Duration;

use anyhow::{ensure, Context, Result};
use neoism_agent_core::{McpConfig, McpOAuthSetting};
use reqwest::header::{HeaderValue, ACCEPT, CONTENT_TYPE};
use reqwest::{Client, Response, Url};
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use tokio_stream::StreamExt;

#[cfg(test)]
use super::super::mcp_runtime::MCP_PROTOCOL_VERSION;
#[cfg(test)]
use super::parse_http_rpc_events;

pub(super) const MAX_MCP_RESPONSE_BYTES: usize = 10 * 1024 * 1024;
const SESSION_ID: &str = "mcp-session-id";
const PROTOCOL_VERSION: &str = "mcp-protocol-version";
const STREAMABLE_HTTP_VERSION: &str = "2025-06-18";
const MAX_REVIEWED_DEFINITION_BYTES: usize = 16 * 1024;
const ADMISSION_CAPABILITY: &str = "io.neoism.detached-admission.v2";
const ADMISSION_CALL: &str = "io.neoism.detached-admission.v2/call";
const ADMISSION_REATTACH: &str = "io.neoism.detached-admission.v2/reattach";

// Set only by the explicitly built integration executable, scoped to its
// own task and exact ephemeral loopback URL. No environment trust override.
#[cfg(feature = "reviewed-store-smoke")]
tokio::task_local! { pub(crate) static SMOKE_TRUST: (String, reqwest::Certificate); }

/// An independently reviewed logical provider and immutable handler revision,
/// at an independently reviewed HTTPS endpoint. TLS authenticates the origin;
/// these identifiers are not certificate pins or a substitute for provider trust.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct ProviderPin {
    pub provider_id: String,
    pub revision: String,
}

impl ProviderPin {
    pub(crate) fn validate(&self) -> Result<()> {
        ensure!(
            [&self.provider_id, &self.revision].into_iter().all(|token| {
                !token.is_empty() && token.len() <= 128
                    && token.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
            }),
            "invalid detached MCP provider pin"
        );
        Ok(())
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct DetachedBinding {
    pub provider: ProviderPin,
    pub raw_tool_name: String,
    /// SHA-256 of the complete raw tool declaration (before normalization).
    pub definition_sha256: [u8; 32],
    /// SHA-256 of the exact compact JSON authority metadata produced by Neoism.
    /// Provision the expected digest out of band, not by echoing a request.
    pub authority_sha256: [u8; 32],
}

/// Contract for the cooperative provider: compare the entire binding against
/// current provider-owned state, then select and execute the pinned handler in
/// the same critical section/transaction (or acquire an equivalent immutable
/// execution lease). Every policy/handler update must use that same fence.
/// The authority digest must be independently provisioned, not learned from
/// this request. It binds effective authority but is NOT a secret or caller
/// authentication. Deployment must independently authorize the operation.
/// Do not implement this as list/check followed by a standard `tools/call`.
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ConditionalCall {
    binding: DetachedBinding,
    arguments: Map<String, Value>,
}

/// Provider-generated, unguessable reference to one accepted operation. Never
/// log it or treat it as sole authorization. It is not the MCP session ID.
#[derive(Clone, Eq, PartialEq, Deserialize, Serialize)]
#[serde(transparent)]
struct OperationHandle([u8; 32]);

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct OperationReply {
    handle: OperationHandle,
    result: Value,
}

/// A provider must look up the accepted record and compare its full binding
/// and current authority under the same lock used to admit work. A miss must
/// not create a record, select a handler, execute, or accept new arguments.
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ConditionalReattach {
    handle: OperationHandle,
    binding: DetachedBinding,
}

/// Private, in-memory receipt issued only after a usable submission reply.
/// No constructor from checkpoint or script data, and no recovery by guess
/// when submission delivery is uncertain.
struct AcceptedOperation {
    endpoint: Url,
    binding: DetachedBinding,
    handle: OperationHandle,
}

/// Negotiated transport, not a checkpoint claim. No conversion into an ordinary
/// MCP runtime or a name-addressed tool, and no way to change the binding.
pub(crate) struct DetachedRemote {
    remote: CredentialFreeRemote,
    binding: DetachedBinding,
    lookup_negotiated: bool,
}

impl DetachedRemote {
    #[cfg(feature = "reviewed-store-smoke")]
    pub(crate) async fn fixture_first_submit(mut self, first: crate::state::FirstAssociation) -> Result<()> {
        ensure!(self.lookup_negotiated && self.remote.endpoint.host_str() == Some("127.0.0.1")
            && SMOKE_TRUST.try_with(|(url, _)| url == self.remote.endpoint.as_str()).unwrap_or(false), "not the private fixture");
        let method = "io.neoism.fixture-intent.v1/submit";
        let (response, id) = self.remote.request_once(method, json!({"key":first.into_fixture_key(),"binding":self.binding,"arguments":{}})).await?;
        let _: Value = decode_json_result(method, id, response).await?;
        Ok(())
    }
    /// Admission v2 by itself promises no persistent identity lookup. The
    /// private fixture extension requires a second affirmative negotiation.
    pub(crate) async fn verify_lookup_protocol(&mut self) -> Result<()> {
        self.lookup_negotiated = false;
        let method = "io.neoism.fixture-intent.v1/describe";
        let (response, id) = self.remote.request_once(method, json!({})).await?;
        let pin: ProviderPin = decode_json_result(method, id, response).await?;
        ensure!(pin == self.binding.provider, "fixture intent protocol not negotiated");
        self.lookup_negotiated = true;
        Ok(())
    }

    async fn lookup_operation_once(mut self, key: [u8; 32]) -> Result<(AcceptedOperation, Value)> {
        ensure!(self.lookup_negotiated, "persistent lookup was not negotiated");
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct LookupReply { key: [u8; 32], operation: OperationReply }
        let method = "io.neoism.fixture-intent.v1/lookup";
        let params = json!({"key":key,"binding":self.binding});
        let (response, id) = self.remote.request_once(method, params).await?;
        let reply: LookupReply = decode_json_result(method, id, response).await?;
        ensure!(reply.key == key, "mismatched lookup reply");
        Ok((AcceptedOperation { endpoint: self.remote.endpoint, binding: self.binding, handle: reply.operation.handle }, reply.operation.result))
    }

    pub(crate) async fn lookup_result_once(self, key: [u8; 32]) -> Result<Value> {
        Ok(self.lookup_operation_once(key).await?.1)
    }
    pub(crate) async fn connect(
        config: &McpConfig,
        timeout: Duration,
        binding: DetachedBinding,
    ) -> Result<Self> {
        ensure!(
            credential_free_endpoint(config)?.scheme() == "https",
            "detached MCP requires HTTPS"
        );
        Self::negotiate(config, timeout, binding).await
    }

    async fn negotiate(
        config: &McpConfig,
        timeout: Duration,
        binding: DetachedBinding,
    ) -> Result<Self> {
        binding.provider.validate()?;
        let remote =
            CredentialFreeRemote::initialize(config, timeout, Some(&binding.provider))
                .await?;
        let mut negotiated = Self { remote, binding, lookup_negotiated: false };
        negotiated.verify_definition().await?;
        Ok(negotiated)
    }

    pub(crate) async fn verify_definition(&mut self) -> Result<()> {
        let raw = self.remote.reviewed_definition(&self.binding.raw_tool_name).await?;
        let actual: [u8; 32] = Sha256::digest(raw.get().as_bytes()).into();
        ensure!(
            actual == self.binding.definition_sha256,
            "reviewed MCP tool definition changed"
        );
        Ok(())
    }

    /// Future dispatch primitive, not exposed by the composition authority.
    /// Requires a separate atomic local checkpoint claim before production use.
    /// Consumes the connection even on rejection, lost reply, or cancellation.
    /// An error is not proof of non-execution and must never trigger replay.
    /// The reply identifies the accepted operation; it does not authorize a
    /// future call or establish that provider-side checks were implemented.
    #[allow(dead_code)] // No detached recovery dispatch is wired.
    async fn invoke_once(
        self,
        arguments: Map<String, Value>,
    ) -> Result<(AcceptedOperation, Value)> {
        let Self { mut remote, binding, .. } = self;
        let params = serde_json::to_value(ConditionalCall {
            binding: binding.clone(),
            arguments,
        })?;
        let (response, id) = remote.request_once(ADMISSION_CALL, params).await?;
        let OperationReply { handle, result } =
            decode_json_result(ADMISSION_CALL, id, response).await?;
        Ok((AcceptedOperation { endpoint: remote.endpoint, binding, handle }, result))
    }

    /// Read the result of the same accepted operation on a newly negotiated
    /// connection. A failed lookup/response ends this attempt; there is no
    /// submission, fallback, or retry, even if the operation record disappeared.
    #[allow(dead_code)] // No detached recovery dispatch is wired.
    async fn reattach_once(self, accepted: &AcceptedOperation) -> Result<Value> {
        let Self { mut remote, binding, .. } = self;
        ensure!(
            remote.endpoint == accepted.endpoint && binding == accepted.binding,
            "detached MCP operation scope changed"
        );
        let params = serde_json::to_value(ConditionalReattach {
            handle: accepted.handle.clone(),
            binding,
        })?;
        let (response, id) = remote.request_once(ADMISSION_REATTACH, params).await?;
        let reply: OperationReply = decode_json_result(ADMISSION_REATTACH, id, response).await?;
        ensure!(
            reply.handle == accepted.handle,
            "mismatched detached MCP operation reply"
        );
        Ok(reply.result)
    }
}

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
    #[cfg(test)]
    pub(crate) async fn connect(config: &McpConfig, timeout: Duration) -> Result<Self> {
        Self::initialize(config, timeout, None).await
    }

    async fn initialize(
        config: &McpConfig,
        timeout: Duration,
        provider: Option<&ProviderPin>,
    ) -> Result<Self> {
        let endpoint = credential_free_endpoint(config)?;
        // No caller-supplied builder, default credentials, cookie store, or
        // client identity. In particular, never consult proxy environment settings.
        let builder = Client::builder();
        #[cfg(feature = "reviewed-store-smoke")]
        let builder = match SMOKE_TRUST.try_with(|(url, cert)| (url.clone(), cert.clone())) {
            Ok((url, cert)) => {
                ensure!(endpoint.host_str() == Some("127.0.0.1") && endpoint.scheme() == "https" && endpoint.as_str() == url, "outside fixture trust scope");
                builder.tls_built_in_root_certs(false).add_root_certificate(cert)
            }
            Err(_) => builder,
        };
        let client = builder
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
        let capabilities = if provider.is_some() {
            json!({"experimental": {(ADMISSION_CAPABILITY): {}}})
        } else {
            json!({})
        };
        let (response, id) = connection
            .request_once(
                "initialize",
                json!({
                    "protocolVersion": STREAMABLE_HTTP_VERSION,
                    "capabilities": capabilities,
                    "clientInfo": {"name": "neoism-agent", "version": env!("CARGO_PKG_VERSION")}
                }),
            )
            .await?;
        let session_id = response.headers().get(SESSION_ID).cloned();
        connection.protocol_version = Some(if let Some(expected) = provider {
            let initialized: AdmissionInitialize = decode_json_result("initialize", id, response).await?;
            ensure!(
                session_id.is_some() && initialized.protocol_version == STREAMABLE_HTTP_VERSION
                    && initialized.capabilities.experimental.and_then(|ext| ext.admission).as_ref() == Some(expected),
                "detached MCP provider did not negotiate the reviewed identity and revision"
            );
            STREAMABLE_HTTP_VERSION
        } else {
            #[cfg(not(test))]
            anyhow::bail!("detached MCP requires reviewed provider negotiation");
            #[cfg(test)]
            {
                let initialized = decode_response("initialize", id, response).await?;
                match initialized["protocolVersion"].as_str() {
                    Some(STREAMABLE_HTTP_VERSION) => STREAMABLE_HTTP_VERSION,
                    Some("2025-03-26") => "2025-03-26",
                    Some(MCP_PROTOCOL_VERSION) => MCP_PROTOCOL_VERSION,
                    _ => anyhow::bail!("unsupported credential-free MCP protocol version"),
                }
            }
        });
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

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AdmissionInitialize {
    protocol_version: String,
    capabilities: AdmissionCapabilities,
}

#[derive(Deserialize)]
struct AdmissionCapabilities {
    experimental: Option<AdmissionExperimental>,
}

#[derive(Deserialize)]
struct AdmissionExperimental {
    #[serde(rename = "io.neoism.detached-admission.v2")]
    admission: Option<ProviderPin>,
}

async fn decode_json_result<T: serde::de::DeserializeOwned>(
    method: &str,
    id: u64,
    response: Response,
) -> Result<T> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Reply<T> {
        jsonrpc: String,
        id: u64,
        result: T,
    }
    ensure!(
        response.headers().get(CONTENT_TYPE).and_then(|head| head.to_str().ok())
            .is_some_and(|value| value.split(';').next().is_some_and(|mime| mime.trim().eq_ignore_ascii_case("application/json"))),
        "detached MCP {method} requires a JSON reply"
    );
    let reply: Reply<T> = serde_json::from_slice(&bounded_body(response).await?)
        .map_err(|_| anyhow::anyhow!("detached MCP {method} rejected or invalid reply"))?;
    ensure!(reply.id == id && reply.jsonrpc == "2.0", "mismatched detached MCP {method} reply");
    Ok(reply.result)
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

#[cfg(test)]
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

#[cfg(test)]
#[path = "credential_free_admission_tests.rs"]
mod admission_tests;
