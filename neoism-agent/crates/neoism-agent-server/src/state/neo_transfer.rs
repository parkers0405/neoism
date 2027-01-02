//! Both tables deliberately outlive the session. A missing root, stale client,
//! or interrupted import must not remove an affirmative ownership decision.
use super::{conversation_search, int, session_list_index_statement, store_i64, text, SessionInfo, SessionStore, SqlValue};
use neoism_agent_core::MessageWithParts;

pub(super) const FENCES: &str = "CREATE TABLE IF NOT EXISTS neo_fences (
    session_id TEXT PRIMARY KEY, successor TEXT NOT NULL
)";
pub(super) const COPIES: &str = "CREATE TABLE IF NOT EXISTS neo_checkpoints (
    session_id TEXT PRIMARY KEY, source TEXT NOT NULL, participant TEXT NOT NULL,
    snapshot TEXT NOT NULL, released INTEGER NOT NULL DEFAULT 0, requested INTEGER NOT NULL DEFAULT 0
)";

impl SessionStore {
    // requested=2 reserves this exact versioned checkpoint until installation.
    // Old unversioned installed rows can have requested=1, never resume them.
    pub(crate) async fn pending_neo_links(&self) -> anyhow::Result<Vec<(String, String, Option<u64>)>> {
        self.db.fetch_all("SELECT session_id, source, requested, json_extract(snapshot,'$.epoch') AS epoch FROM neo_checkpoints
            WHERE requested = 2 OR (requested = 0 AND released = 0)
            ORDER BY requested DESC LIMIT 4", vec![]).await?.into_iter().map(|row| {
                let requested = if row.get_i64("requested")? == 2 { Some(row.get_i64("epoch")?.try_into()?) } else { None };
                Ok((row.get_str("session_id")?, row.get_str("source")?, requested))
            }).collect()
    }

    pub(crate) async fn request_neo(&self, id: &str, source: &str, snapshot: &str) -> anyhow::Result<()> {
        let n = self.db.execute("UPDATE neo_checkpoints SET requested = 2 WHERE session_id = ? AND source = ? AND snapshot = ? AND released = 0
            AND NOT EXISTS (SELECT 1 FROM neo_checkpoints WHERE requested != 0 AND session_id != ?)
            AND NOT EXISTS (SELECT 1 FROM neo_primary WHERE session_id != ?)", vec![text(id), text(source), text(snapshot), text(id), text(id)]).await?;
        anyhow::ensure!(n == 1, "Different primary or transfer pending");
        Ok(())
    }

    pub(crate) async fn neo_reserved(&self) -> anyhow::Result<bool> {
        Ok(self.db.fetch_optional("SELECT session_id FROM neo_checkpoints WHERE requested = 2 OR
            (requested = 1 AND NOT EXISTS (SELECT 1 FROM neo_primary)) LIMIT 1", vec![]).await?.is_some())
    }

    pub(crate) async fn neo_imported(&self, id: &str) -> anyhow::Result<bool> {
        Ok(self.db.fetch_optional("SELECT session_id FROM neo_checkpoints WHERE session_id = ? AND released = 1", vec![text(id)]).await?.is_some())
    }
    pub(crate) async fn neo_fence(&self, id: &str) -> anyhow::Result<Option<String>> {
        self.db.fetch_optional("SELECT successor FROM neo_fences WHERE session_id = ?", vec![text(id)])
            .await?.map(|row| row.get_str("successor")).transpose()
    }

    pub(crate) async fn neo_fenced(&self, id: &str) -> anyhow::Result<bool> {
        Ok(self.neo_fence(id).await?.is_some())
    }

    pub(crate) async fn fence_neo(&self, id: &str, successor: &str) -> anyhow::Result<bool> {
        self.db.execute("INSERT OR IGNORE INTO neo_fences(session_id, successor) VALUES (?, ?)",
            vec![text(id), text(successor)]).await?;
        Ok(self.neo_fence(id).await?.as_deref() == Some(successor))
    }

    pub(crate) async fn neo_unsettled(&self, id: &str) -> anyhow::Result<bool> {
        if self.queued_prompt_count(id).await? != 0 || self.compaction_queued(id).await? { return Ok(true); }
        Ok(self.db.fetch_optional("SELECT 1 AS busy WHERE
            EXISTS (SELECT 1 FROM session_runs WHERE session_id = ? AND status IN ('running','retry','suspended'))
            OR EXISTS (SELECT 1 FROM session_run_claims WHERE session_id = ?)
            OR EXISTS (SELECT 1 FROM interaction_requests WHERE session_id = ? AND state = 'pending')
            OR EXISTS (SELECT 1 FROM execution_activity WHERE root_session_id = ? AND finished = 0)
            OR EXISTS (SELECT 1 FROM execution_subtasks WHERE root_session_id = ? AND status IN ('running','pending'))
            OR EXISTS (SELECT 1 FROM workflows WHERE active = 1 AND instr(definition_json, ?) > 0)",
            vec![text(id); 6]).await?.is_some())
    }

    pub(crate) async fn neo_receipts(&self, id: &str) -> anyhow::Result<Vec<(String, String)>> {
        self.db.fetch_all("SELECT message_id, digest FROM mobile_prompt_receipts WHERE session_id = ? ORDER BY message_id", vec![text(id)])
            .await?.into_iter().map(|r| Ok((r.get_str("message_id")?, r.get_str("digest")?))).collect()
    }

    pub(crate) async fn neo_copy(&self, id: &str) -> anyhow::Result<Option<(String, String, String, bool, bool)>> {
        self.db.fetch_optional("SELECT participant, snapshot, released, requested, source FROM neo_checkpoints WHERE session_id = ?", vec![text(id)])
            .await?.map(|r| {
                Ok((r.get_str("source")?, r.get_str("participant")?, r.get_str("snapshot")?, r.get_i64("released")? == 1, r.get_i64("requested")? == 2))
            }).transpose()
    }

    pub(crate) async fn stage_neo(&self, id: &str, source: &str, participant: &str, snapshot: &str) -> anyhow::Result<()> {
        // Turso rejects subqueries in an UPSERT's DO UPDATE predicate, even
        // on first contact. Keep the fence check and write in one transaction.
        let _writer = self.db.lock_writer().await;
        let mut connection = self.db.database.connect()?;
        let tx = connection.transaction_with_behavior(turso::transaction::TransactionBehavior::Immediate).await?;
        let inserted = tx.execute("INSERT OR IGNORE INTO neo_checkpoints(session_id, source, participant, snapshot)
            VALUES (?, ?, ?, ?)", vec![text(id), text(source), text(participant), text(snapshot)]).await?;
        if inserted == 0 {
            let changed = tx.execute("UPDATE neo_checkpoints SET source=?, participant=?, snapshot=?, released=0, requested=0
                WHERE session_id=? AND ((requested=0 AND released=0 AND source=? AND participant=?)
                    OR (released=1 AND requested!=2 AND EXISTS (SELECT 1 FROM neo_fences WHERE session_id=?)))",
                vec![text(source), text(participant), text(snapshot), text(id), text(source), text(participant), text(id)]).await?;
            if changed != 1 {
                tx.rollback().await?;
                anyhow::bail!("Conflicting checkpoint");
            }
        }
        tx.commit().await?;
        Ok(())
    }

    pub(crate) async fn decline_neo(&self, id: &str, participant: &str, snapshot: &str) -> anyhow::Result<()> {
        self.db.execute("UPDATE neo_checkpoints SET requested=0 WHERE session_id=? AND participant=? AND snapshot=? AND requested=2 AND released=0",
            vec![text(id), text(participant), text(snapshot)]).await?;
        Ok(())
    }

    pub(crate) async fn witness_neo(&self, id: &str, participant: &str, snapshot: &str) -> anyhow::Result<()> {
        let changed = self.db.execute("UPDATE neo_checkpoints SET released = 1 WHERE session_id = ? AND participant = ? AND snapshot = ? AND requested = 2",
            vec![text(id), text(participant), text(snapshot)]).await?;
        anyhow::ensure!(changed == 1, "Checkpoint changed");
        Ok(())
    }

    // No upserts of session, message, or receipt IDs. A collision rolls back
    // the entire install. Park a prior non-primary root without touching its
    // messages, settings, or ownership of any associated local tasks.
    pub(crate) async fn install_neo(&self, key: &str, info: &SessionInfo, prior: Option<&SessionInfo>,
        messages: &[MessageWithParts], receipts: &[(String, String)], fence: Option<&str>,
        participant: &str, snapshot: &str, proof: &str) -> anyhow::Result<()> {
        let id = info.id.as_str();
        let mut writes: Vec<(String, Vec<SqlValue>)> = Vec::new();
        if let Some(old) = prior {
            let old_id = old.id.as_str();
            writes.push(("INSERT INTO neo_fences(session_id, successor) VALUES (?, 'dormant')".to_owned(), vec![text(old_id)]));
            writes.push(("UPDATE sessions SET info_json = json_remove(info_json, '$.neoOwnerKey')
                WHERE id = ? AND json_extract(info_json, '$.neoOwnerKey') = ?".to_owned(), vec![text(old_id), text(key)]));
        }
        if fence.is_none() {
            writes.push(("INSERT INTO neo_primary(owner_key, session_id) VALUES (?, ?)".to_owned(), vec![text(key), text(id)]));
            writes.push(("INSERT INTO sessions(id, tenant_id, info_json, updated) VALUES (?, 'local', ?, ?)".to_owned(),
                vec![text(id), text(serde_json::to_string(info)?), int(store_i64(info.time.updated))]));
        }
        writes.push(session_list_index_statement(info)?);
        writes.push(conversation_search::dirty_session(id));
        for message in messages {
            let (mid, created) = match &message.info {
                neoism_agent_core::MessageInfo::User(m) => (&m.id, m.time.created),
                neoism_agent_core::MessageInfo::Assistant(m) => (&m.id, m.time.created),
            };
            writes.push(("INSERT INTO messages(id, tenant_id, session_id, message_json, created, position) VALUES (?, 'local', ?, ?, ?, (SELECT COALESCE(MAX(position), -1) + 1 FROM messages WHERE session_id = ?))".to_owned(),
                vec![text(mid.as_str()), text(id), text(serde_json::to_string(message)?), int(store_i64(created)), text(id)]));
        }
        for (mid, digest) in receipts {
            writes.push(("INSERT INTO mobile_prompt_receipts(message_id, session_id, digest) VALUES (?, ?, ?)".to_owned(),
                vec![text(mid), text(id), text(digest)]));
        }
        // The release witness, exact local fence and append are one commit.
        // A late callback can't un-fence a different generation.
        let _writer = self.db.lock_writer().await;
        let mut connection = self.db.database.connect()?;
        let tx = connection.transaction_with_behavior(turso::transaction::TransactionBehavior::Immediate).await?;
        if tx.execute("UPDATE neo_checkpoints SET requested=0, participant=? WHERE session_id=? AND participant=? AND snapshot=? AND released=1 AND requested=2",
            vec![text(proof),text(id),text(participant),text(snapshot)]).await? != 1 {
            tx.rollback().await?;
            anyhow::bail!("Stale ownership witness");
        }
        if let Some(fence) = fence {
            if tx.execute("DELETE FROM neo_fences WHERE session_id=? AND successor=? AND EXISTS (SELECT 1 FROM neo_primary WHERE session_id=? AND owner_key=?)",
                vec![text(id),text(fence),text(id),text(key)]).await? != 1 ||
                tx.execute("UPDATE sessions SET info_json=?, updated=? WHERE id=? AND tenant_id='local' AND json_extract(info_json,'$.neoOwnerKey')=?",
                    vec![text(serde_json::to_string(info)?),int(store_i64(info.time.updated)),text(id),text(key)]).await? != 1 {
                tx.rollback().await?;
                anyhow::bail!("Predecessor changed");
            }
        }
        for (sql, values) in writes { tx.execute(&sql, values).await?; }
        tx.commit().await?;
        Ok(())
    }
}