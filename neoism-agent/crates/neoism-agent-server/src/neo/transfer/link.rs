use super::*;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use futures::{SinkExt, StreamExt};
use neoism_agent_service_api::server_registry::{ConfigGroup, config_directory};
use std::net::{IpAddr, SocketAddr};
use tokio::net::TcpStream;
use tokio_rustls::{TlsConnector, client::TlsStream, rustls};
use tokio_tungstenite::{WebSocketStream, tungstenite::{Message, client::IntoClientRequest, protocol::WebSocketConfig}};

#[derive(serde::Deserialize)]
pub(super) struct Personal {
    endpoint: String,
    token: String,
    workspace_root: Option<String>,
}

impl Personal {
    pub fn grant(&self) -> String { digest(&self.token) }
}

async fn personal_devices() -> anyhow::Result<Vec<(String, Personal)>> {
    let file = ConfigGroup::Devices.directory(&config_directory()).join("mobile-devices.json");
    let devices: Vec<Personal> = serde_json::from_slice(&tokio::fs::read(file).await?)?;
    Ok(devices.into_iter().filter(|d| {
        d.workspace_root.is_none() && d.token.starts_with("ndm_") && d.token.len() == 47
    }).map(|d| {
        let source = format!("{:x}", Sha256::new().chain_update(&d.endpoint).chain_update([0]).chain_update(&d.token).finalize());
        (source, d)
    }).collect())
}

pub(super) async fn sources() -> anyhow::Result<Vec<String>> {
    Ok(personal_devices().await?.into_iter().map(|(source, _)| source).collect())
}

pub(super) async fn saved(source: &str) -> anyhow::Result<Personal> {
    let mut matches = personal_devices().await?.into_iter().filter_map(|(key, device)| (key == source).then_some(device));
    let device = matches.next().ok_or_else(|| anyhow::anyhow!("Missing personal pairing"))?;
    anyhow::ensure!(matches.next().is_none(), "Ambiguous personal pairing");
    Ok(device)
}

pub(super) struct Link(WebSocketStream<TlsStream<TcpStream>>);

impl Link {
    pub async fn connect(d: &Personal) -> anyhow::Result<Self> {
        let url = url::Url::parse(&d.endpoint)?;
        anyhow::ensure!(url.scheme() == "wss" && url.path() == "/mobile-device/session" && url.query().is_none()
            && url.username().is_empty() && url.password().is_none() && url.as_str() == d.endpoint, "Not personal chat");
        let ip = url.host_str().unwrap_or_default().trim_matches(['[', ']']).parse::<IpAddr>()?;
        anyhow::ensure!(ip.is_loopback() || match ip {
            IpAddr::V4(ip) => matches!(ip.octets(), [100, 64..=127, _, _]),
            IpAddr::V6(ip) => ip.segments()[..3] == [0xfd7a, 0x115c, 0xa1e0],
        }, "Not private");
        let addr = SocketAddr::new(ip, url.port_or_known_default().unwrap_or(443));
        let pin = url.fragment().filter(|v| !v.is_empty() && v.len() <= 1400).ok_or_else(|| anyhow::anyhow!("Unpinned link"))?;
        let mut roots = rustls::RootCertStore::empty();
        roots.add(URL_SAFE_NO_PAD.decode(pin)?.into())?;
        let config = rustls::ClientConfig::builder_with_provider(rustls::crypto::ring::default_provider().into())
            .with_safe_default_protocol_versions()?.with_root_certificates(roots).with_no_client_auth();
        let tcp = TcpStream::connect(addr).await?;
        let tls = TlsConnector::from(std::sync::Arc::new(config)).connect(ip.into(), tcp).await?;
        let mut request = format!("wss://{addr}/mobile-device/session").into_client_request()?;
        request.headers_mut().insert("authorization", format!("Bearer {}", d.token).parse()?);
        let limits = WebSocketConfig { max_message_size: Some(MAX + 4096), max_frame_size: Some(MAX + 4096), ..Default::default() };
        let (socket, _) = tokio_tungstenite::client_async_with_config(request, tls, Some(limits)).await?;
        let mut link = Self(socket);
        link.send(json!({"Workspace":{"request_id":1,"message":{"Hello":{}}}})).await?;
        anyhow::ensure!(link.read().await?["WorkspaceReply"]["message"]["HelloAck"]["accepted"] == true, "Personal chat refused");
        Ok(link)
    }

    async fn send(&mut self, value: Value) -> anyhow::Result<()> {
        self.0.send(Message::Text(value.to_string())).await?;
        Ok(())
    }

    async fn read(&mut self) -> anyhow::Result<Value> {
        let Some(Ok(Message::Text(text))) = self.0.next().await else { anyhow::bail!("No ownership proof"); };
        Ok(serde_json::from_str(&text)?)
    }

    pub async fn checkpoint(&mut self, id: &str, participant: &str) -> anyhow::Result<Value> {
        let mut reply = self.request(id, "checkpoint", participant, 3).await?;
        let Some(cursor) = reply["snapshot"]["cursor"].as_str().map(str::to_owned) else { return Ok(reply); };
        let total = reply["snapshot"]["total"].as_u64().unwrap_or_default() as usize;
        anyhow::ensure!(hex(&cursor) && total > PAGE && total <= MAX_COPY, "Invalid checkpoint");
        let mut bytes = Vec::with_capacity(total);
        loop {
            let page = &reply["snapshot"];
            anyhow::ensure!(page["offset"] == bytes.len() && page["cursor"] == cursor && page["total"] == total, "Checkpoint changed");
            let block = URL_SAFE_NO_PAD.decode(page["data"].as_str().unwrap_or_default())?;
            anyhow::ensure!(block.len() == PAGE.min(total - bytes.len()), "Incomplete checkpoint");
            bytes.extend(block);
            if bytes.len() == total { break; }
            reply = self.request(id, "checkpoint", &format!("{cursor}:{}",bytes.len()), 10 + bytes.len() as u64).await?;
        }
        let raw = String::from_utf8(bytes)?;
        anyhow::ensure!(digest(&raw) == cursor, "Checkpoint mismatch");
        reply["snapshot"] = serde_json::from_str(&raw)?;
        Ok(reply)
    }

    pub async fn request(&mut self, id: &str, op: &str, source: &str, seq: u64) -> anyhow::Result<Value> {
        self.send(json!({"Agent":{"request_id":seq,"message":{"NeoHandoff":{
            "request_id":seq,"session_id":id,"op":op,"source":source
        }}}})).await?;
        for _ in 0..8 {
            let value = self.read().await?;
            let msg = &value["AgentReply"]["message"];
            if matches!(op, "checkpoint" | "history") && msg["NeoCheckpoint"]["request_id"] == seq {
                return Ok(json!({"status":"checkpoint", "snapshot":msg["NeoCheckpoint"]["snapshot"]}));
            }
            if msg["NeoResolved"]["request_id"] == seq { return Ok(msg["NeoResolved"].clone()); }
        }
        anyhow::bail!("Uncorrelated reply")
    }
}