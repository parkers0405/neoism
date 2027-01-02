//! Host-only rollback. No session delete events, outbound tombstones, or prompt admission.
use super::{conversation_search, session_list_index_statement, AppState, SessionInfo};
use crate::{caller, error::ApiError, neo, office_sync};
use anyhow::{ensure, Context, Result};
use neoism_agent_core::{MessageInfo, MessageWithParts, Part};
use serde_json::{json, Value};
use turso::Connection;

// Inert, not registered with search, session listing, export, or run recovery.
pub(super) const ARCHIVE: &str = "CREATE TABLE IF NOT EXISTS neo_unsync_archive (
    session_id TEXT NOT NULL, item TEXT NOT NULL, position INTEGER NOT NULL,
    body TEXT NOT NULL, PRIMARY KEY(session_id,item))";
pub(super) const RECEIPTS: &str = "CREATE TABLE IF NOT EXISTS neo_retired_receipts (
    message_id TEXT PRIMARY KEY, session_id TEXT NOT NULL, digest TEXT NOT NULL)";

const OWNERSHIP: &str = "Personal Neo ownership is ambiguous. Check the original host and restore the matching local backup before retrying Unsync.";
const PENDING: &str = "Unfinished Neo handoff. Reconnect the original devices and finish the transfer before turning All Devices off again.";
const WORK: &str = "Transferred Neo has active or linked work. Finish prompts, detach linked tasks and check workflows before retrying Unsync.";
const DIVERGED: &str = "Cannot separate transferred history from local edits. Export the conversation and reconcile it with the original host before retrying Unsync.";

impl AppState {
    pub(crate) async fn unsync_local(&self) -> Result<(), ApiError> {
        let (key, _owner) = neo::owner_lock(self, None).await?;
        let _write = self
            .inner
            .neo_transfer
            .try_write()
            .map_err(|_| ApiError::conflict(WORK))?;
        let store = &self.inner.store;
        let primary = store.neo_primary(&key).await?;
        let _guards = if let Some(id) = &primary {
            let prompt = self
                .inner
                .session_coordinator
                .prompt_admission_guard(id)
                .await;
            let execution = crate::execution_activity::admission_guard(self, id)
                .await
                .ok_or_else(|| ApiError::conflict(OWNERSHIP))?;
            Some((prompt, execution))
        } else {
            None
        };
        self.restore(&key, primary.as_deref()).await.map_err(|error| {
            // Never return database contents, raw snapshots or SQL errors via the bridge.
            let reason = error.to_string();
            ApiError::conflict(match reason.as_str() {
                OWNERSHIP | PENDING | WORK | DIVERGED => reason,
                _ => "Could not verify local storage or settings. Keep All Devices off, check the database and retry Unsync.".into(),
            })
        })
    }

    async fn restore(&self, key: &str, primary: Option<&str>) -> Result<()> {
        let store = &self.inner.store;
        let db = &store.db;
        let _writer = db.lock_writer().await;
        let mut connection = db.database.connect()?;
        let tx = connection
            .transaction_with_behavior(turso::transaction::TransactionBehavior::Immediate)
            .await?;
        // All store reads precede the first mutation, under the immediate writer reservation.
        let result = async {
            ensure!(store.neo_primary(key).await?.as_deref() == primary, OWNERSHIP);
            let root = store.neo_session(key).await?;
            let current = root.as_ref().map(|s| s.id.as_str());
            ensure!(primary.is_none() || primary == current, OWNERSHIP);
            let mut parked = None;
            for row in db.fetch_all("SELECT session_id, successor FROM neo_fences WHERE successor='dormant'", vec![]).await? {
                ensure!(parked.replace(row.get_str("session_id")?).is_none(), OWNERSHIP);
            }
            // An orphaned personal row (missing owner index or parking fence)
            // must not fall through as an empty host and mint another Neo.
            for row in db.fetch_all("SELECT id FROM sessions WHERE tenant_id='local'
                AND json_extract(info_json,'$.sessionScope')='root'
                AND json_extract(info_json,'$.neoOwner')='local-operator'
                AND json_extract(info_json,'$.time.archived') IS NULL", vec![]).await? {
                let id = row.get_str("id")?;
                ensure!(Some(id.as_str()) == current || Some(&id) == parked.as_ref(), OWNERSHIP);
            }
            let mut installed = None;
            for row in db.fetch_all("SELECT session_id,requested,released FROM neo_checkpoints", vec![]).await? {
                let id = row.get_str("session_id")?;
                match (row.get_i64("requested")?, row.get_i64("released")?) {
                    (0, 0) if store.get_session(&id).await?.is_none() => (), // unclaimed standby
                    (0 | 1, 1) if Some(id.as_str()) == primary => installed = Some(id),
                    _ => anyhow::bail!(PENDING),
                }
            }
            // A relay can append to an originally native root. Never treat a released
            // checkpoint alone as evidence that the entire session came from a peer.
            ensure!(parked.is_some() == installed.is_some(), OWNERSHIP);
            if let Some(root) = &root {
                validate_root(&tx, root, Some(key)).await?;
                if installed.is_none() {
                    ensure!(!store.neo_fenced(root.id.as_str()).await?, PENDING);
                }
            }
            if let (Some(old), Some(id), Some(root)) = (&parked, &installed, &root) {
                let mut native = store.get_session(old).await?.context(OWNERSHIP)?;
                ensure!(old != id && native.id.as_str() == old, OWNERSHIP);
                validate_root(&tx, &native, None).await?;
                ensure!(neo::transfer::idle(self, root).await? && neo::transfer::idle(self, &native).await?
                    && store.list_task_sessions(id).await?.is_empty(), WORK);
                let (source, proof, raw, _, _) = store.neo_copy(id).await?.context(OWNERSHIP)?;
                ensure!([source, proof].iter().all(|s| s.len() == 64 && s.bytes().all(|c| c.is_ascii_hexdigit())), OWNERSHIP);
                let snapshot = installed_snapshot(&raw).context(DIVERGED)?;
                ensure!(snapshot.id == *id && snapshot.created == root.time.created, DIVERGED);
                let receipts = store.neo_receipts(id).await?;
                ensure!(snapshot.receipts.iter().all(|r| receipts.binary_search(r).is_ok()), DIVERGED);
                let expected = snapshot.restore().context(DIVERGED)?;
                retire(&tx, root, expected, receipts.len()).await?;

                native.extra.insert("neoOwnerKey".into(), json!(key));
                // install_neo could only park an *unpinned* root. Restore that exact
                // state rather than electing another shared primary on this host.
                ensure!(tx.execute("DELETE FROM neo_primary WHERE owner_key=? AND session_id=?", [key,id]).await? == 1, OWNERSHIP);
                ensure!(tx.execute("UPDATE sessions SET info_json=json_set(info_json,'$.neoOwnerKey',?) WHERE id=? AND tenant_id='local'", [key,old]).await? == 1, OWNERSHIP);
                ensure!(tx.execute("DELETE FROM neo_fences WHERE session_id=? AND successor='dormant'", [old.as_str()]).await? == 1, OWNERSHIP);
                for (sql, args) in [session_list_index_statement(&native)?, conversation_search::dirty_session(old)] {
                    tx.execute(&sql, args).await?;
                }
                validate_root(&tx, &native, Some(key)).await?;
                ensure!(!exists(&tx, "SELECT 1 FROM neo_fences WHERE session_id=?", old).await?
                    && !exists(&tx, "SELECT 1 FROM neo_primary WHERE owner_key=?", key).await?, OWNERSHIP);
            }
            // Keep native publication generations, dirty indexes and revocations.
            for table in ["office_records", "office_replicas", "office_commits", "office_acks", "neo_history_copies", "neo_checkpoints"] {
                tx.execute(&format!("DELETE FROM {table}"), ()).await?;
                ensure!(tx.query(&format!("SELECT 1 FROM {table} LIMIT 1"), ()).await?.next().await?.is_none());
            }
            ensure!(!self.is_retired() && office_sync::master().await == Some(false));
            Ok(())
        }.await;
        if result.is_err() {
            tx.rollback().await?;
            return result;
        }
        tx.commit().await?;
        Ok(())
    }
}

async fn exists(tx: &Connection, sql: &str, id: &str) -> Result<bool> {
    Ok(tx.query(sql, [id]).await?.next().await?.is_some())
}

async fn validate_root(
    tx: &Connection,
    root: &SessionInfo,
    key: Option<&str>,
) -> Result<()> {
    let field = |name: &str| root.extra.get(name).and_then(Value::as_str);
    ensure!(
        root.is_neo()
            && root.agent.as_deref() == Some("neo")
            && root.task_parent_id().is_none()
            && root.workspace_id.is_none()
            && root.time.archived.is_none()
            && !root.extra.contains_key("externalAgent")
            && !root.extra.contains_key("neoSessionId")
            && field("sessionScope") == Some("root")
            && field("neoOwner") == Some(neo::OWNER)
            && field(caller::CREATED_BY_EXTRA_KEY) == Some(neo::OWNER)
            && field(caller::TENANT_EXTRA_KEY) == Some("local"),
        OWNERSHIP
    );
    let mut rows = tx
        .query(
            "SELECT info_json FROM sessions WHERE id=? AND tenant_id='local'",
            [root.id.as_str()],
        )
        .await?;
    let row = rows.next().await?.context(OWNERSHIP)?;
    let saved: SessionInfo = serde_json::from_str(&row.get::<String>(0)?)?;
    ensure!(
        saved.id == root.id
            && saved.extra.get("neoOwnerKey") == key.map(|k| json!(k)).as_ref(),
        OWNERSHIP
    );
    Ok(())
}

fn installed_snapshot(raw: &str) -> Result<neo::transfer::Snapshot> {
    let mut snapshot: Value = serde_json::from_str(raw)?;
    if snapshot.get("epoch").is_none() && snapshot.get("predecessor").is_none() {
        // The pre-relay installer persisted requested=1 and no epoch fields.
        let fields = snapshot.as_object_mut().context(DIVERGED)?;
        fields.insert("epoch".into(), json!(0));
        fields.insert("predecessor".into(), json!(""));
    }
    Ok(serde_json::from_value(snapshot)?)
}

async fn retire(
    tx: &Connection,
    root: &SessionInfo,
    expected: Vec<MessageWithParts>,
    receipts: usize,
) -> Result<()> {
    let id = root.id.as_str();
    for sql in [
        "SELECT 1 FROM session_cabinet WHERE session_id=?",
        "SELECT 1 FROM office_builds WHERE session_id=?",
        "SELECT 1 FROM workflows WHERE instr(definition_json,?)>0",
        "SELECT 1 FROM prompt_queue WHERE session_id=?",
    ] {
        ensure!(!exists(tx, sql, id).await?, WORK);
    }
    let mut rows = tx.query("SELECT id,tenant_id,message_json,position FROM messages WHERE session_id=? ORDER BY position,id", [id]).await?;
    let mut prefix = expected.into_iter();
    let mut suffix = Vec::new();
    while let Some(row) = rows.next().await? {
        let mid = row.get::<String>(0)?;
        let raw = row.get::<String>(2)?;
        let message: MessageWithParts = serde_json::from_str(&raw).context(DIVERGED)?;
        let (actual, session) = match &message.info {
            MessageInfo::User(m) => (&m.id, &m.session_id),
            MessageInfo::Assistant(m) => {
                ensure!(m.time.completed.is_some(), WORK);
                (&m.id, &m.session_id)
            }
        };
        ensure!(
            row.get::<String>(1)? == "local"
                && mid == actual.as_str()
                && session == &root.id,
            DIVERGED
        );
        if let Some(mut imported) = prefix.next() {
            // Snapshot::restore generates a fresh part ID. Every other field,
            // including role, local/history model, text and parent, must match.
            let ([Part::Text(old)], [Part::Text(new)]) =
                (message.parts.as_slice(), imported.parts.as_mut_slice())
            else {
                anyhow::bail!(DIVERGED);
            };
            new.id = old.id.clone();
            ensure!(
                serde_json::from_str::<Value>(&raw)? == serde_json::to_value(imported)?,
                DIVERGED
            );
        } else {
            suffix.push((mid, row.get::<i64>(3)?, raw));
        }
    }
    drop(rows);
    ensure!(prefix.len() == 0, DIVERGED);
    for (mid, position, raw) in suffix {
        ensure!(
            tx.execute(
                "INSERT INTO neo_unsync_archive VALUES(?,?,?,?)",
                (id, mid, position, raw)
            )
            .await?
                == 1
        );
    }
    // Preserve local settings and drafts without retaining a runnable root.
    ensure!(tx.execute("INSERT INTO neo_unsync_archive SELECT id,'session',-1,json_remove(info_json,'$.neoOwnerKey','$.neoAppearance') FROM sessions WHERE id=?", [id]).await? == 1);
    ensure!(tx.execute("INSERT INTO neo_retired_receipts SELECT message_id,session_id,digest FROM mobile_prompt_receipts WHERE session_id=?", [id]).await? as usize == receipts);
    // Never erase a release proof, even when the successor has not yet retried.
    tx.execute(
        "INSERT OR IGNORE INTO neo_fences VALUES(?,'unsynced')",
        [id],
    )
    .await?;
    for (sql, args) in conversation_search::delete_session(id) {
        tx.execute(&sql, args).await?;
    }
    for table in [
        "messages",
        "mobile_prompt_receipts",
        "session_list_index",
        "message_embeddings",
    ] {
        tx.execute(&format!("DELETE FROM {table} WHERE session_id=?"), [id])
            .await?;
    }
    ensure!(
        tx.execute(
            "DELETE FROM sessions WHERE id=? AND tenant_id='local'",
            [id]
        )
        .await?
            == 1,
        OWNERSHIP
    );
    for table in [
        "messages",
        "mobile_prompt_receipts",
        "session_list_index",
        "message_embeddings",
        "conversation_search_docs",
        "conversation_search_dirty",
    ] {
        ensure!(
            !exists(tx, &format!("SELECT 1 FROM {table} WHERE session_id=?"), id).await?
        );
    }
    ensure!(
        !exists(tx, "SELECT 1 FROM sessions WHERE id=?", id).await?
            && exists(tx, "SELECT 1 FROM neo_fences WHERE session_id=?", id).await?,
        OWNERSHIP
    );
    Ok(())
}
