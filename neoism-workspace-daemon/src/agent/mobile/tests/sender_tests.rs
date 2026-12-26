use super::*;
use crate::agent::{dispatcher, reply_queue};
use std::{fs, path::PathBuf};

fn fixture_dir() -> Option<PathBuf> {
    std::env::var_os("NEOISM_SENDER_FIXTURE").map(PathBuf::from)
}

fn profile(name: &str) -> Value {
    json!({"v":1,"name":name,"seed":"0123456789abcdef0123456789abcdef","gold":true})
}

#[tokio::test]
async fn sender_prompt_transport() {
    let dir = fixture_dir();
    let (tx, mut recorded) = mpsc::unbounded_channel();
    let reliable = tx.clone();
    let app = Router::new()
        .route("/v2/health", get(|| async { Json(json!({"healthy":true,"version":"test","providerCredentialStore":"test"})) }))
        .route("/v2/providers/configured", get(|| async { Json(json!({"providers":[{"id":"mock","models":{"model":{}}}]})) }))
        .route("/v2/sessions/test-session/prompt", post(move |Json(body): Json<Value>| async move {
            tx.send(body).unwrap();
            Json(json!({}))
        }))
        .route("/v2/sessions/test-session/mobile-prompt", post(move |Json(body): Json<Value>| async move {
            let ack = json!({"acceptedMessageId":body["messageId"]});
            reliable.send(body).unwrap();
            Json(ack)
        }));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap(); });
    for device in ["phone", "mac", "desktop"] {
        let wire: Value = match &dir {
            Some(dir) => serde_json::from_slice(&fs::read(dir.join(format!("prompt-{device}.json"))).unwrap()).unwrap(),
            None => json!({"SubmitPrompt":{
                "session_id":"test-session","message_id":"msg_rune_0123456789abcdef0123456789abcdef",
                "text":"Hello","author":"client","delivery":"queue","sender":profile(device)
            }}),
        };
        let prompt = &wire["SubmitPrompt"];
        assert_eq!(prompt["session_id"], "test-session");
        let request: Request = serde_json::from_value(wire.clone()).unwrap();
        let (tx, _rx) = reply_queue::channel();
        let label = format!("My {device}");
        let mut agent = MobileAgent::new(endpoint.clone(), label.clone(), tx);
        match device {
            "phone" => {
                assert!(agent.mobile_prompt(42, request).is_none());
                let receipt = timeout(Duration::from_secs(5), agent.reap()).await.unwrap().unwrap();
                assert!(matches!(&receipt, (42, Reply::MobilePromptReceipt { accepted:true, message_id, .. })
                    if prompt["message_id"] == *message_id), "{receipt:?}");
            }
            "mac" => agent.admit(request).unwrap(),
            _ => dispatcher::dispatch(&agent.agent, request),
        }
        let body = timeout(Duration::from_secs(5), recorded.recv()).await.unwrap().unwrap();
        assert_eq!(body["messageId"], prompt["message_id"]);
        assert_eq!(body["parts"][0]["text"], prompt["text"]);
        assert_eq!(body["sender"], prompt["sender"]);
        assert_eq!(body["author"], if device == "desktop" { prompt["author"].clone() } else { json!(label) });
        if let Some(dir) = &dir {
            fs::write(dir.join(format!("body-{device}.json")), serde_json::to_vec(&body).unwrap()).unwrap();
        }
    }
    server.abort();
}

#[test]
fn sender_history_transport() {
    let dir = fixture_dir();
    for device in ["phone", "mac", "desktop"] {
        let items: Vec<Value> = match &dir {
            Some(dir) => serde_json::from_slice(&fs::read(dir.join(format!("history-{device}.json"))).unwrap()).unwrap(),
            None => vec![json!({
                "info":{"role":"user","id":"msg_test","sessionId":"test-session","time":{"created":1},
                    "agent":"build","model":{"providerId":"openai","modelId":"test"},"author":"legacy","sender":profile(device)},
                "parts":[{"type":"text","id":"prt_test","text":"Hello"}]
            })],
        };
        let rows = history_messages_from_response(&items);
        let info = &items.iter().find(|item| item["info"]["role"] == "user").unwrap()["info"];
        let row = rows.iter().find(|row| info["id"] == row.id).unwrap();
        assert_eq!(serde_json::to_value(&row.sender).unwrap(), info["sender"]);
        assert_eq!(row.author.as_deref(), info["author"].as_str());
        if let Some(dir) = &dir {
            let part = serde_json::from_slice(&fs::read(dir.join(format!("part-{device}.json"))).unwrap()).unwrap();
            let live = events::history_from_part(&part).unwrap();
            assert_eq!(live.id, row.id);
            assert_eq!(live.sender, row.sender);
            assert_eq!(live.text, row.text);
            fs::write(dir.join(format!("live-{device}.json")), serde_json::to_vec(&live).unwrap()).unwrap();
            fs::write(dir.join(format!("rows-{device}.json")), serde_json::to_vec(&rows).unwrap()).unwrap();
        }
    }
}

#[test]
fn sender_live_and_invalid() {
    for sender in [profile("Display"), profile(""), Value::Null] {
        let live = events::history_from_part(&json!({"id":"prt_test","messageID":"msg_test",
            "role":"user","type":"text","text":"Hello","author":"legacy","sender":sender})).unwrap();
        assert_eq!(live.author.as_deref(), Some("legacy"));
        let saved = history_messages_from_response(&[json!({
            "info":{"role":"user","id":"msg_test","sessionId":"test-session","time":{"created":1},
                "agent":"build","model":{"providerId":"mock","modelId":"model"},"author":"legacy","sender":sender},
            "parts":[{"type":"text","id":"prt_test","text":"Hello"}]
        })]);
        assert_eq!(saved[0].author, live.author);
        assert_eq!(saved[0].sender, live.sender);
        let body = prompt_body("msg_test", "Hello".into(), Some("legacy".into()),
            serde_json::from_value(sender.clone()).unwrap(), vec![], None, None, None, None,
            neoism_protocol::agent::PromptDelivery::Queue);
        assert_eq!(body["author"], "legacy");
        if sender == profile("Display") {
            assert_eq!(serde_json::to_value(live.sender).unwrap(), sender);
            assert_eq!(body["sender"], sender);
        } else {
            assert!(live.sender.is_none() && body.get("sender").is_none());
        }
    }
}