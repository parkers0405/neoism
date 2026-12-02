//! Checkpoints are private agent state, never client-provided bytes or artifacts.
use super::{
    run_recovery::{fresh_interactive_claim_params, FRESH_INTERACTIVE_CLAIM},
    text, AppState, SqlValue,
};
use crate::tool_composition::background::{Owner, RestartMode, WaitAuthority};
use neoism_agent_composition::MAX_CHECKPOINT_BYTES;
use neoism_agent_core::Id;
use rand::{rngs::OsRng, RngCore};

pub(super) const CREATE_TABLE: &str = "CREATE TABLE IF NOT EXISTS composition_checkpoints (
    session_id TEXT NOT NULL, id TEXT NOT NULL, directory TEXT NOT NULL, snapshot BLOB NOT NULL,
    PRIMARY KEY (session_id, id)
)";

// Storage is the mode discriminator. In particular, even readers with the old
// foreground schema cannot claim a detached snapshot. The mixed-catalog
// detached table is permanently save-only; never migrate its rows into a restartable mode.
pub(super) const CREATE_DETACHED_TABLE: &str = "CREATE TABLE IF NOT EXISTS composition_detached_checkpoints (
    session_id TEXT NOT NULL, id TEXT NOT NULL, directory TEXT NOT NULL, snapshot BLOB NOT NULL,
    PRIMARY KEY (session_id, id)
)";

pub(super) const CREATE_WAIT_CHECKPOINT_TABLE: &str = "CREATE TABLE IF NOT EXISTS composition_detached_wait_checkpoints (
    session_id TEXT NOT NULL, id TEXT NOT NULL, directory TEXT NOT NULL,
    snapshot BLOB NOT NULL, authority TEXT NOT NULL, origin_run TEXT NOT NULL, PRIMARY KEY (session_id, id)
)";

pub(super) const CREATE_SESSION_CHECKPOINT_TABLE: &str = "CREATE TABLE IF NOT EXISTS composition_detached_session_checkpoints (
    session_id TEXT NOT NULL, id TEXT NOT NULL, directory TEXT NOT NULL,
    snapshot BLOB NOT NULL, authority TEXT NOT NULL, origin_run TEXT NOT NULL, PRIMARY KEY (session_id, id)
)";

// One retention budget, including private associated rows that must survive lookup.
pub(super) const HAS_ROOM: &str = "(SELECT COUNT(*) FROM composition_checkpoints WHERE session_id = ?)
    + (SELECT COUNT(*) FROM composition_detached_checkpoints WHERE session_id = ?)
    + (SELECT COUNT(*) FROM composition_detached_wait_checkpoints WHERE session_id = ?)
    + (SELECT COUNT(*) FROM composition_detached_session_checkpoints WHERE session_id = ?)
    + (SELECT COUNT(*) FROM composition_reviewed_intents_v1 WHERE session_id = ?) < 4";

pub(crate) enum Mode<'a> {
    Foreground,
    Detached,
    Restartable { mode: RestartMode, authority: &'a str, origin_run: &'a str },
}

pub(crate) fn ensure_available(state: &AppState) -> Result<(), String> {
    let services = state.services();
    if services.hosted || services.workspace_worker.is_some() {
        return Err("composition checkpoints are supported only on local agent servers".into());
    }
    Ok(())
}

pub(crate) async fn save(
    state: &AppState,
    session_id: &Id,
    directory: &str,
    mode: Mode<'_>,
    bytes: Vec<u8>,
) -> Result<String, String> {
    ensure_available(state)?;
    if bytes.len() > MAX_CHECKPOINT_BYTES {
        return Err("composition checkpoint exceeds the retained snapshot limit".into());
    }
    let mut random = [0; 16];
    OsRng.try_fill_bytes(&mut random).map_err(|_| "could not generate checkpoint ID")?;
    let id = format!("{:032x}", u128::from_be_bytes(random));
    let session = session_id.as_str();
    let (table, authority) = match mode {
        Mode::Foreground => ("composition_checkpoints", None),
        Mode::Detached => ("composition_detached_checkpoints", None),
        Mode::Restartable { mode, authority, origin_run } => (mode.table(), Some((authority, origin_run))),
    };
    let mut params = vec![text(session), text(&id), text(directory), SqlValue::Blob(bytes)];
    let (column, slot) = if let Some((authority, origin_run)) = authority {
        params.extend([text(authority), text(origin_run)]);
        (", authority, origin_run", ", ?, ?")
    } else {
        ("", "")
    };
    params.extend((0..6).map(|_| text(session))); // session existence + five quota counts
    let count = state.inner.store.db.execute(
        &format!("INSERT INTO {table} (session_id, id, directory, snapshot{column})
         SELECT ?, ?, ?, ?{slot} WHERE EXISTS (SELECT 1 FROM sessions WHERE id = ?)
         AND {HAS_ROOM}"),
         params,
    ).await.map_err(|_| "could not save composition checkpoint")?;
    if count != 1 {
        return Err("conversation no longer exists or already has four pending checkpoints".into());
    }
    Ok(id)
}

// Compare the session row and association state again in the deleting statement.
// The fresh-turn claim is also part of the conditional write, not just a prior read.
pub(super) const SESSION_STAMP: &str = "SELECT json_array(s.info_json, s.tenant_id,
    (SELECT workspace_id FROM hosted_chat_sessions WHERE session_id = s.id),
    (SELECT workspace_id FROM hosted_chat_revocations WHERE session_id = s.id),
    (SELECT d.directory FROM hosted_chat_directories d JOIN hosted_chat_sessions h
     ON d.workspace_id = h.workspace_id WHERE h.session_id = s.id)) FROM sessions s WHERE s.id = ?";

pub(crate) async fn take_restartable(
    state: &AppState,
    owner: &Owner,
    authority: &WaitAuthority,
    snapshot: &crate::workspace_runtime::PluginGenerationLease,
    active: &str,
    cancel: &std::sync::atomic::AtomicBool,
    job_cancel: &std::sync::atomic::AtomicBool,
    id: &str,
    limits: &neoism_agent_composition::Limits,
) -> Result<Vec<u8>, String> {
    ensure_available(state)?;
    if !valid_id(id) {
        return Err("invalid composition checkpoint ID".into());
    }
    let session = owner.session.as_str();
    let metadata = authority.metadata(owner);
    let mode = authority.mode();
    let table = mode.table();
    let params = vec![text(session), text(id), text(&owner.directory), text(&metadata), text(active)];
    let db = &state.inner.store.db;
    let unavailable = "restartable background checkpoint unavailable, already claimed, from this turn, or authority changed";
    let row = db.fetch_optional(
        &format!("SELECT snapshot FROM {table} WHERE session_id = ? AND id = ? AND directory = ? AND authority = ? AND origin_run <> ?"),
        params.clone(),
    ).await.map_err(|_| "could not read restartable background checkpoint")?;
    let Some(SqlValue::Blob(bytes)) = row.and_then(|row| row.values.into_iter().next()) else {
        return Err(unavailable.into());
    };
    if bytes.len() > MAX_CHECKPOINT_BYTES {
        return Err("stored composition checkpoint exceeds the retained snapshot limit".into());
    }
    neoism_agent_composition::validate_checkpoint(&bytes, &mode.descriptors(), limits)?;
    let row = db.fetch_optional(SESSION_STAMP, vec![text(session)])
        .await.map_err(|_| "could not verify current conversation state")?;
    let Some(SqlValue::Text(stamp)) = row.and_then(|row| row.values.into_iter().next()) else {
        return Err(unavailable.into());
    };
    if !state.inner.store.fresh_interactive_prompt_claim(session, active).await
        .map_err(|_| "could not verify the interactive turn")?
    {
        return Err(unavailable.into());
    }
    authority.authorize(state, owner, snapshot).await?;
    use std::sync::atomic::Ordering;
    if cancel.load(Ordering::SeqCst) || job_cancel.load(Ordering::SeqCst) || snapshot.is_retiring() || state.is_retired() {
        return Err("background composition handoff cancelled".into());
    }
    let mut params = params;
    params.extend([text(session), text(&stamp)]);
    params.extend(fresh_interactive_claim_params(session, active));
    let deleted = db.execute(
        &format!("DELETE FROM {table}
         WHERE session_id = ? AND id = ? AND directory = ? AND authority = ? AND origin_run <> ?
           AND ({SESSION_STAMP}) = ?
           AND EXISTS ({FRESH_INTERACTIVE_CLAIM})"),
        params,
    ).await.map_err(|_| "could not claim restartable background checkpoint")?;
    if deleted != 1 {
        return Err(unavailable.into());
    }
    Ok(bytes)
}

pub(crate) async fn take(
    state: &AppState,
    session_id: &Id,
    directory: &str,
    id: &str,
    validate: impl FnOnce(&[u8]) -> Result<(), String> + Send,
) -> Result<Vec<u8>, String> {
    ensure_available(state)?;
    if !valid_id(id) {
        return Err("invalid composition checkpoint ID".into());
    }
    let params = vec![text(session_id.as_str()), text(id), text(directory)];
    let db = &state.inner.store.db;
    let row = db.fetch_optional(
        "SELECT snapshot FROM composition_checkpoints WHERE session_id = ? AND id = ? AND directory = ?",
        params.clone(),
    ).await.map_err(|_| "could not read composition checkpoint")?;
    let Some(SqlValue::Blob(bytes)) = row.and_then(|row| row.values.into_iter().next()) else {
        return Err("composition checkpoint unavailable or already consumed".into());
    };
    if bytes.len() > MAX_CHECKPOINT_BYTES {
        return Err("stored composition checkpoint exceeds the retained snapshot limit".into());
    }
    validate(&bytes)?;
    // The read does not authorize dispatch. Only the caller that commits the
    // deletion can use the bytes, even if several callers read the same row.
    let deleted = db.execute(
        "DELETE FROM composition_checkpoints WHERE session_id = ? AND id = ? AND directory = ?",
        params,
    ).await.map_err(|_| "could not claim composition checkpoint")?;
    if deleted != 1 {
        return Err("composition checkpoint unavailable or already consumed".into());
    }
    Ok(bytes)
}

fn valid_id(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Summary {
    pub checkpoint_id: String,
    mode: &'static str,
}

pub(crate) async fn list(
    state: &AppState,
    session_id: &Id,
    directory: &str,
) -> Result<Vec<Summary>, String> {
    ensure_available(state)?;
    let canonical = crate::workspace_runtime::canonical_location(directory);
    let rows = state.inner.store.db.fetch_all(
        "SELECT id, 'foreground' FROM composition_checkpoints WHERE session_id = ? AND directory = ?
         UNION ALL SELECT id, 'saveOnly' FROM composition_detached_checkpoints WHERE session_id = ? AND directory = ?
         UNION ALL SELECT id, 'backgroundWait' FROM composition_detached_wait_checkpoints WHERE session_id = ? AND directory = ?
         UNION ALL SELECT id, 'backgroundSession' FROM composition_detached_session_checkpoints WHERE session_id = ? AND directory = ?
         ORDER BY id LIMIT 4",
        vec![text(session_id.as_str()), text(directory), text(session_id.as_str()), text(canonical.to_string_lossy()),
              text(session_id.as_str()), text(canonical.to_string_lossy()), text(session_id.as_str()), text(canonical.to_string_lossy())],
    ).await.map_err(|_| "could not list composition checkpoints")?;
    rows.into_iter().map(|row| match row.values.as_slice() {
        [SqlValue::Text(id), SqlValue::Text(mode)] if valid_id(id) => Ok(Summary {
            checkpoint_id: id.clone(),
            mode: match mode.as_str() {
                "foreground" => "foreground",
                "saveOnly" => "saveOnly",
                "backgroundWait" => "backgroundWait",
                "backgroundSession" => "backgroundSession",
                _ => return Err("invalid stored composition checkpoint mode".into()),
            },
        }),
        _ => Err("invalid stored composition checkpoint ID".into()),
    }).collect()
}

pub(crate) async fn discard(
    state: &AppState,
    session_id: &Id,
    directory: &str,
    id: &str,
) -> Result<bool, String> {
    ensure_available(state)?;
    if !valid_id(id) {
        return Ok(false);
    }
    let canonical = crate::workspace_runtime::canonical_location(directory);
    state.inner.store.db.execute_transaction_with_results(vec![
        ("DELETE FROM composition_checkpoints WHERE session_id = ? AND id = ? AND directory = ?".into(),
            vec![text(session_id.as_str()), text(id), text(directory)]),
        ("DELETE FROM composition_detached_checkpoints WHERE session_id = ? AND id = ? AND directory = ?".into(),
             vec![text(session_id.as_str()), text(id), text(canonical.to_string_lossy())]),
        ("DELETE FROM composition_detached_wait_checkpoints WHERE session_id = ? AND id = ? AND directory = ?".into(),
             vec![text(session_id.as_str()), text(id), text(canonical.to_string_lossy())]),
        ("DELETE FROM composition_detached_session_checkpoints WHERE session_id = ? AND id = ? AND directory = ?".into(),
             vec![text(session_id.as_str()), text(id), text(canonical.to_string_lossy())]),
    ]).await.map(|deleted| deleted.into_iter().any(|count| count == 1))
        .map_err(|_| "could not discard composition checkpoint".into())
}