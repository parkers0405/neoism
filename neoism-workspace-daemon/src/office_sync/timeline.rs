//! Read-only personal history over an already established desktop sync link.
//! Unlike transfer, this never elects an owner, creates a chat or sends a prompt.
use super::{store::Local, wire::{Frame, Link}, *};
use base64::{Engine, engine::general_purpose::STANDARD};
use neoism_protocol::office_sync::MAX_NEO_HISTORY;
use serde::{Deserialize, Serialize};
use std::time::Instant;

// Keep the list of eligible offline copies tied to the actual local grants,
// not to a remote-supplied name, even across daemons restarting independently.
pub(super) async fn refresh_sources() {
    static LAST: Mutex<Option<(Vec<String>, Instant)>> = Mutex::new(None);
    let Ok(peers) = tokio::task::spawn_blocking(workspace_peers).await else { return };
    if LAST.lock().as_ref().map_or(peers.is_empty(), |(old, at)| {
        old == &peers && (peers.is_empty() || at.elapsed() < Duration::from_secs(15))
    }) { return; }
    let Ok(_read) = super::unsync::BRIDGE.try_read() else { return };
    let Ok(local) = Local::new("0".repeat(64), Default::default(), None, None) else { return };
    let op = Operation::NeoSources { peers: peers.clone() };
    if matches!(timeout(Duration::from_secs(2), local.request(op, Default::default(), 1024)).await,
        Ok(Ok(Reply::Acked))) {
        *LAST.lock() = Some((peers, Instant::now()));
    }
}

const BLOCK: usize = 256 * 1024;

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
enum Packet {
    Cursor(Option<String>),
    Begin { cursor: String, bytes: usize },
    Data(String),
    Unchanged,
    Unavailable,
}

async fn send(link: &mut Link, value: Packet) -> Result<()> {
    link.send(Frame::Timeline(serde_json::to_value(value)?)).await
}

async fn recv(link: &mut Link) -> Result<Packet> {
    let Frame::Timeline(frame) = link.recv().await? else { anyhow::bail!("expected timeline") };
    Ok(serde_json::from_value(frame)?)
}

fn valid(cursor: &str) -> bool {
    cursor.len() == 64 && cursor.bytes().all(|b| b.is_ascii_hexdigit())
}

async fn send_native(link: &mut Link, local: &Local, cursor: String) -> Result<()> {
    let Ok(Reply::NeoExport { cursor, body }) = local.call(Operation::NeoExport { cursor }).await else {
        // A temporarily unavailable local transcript doesn't stop project chat sync.
        return send(link, Packet::Unavailable).await;
    };
    let Some(body) = body else { return send(link, Packet::Unchanged).await };
    ensure!(valid(&cursor) && (1..=MAX_NEO_HISTORY).contains(&body.len()));
    send(link, Packet::Begin { cursor, bytes: body.len() }).await?;
    for block in body.as_bytes().chunks(BLOCK) {
        ensure!(local.verify(None).await?.allows(Feature::History));
        send(link, Packet::Data(STANDARD.encode(block))).await?;
    }
    Ok(())
}

async fn receive(link: &mut Link, local: &Local) -> Result<()> {
    let (cursor, bytes) = match recv(link).await? {
        Packet::Unchanged | Packet::Unavailable => return Ok(()),
        Packet::Begin { cursor, bytes } => (cursor, bytes),
        _ => anyhow::bail!("unexpected history message"),
    };
    ensure!(valid(&cursor) && (1..=MAX_NEO_HISTORY).contains(&bytes));
    let mut buffer = Vec::new();
    while buffer.len() < bytes {
        let Packet::Data(data) = recv(link).await? else { anyhow::bail!("interrupted history") };
        let block = STANDARD.decode(data)?;
        ensure!(block.len() == BLOCK.min(bytes - buffer.len()));
        buffer.extend_from_slice(&block);
    }
    ensure!(cursor == format!("{:x}", Sha256::digest(&buffer)));
    let body = String::from_utf8(buffer)?;
    ensure!(matches!(local.call(Operation::NeoApply { cursor, body }).await?, Reply::Acked));
    Ok(())
}

pub(super) async fn exchange(link: &mut Link, local: &Local) -> Result<()> {
    let current = match local.call(Operation::NeoCursor).await {
        Ok(Reply::NeoCursor { cursor }) => Some(cursor),
        _ => None,
    };
    let enabled = current.is_some();
    send(link, Packet::Cursor(current)).await?;
    let Packet::Cursor(other) = recv(link).await? else { anyhow::bail!("expected history cursor") };
    let Some(other) = other.filter(|_| enabled) else { return Ok(()) };
    ensure!(other == "initial" || valid(&other));
    if matches!(link, Link::Client(_)) {
        receive(link, local).await?;
        send_native(link, local, other).await
    } else {
        send_native(link, local, other).await?;
        receive(link, local).await
    }
}