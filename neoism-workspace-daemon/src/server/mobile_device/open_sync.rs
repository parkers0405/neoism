use super::*;
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

// Set RUNE_TEST_BIN to the absolute executable printed by `cargo test --no-run`
// in rune/app. Only the agent HTTP backend and network delay are simulated.
#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
#[ignore = "requires the Rune test executable"]
async fn mobile_open_sync() {
    let bin = std::env::var("RUNE_TEST_BIN").unwrap();
    let dir = tempfile::tempdir().unwrap();
    let mut state = tests::state();
    state.avatar_path = dir.path().join("avatar");
    state.workspace_root = dir.path().into();
    let now = Instant::now();
    let code = state.credentials.lock().mint("test", now, None).unwrap();
    let token = state.credentials.lock().claim(&code, "fixture".into(), "test", now).unwrap();
    let history = (0..80).map(|i| json!({
        "info":{"id":format!("msg_{i}"),"role":"user","time":{"created":1000+i}},
        "parts":[{"id":format!("part_{i}"),"type":"text","text":"a".repeat(32 << 10)}]
    })).collect::<Vec<_>>();
    let baseline = (0..512).flat_map(|i| [
        json!({"type":"session.catalog.family","data":{"sessionID":format!("root_{i}"),"snapshot":{"directory":"/fixture","branches":[],"familyRevision":1}}}),
        json!({"type":"session.catalog.activity","data":{"sessionID":format!("root_{i}"),"activity":"idle"}}),
    ]).map(|event| format!("data: {event}\n\n")).collect::<String>();
    let backend = Router::new()
        .route("/v2/health", get(|| async { Json(json!({"healthy":true,"version":"test","providerCredentialStore":"test"})) }))
        .route("/v2/session-catalog/events", get(move || async move {
            let stream = futures::stream::once(async move {
                tokio::time::sleep(Duration::from_millis(250)).await;
                Ok::<_, io::Error>(baseline)
            });
            use futures::StreamExt;
            ([(header::CONTENT_TYPE, "text/event-stream")], axum::body::Body::from_stream(stream.chain(futures::stream::pending())))
        }))
        .route("/v2/events", get(|| async {
            axum::body::Body::from_stream(futures::stream::pending::<Result<String, io::Error>>())
        }))
        .route("/v2/sessions/test/messages", get(move || async move { Json(history) }))
        .route("/v2/session-projects", get(|| async { Json(json!({"items":[]})) }))
        .fallback(get(|| async { Json(json!({})) }));
    let (addr, _backend) = tests::serve(backend).await;
    state.agent_endpoint = format!("http://{addr}");
    let cert = rcgen::generate_simple_self_signed(vec!["127.0.0.1".into()]).unwrap();
    let pin = URL_SAFE_NO_PAD.encode(cert.cert.der());
    let crt = dir.path().join("cert");
    let key = dir.path().join("key");
    fs::write(&crt, cert.cert.pem()).unwrap();
    fs::write(&key, cert.signing_key.serialize_pem()).unwrap();
    let acceptor = tls_acceptor(&crt, &key).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("wss://{}/mobile-device/session#{pin}", proxy.local_addr().unwrap());
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let (mut phone, _) = proxy.accept().await.unwrap();
        let mut host = tokio::net::TcpStream::connect(addr).await.unwrap();
        let (mut up, mut down) = phone.split();
        let (mut rx, mut tx) = host.split();
        let delay = async {
            let mut buf = [0; 32 << 10];
            while let Ok(n @ 1..) = rx.read(&mut buf).await {
                tokio::time::sleep(Duration::from_millis(35)).await;
                if down.write_all(&buf[..n]).await.is_err() { break; }
            }
        };
        tokio::select! { _ = delay => {}, _ = tokio::io::copy(&mut up, &mut tx) => {} }
    });
    let child = tokio::task::spawn_blocking(move || {
        std::process::Command::new(bin).args(["paired_open_sync_client", "--ignored", "--nocapture"])
            .env("HOME", dir.path()).env("NEOISM_PAIR_TRACE", "1")
            .env("OPEN_FIXTURE_URL", url).env("OPEN_FIXTURE_TOKEN", token).status().unwrap()
    });
    let (stream, peer) = timeout(Duration::from_secs(8), listener.accept()).await.unwrap().unwrap();
    // As in the listener, keep the credential watch senders alive past HTTP upgrade.
    serve_phone(stream, peer, acceptor, phone_router(state.clone())).await;
    assert!(child.await.unwrap().success());
}