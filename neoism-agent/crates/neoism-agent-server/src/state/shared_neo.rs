//! Host-local confirmation, not a transferable lease. Deliberately independent
//! of session metadata updates, archival, and deletion. Never expires on sleep.
use super::{conversation_search, decode_json, int, session_list_index_statement, store_i64, text, turso_busy_retry, SessionInfo, SessionStore};

pub(super) const CREATE: &str = "CREATE TABLE IF NOT EXISTS neo_primary (
    owner_key TEXT PRIMARY KEY, session_id TEXT NOT NULL UNIQUE
)";

impl SessionStore {
    pub(crate) async fn neo_primary(&self, key: &str) -> anyhow::Result<Option<String>> {
        self.db.fetch_optional("SELECT session_id FROM neo_primary WHERE owner_key = ?", vec![text(key)])
            .await?.map(|row| row.get_str("session_id")).transpose()
    }

    pub(crate) async fn confirm_neo(&self, key: &str, id: &str) -> anyhow::Result<bool> {
        // Never update an existing pin. The unique owner index on sessions
        // arbitrates concurrent first opens, even across AppState instances.
        self.db.execute("INSERT OR IGNORE INTO neo_primary(owner_key, session_id)
            SELECT ?, id FROM sessions WHERE id = ? AND tenant_id = 'local'
            AND json_extract(info_json, '$.neoOwnerKey') = ?", vec![text(key), text(id), text(key)]).await?;
        Ok(self.neo_primary(key).await?.as_deref() == Some(id))
    }

    pub(crate) async fn legacy_neos(&self) -> anyhow::Result<Vec<(SessionInfo, String)>> {
        let rows = self.db.fetch_all("SELECT id, tenant_id, info_json FROM sessions
            WHERE json_extract(info_json, '$.sessionRole') = 'neo'
            AND json_type(info_json, '$.neoOwnerKey') IS NULL", vec![]).await?;
        rows.into_iter().map(|row| {
            let raw = row.get_str("info_json")?;
            let info: SessionInfo = decode_json(raw.clone())?;
            anyhow::ensure!(row.get_str("id")? == info.id.as_str()
                && row.get_str("tenant_id")? == crate::caller::session_tenant(&info), "Inconsistent Neo owner");
            Ok((info, raw))
        }).collect()
    }

    /// Compare and adopt only the row we inspected. Never rewrite a concurrent
    /// model or ownership change. A shared first open commits its pin together
    /// with the root, even if the connection disappears before the response.
    pub(crate) async fn save_neo_root(&self, info: &SessionInfo, previous: Option<String>, primary: Option<&str>) -> anyhow::Result<bool> {
        let id = info.id.as_str();
        let json = serde_json::to_string(info)?;
        let updated = int(store_i64(info.time.updated));
        let (sql, params) = match previous {
            Some(raw) => ("UPDATE sessions SET tenant_id = 'local', info_json = ?, updated = ? WHERE id = ? AND info_json = ?",
                vec![text(json), updated, text(id), text(raw)]),
            None => ("INSERT INTO sessions (id, tenant_id, info_json, updated) VALUES (?, 'local', ?, ?)",
                vec![text(id), text(json), updated]),
        };
        let projection = [session_list_index_statement(info)?, conversation_search::dirty_session(id)];
        let _writer = self.db.lock_writer().await;
        Ok(turso_busy_retry(|| async {
            let mut connection = self.db.database.connect()?;
            let tx = connection.transaction_with_behavior(turso::transaction::TransactionBehavior::Immediate).await?;
            if tx.execute(sql, params.clone()).await? != 1 {
                tx.rollback().await?;
                return Ok(false);
            }
            if let Some(key) = primary {
                tx.execute("INSERT INTO neo_primary(owner_key, session_id) VALUES (?, ?)", vec![text(key), text(id)]).await?;
            }
            for (sql, values) in &projection { tx.execute(sql, values.clone()).await?; }
            tx.commit().await?;
            Ok(true)
        }).await?)
    }
}