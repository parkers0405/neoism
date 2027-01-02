//! A pair first intersects scoped project fingerprints. In each direction the
//! receiver then pulls native streams; replicas are never offered as sources.
use super::*;
use axum::extract::ws::{WebSocket, Message};
use futures::{SinkExt, StreamExt};
use neoism_protocol::office_sync::{Office, Operation, Reply, Cursor, Page, MAX_PAGE_BYTES, MAX_RECORDS};
use serde::{Serialize, Deserialize};
use tokio_tungstenite::tungstenite::Message as ClientMessage;
use store::Local;

pub(super) enum Link { Client(pairing::Socket), Host(WebSocket) }

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Head { office: Office, cursor: Cursor }

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
enum Frame {
    Projects(Vec<String>),
    Catalog(Vec<Head>),
    Pull { id: String, after: Cursor },
    Page(Page),
    Ack { id: String, cursor: Cursor },
    Done,
}

impl Link {
    async fn send(&mut self, frame: Frame) -> Result<()> {
        let bytes = serde_json::to_vec(&frame)?;
        ensure!(bytes.len() <= LIMIT);
        match self {
            Self::Client(s) => s.send(ClientMessage::Binary(bytes)).await?,
            Self::Host(s) => s.send(Message::Binary(bytes)).await?,
        }
        Ok(())
    }

    async fn recv(&mut self) -> Result<Frame> {
        let bytes = match self {
            Self::Client(s) => {
                let Some(Ok(ClientMessage::Binary(bytes))) = s.next().await else { anyhow::bail!("link closed") };
                bytes
            }
            Self::Host(s) => {
                let Some(Ok(Message::Binary(bytes))) = s.recv().await else { anyhow::bail!("link closed") };
                bytes
            }
        };
        ensure!(bytes.len() <= LIMIT);
        Ok(serde_json::from_slice(&bytes)?)
    }
}

fn opaque(s: &str) -> bool {
    (1..=128).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b,b'_'|b'-'))
}

fn valid(cursor: &Cursor) -> bool {
    cursor.revision > 0 && cursor.digest.len() == 64 && cursor.digest.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

fn heads(local: &Local, entries: &[Head]) -> Result<BTreeMap<String, usize>> {
    ensure!(entries.len() <= 512);
    let mut ids = BTreeMap::new();
    for (idx, entry) in entries.iter().enumerate() {
        let office = &entry.office;
        local.directory(&office.git_repo_key)?;
        ensure!(opaque(&office.origin_id) && opaque(&office.appointment_id) && opaque(&office.session_id)
            && office.session_id.starts_with("ses_") && office.profile.valid() && valid(&entry.cursor));
        ensure!(ids.insert(office.id(), idx).is_none());
    }
    Ok(ids)
}

fn validate(page: &Page, head: &Head, after: &Cursor) -> Result<()> {
    ensure!(page.office == head.office && &page.after == after && valid(&page.cursor));
    ensure!(page.cursor.revision > after.revision && page.cursor.revision <= head.cursor.revision);
    ensure!(page.more == (page.cursor.revision < head.cursor.revision) && (page.more || page.cursor == head.cursor));
    ensure!(page.records.len() <= MAX_RECORDS && serde_json::to_vec(page)?.len() <= MAX_PAGE_BYTES);
    let mut seen = BTreeSet::new();
    for record in &page.records {
        ensure!(opaque(&record.message_id) && seen.insert(&record.message_id));
        ensure!(!record.deleted || record.text.is_empty());
    }
    Ok(())
}

const PAGES: usize = 16;

async fn publish(link: &mut Link, local: &Local) -> Result<()> {
    let Reply::Catalog { entries } = local.call(Operation::Catalog).await? else { anyhow::bail!("catalog") };
    let mut catalog = Vec::new();
    for entry in entries {
        ensure!(local.directory(&entry.office.git_repo_key)? == entry.directory);
        catalog.push(Head { office: entry.office, cursor: entry.cursor });
    }
    let ids = heads(local, &catalog)?;
    link.send(Frame::Catalog(catalog.iter().map(|h| Head { office: h.office.clone(), cursor: h.cursor.clone() }).collect())).await?;
    let mut pages = 0;
    let mut seen = BTreeSet::new();
    loop {
        let (id, cursor) = match link.recv().await? {
            Frame::Done => return Ok(()),
            Frame::Pull { id, after } => {
                ensure!(pages < PAGES && (after == Cursor::default() || valid(&after)));
                let head = &catalog[*ids.get(&id).ok_or_else(|| anyhow::anyhow!("unknown office"))?];
                ensure!(after.revision < head.cursor.revision);
                let Reply::Page { page } = local.call(Operation::Pull { office: head.office.clone(), after: after.clone() }).await? else { anyhow::bail!("pull") };
                validate(&page, head, &after)?;
                let expected = page.cursor.clone();
                local.verify(Some(&head.office.git_repo_key)).await?;
                link.send(Frame::Page(page)).await?;
                let Frame::Ack { id: ack, cursor } = link.recv().await? else { anyhow::bail!("receipt") };
                ensure!(id == ack && expected == cursor);
                pages += 1;
                (id, cursor)
            }
            Frame::Ack { id, cursor } => {
                let idx = ids.get(&id).ok_or_else(|| anyhow::anyhow!("unknown receipt"))?;
                ensure!(catalog[*idx].cursor == cursor);
                (id, cursor)
            }
            _ => anyhow::bail!("invalid pull"),
        };
        ensure!(seen.insert(id.clone()));
        let office = catalog[ids[&id]].office.clone();
        ensure!(matches!(local.call(Operation::Ack { office, cursor }).await?, Reply::Acked));
    }
}

async fn receive(link: &mut Link, local: &Local) -> Result<bool> {
    let Frame::Catalog(entries) = link.recv().await? else { anyhow::bail!("expected catalog") };
    heads(local, &entries)?;
    let Reply::Replicas { entries: saved } = local.call(Operation::Replicas).await? else { anyhow::bail!("replicas") };
    let mut cursors = BTreeMap::new();
    for entry in saved {
        ensure!(local.directory(&entry.office.git_repo_key)? == entry.directory);
        ensure!(cursors.insert(entry.office.id(), entry).is_none());
    }
    let mut more = false;
    let mut pages = 0;
    for head in entries {
        let id = head.office.id();
        let directory = local.directory(&head.office.git_repo_key)?.to_owned();
        let after = if let Some(old) = cursors.get(&id) {
            ensure!(old.directory == directory && old.office.kind == head.office.kind && old.office.session_id == head.office.session_id);
            ensure!(!old.office.revoked || head.office.revoked);
            old.cursor.clone()
        } else {
            let Reply::Cursor { cursor } = local.call(Operation::Cursor { office: head.office.clone() }).await? else { anyhow::bail!("cursor") };
            cursor
        };
        if after == head.cursor {
            // The last receipt may have been lost after the durable write.
            link.send(Frame::Ack { id, cursor: after }).await?;
            continue;
        }
        ensure!(after.revision < head.cursor.revision);
        if pages == PAGES { more = true; break; }
        link.send(Frame::Pull { id: id.clone(), after: after.clone() }).await?;
        let Frame::Page(page) = link.recv().await? else { anyhow::bail!("page") };
        validate(&page, &head, &after)?;
        more |= page.more;
        let expected = page.cursor.clone();
        let Reply::Cursor { cursor } = local.call(Operation::Apply { directory, page }).await? else { anyhow::bail!("apply") };
        ensure!(cursor == expected);
        link.send(Frame::Ack { id, cursor }).await?;
        pages += 1;
    }
    link.send(Frame::Done).await?;
    Ok(more)
}

pub(super) async fn exchange(mut link: Link, mut local: Local) -> Result<bool> {
    local.verify(None).await?;
    let tag = |key: &String| format!("{:x}", Sha256::new().chain_update(&local.peer).chain_update(key).finalize());
    let client = matches!(link, Link::Client(_));
    if !client { link.send(Frame::Projects(local.projects.values().map(tag).collect())).await?; }
    let Frame::Projects(tags) = link.recv().await? else { anyhow::bail!("projects") };
    ensure!(tags.len() <= 1024);
    let tags: BTreeSet<_> = tags.into_iter().collect();
    local.projects.retain(|_,key| tags.contains(&tag(key)));
    if client { link.send(Frame::Projects(local.projects.values().map(tag).collect())).await?; }
    if local.projects.is_empty() { return Ok(false); }
    if client {
        let more = receive(&mut link, &local).await?;
        publish(&mut link, &local).await?;
        Ok(more)
    } else {
        publish(&mut link, &local).await?;
        receive(&mut link, &local).await
    }
}