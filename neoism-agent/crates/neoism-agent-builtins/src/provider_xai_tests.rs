use super::*;
use futures::StreamExt;
use neoism_agent_core::{ProviderMessage, ProviderRole, ToolListItem};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

async fn exchange(model: &str, oauth: bool, status: u16, reply: &'static str)
    -> (Value, Vec<anyhow::Result<ProviderStreamEvent>>)
{
    exchange_variant(model, oauth, status, reply, Some("xhigh")).await
}

async fn exchange_variant(model: &str, oauth: bool, status: u16, reply: &'static str, variant: Option<&str>)
    -> (Value, Vec<anyhow::Result<ProviderStreamEvent>>)
{
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/v1/", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        let mut socket = BufReader::new(listener.accept().await.unwrap().0);
        let mut headers = String::new();
        while !headers.ends_with("\r\n\r\n") {
            assert_ne!(socket.read_line(&mut headers).await.unwrap(), 0);
        }
        let headers = headers.to_ascii_lowercase();
        assert!(headers.contains("accept: text/event-stream\r"));
        assert!(headers.contains("content-type: application/json\r"));
        assert_eq!(headers.matches("authorization:").count(), 1);
        assert!(headers.starts_with(if oauth { "post /v1/responses http" } else { "post /v1/chat/completions http" }));
        assert!(headers.contains(if oauth { "authorization: bearer fixture-oauth\r" }
            else { "authorization: bearer fixture-api\r" }));
        let len = headers.lines().find_map(|s| s.strip_prefix("content-length: ")).unwrap();
        let mut bytes = vec![0; len.parse().unwrap()];
        socket.read_exact(&mut bytes).await.unwrap();
        let mime = if status == 200 { "text/event-stream" } else { "application/json" };
        socket.write_all(format!("HTTP/1.1 {status} fixture\r\nContent-Type: {mime}\r\nRetry-After: 2\r\nContent-Length: {}\r\n\r\n", reply.len()).as_bytes()).await.unwrap();
        for chunk in reply.as_bytes().chunks(13) {
            socket.write_all(chunk).await.unwrap();
        }
        serde_json::from_slice::<Value>(&bytes).unwrap()
    });
    let path = std::env::temp_dir().join(format!("neoism-xai-{}.json", rand::random::<u64>()));
    let store = AuthStore::new(path.clone());
    let auth = if oauth {
        AuthInfo::OAuth { access: "fixture-oauth".into(), refresh: String::new(), expires: u64::MAX,
            account_id: None, enterprise_url: None, client_id: None }
    } else {
        AuthInfo::Api { key: "fixture-api".into(), metadata: None }
    };
    store.set("xai", auth).await.unwrap();
    let registry = super::super::ProviderRegistry::from_env(store);
    let mut request: ProviderGenerationRequest = serde_json::from_value(json!({
        "providerId":"xai", "modelId":"local-alias", "variant":variant, "messages":[],
        "api":{"id":model,"url":url,"npm":"@ai-sdk/xai"},
        "headers":{"Authorization":"Bearer ignored-fixture"},
        "options":{"stop":["end"],"presence_penalty":1,"thinking":true}
    })).unwrap();
    request.messages.push(ProviderMessage::text(ProviderRole::User, "hello"));
    request.tools.push(ToolListItem { id:"lookup".into(), description:"test".into(),
        parameters:json!({"type":"object","properties":{"q":{"type":"string"}}}), output_schema:None });
    let stream = registry.stream(request).await.unwrap();
    let events = tokio::time::timeout(Duration::from_secs(4), stream.events.collect::<Vec<_>>()).await.unwrap();
    let _ = std::fs::remove_file(path);
    (tokio::time::timeout(Duration::from_secs(2), server).await.unwrap().unwrap(), events)
}

#[tokio::test]
async fn xai_198_final_assistant_output_is_visible_exactly_once() {
    use ProviderStreamEvent::*;
    for reply in [
        concat!(r#"data: {"type":"response.output_text.done","text":"Hello!"}"#, "\n\n",
            r#"data: {"type":"response.completed","response":{"status":"completed","output":[]}}"#),
        r#"data: {"type":"response.completed","response":{"status":"completed","output":[{"type":"reasoning","content":[{"type":"output_text","text":"hidden"}]},{"type":"message","role":"assistant","content":[{"type":"output_text","text":"Hello!"}]}]}}"#,
        concat!(r#"data: {"type":"response.output_text.delta","delta":"Hello!"}"#, "\r\n\r\n",
            r#"data: {"type":"response.completed","response":{"status":"completed","output":[{"type":"message","role":"assistant","content":[{"type":"output_text","text":"Hello!"}]}]}}"#),
    ] {
        let (_, events) = exchange_variant("grok-4.7", true, 200, reply, None).await;
        let events = events.into_iter().collect::<anyhow::Result<Vec<_>>>().unwrap();
        let text: String = events.iter().filter_map(|e| match e { TextDelta {delta,..} => Some(delta.as_str()), _ => None }).collect();
        assert_eq!(text, "Hello!");
        assert!(!format!("{events:?}").contains("hidden"));
        assert!(matches!(events.last(), Some(Finish{..})));
    }
}

#[tokio::test]
async fn xai_198_whitespace_is_not_a_successful_turn() {
    let (_, events) = exchange_variant("grok-4.7", true, 200, concat!(
        r#"data: {"type":"response.output_text.delta","delta":"  \n"}"#, "\n\n",
        r#"data: {"type":"response.completed","response":{"status":"completed","output":[]}}"#
    ), None).await;
    assert!(events.last().unwrap().is_err());
}

#[tokio::test]
async fn xai_198_failed_status_and_untyped_errors_are_terminal() {
    for reply in [
        r#"data: {"error":"private-value","code":"permission_denied"}"#,
        concat!(r#"data: {"type":"response.output_text.delta","delta":"partial"}"#, "\n\n",
            r#"data: {"type":"response.completed","response":{"status":"failed","error":{"message":"private-value"}}}"#),
    ] {
        let (_, events) = exchange_variant("grok-4.7", true, 200, reply, None).await;
        let err = events.last().unwrap().as_ref().unwrap_err().to_string();
        assert!(err.contains("xAI reported"), "{err}");
        assert!(!err.contains("private-value"));
    }
}

#[tokio::test]
async fn xai_oauth_default_and_explicit_off_are_distinct() {
    use ProviderStreamEvent::*;
    const DELTA: &str = r#"data: {"type":"response.output_text.delta","delta":"ok"}"#;
    // The original Chat Completions decoder needs `choices` and cannot
    // consume even the first visible Responses delta.
    assert!(parse_stream_line(DELTA.as_bytes()).is_err());
    for effort in [None, Some("none")] {
        let (body, events) = exchange_variant("grok-4.3", true, 200, concat!(
            r#"data: {"type":"response.output_text.delta","delta":"ok"}"#, "\n\n",
            r#"data: {"type":"response.completed","response":{"status":"completed","output":[]}}"#, "\n\n"
        ), effort).await;
        assert_eq!(body.get("reasoning").cloned(), effort.map(|level| json!({"effort":level})));
        let events = events.into_iter().collect::<anyhow::Result<Vec<_>>>().unwrap();
        assert_eq!(events.iter().any(|e| matches!(e, ReasoningStart {..})), effort.is_none());
        assert!(matches!(events.last(), Some(Finish {..})));
    }
}

#[tokio::test]
async fn xai_registry_chat_stream_tracks_private_thinking_and_usage() {
    use ProviderStreamEvent::*;
    let (body, events) = exchange("grok-4.7", false, 200, concat!(
        "data: {\"choices\":[{\"delta\":{\"role\":\"assistant\",\"tool_calls\":null,\"reasoning_content\":\"private-trace\"}}]}\r\n\r\n",
        "data: {\"choices\":[{\"delta\":{\"content\":\"hello\"},\"finish_reason\":\"stop\"}]}\n\n",
        "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":10,\"completion_tokens\":2,\"total_tokens\":19,\"completion_tokens_details\":{\"reasoning_tokens\":7},\"prompt_tokens_details\":{\"cached_tokens\":3}}}\n\n",
        "data: [DONE]"
    )).await;
    assert_eq!(body["model"], "grok-4.7");
    assert_eq!(body["reasoning_effort"], "xhigh");
    assert_eq!(body["stream_options"]["include_usage"], true);
    for key in ["reasoning", "stop", "presence_penalty", "thinking"] { assert!(body.get(key).is_none()); }
    let events = events.into_iter().collect::<anyhow::Result<Vec<_>>>().unwrap();
    assert!(!format!("{events:?}").contains("private-trace"));
    assert!(matches!(events.as_slice(), [Start, StartStep, ReasoningStart{..}, ReasoningEnd{..},
        TextStart{..}, TextDelta{delta,..}, TextEnd{..}, FinishStep{..},
        Finish{output_tokens:9,reasoning_tokens:7,cache_read_tokens:3,total_tokens:Some(19),..}] if delta == "hello"));
}

#[tokio::test]
async fn xai_non_reasoning_chat_tool_fragments() {
    let (body, events) = exchange("grok-4-fast-non-reasoning", false, 200, concat!(
        r#"data: {"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call1","function":{"name":"lookup","arguments":"{\"q\":"}}]}}]}"#, "\n\n",
        r#"data: {"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"\"test\"}"}}]},"finish_reason":"tool_calls"}]}"#, "\n\ndata: [DONE]\n"
    )).await;
    assert!(body.get("reasoning_effort").is_none());
    assert_eq!(body["tools"][0]["function"]["name"], "lookup");
    let events = events.into_iter().collect::<anyhow::Result<Vec<_>>>().unwrap();
    assert!(!events.iter().any(|e| matches!(e, ProviderStreamEvent::ReasoningStart{..})));
    assert!(events.iter().any(|e| matches!(e, ProviderStreamEvent::ToolCall{id,name,input}
        if id == "call1" && name == "lookup" && input["q"] == "test")));
}

#[tokio::test]
async fn xai_oauth_responses_stream_with_and_without_thinking() {
    use ProviderStreamEvent::*;
    for (model, level) in [("grok-4.7", Some("xhigh")), ("grok-build-latest", Some("high")), ("grok-4-fast-non-reasoning", None)] {
        let (body, results) = exchange(model, true, 200, concat!(
            "event: response.created\r\ndata: {\"type\":\"response.created\"}\r\n\r\n",
            "data: {\"type\":\"response.output_text.delta\",\"delta\":\"hello\"}\n\n",
            r#"data: {"type":"response.completed","response":{"status":"completed","output":[{"type":"message","content":[{"type":"output_text","text":"hello"}]}],"usage":{"input_tokens":7,"output_tokens":1,"total_tokens":8}}}"#
        )).await;
        assert_eq!(body["model"], model);
        assert_eq!(body["store"], false);
        assert_eq!(body["input"][0]["role"], "user");
        assert_eq!(body["tools"][0]["name"], "lookup");
        assert_eq!(body["reasoning"]["effort"].as_str(), level);
        for field in ["messages", "reasoning_effort", "include", "stream_options", "thinking", "stop"] {
            assert!(body.get(field).is_none());
        }
        let events = results.into_iter().collect::<anyhow::Result<Vec<_>>>().unwrap();
        assert_eq!(events.iter().any(|e| matches!(e, ReasoningStart{..})), level.is_some());
        assert!(events.iter().any(|e| matches!(e, TextDelta{delta,..} if delta == "hello")));
        assert!(matches!(events.last(), Some(Finish {total_tokens:Some(8),..})));
    }
}

#[tokio::test]
async fn xai_oauth_responses_tool_stream_filters_hidden_items() {
    use ProviderStreamEvent::*;
    let (_, results) = exchange("grok-4.7", true, 200, concat!(
        r#"data: {"type":"response.reasoning_text.delta","delta":"private-trace"}"#, "\n\n",
        r#"data: {"type":"response.output_item.added","output_index":1,"item":{"type":"function_call","id":"fc1","call_id":"call1","name":"lookup","arguments":""}}"#, "\n\n",
        r#"data: {"type":"response.function_call_arguments.delta","item_id":"fc1","output_index":1,"delta":"{\"q\":"}"#, "\n\n",
        r#"data: {"type":"response.function_call_arguments.delta","item_id":"fc1","output_index":1,"delta":"\"test\"}"}"#, "\n\n",
        r#"data: {"type":"response.completed","response":{"output":[{"type":"reasoning","encrypted_content":"private-trace"},{"type":"function_call","id":"fc1","call_id":"call1","name":"lookup","arguments":"{\"q\":\"test\"}"}],"usage":{"input_tokens":8,"output_tokens":6,"output_tokens_details":{"reasoning_tokens":4},"total_tokens":14}}}"#, "\n\n"
    )).await;
    let events = results.into_iter().collect::<anyhow::Result<Vec<_>>>().unwrap();
    assert!(!format!("{events:?}").contains("private-trace"));
    assert_eq!(events.iter().filter(|e| matches!(e, ToolCall{id, input, ..} if id == "call1" && input["q"] == "test")).count(), 1);
    assert!(matches!(events.last(), Some(Finish{output_tokens:6,reasoning_tokens:4,..})));
}

#[test]
fn xai_responses_keeps_tool_unions_below_the_object_root() {
    let mut request: ProviderGenerationRequest = serde_json::from_value(json!({
        "providerId":"xai", "modelId":"grok-4.7", "messages":[]
    })).unwrap();
    for (name, key) in [("compose", "oneOf"), ("neo_task", "anyOf")] {
        let parameters = json!({
            "type":"object", "properties":{"a":{"oneOf":[{"type":"string"},{"type":"number"}]},"b":{"type":"string"}},
            "allOf":[{"minProperties":1}], (key):[{"required":["a"]},{"required":["b"]}]
        });
        request.tools = vec![ToolListItem {
            id: name.into(), description: name.into(), parameters: parameters.clone(), output_schema: None,
        }];
        let (body, _) = xai_responses_body(&request, "grok-4.7");
        let wire = &body["tools"][0]["parameters"];
        assert!(wire.get(key).is_none());
        assert_eq!(wire["allOf"][0], parameters["allOf"][0]);
        assert_eq!(wire["allOf"][1][key], parameters[key]);
        assert_eq!(wire["properties"], parameters["properties"]);
        assert_eq!(request.tools[0].parameters, parameters);
    }
}

#[test]
fn xai_responses_normalizes_both_chat_token_limits() {
    let mut request: ProviderGenerationRequest = serde_json::from_value(json!({
        "providerId":"xai", "modelId":"grok-4.7", "messages":[],
        "options":{"max_tokens":100,"max_completion_tokens":200}
    })).unwrap();
    for expected in [200, 300] {
        let (body, _) = xai_responses_body(&request, "grok-4.7");
        assert_eq!(body["max_output_tokens"], expected);
        assert!(body.get("max_tokens").is_none());
        assert!(body.get("max_completion_tokens").is_none());
        request.options.insert("max_output_tokens".into(), json!(300));
    }
}

#[tokio::test]
async fn xai_rejections_identify_fields_without_echoing_values() {
    for (status, reply, hint) in [
        (400, r#"{"error":"private-value tool root must be object; root schema is anyOf/oneOf"}"#, "object root"),
        (400, r#"{"error":{"param":"tools[0].parameters.properties.private-value","message":"private-value"}}"#, "parameter schemas"),
        (422, r#"{"error":"reasoning.effort: private-value"}"#, "effort levels"),
        (400, r#"{"param":"private-value","code":"private-value"}"#, "check model, tools and parameters"),
    ] {
        let (_, events) = exchange_variant("grok-4.7", true, status, reply, None).await;
        let error = events.last().unwrap().as_ref().unwrap_err().downcast_ref::<ProviderError>().unwrap();
        assert!(error.message.contains(hint));
        assert!(error.body.is_none());
        assert!(!format!("{error:?}").contains("private-value"));
    }
}

#[tokio::test]
async fn xai_errors_and_truncation_are_not_success_or_raw_payloads() {
    for (status, reply) in [
        (400, r#"{"error":"private-value","code":"invalid_argument"}"#),
        (403, r#"{"error":"private-value","code":"permission_denied"}"#),
        (429, r#"{"code":"rate_limit","error":"private-value"}"#),
        (401, r#"{"error":{"message":"private-value"}}"#),
        (200, "data: {\"error\":\"private-value\"}\n"),
        (200, "data: {\"type\":\"response.failed\",\"response\":{\"error\":{\"message\":\"private-value\"}}}\n"),
        (200, "data: {\"type\":\"response.output_text.delta\",\"delta\":\"partial\"}\n"),
        (200, "data: {bad-json}\n"),
        (200, "data: {\"choices\":[{\"delta\":{\"content\":\"partial\"}}]}\n"),
        (200, "data: [DONE]\n"),
    ] {
        let (_, events) = exchange("grok-4.3", true, status, reply).await;
        let error = events.last().unwrap().as_ref().unwrap_err();
        assert!(!format!("{error:?}").contains("private-value"));
        if status != 200 {
            let error = error.downcast_ref::<ProviderError>().unwrap();
            assert_eq!(error.status, Some(status));
            assert!(error.to_string().contains(&status.to_string()));
            assert!(error.body.is_none());
            assert_eq!(error.retryable, status == 429);
            assert_eq!(error.retry_after_ms, Some(2000));
        }
    }
}