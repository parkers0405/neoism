//! Client-only instruction projection. Never apply this to persistence or provider input.
use axum::body::{to_bytes, Body, HttpBody};
use axum::http::{header, Request, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use serde_json::{Map, Value};

/// Project a historical or live event immediately before client delivery.
/// Public so daemon websocket adapters can use the same boundary policy.
pub fn project_client_event(event: &mut neoism_agent_core::EventPayload) {
    project_event_data(&event.kind, &mut event.properties);
}

pub(crate) fn project_event_data(kind: &str, data: &mut Value) {
    if kind == neoism_agent_core::event_type::SESSION_CONTEXT_UPDATED {
        if let Some(epoch) = data.get_mut("epoch") {
            *epoch = public_epoch(epoch);
        }
    }
    project_client_json(data);
}

/// Retain only known, typed epoch metadata; new private fields fail closed.
fn public_epoch(epoch: &Value) -> Value {
    let mut result = Map::new();
    for key in ["generation", "baselineSeq", "updated"] {
        if let Some(value) = epoch.get(key).filter(|value| value.is_u64()) {
            result.insert(key.into(), value.clone());
        }
    }
    for key in ["sources", "changedSources", "instructionSources"] {
        if let Some(values) = epoch.get(key).and_then(Value::as_array) {
            result.insert(
                key.into(),
                Value::Array(values.iter().filter(|v| v.is_string()).cloned().collect()),
            );
        }
    }
    // Old journal/session rows contain snapshots rather than public source names.
    if !result.contains_key("sources") {
        if let Some(sources) = epoch.pointer("/snapshot/sources").and_then(Value::as_object) {
            result.insert(
                "sources".into(),
                Value::Array(
                    sources.keys()
                        .filter(|key| !matches!(key.as_str(), "instructionState" | "instructionUpdates"))
                        .cloned().map(Value::String).collect(),
                ),
            );
        }
    }
    if !result.contains_key("instructionSources") {
        if let Some(loaded) = epoch
            .pointer("/snapshot/sources/instructionState/loaded")
            .and_then(Value::as_array)
        {
            result.insert(
                "instructionSources".into(),
                Value::Array(loaded.iter()
                    .filter_map(|entry| entry.get("filepath").filter(|v| v.is_string()).cloned())
                    .collect()),
            );
        }
    }
    Value::Object(result)
}

fn public_instructions(value: &Value) -> Value {
    Value::Array(value.as_array().into_iter().flatten().filter_map(|entry| {
        let mut result = Map::new();
        for key in ["filepath", "path"] {
            if let Some(value) = entry.get(key).filter(|v| v.is_string()) {
                result.insert(key.into(), value.clone());
            }
        }
        if let Some(value) = entry.get("loaded").filter(|v| v.is_boolean()) {
            result.insert("loaded".into(), value.clone());
        }
        (!result.is_empty()).then_some(Value::Object(result))
    }).collect())
}

/// Sanitize reserved transport fields, not ordinary file/tool/user data.
/// Opaque data fields are deliberately not traversed: reading AGENTS.md is a
/// normal user-requested read and its output must remain intact.
pub fn project_client_json(value: &mut Value) {
    match value {
        Value::Array(values) => values.iter_mut().for_each(project_client_json),
        Value::Object(object) => {
            // Recognize both legacy payloads and v2 event envelopes.
            let kind = object.get("type")
                .or_else(|| object.get("kind"))
                .and_then(Value::as_str)
                .map(str::to_owned);
            if kind.as_deref() == Some(neoism_agent_core::event_type::SESSION_CONTEXT_UPDATED) {
                for key in ["properties", "data"] {
                    if let Some(epoch) = object.get_mut(key).and_then(|data| data.get_mut("epoch")) {
                        *epoch = public_epoch(epoch);
                    }
                }
            }
            for (key, value) in object.iter_mut() {
                match key.as_str() {
                    "contextEpoch" => *value = public_epoch(value),
                    "instructionContext" => *value = public_instructions(value),
                    "output" | "input" | "arguments" | "text" | "content" => {}
                    _ => project_client_json(value),
                }
            }
        }
        _ => {}
    }
}

/// Axum Json responses have an exact-sized body. Never collect SSE, websocket,
/// or unknown-length plugin streams; those project at their event serializer.
pub(crate) async fn project_json_response(request: Request<Body>, next: Next) -> Response {
    // Artifact downloads are ordinary file data, even when their MIME is JSON.
    let artifact_content = request.uri().path().starts_with("/v2/artifacts/")
        && request.uri().path().ends_with("/content");
    let response = next.run(request).await;
    let json = response.headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.split(';').next().is_some_and(|mime| mime.trim() == "application/json"));
    if artifact_content || !json || response.body().size_hint().exact().is_none() {
        return response;
    }
    let (mut parts, body) = response.into_parts();
    let bytes = match to_bytes(body, usize::MAX).await {
        Ok(bytes) => bytes,
        Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    };
    let Ok(mut value) = serde_json::from_slice::<Value>(&bytes) else {
        return Response::from_parts(parts, Body::from(bytes));
    };
    project_client_json(&mut value);
    let Ok(bytes) = serde_json::to_vec(&value) else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    // Any length/digest describing the original body is no longer valid.
    for key in [header::CONTENT_LENGTH, header::ETAG] {
        parts.headers.remove(key);
    }
    parts.headers.remove("content-md5");
    Response::from_parts(parts, Body::from(bytes))
}