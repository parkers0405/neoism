use neoism_protocol::agent::{AgentClientMessage, AgentServerMessage};
use std::time::Duration;
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::TcpListener,
    sync::mpsc,
    time::timeout,
};

#[tokio::test]
async fn only_contacts_supplied_endpoint_with_explicit_credentials() {
    let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/", server.local_addr().unwrap());
    let (tx, requests) = mpsc::unbounded_channel();
    let (reply, mut replies) = mpsc::unbounded_channel();
    let bridge = tokio::spawn(neoism_agent_bridge::run(
        base,
        "explicit".into(),
        "/remote project".into(),
        requests,
        move |msg| reply.send(msg).unwrap(),
    ));
    timeout(Duration::from_secs(5), async {
        tx.send(AgentClientMessage::GetConfigDefaults { directory: None }).unwrap();
        let (socket, _) = server.accept().await.unwrap();
        let mut reader = BufReader::new(socket);
        let mut headers = String::new();
        while !headers.ends_with("\r\n\r\n") {
            assert_ne!(reader.read_line(&mut headers).await.unwrap(), 0);
        }
        assert!(headers.starts_with("GET /v2/config/defaults?directory=%2Fremote%20project HTTP/1.1"));
        assert!(headers.to_lowercase().contains("\r\nauthorization: bearer explicit\r\n"));
        reader.get_mut().write_all(b"HTTP/1.1 302 Found\r\nLocation: /unexpected\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await.unwrap();
        drop(reader);
        assert!(matches!(replies.recv().await, Some(AgentServerMessage::ConfigDefaultsFailed { error }) if error.contains("302")));
        drop(tx);
        bridge.await.unwrap();
    }).await.unwrap();
}