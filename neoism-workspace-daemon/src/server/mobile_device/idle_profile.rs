use super::{tests::{serve, state}, *};
use futures::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio_tungstenite::{connect_async, tungstenite::{client::IntoClientRequest, Message}};

#[test]
fn profile_refresh_cannot_block_idle_heartbeat() {
    tokio::runtime::Builder::new_current_thread().enable_all().max_blocking_threads(1)
        .build().unwrap().block_on(async {
            let dir = tempfile::tempdir().unwrap();
            let mut state = state();
            state.workspace_root = dir.path().to_owned();
            state.avatar_path = dir.path().join("profile.json");
            let now = Instant::now();
            let code = state.credentials.lock().mint("test", now, None).unwrap();
            let token = state.credentials.lock().claim(&code, "fixture".into(), "test", now).unwrap();
            let (addr, task) = serve(phone_router(state)).await;
            let mut request = format!("ws://{addr}/mobile-device/session").into_client_request().unwrap();
            request.headers_mut().insert("Authorization", format!("Bearer {token}").parse().unwrap());
            let (mut socket, _) = connect_async(request).await.unwrap();
            let workspace = |message: Value| Message::Text(json!({"Workspace":{"request_id":0,"message":message}}).to_string());
            socket.send(workspace(json!({"Hello":{"client_name":"neoism-rune","neo_profile":true}}))).await.unwrap();
            timeout(Duration::from_secs(3), async {
                while !socket.next().await.unwrap().unwrap().to_text().unwrap().contains("NeoProfile") {}
            }).await.unwrap();

            // Hold the sole file worker across the next two-second refresh.
            let (release, held) = std::sync::mpsc::channel::<()>();
            let blocker = tokio::task::spawn_blocking(move || held.recv());
            tokio::time::sleep(Duration::from_millis(2200)).await;
            socket.send(workspace(json!({"Ping":{"nonce":"rune-1"}}))).await.unwrap();
            let frame = timeout(Duration::from_secs(1), socket.next()).await
                .expect("heartbeat blocked behind periodic profile read").unwrap().unwrap();
            let reply: Value = serde_json::from_str(frame.to_text().unwrap()).unwrap();
            assert_eq!(reply["WorkspaceReply"]["message"]["Pong"]["nonce"], "rune-1");
            release.send(()).unwrap();
            blocker.await.unwrap().unwrap();
            task.abort();
        });
}