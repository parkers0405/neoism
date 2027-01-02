//! A pair first intersects scoped project fingerprints. In each direction the
//! receiver then pulls native streams; replicas are never offered as sources.
use super::*;
use crate::sync_progress::{Meter, REPLICAS};
use neoism_protocol::sync_progress::{Preferences, Replicas};
use axum::extract::ws::{WebSocket, Message};
use futures::{SinkExt, StreamExt};
use neoism_protocol::office_sync::{Office, Operation, Reply, Cursor, Page, MAX_PAGE_BYTES, MAX_RECORDS};
use serde::{Serialize, Deserialize};
use tokio_tungstenite::tungstenite::Message as ClientMessage;
use store::Local;
use base64::{Engine, engine::general_purpose::STANDARD};
use std::net::IpAddr;

pub(super) enum Link { Client(pairing::Socket), Host(WebSocket) }

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Head { office: Office, cursor: Cursor }

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Frame {
    Workspace { grant: String, preferences: bool },
    Timeline(serde_json::Value),
    Reciprocal { challenge: String, proof: Option<String> },
    Settings(Option<String>),
    Projects(Vec<String>),
    Catalog(Vec<Head>),
    Pull { id: String, after: Cursor },
    Page(Page),
    Ack { id: String, cursor: Cursor },
    Done,
}

impl Link {
    pub(super) async fn send(&mut self, frame: Frame) -> Result<()> {
        let bytes = serde_json::to_vec(&frame)?;
        ensure!(bytes.len() <= LIMIT);
        match self {
            Self::Client(s) => s.send(ClientMessage::Binary(bytes)).await?,
            Self::Host(s) => s.send(Message::Binary(bytes)).await?,
        }
        Ok(())
    }

    pub(super) async fn recv(&mut self) -> Result<Frame> {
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

async fn publish(link: &mut Link, local: &Local, v2: bool, permitted: &impl Fn(&Office) -> bool) -> Result<()> {
    let op = if v2 { Operation::ProjectCatalog } else { Operation::Catalog };
    let Reply::Catalog { entries } = local.call(op).await? else { anyhow::bail!("catalog") };
    let mut catalog = Vec::new();
    for entry in entries {
        if !permitted(&entry.office) { continue; }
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
                ensure!(store::allowed(&local.verify(Some(&head.office.git_repo_key)).await?, &head.office));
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

async fn receive(link: &mut Link, local: &Local, v2: bool, progress: &Meter<Replicas>, permitted: &impl Fn(&Office) -> bool) -> Result<bool> {
    let Frame::Catalog(entries) = link.recv().await? else { anyhow::bail!("expected catalog") };
    ensure!(v2 || entries.iter().all(|h| h.office.kind != neoism_protocol::office_sync::Kind::Build));
    heads(local, &entries)?;
    ensure!(entries.iter().all(|h| permitted(&h.office)));
    let Reply::Replicas { entries: saved } = local.call(Operation::Replicas).await? else { anyhow::bail!("replicas") };
    let mut cursors = BTreeMap::new();
    for entry in saved {
        ensure!(local.directory(&entry.office.git_repo_key)? == entry.directory);
        ensure!(cursors.insert(entry.office.id(), entry).is_none());
    }
    let mut more = false;
    let mut pages = 0;
    let choices = local.verify(None).await?;
    let eligible = |feature| local.projects.values().any(|key| choices.allows_project(feature, key));
    let mut history = (v2 && eligible(Feature::History)).then_some(0);
    let mut cabinet = eligible(Feature::Cabinet).then_some(0);
    for head in &entries {
        if !store::allowed(&choices, &head.office) { continue; }
        let total = if head.office.kind == neoism_protocol::office_sync::Kind::Build { &mut history } else { &mut cabinet };
        if let Some(n) = total { *n += 1; }
    }
    progress.update(|r| { r.history.total = history; r.cabinet.total = cabinet; });
    for head in entries {
        if !store::allowed(&choices, &head.office) { continue; }
        let caught_up = |r: &mut Replicas| {
            if head.office.kind == neoism_protocol::office_sync::Kind::Build { r.history.done += 1; }
            else { r.cabinet.done += 1; }
        };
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
            progress.update(caught_up);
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
        if expected == head.cursor { progress.update(caught_up); }
        pages += 1;
    }
    link.send(Frame::Done).await?;
    Ok(more)
}

// A reverse grant is never sent over the link. The listener proves possession
// of a saved personal pairing to the exact authenticated client address. The
// client checks it against its live registry and proves the same grant back.
async fn settings(link: &mut Link, local: &Local, ip: IpAddr, progress: &Meter<Replicas>) -> Result<()> {
    let challenge = uuid::Uuid::new_v4().simple().to_string();
    let proof = |role: &str, key: &str, nonce: &str| format!("{:x}", Sha256::new()
        .chain_update(b"neoism/reciprocal/v2").chain_update(role).chain_update(&local.peer)
        .chain_update(nonce).chain_update(key).finalize());
    let host = matches!(link, Link::Host(_));
    // Withhold the reciprocal proof when paused. Neither peer then sends a
    // preference snapshot, but the project handshake can continue normally.
    let preferences = local.verify(None).await?.allows(Feature::Preferences);
    let reverse = if host {
        let Frame::Reciprocal { challenge: nonce, proof: None } = link.recv().await? else { anyhow::bail!("challenge") };
        ensure!(nonce.len() == 32);
        // Use only the local tailnet's identity data. Still require exactly
        // one matching pairing and the normal reciprocal credential proof.
        let same_desktop = trust::same_desktop_as(ip).await;
        let mut devices = tokio::task::spawn_blocking(pairing::devices).await?.into_values()
            .filter(|d| d.grant.is_none() && same_desktop(d.addr.ip()));
        let key = devices.next().filter(|_| preferences && devices.next().is_none()).map(|d| d.peer);
        let answer = key.as_ref().map(|k| proof("host", k, &nonce));
        link.send(Frame::Reciprocal { challenge: challenge.clone(), proof: answer }).await?;
        let Frame::Reciprocal { proof: answer, .. } = link.recv().await? else { anyhow::bail!("answer") };
        key.filter(|k| Some(proof("client", k, &challenge)) == answer)
    } else {
        link.send(Frame::Reciprocal { challenge: challenge.clone(), proof: None }).await?;
        let Frame::Reciprocal { challenge: nonce, proof: answer } = link.recv().await? else { anyhow::bail!("answer") };
        ensure!(nonce.len() == 32);
        let grants = tokio::task::spawn_blocking(crate::server::mobile_device::office_upgrade::personal).await?;
        let key = grants.into_iter().map(|(k,_)| k).find(|k| preferences && Some(proof("host", k, &challenge)) == answer);
        let response = key.as_ref().map(|k| proof("client", k, &nonce));
        link.send(Frame::Reciprocal { challenge: nonce, proof: response }).await?;
        key
    };
    if reverse.is_none() { return Ok(()); }
    share_settings(link, local, progress).await
}

async fn share_settings(link: &mut Link, local: &Local, progress: &Meter<Replicas>) -> Result<()> {
    // If paused mid-handshake, still exchange an empty frame.
    let payload = if local.verify(None).await?.allows(Feature::Preferences) {
        progress.update(|r| r.preferences = Preferences::Exchanging);
        let bytes = crate::portable_settings::snapshot().await.ok();
        if local.verify(None).await?.allows(Feature::Preferences) {
            bytes.filter(|b| b.len() <= 65536).map(|b| STANDARD.encode(b))
        } else { None }
    } else { None };
    link.send(Frame::Settings(payload)).await?;
    let Frame::Settings(data) = link.recv().await? else { anyhow::bail!("settings") };
    if let Some(data) = data {
        if !local.verify(None).await?.allows(Feature::Preferences) {
            progress.update(|r| r.preferences = Preferences::Unavailable);
            return Ok(());
        }
        let bytes = STANDARD.decode(data)?;
        ensure!(bytes.len() <= 65536);
        let merged = crate::portable_settings::merge(bytes).await.is_ok();
        progress.update(|r| r.preferences = if merged { Preferences::Merged } else { Preferences::Unavailable });
    } else {
        progress.update(|r| r.preferences = Preferences::Unavailable);
    }
    Ok(())
}

pub(super) async fn exchange(mut link: &mut Link, mut local: Local, v2: bool, ip: IpAddr) -> Result<bool> {
    let choices = local.verify(None).await?;
    let progress = REPLICAS.start(local.device.as_deref().unwrap_or(&local.peer));
    let client = matches!(link, Link::Client(_));
    let workspace = local.grant.is_some();
    if let Some(grant) = &local.grant {
        // Only v3, bound to the saved root and the host's validated grant.
        // Never request a reciprocal credential or disclose a filesystem path.
        let consent = choices.allows(Feature::Preferences);
        let hello = || Frame::Workspace { grant: grant.clone(), preferences: consent };
        if client { link.send(hello()).await?; }
        let Frame::Workspace { grant: remote, preferences } = link.recv().await? else { anyhow::bail!("workspace binding") };
        ensure!(grant == &remote && desktop(ip).await);
        if !client { link.send(hello()).await?; }
        if preferences && consent { share_settings(link, &local, &progress.0).await?; }
        super::timeline::exchange(&mut link, &local).await?;
    } else if v2 {
        settings(link, &local, ip, &progress.0).await?;
    }
    let choices = local.verify(None).await?;
    // Legacy links have one tag per project. On v3 intersect each feature
    // separately, before sending even catalog metadata to the other end.
    let tag = |key: &str, feature: Feature| {
        let mut digest = Sha256::new().chain_update(&local.peer).chain_update(key);
        if workspace { digest.update(feature.key()); }
        format!("{:x}", digest.finalize())
    };
    let mut offer = BTreeSet::new();
    for key in local.projects.values() {
        for feature in [Feature::Cabinet, Feature::History] {
            if (v2 || feature == Feature::Cabinet) && choices.allows_project(feature, key) {
                offer.insert(tag(key, feature));
            }
        }
    }
    if !client { link.send(Frame::Projects(offer.iter().cloned().collect())).await?; }
    let Frame::Projects(tags) = link.recv().await? else { anyhow::bail!("projects") };
    ensure!(tags.len() <= if workspace { 2048 } else { 1024 });
    let common: BTreeSet<_> = tags.into_iter().filter(|t| offer.contains(t)).collect();
    local.projects.retain(|_,key| common.contains(&tag(key, Feature::Cabinet))
        || common.contains(&tag(key, Feature::History)));
    if client { link.send(Frame::Projects(common.iter().cloned().collect())).await?; }
    let permitted = |office: &Office| !workspace || common.contains(&tag(&office.git_repo_key, Feature::for_office(office.kind)));
    let more = if local.projects.is_empty() {
        false
    } else if client {
        let more = receive(link, &local, v2, &progress.0, &permitted).await?;
        publish(link, &local, v2, &permitted).await?;
        more
    } else {
        publish(link, &local, v2, &permitted).await?;
        receive(link, &local, v2, &progress.0, &permitted).await?
    };
    progress.observed();
    Ok(more)
}