//! HTTP/SSE agent instances have no daemon handshake or workspace claim.
use super::{Family, Inbox, Inbound, Outbound, Target, Transport, push};
use std::{sync::Arc, time::Duration};
use tokio::sync::mpsc;

// Health can be public. Check the actual authenticated API before accepting a credential.
pub(crate) async fn probe_instance(base: &str, token: &str) -> Result<(), String> {
    let client = reqwest::Client::builder().no_proxy().redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(8)).build().map_err(|e| e.to_string())?;
    let response = client.get(format!("{}/v2/sessions?limit=1", base.trim_end_matches('/')))
        .bearer_auth(token).send().await.map_err(|_| "Could not reach the agent instance. Check the URL and connection.")?;
    match response.status().as_u16() {
        401 | 403 => return Err("The instance rejected the password.".into()),
        200 => (),
        status => return Err(format!("Agent instance returned HTTP {status}. Check the instance URL.")),
    }
    #[derive(serde::Deserialize)]
    struct Catalog { #[serde(rename = "items")] _items: Vec<serde::de::IgnoredAny> }
    response.json::<Catalog>().await.map(|_| ()).map_err(|_| "Expected a Neoism Agent API, not a web page or daemon.".into())
}

// Optional metadata, never used to establish a connection. Run only after
// authenticated discovery; do not follow redirects or block the SSE bridge.
async fn version(base: &str, token: &str) -> Option<String> {
    let client = reqwest::Client::builder().no_proxy().redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(4)).build().ok()?;
    let mut response = client.get(format!("{base}/v2/health")).bearer_auth(token).send().await.ok()?.error_for_status().ok()?;
    let mut data = Vec::new();
    while let Some(chunk) = response.chunk().await.ok()? {
        if data.len() + chunk.len() > 65536 { return None; }
        data.extend_from_slice(&chunk);
    }
    serde_json::from_slice::<serde_json::Value>(&data).ok()?["version"].as_str().map(str::to_owned)
}

pub(super) fn start(target: Target, inbox: Inbox, wake: impl Fn() + Send + Sync + 'static, observed: super::PeerVersion) -> Transport {
    let (sender, mut requests) = mpsc::unbounded_channel();
    let wake = Arc::new(wake);
    std::thread::Builder::new().name("neoism-instance".into()).spawn(move || {
        let mut again = false;
        let mut delay = 1;
        let base = target.url.trim_end_matches('/');
        let token = target.auth_token.as_deref().unwrap_or_default();
        while !requests.is_closed() {
            // Dropping this runtime on disconnect also cancels the old session's SSE subscriptions.
            let runtime = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
                Ok(runtime) => runtime,
                Err(error) => { push(&inbox, &*wake, Inbound::Disconnected(error.to_string())); return; }
            };
            let result: Result<(), String> = runtime.block_on(async {
                probe_instance(base, token).await?;
                let (tx, rx) = mpsc::unbounded_channel();
                let events = inbox.clone();
                let notify = wake.clone();
                let bridge = neoism_agent_bridge::run(base.to_owned(), token.to_owned(), "/workspace".into(), rx,
                    move |message| push(&events, &*notify, Inbound::Agent(Box::new(message))));
                tokio::pin!(bridge);
                push(&inbox, &*wake, Inbound::Connected { again });
                again = true;
                delay = 1;
                let monitor = async {
                    observed.observe(version(base, token).await.as_deref());
                    wake();
                    loop {
                        tokio::time::sleep(Duration::from_secs(30)).await;
                        if let Err(error) = probe_instance(base, token).await { break error; }
                    }
                };
                tokio::pin!(monitor);
                loop {
                    let request = tokio::select! {
                        _ = &mut bridge => return Err("Agent connection closed".into()),
                        reason = &mut monitor => return Err(reason),
                        request = requests.recv() => request,
                    };
                    let message = match request {
                        Some(Outbound::Request(_, Family::Agent, value, _)) => serde_json::from_value(value).map_err(|e| e.to_string())?,
                        Some(Outbound::Prompt(_, _, destination, prompt, _)) if destination == target => *prompt,
                        Some(Outbound::Close(_, _, done)) => { let _ = done.send(()); return Ok(()); }
                        None => return Ok(()),
                        _ => continue,
                    };
                    tx.send(message).map_err(|_| "Agent connection closed")?;
                }
            });
            observed.observe(None);
            let Err(reason) = result else { break };
            drop(runtime);
            push(&inbox, &*wake, Inbound::Disconnected(reason));
            std::thread::sleep(Duration::from_secs(delay));
            delay = (delay * 2).min(15);
        }
    }).expect("spawn instance thread");
    Transport::Instance(sender)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::daemon::Daemon;
    use neoism_protocol::agent::{AgentClientMessage, AgentServerMessage};

    #[test]
    #[ignore = "set NEOISM_TEST_AGENT_BINARY to a standalone neoism-agent executable"]
    fn instance_live_catalog_without_daemon() {
        use std::{net::TcpListener, process::{Child, Command}, time::Instant};
        struct Server(Child);
        impl Drop for Server {
            fn drop(&mut self) { let _ = self.0.kill(); let _ = self.0.wait(); }
        }
        let dir = tempfile::tempdir().unwrap();
        let port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let base = format!("http://127.0.0.1:{port}");
        let token = uuid::Uuid::new_v4().to_string();
        let _server = Server(Command::new(std::env::var_os("NEOISM_TEST_AGENT_BINARY").unwrap())
            .args(["serve", "--hostname", "127.0.0.1", "--port", &port.to_string()])
            .current_dir(dir.path()).env_clear().env("PATH", std::env::var_os("PATH").unwrap())
            .env("HOME", dir.path()).env("NEOISM_CONFIG_DIR", dir.path().join("config"))
            .env("XDG_DATA_HOME", dir.path()).env("NEOISM_AGENT_TOKEN", &token).spawn().unwrap());
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let deadline = Instant::now() + Duration::from_secs(25);
        while let Err(error) = rt.block_on(probe_instance(&base, &token)) {
            assert!(Instant::now() < deadline, "{error}");
            std::thread::sleep(Duration::from_millis(100));
        }
        assert!(rt.block_on(probe_instance(&base, "wrong")).is_err());
        let target = Target { url: base, auth_token: Some(token), ..Default::default() };
        let (wake, rx) = std::sync::mpsc::channel();
        let (daemon, inbox) = Daemon::start_to(Some(target), move || { let _ = wake.send(()); });
        let mut catalog = false;
        let mut created = None;
        let directory = dir.path().canonicalize().unwrap().to_string_lossy().into_owned();
        let mut providers = false;
        while !catalog || !providers {
            rx.recv_timeout(deadline.saturating_duration_since(Instant::now())).expect("agent response");
            for event in inbox.lock().unwrap().drain(..) {
                match event {
                    Inbound::Connected { .. } => {
                        daemon.agent(&AgentClientMessage::CreateThread {
                            directory: Some(directory.clone()), title: Some("Instance smoke".into()),
                            agent: None, model: None, connection_id: None, thinking: None, external_provider: None,
                        });
                        daemon.agent(&AgentClientMessage::ListProviders);
                    }
                    Inbound::Disconnected(reason) => panic!("{reason}"),
                    Inbound::Agent(message) => match *message {
                        AgentServerMessage::ThreadCreated { session_id, .. } => {
                            created = Some(session_id);
                            daemon.agent(&AgentClientMessage::ListThreads { directory: Some(directory.clone()), limit: Some(2), cursor: None });
                        }
                        AgentServerMessage::ThreadList { threads, .. } => {
                            assert!(threads.iter().any(|t| Some(&t.session_id) == created.as_ref()), "{created:?} missing from {threads:?}");
                            catalog = true;
                        }
                        AgentServerMessage::ProviderCatalog { .. } => providers = true,
                        other => eprintln!("unexpected reply: {other:?}"),
                    },
                    _ => (),
                }
            }
        }
        daemon.close("instance").recv_timeout(Duration::from_secs(2)).unwrap();
    }
}