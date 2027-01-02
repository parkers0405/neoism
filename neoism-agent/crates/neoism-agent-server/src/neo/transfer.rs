//! A pull moves one confirmed root, never a whole profile. Only the predecessor
//! may release, and only the recipient that saved this exact checkpoint may
//! install. Neither side interprets a timeout as a change of ownership.
mod link;
mod history;
use neoism_protocol::all_devices::{Feature, Policy};
mod snapshot;
pub(crate) use snapshot::visible;

use super::*;
use sha2::{Digest, Sha256};
pub(crate) use snapshot::Snapshot;
use crate::office_sync::BRIDGE;
use neoism_agent_core::{Id, IdKind};

const MAX: usize = 512 * 1024;
const PAGE: usize = 320 * 1024;
const MAX_COPY: usize = 32 * 1024 * 1024;

pub(crate) async fn trusted_history_source(source: &str) -> bool {
    hex(source) && permitted(false).await
        && link::saved(source).await.is_ok()
}

// Never discover or select peers here. Only refresh an explicitly selected
// standby, or resume the exact pull previously requested by the operator.
pub(crate) fn resume(state: &AppState) {
    if state.services().hosted || state.services().workspace_worker.is_some() { return; }
    history::resume(state);
    let weak = Arc::downgrade(&state.inner);
    tokio::spawn(async move {
        let mut delay = 5;
        loop {
            tokio::time::sleep(std::time::Duration::from_secs(delay)).await;
            delay = 45;
            let Some(inner) = weak.upgrade() else { return; };
            let state = AppState { inner };
            if state.is_retired() { return; }
            let Ok(links) = state.inner.store.pending_neo_links().await else { continue; };
            for (id, source, requested) in links {
                if !permitted(requested.is_some()).await { continue; }
                let _ = pull(&state, &id, &source, requested).await;
                if requested.is_some() { break; }
            }
        }
    });
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Request {
    op: String,
    source: String,
    grant: Option<String>,
}

async fn config() -> anyhow::Result<Value> {
    let path = neoism_agent_service_api::server_registry::config_directory().join("config.json");
    Ok(neoism_protocol::jsonc_edit::parse_config(&tokio::fs::read_to_string(path).await?)?)
}

// Ownership transfer necessarily includes the transcript. A history-only
// checkpoint never needs compute consent, but a release needs both.
async fn permitted(transfer: bool) -> bool {
    let Ok(value) = config().await else { return false };
    let policy = Policy::from_config(&value);
    policy.allows(Feature::History) && (!transfer || policy.allows(Feature::Compute))
}

fn hex(s: &str) -> bool { s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()) }
fn digest(s: &str) -> String { format!("{:x}", Sha256::digest(s.as_bytes())) }
fn status(name: &str) -> Value { json!({"status":name,"session_id":null}) }
fn ready(id: &str, epoch: u64) -> Value { json!({"status":"ready","session_id":id,"epoch":epoch}) }

// Installed checkpoints retain the proof minted by the prior owner's fence.
// For pre-epoch installs reconstruct that exact legacy decision, not a new one.
async fn authority(state: &AppState, id: &str) -> anyhow::Result<(u64, String)> {
    let store = &state.inner.store;
    if let Some(fence) = store.neo_fence(id).await? {
        return Ok((fence.split_once(':').map_or(Ok(0), |(e,_)| e.parse::<u64>())?, String::new()));
    }
    if let Some((source, participant, raw, true, false)) = store.neo_copy(id).await? {
        let value: Value = serde_json::from_str(&raw)?;
        if let Some(epoch) = value["epoch"].as_u64() {
            anyhow::ensure!(hex(&participant) && epoch < i64::MAX as u64, "Invalid install");
            return Ok((epoch + 1, participant));
        }
        let grant = link::saved(&source).await?.grant();
        return Ok((1, digest(&format!("{grant}:{participant}:{}", digest(&raw)))));
    }
    Ok((0, String::new()))
}

fn decision(id: &str, grant: &str, request: &str) -> String {
    digest(&format!("neo-relay-v2:{id}:{grant}:{request}"))
}
fn unavailable(_: ApiError) -> anyhow::Error { anyhow::anyhow!("Personal Neo unavailable") }

pub(super) async fn handle(state: &AppState, id: &str, request: Request) -> Result<Value, ApiError> {
    if Id::parse(IdKind::Session, id.to_owned()).is_err() || request.source.len() > 160
        || !permitted(matches!(request.op.as_str(), "pull" | "relay" | "release")).await {
        return Ok(status("pending"));
    }
    let result = match request.op.as_str() {
        "history" if request.grant.as_deref().is_some_and(hex) =>
            history::serve(state, id, &request.source).await,
        "saved" if hex(&request.source) => {
            let _ = link::saved(&request.source).await.map_err(|_| ApiError::forbidden("Personal pairing required"))?;
            let Some((source, _, raw, _, _)) = state.inner.store.neo_copy(id).await? else { return Ok(status("pending")); };
            if source != request.source { return Ok(status("pending")); }
            let mut value: Value = serde_json::from_str(&raw).map_err(|_| ApiError::conflict("Invalid saved conversation"))?;
            if let Some(v) = value.as_object_mut() { v.remove("receipts"); v.remove("predecessor"); }
            return Ok(json!({"status":"copied", "session_id":id,"cursor":digest(&raw),"snapshot":value}));
        }
        "pull" | "replicate" | "relay" => {
            let (source, epoch) = match request.op.as_str() {
                "relay" => match request.source.split_once(':') {
                    Some((source, epoch)) if hex(source) && epoch.parse::<u64>().is_ok_and(|n| n < i64::MAX as u64 && n.to_string() == epoch) =>
                        (source.to_owned(), epoch.parse::<u64>().ok()),
                    _ => return Ok(status("pending")),
                },
                _ if hex(&request.source) => (request.source, (request.op == "pull").then_some(0)),
                _ => return Ok(status("pending")),
            };
            // Keep processing a received release even if the initiating client
            // disconnects. This task cannot execute or resubmit a prompt.
            let state = state.clone();
            let id = id.to_owned();
            tokio::spawn(async move { pull(&state, &id, &source, epoch).await }).await
                .map_err(|_| ApiError::conflict("Ownership pending"))?
        }
        "checkpoint" | "release" if request.grant.as_deref().is_some_and(hex) =>
            give(state, id, &request).await,
        _ => return Ok(status("pending")),
    };
    Ok(result.unwrap_or_else(|_| status("pending")))
}

pub(crate) async fn idle(state: &AppState, root: &SessionInfo) -> anyhow::Result<bool> {
    let id = root.id.as_str();
    let (run, worker, _) = state.inner.session_coordinator.queue_identity(id).await;
    if run.is_some() || worker || state.inner.store.neo_unsettled(id).await? || root.time.compacting.is_some() {
        return Ok(false);
    }
    // Linked builds keep local permissions and may wake the predecessor. Do
    // not orphan their outstanding side effects or import a runnable task.
    let mut family = std::collections::BTreeSet::new();
    let mut remaining = vec![id.to_owned()];
    while let Some(parent) = remaining.pop() {
        for child in state.inner.store.list_task_sessions(&parent).await? {
            let sid = child.id.as_str();
            if family.len() >= 256 || sid == id { return Ok(false); }
            if !family.insert(sid.to_owned()) { continue; }
            let (run, worker, _) = state.inner.session_coordinator.queue_identity(sid).await;
            if run.is_some() || worker || state.inner.store.neo_unsettled(sid).await?
                || child.extra.get("subtaskCompletions").and_then(Value::as_array)
                    .is_some_and(|rows| rows.iter().any(|r| r["pending"] == true)) { return Ok(false); }
            remaining.push(sid.to_owned());
        }
    }
    Ok(!crate::background_job::family_has_running_jobs(state, &family, id).await)
}

async fn give(state: &AppState, id: &str, request: &Request) -> anyhow::Result<Value> {
    let _sync = BRIDGE.read().await;
    let (key, _owner) = owner_lock(state, None).await.map_err(unavailable)?;
    let store = &state.inner.store;
    let release = request.op == "release";
    let grant = request.grant.as_deref().unwrap_or_default();
    let (epoch, _) = authority(state, id).await?;
    let successor = format!("{epoch}:{}", decision(id, grant, &request.source));
    let proof = || json!({"status":"released","session_id":id});
    if let Some(fence) = store.neo_fence(id).await? {
        return Ok(if release && fence == successor { proof() } else if release { status("superseded") } else { status("pending") });
    }
    let Ok(_write) = state.inner.neo_transfer.try_write() else { return Ok(status("busy")); };
    let _initializing = state.inner.session_coordinator.prompt_admission_guard(id).await;
    let Some(_execution) = crate::execution_activity::admission_guard(state, id).await else { return Ok(status("pending")); };
    let Candidate::Root(root, true) = candidate(state, &key).await.map_err(unavailable)? else { return Ok(status("pending")); };
    if root.id.as_str() != id { return Ok(status("pending")); }
    if !idle(state, &root).await? { return Ok(status("busy")); }
    let snapshot = serde_json::to_value(Snapshot::capture(state, &root).await?)?;
    let raw = snapshot.to_string();
    if raw.len() > MAX_COPY { return Ok(status("pending")); }
    if !release {
        if raw.len() > PAGE {
            use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
            let cursor = digest(&raw);
            let offset = match request.source.split_once(':') {
                None => 0,
                Some((expected, offset)) if expected == cursor => offset.parse::<usize>()?,
                _ => return Ok(status("pending")),
            };
            anyhow::ensure!(offset < raw.len() && offset % PAGE == 0, "Invalid offset");
            let data = URL_SAFE_NO_PAD.encode(&raw.as_bytes()[offset..(offset + PAGE).min(raw.len())]);
            return Ok(json!({"status":"checkpoint","session_id":id,"snapshot":{
                "cursor":cursor,"offset":offset,"total":raw.len(),"data":data
            }}));
        }
        return Ok(json!({"status":"checkpoint","session_id":id,"snapshot":snapshot}));
    }
    let Some((requested, target)) = request.source.split_once(':') else { return Ok(status("pending")); };
    let Some((participant, expected)) = target.split_once(':') else { return Ok(status("pending")); };
    if requested != epoch.to_string() || !hex(participant) || digest(&raw) != expected { return Ok(status("superseded")); }
    if !permitted(true).await || !store.fence_neo(id, &successor).await? { return Ok(status("pending")); }
    Ok(proof())
}

// An incoming copy is not authority. Reacquiring an existing root requires
// the immediate successor's receipt AND an exact prefix of the local log.
async fn returning(state: &AppState, key: &str, snapshot: &Snapshot, fence: &str) -> anyhow::Result<(SessionInfo, usize, Vec<(String,String)>)> {
    let store = &state.inner.store;
    let (epoch, proof) = match fence.split_once(':') {
        Some((n, proof)) => (n.parse::<u64>()?, proof),
        None => (0, fence),
    };
    anyhow::ensure!(epoch.checked_add(1) == Some(snapshot.epoch) && proof == snapshot.predecessor && hex(proof), "Unproven successor");
    let root = store.neo_session(key).await?.ok_or_else(|| anyhow::anyhow!("Missing predecessor"))?;
    anyhow::ensure!(root.id.as_str() == snapshot.id && root.is_neo() && root.time.archived.is_none()
        && root.extra.get("neoOwner") == Some(&json!(OWNER)) && root.parent_id.is_none()
        && root.extra.get(caller::CREATED_BY_EXTRA_KEY) == Some(&json!(OWNER))
        && root.extra.get(caller::TENANT_EXTRA_KEY) == Some(&json!("local"))
        && store.neo_primary(key).await?.as_deref() == Some(root.id.as_str()), "Invalid predecessor");
    let old = Snapshot::capture(state, &root).await?;
    let skip = snapshot.extends(&old)?;
    let receipts = snapshot.receipts.iter().filter(|item| old.receipts.binary_search(item).is_err()).cloned().collect();
    Ok((root, skip, receipts))
}

async fn pull(state: &AppState, id: &str, source: &str, requested: Option<u64>) -> anyhow::Result<Value> {
    let _sync = BRIDGE.read().await;
    anyhow::ensure!(!state.is_retired() && permitted(requested.is_some()).await);
    let gate = state.inner.subtask_parent_locks.lock().await.entry("neo:pull".into())
        .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(()))).clone();
    let Ok(_pull) = gate.try_lock() else { return Ok(status("busy")); };
    let store = &state.inner.store;
    let device = link::saved(source).await?;
    let fence = store.neo_fence(id).await?;
    let mut participant = digest(&Id::ascending(IdKind::Event).to_string());
    let mut raw = String::new();
    let mut witnessed = false;
    let mut reserved = false;
    if let Some((saved_source, who, copy, released, pending)) = store.neo_copy(id).await? {
        if released && !pending {
            if fence.is_none() {
                let (key, _owner) = owner_lock(state, None).await.map_err(unavailable)?;
                let (epoch, _) = authority(state, id).await?;
                anyhow::ensure!(saved_source == source && requested.is_none_or(|e| e + 1 == epoch), "Stale confirmation");
                return match candidate(state, &key).await.map_err(unavailable)? {
                    Candidate::Root(root, true) if root.id.as_str() == id => Ok(ready(id, epoch)),
                    _ => Ok(status("pending")),
                };
            }
        } else {
            anyhow::ensure!(saved_source == source, "Different source");
            participant = who;
            raw = copy;
            witnessed = released;
            reserved = pending;
        }
    }
    if reserved && requested.is_none() { return Ok(status("pending")); }
    let mut socket = None;
    // Once reserved, never substitute another checkpoint for a possibly
    // committed release. A retry asks the same grant for the same decision.
    if !reserved && (requested.is_none() || raw.is_empty()) {
        let (link, reply) = tokio::time::timeout(std::time::Duration::from_secs(20), async {
            let mut link = link::Link::connect(&device).await?;
            let reply = link.checkpoint(id, &participant).await?;
            Ok::<_, anyhow::Error>((link,reply))
        }).await??;
        if reply["status"] == "busy" { return Ok(status("busy")); }
        anyhow::ensure!(reply["status"] == "checkpoint", "No checkpoint");
        raw = reply["snapshot"].to_string();
        socket = Some(link);
    }
    anyhow::ensure!(raw.len() <= MAX_COPY, "Too large");
    let snapshot: Snapshot = serde_json::from_str(&raw)?;
    anyhow::ensure!(snapshot.id == id && requested.is_none_or(|epoch| epoch == snapshot.epoch), "Stale checkpoint");
    let messages = snapshot.restore()?;
    let cursor = digest(&raw);
    if !reserved {
        let (key, _owner) = owner_lock(state, None).await.map_err(unavailable)?;
        if let Some(fence) = &fence {
            returning(state, &key, &snapshot, fence).await?;
        } else {
            match candidate(state, &key).await.map_err(unavailable)? {
                Candidate::Empty => (),
                Candidate::Root(root, false) if root.id.as_str() != id && idle(state, &root).await? => (),
                _ => return Ok(status("pending")),
            }
            anyhow::ensure!(store.get_session(id).await?.is_none(), "Session collision");
        }
        anyhow::ensure!(permitted(requested.is_some()).await, "Sync paused");
        store.stage_neo(id, source, &participant, &raw).await?;
        if requested.is_none() {
            return Ok(json!({"status":"copied","session_id":id,"cursor":cursor,"epoch":snapshot.epoch}));
        }
        anyhow::ensure!(permitted(true).await, "Transfer paused");
        store.request_neo(id, source, &raw).await?;
    }
    let request = format!("{}:{participant}:{cursor}",snapshot.epoch);
    let proof = decision(id, &device.grant(), &request);
    if !witnessed {
        let reply = tokio::time::timeout(std::time::Duration::from_secs(20), async {
            let mut socket = match socket { Some(socket) => socket, None => link::Link::connect(&device).await? };
            anyhow::ensure!(!state.is_retired() && permitted(true).await, "Transfer paused");
            socket.request(id, "release", &request, 4).await
        }).await??;
        if reply["status"] == "superseded" {
            store.decline_neo(id, &participant, &raw).await?;
            return Ok(status("pending"));
        }
        if reply["status"] == "busy" { return Ok(status("busy")); }
        anyhow::ensure!(reply["status"] == "released" && reply["session_id"] == id, "No release proof");
        store.witness_neo(id, &participant, &raw).await?;
    }
    anyhow::ensure!(trusted_history_source(source).await, "Pairing removed");
    let (key, _owner) = owner_lock(state, None).await.map_err(unavailable)?;
    let Ok(_write) = state.inner.neo_transfer.try_write() else { return Ok(status("busy")); };
    let (mut root, prior, skip, receipts) = if let Some(fence) = &fence {
        let (root, skip, receipts) = returning(state, &key, &snapshot, fence).await?;
        (root, None, skip, receipts)
    } else {
        let prior = match candidate(state, &key).await.map_err(unavailable)? {
            Candidate::Root(root, false) if root.id.as_str() != id => Some(root),
            Candidate::Empty => None,
            _ => return Ok(status("pending")),
        };
        let mut root = root_info(state, &key, None).await.map_err(unavailable)?;
        root.id = Id::parse(IdKind::Session, id.to_owned())?;
        root.time.created = snapshot.created;
        (root, prior, 0, snapshot.receipts)
    };
    let _admission = if let Some(old) = prior.as_ref().or_else(|| fence.as_ref().map(|_| &root)) {
        let initializing = state.inner.session_coordinator.prompt_admission_guard(old.id.as_str()).await;
        let guard = crate::execution_activity::admission_guard(state, old.id.as_str()).await;
        if guard.is_none() || !idle(state, old).await? { return Ok(status("busy")); }
        Some((initializing, guard))
    } else { None };
    root.time.updated = crate::now_millis();
    root.extra.insert("neoAppearance".into(), snapshot.appearance);
    anyhow::ensure!(!state.is_retired() && permitted(true).await, "Transfer paused");
    store.install_neo(&key, &root, prior.as_ref(), &messages[skip..], &receipts, fence.as_deref(), &participant, &raw, &proof).await?;
    let event = if fence.is_some() { event_type::SESSION_UPDATED } else { event_type::SESSION_CREATED };
    state.publish(EventPayload::new(event, json!({"sessionID":id,"info":root})));
    Ok(ready(id, snapshot.epoch + 1))
}