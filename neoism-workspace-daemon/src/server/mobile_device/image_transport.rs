use super::{
    tests::{serve, state},
    *,
};
use base64::engine::general_purpose::STANDARD;
use futures::{SinkExt, StreamExt};
use image_rs::ImageEncoder;
use serde_json::{json, Value};
use tokio_tungstenite::{
    connect_async,
    tungstenite::{client::IntoClientRequest, Error, Message as Frame},
};

const KEY: &str = "synthetic-image-transport-test-signing-key";

#[test]
fn paired_images_stay_on_authenticated_host() {
    // The daemon prefers the runtime token file over environment keys. Isolate
    // both without changing process-global state for concurrent tests.
    if std::env::var_os("IMAGE_TRANSPORT_CHILD").is_none() {
        let root = tempfile::tempdir().unwrap();
        let result = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", std::thread::current().name().unwrap()])
            .env_clear()
            // Winsock needs SystemRoot, not the parent's credentials.
            .envs(std::env::var_os("SystemRoot").filter(|_| cfg!(windows)).map(|root| ("SystemRoot", root)))
            .current_dir(root.path())
            .env("IMAGE_TRANSPORT_CHILD", "1")
            .env("NEOISM_AGENT_SIGNING_KEY", KEY)
            .env("NEOISM_HOST_ID", "synthetic")
            .env("HOME", root.path())
            .env("XDG_RUNTIME_DIR", root.path())
            .env("TMPDIR", root.path())
            .env("TEMP", root.path())
            .env("TMP", root.path())
            .output()
            .unwrap();
        assert!(
            result.status.success() && String::from_utf8_lossy(&result.stdout).contains("1 passed"),
            "{result:?}"
        );
        return;
    }
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            timeout(Duration::from_secs(10), check_hosts()).await.unwrap();
        });
}

async fn check_hosts() {
    let (tx, mut posted) = tokio::sync::mpsc::unbounded_channel();
    let mut hosts = Vec::new();
    for label in ["Paired Mac", "Paired phone"] {
        let tx = tx.clone();
        let agent = Router::new()
            .route(
                "/v2/health",
                get(|| async {
                    Json(json!({"healthy":true,"version":"test","providerCredentialStore":"test"}))
                }),
            )
            .route(
                "/v2/sessions/shared/mobile-prompt",
                post(move |headers: HeaderMap, Json(body): Json<Value>| async move {
                    let bearer = headers["authorization"]
                        .to_str()
                        .unwrap()
                        .strip_prefix("Bearer ")
                        .unwrap();
                    neoism_agent_service_api::daemon_credential::verify(
                        bearer,
                        KEY.as_bytes(),
                        time::OffsetDateTime::now_utc().unix_timestamp(),
                    )
                    .unwrap();
                    let id = body["messageId"].clone();
                    tx.send((label, body)).unwrap();
                    Json(json!({"acceptedMessageId":id}))
                }),
            );
        let (agent, agent_task) = serve(agent).await;
        let mut desktop = state();
        desktop.agent_endpoint = format!("http://{agent}");
        let now = Instant::now();
        let code = desktop.credentials.lock().mint("test phrase", now, None).unwrap();
        let token = desktop
            .credentials
            .lock()
            .claim(&code, label.into(), "test phrase", now)
            .unwrap();
        let (addr, task) = serve(phone_router(desktop)).await;
        hosts.push((addr, token, label, task, agent_task));
    }

    // Identical session and message IDs must not select a different desktop.
    for (i, (addr, token, label, ..)) in hosts.iter().enumerate() {
        let request = |token: &str| {
            let mut req = format!("ws://{addr}/mobile-device/session")
                .into_client_request()
                .unwrap();
            req.headers_mut()
                .insert("Authorization", format!("Bearer {token}").parse().unwrap());
            req
        };
        assert!(matches!(connect_async(request(&hosts[1-i].1)).await,
            Err(Error::Http(response)) if response.status().as_u16() == 401));
        let (mut socket, _) = connect_async(request(token)).await.unwrap();
        let frame = |value: Value| Frame::Text(value.to_string().into());
        socket
            .send(frame(
                json!({"Workspace":{"request_id":1,"message":{"Hello":{"mobile_prompt":true}}}}),
            ))
            .await
            .unwrap();
        let parse = |frame: Frame| serde_json::from_str::<Value>(frame.to_text().unwrap()).unwrap();
        assert_eq!(
            parse(socket.next().await.unwrap().unwrap())["WorkspaceReply"]["message"]["HelloAck"]["accepted"],
            true
        );
        assert_eq!(
            parse(socket.next().await.unwrap().unwrap())["AgentReply"]["message"],
            "MobilePromptReady"
        );
        assert!(parse(socket.next().await.unwrap().unwrap())["FilesReply"].is_object());

        let mut png = Vec::new();
        image_rs::codecs::png::PngEncoder::new(&mut png)
            .write_image(
                &[i as u8, 128, 255, 255],
                1,
                1,
                image_rs::ExtendedColorType::Rgba8,
            )
            .unwrap();
        socket.send(frame(json!({"MobilePrompt":{"request_id":2,"message":{"SubmitPrompt":{
            "session_id":"shared","message_id":"same-id","author":"spoof","text":"","delivery":"queue",
            "attachments":[{"kind":"image/png","path":"sample.png","bytes":png}]
        }}}}))).await.unwrap();
        let reply = parse(socket.next().await.unwrap().unwrap());
        assert_eq!(reply["AgentReply"]["request_id"], 2);
        let receipt = &reply["AgentReply"]["message"]["MobilePromptReceipt"];
        assert_eq!(receipt["accepted"], true, "{reply}");
        assert_eq!(receipt["message_id"], "same-id");
        let (destination, body) = posted.recv().await.unwrap();
        assert_eq!(destination, *label);
        assert_eq!(body["author"], *label);
        assert_eq!(body["messageId"], "same-id");
        let parts = body["parts"].as_array().unwrap();
        assert_eq!(parts.len(), 2);
        assert_eq!(parts[0], json!({"type":"text","text":""}));
        assert_eq!(parts[1]["type"], "file");
        assert_eq!(parts[1]["filename"], "sample.png");
        assert_eq!(parts[1]["mime"], "image/png");
        let payload = parts[1]["url"]
            .as_str()
            .unwrap()
            .strip_prefix("data:image/png;base64,")
            .unwrap();
        assert_eq!(STANDARD.decode(payload).unwrap(), png);
        assert!(posted.try_recv().is_err());
    }
    for (_, _, _, task, agent_task) in hosts {
        task.abort();
        agent_task.abort();
    }
}
