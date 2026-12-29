use super::*;

pub(crate) async fn wait_for_local_agent_server(
    inner: &AgentInner,
) -> Result<(), String> {
    wait_for_configured_local_agent(&inner.agent_http, &inner.agent_server).await
}

pub(crate) async fn wait_for_configured_local_agent(
    client: &reqwest::Client,
    server: &str,
) -> Result<(), String> {
    if local_bind_target(server).is_none() {
        return Ok(());
    }
    let health_url = format!("{server}{AGENT_SERVER_HEALTH_PATH}");
    wait_for_agent_health(client, &health_url, AGENT_SERVER_READY_TIMEOUT).await
}

async fn wait_for_agent_health(
    client: &reqwest::Client,
    health_url: &str,
    budget: Duration,
) -> Result<(), String> {
    // The outer deadline includes headers and the complete health body. An
    // accepting-but-silent socket must not bypass the startup budget.
    tokio::time::timeout(budget, async {
        loop {
            if agent_health_ready(client, health_url).await {
                return;
            }
            tokio::time::sleep(AGENT_SERVER_READY_POLL).await;
        }
    })
    .await
    .map_err(|_| {
        "Agent is still starting or recovering; the service will keep retrying".to_owned()
    })
}

#[cfg(test)]
mod readiness_wait_tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[tokio::test]
    async fn silent_listener_cannot_outlive_readiness_budget() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/v2/health", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let (_stream, _) = listener.accept().await.unwrap();
            std::future::pending::<()>().await;
        });
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let started = tokio::time::Instant::now();
        assert!(
            wait_for_agent_health(&client, &url, Duration::from_millis(100))
                .await
                .is_err()
        );
        assert!(started.elapsed() < Duration::from_secs(1));
        server.abort();
    }

    #[tokio::test]
    async fn safe_reads_retry_unavailability_but_mutations_are_not_replayed() {
        for get in [true, false] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            // A proxy path intentionally avoids the separate owned-local health gate.
            let base = format!("http://{}/agent", listener.local_addr().unwrap());
            let (tx, _rx) = reply_queue::channel();
            let mut session = AgentSession::spawn(Some("test".into()), String::new(), tx);
            let inner = Arc::get_mut(&mut session.inner).unwrap();
            inner.agent_server = base;
            let server = tokio::spawn(async move {
                let statuses: &[&str] = if get {
                    &["503 Unavailable", "200 OK"]
                } else {
                    &["503 Unavailable"]
                };
                for status in statuses {
                    let (mut stream, _) = listener.accept().await.unwrap();
                    let mut request = [0; 4096];
                    let _ = stream.read(&mut request).await.unwrap();
                    let response = format!("HTTP/1.1 {status}\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}");
                    stream.write_all(response.as_bytes()).await.unwrap();
                }
                assert!(tokio::time::timeout(
                    Duration::from_millis(350),
                    listener.accept()
                )
                .await
                .is_err());
            });
            if get {
                assert_eq!(
                    http_get_json(&session.inner, "/test").await.unwrap(),
                    json!({})
                );
            } else {
                assert!(http_post_json(&session.inner, "/test", &json!({}))
                    .await
                    .is_err());
            }
            server.await.unwrap();
        }
    }

    #[tokio::test]
    async fn readiness_retries_invalid_health_until_agent_is_ready() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/v2/health", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            for body in [
                "OK",
                r#"{"healthy":true,"version":"test","providerCredentialStore":"test"}"#,
            ] {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut request = [0; 1024];
                let _ = stream.read(&mut request).await.unwrap();
                let response = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
                stream.write_all(response.as_bytes()).await.unwrap();
            }
        });
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        assert!(wait_for_agent_health(&client, &url, Duration::from_secs(3))
            .await
            .is_ok());
        server.await.unwrap();
    }
}