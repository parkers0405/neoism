//! A pull moves one confirmed root, never a whole profile. Only the predecessor
//! may release, and only the recipient that saved this exact checkpoint may
//! install. Neither side interprets a timeout as a change of ownership.
mod link;
mod snapshot;
pub(crate) use snapshot::visible;

use super::*;
use sha2::{Digest, Sha256};
use snapshot::Snapshot;
use neoism_agent_core::{Id, IdKind};

const MAX: usize = 512 * 1024;
const PAGE: usize = 320 * 1024;
const MAX_COPY: usize = 32 * 1024 * 1024;

pub(crate) async fn trusted_history_source(source: &str) -> bool {
    hex(source) && config().await.is_ok_and(|v| v["agent"]["all-devices"] == true)
        && link::saved(source).await.is_ok()
}

// Never discover or select peers here. Only refresh an explicitly selected
// standby, or resume the exact pull previously requested by the operator.
pub(crate) fn resume(state: &AppState) {
    if state.services().hosted || state.services().workspace_worker.is_some() { return; }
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
                if !config().await.is_ok_and(|v| v["agent"]["all-devices"] == true) { break; }
                let _ = pull(&state, &id, &source, !requested).await;
                if requested { break; }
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
    Ok(serde_json::from_slice(&tokio::fs::read(path).await?)?)
}

fn hex(s: &str) -> bool { s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()) }
fn digest(s: &str) -> String { format!("{:x}", Sha256::digest(s.as_bytes())) }
fn status(name: &str) -> Value { json!({"status":name,"session_id":null}) }
fn ready(id: &str) -> Value { json!({"status":"ready","session_id":id}) }
fn unavailable(_: ApiError) -> anyhow::Error { anyhow::anyhow!("Personal Neo unavailable") }

pub(super) async fn handle(state: &AppState, id: &str, request: Request) -> Result<Value, ApiError> {
    if Id::parse(IdKind::Session, id.to_owned()).is_err() || request.source.len() > 160
        || !config().await.is_ok_and(|v| v["agent"]["all-devices"] == true) {
        return Ok(status("pending"));
    }
    let result = match request.op.as_str() {
        "saved" if hex(&request.source) => {
            let _ = link::saved(&request.source).await.map_err(|_| ApiError::forbidden("Personal pairing required"))?;
            let Some((_, raw, _)) = state.inner.store.neo_copy(id, &request.source).await? else { return Ok(status("pending")); };
            let mut value: Value = serde_json::from_str(&raw).map_err(|_| ApiError::conflict("Invalid saved conversation"))?;
            value.as_object_mut().map(|v| v.remove("receipts"));
            return Ok(json!({"status":"copied", "session_id":id,"cursor":digest(&raw),"snapshot":value}));
        }
        "pull" | "replicate" if hex(&request.source) => {
            // Keep processing a received release even if the initiating client
            // disconnects. This task cannot execute or resubmit a prompt.
            let state = state.clone();
            let id = id.to_owned();
            tokio::spawn(async move { pull(&state, &id, &request.source, request.op == "replicate").await }).await
                .map_err(|_| ApiError::conflict("Ownership pending"))?
        }
        "checkpoint" | "release" if request.grant.as_deref().is_some_and(hex) =>
            give(state, id, &request).await,
        _ => return Ok(status("pending")),
    };
    Ok(result.unwrap_or_else(|_| status("pending")))
}

async fn idle(state: &AppState, root: &SessionInfo) -> anyhow::Result<bool> {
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
    let (key, _owner) = owner_lock(state, None).await.map_err(unavailable)?;
    let store = &state.inner.store;
    let release = request.op == "release";
    let successor = digest(&format!("{}:{}", request.grant.as_deref().unwrap_or_default(), request.source));
    let proof = || json!({"status":"released","session_id":id});
    if let Some(fence) = store.neo_fence(id).await? {
        return Ok(if release && fence == successor { proof() } else { status("pending") });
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
    let Some((participant, expected)) = request.source.split_once(':') else { return Ok(status("pending")); };
    if !hex(participant) || digest(&raw) != expected { return Ok(status("pending")); }
    if !store.fence_neo(id, &successor).await? { return Ok(status("pending")); }
    Ok(proof())
}

async fn pull(state: &AppState, id: &str, source: &str, replicate: bool) -> anyhow::Result<Value> {
    // Serialize pulls on this recipient, not on a network-wide lease.
    let gate = state.inner.subtask_parent_locks.lock().await.entry("neo:pull".into())
        .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(()))).clone();
    let Ok(_pull) = gate.try_lock() else { return Ok(status("busy")); };
    let store = &state.inner.store;
    let device = link::saved(source).await?;
    let copy = store.neo_copy(id, source).await?;
    if store.neo_fenced(id).await? { return Ok(status("pending")); }
    let (participant, mut raw, released) = copy.unwrap_or_else(|| {
        (digest(&Id::ascending(IdKind::Event).to_string()), String::new(), false)
    });
    if !released {
        let result = tokio::time::timeout(std::time::Duration::from_secs(12), async {
            let mut socket = link::Link::connect(&device).await?;
            if !replicate && !raw.is_empty() {
                {
                    let (_key, _owner) = owner_lock(state, None).await.map_err(unavailable)?;
                    store.request_neo(id, source).await?;
                }
                let reply = socket.request(id, "release", &format!("{participant}:{}", digest(&raw)), 2).await?;
                if reply["status"] == "released" && reply["session_id"] == id { return Ok(None); }
                if reply["status"] == "busy" { return Ok(Some(status("busy"))); }
            }
            let reply = socket.checkpoint(id, &participant).await?;
            if reply["status"] == "busy" { return Ok(Some(status("busy"))); }
            anyhow::ensure!(reply["status"] == "checkpoint" && reply["snapshot"]["id"] == id, "No checkpoint");
            raw = reply["snapshot"].to_string();
            anyhow::ensure!(raw.len() <= MAX_COPY, "Too large");
            let snapshot: Snapshot = serde_json::from_str(&raw)?;
            snapshot.restore()?;
            {
                let (key, _owner) = owner_lock(state, None).await.map_err(unavailable)?;
                match candidate(state, &key).await.map_err(unavailable)? {
                    Candidate::Empty => (),
                    Candidate::Root(root, false) if root.id.as_str() != id && idle(state, &root).await? => (),
                    _ => return Ok(Some(status("pending"))),
                }
                anyhow::ensure!(store.get_session(id).await?.is_none(), "Session collision");
                store.stage_neo(id, source, &participant, &raw).await?;
                if !replicate { store.request_neo(id, source).await?; }
            }
            if replicate { return Ok(Some(json!({"status":"copied","session_id":id,"cursor":digest(&raw)}))); }
            let reply = socket.request(id, "release", &format!("{participant}:{}", digest(&raw)), 4).await?;
            if reply["status"] == "busy" { return Ok(Some(status("busy"))); }
            anyhow::ensure!(reply["status"] == "released" && reply["session_id"] == id, "No release proof");
            Ok::<_, anyhow::Error>(None)
        }).await??;
        if let Some(reply) = result { return Ok(reply); }
        store.witness_neo(id, &participant, &raw).await?;
    }
    let (key, _owner) = owner_lock(state, None).await.map_err(unavailable)?;
    let Ok(_write) = state.inner.neo_transfer.try_write() else { return Ok(status("busy")); };
    let prior = match candidate(state, &key).await.map_err(unavailable)? {
        Candidate::Root(root, true) if root.id.as_str() == id => return Ok(ready(id)),
        Candidate::Root(root, false) if root.id.as_str() != id => Some(root),
        Candidate::Empty => None,
        _ => return Ok(status("pending")),
    };
    let _admission = if let Some(old) = &prior {
        let initializing = state.inner.session_coordinator.prompt_admission_guard(old.id.as_str()).await;
        let guard = crate::execution_activity::admission_guard(state, old.id.as_str()).await;
        if guard.is_none() || !idle(state, old).await? { return Ok(status("busy")); }
        Some((initializing, guard))
    } else { None };
    let snapshot: Snapshot = serde_json::from_str(&raw)?;
    anyhow::ensure!(snapshot.id == id, "Wrong saved session");
    let messages = snapshot.restore()?;
    let mut root = root_info(state, &key, None).await.map_err(unavailable)?;
    root.id = Id::parse(IdKind::Session, id.to_owned())?;
    root.time.created = snapshot.created;
    root.extra.insert("neoAppearance".into(), snapshot.appearance.clone());
    store.install_neo(&key, &root, prior.as_ref(), &messages, &snapshot.receipts).await?;
    state.publish(EventPayload::new(event_type::SESSION_CREATED, json!({"sessionID":id,"info":root})));
    Ok(ready(id))
}