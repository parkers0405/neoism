//! Durable single-destination outbox and peer-bound Build admissions. No prompt,
//! token, host response text or project credentials in the routing tables.
use super::{conversation_search, decode_json, int, session_list_index_statement, store_i64, text, SessionStore};
use crate::device_build::{Dispatch, Receipt};
use anyhow::{ensure, Result};
use neoism_agent_core::SessionInfo;

impl SessionStore {
    pub(crate) async fn device_answer(
        &self,
        sid: &str,
        prompt: &str,
    ) -> Result<Option<neoism_agent_core::MessageInfo>> {
        let row = self
            .db
            .fetch_optional(
                "SELECT message_json FROM messages WHERE session_id=? AND tenant_id='local'
            AND json_extract(message_json,'$.info.parentId')=? ORDER BY position DESC LIMIT 1",
                vec![text(sid), text(prompt)],
            )
            .await?;
        row.map(|r| Ok(decode_json::<neoism_agent_core::MessageWithParts>(r.get_str("message_json")?)?.info))
            .transpose()
    }

    pub(super) async fn init_device_jobs(&self) -> Result<()> {
        self.db.execute_transaction(vec![
            ("CREATE TABLE IF NOT EXISTS device_inbox(peer TEXT NOT NULL, request TEXT NOT NULL, root TEXT NOT NULL,
                fingerprint TEXT NOT NULL, session TEXT NOT NULL UNIQUE, result TEXT, PRIMARY KEY(peer,request))".into(),vec![]),
            ("CREATE TABLE IF NOT EXISTS device_outbox(request TEXT PRIMARY KEY, owner TEXT NOT NULL, target TEXT NOT NULL,
                payload TEXT NOT NULL, done INTEGER NOT NULL DEFAULT 0, notified INTEGER NOT NULL DEFAULT 0, checked INTEGER NOT NULL DEFAULT 0)".into(),vec![]),
            ("CREATE INDEX IF NOT EXISTS device_outstanding ON device_outbox(notified,checked)".into(),vec![]),
            // At startup no submitter from the previous process can still own
            // admission. Never recreate a prompt from a reservation alone.
            ("UPDATE device_inbox SET result=? WHERE result IS NULL AND NOT EXISTS (
                SELECT 1 FROM mobile_prompt_receipts r WHERE r.message_id='msg_device_' || device_inbox.session
                AND r.session_id=device_inbox.session)".into(),vec![text(serde_json::to_string(&crate::device_build::Outcome::Interrupted)?)]),
        ]).await
    }

    pub(crate) async fn admit_device_job(
        &self,
        peer: &str,
        id: &str,
        fingerprint: &str,
        info: &SessionInfo,
    ) -> Result<()> {
        self.db
            .execute_transaction(vec![
                (
                    "INSERT INTO device_inbox(peer,request,root,fingerprint,session) VALUES(?,?,?,?,?)".into(),
                    vec![
                        text(peer),
                        text(id),
                        text(&info.directory),
                        text(fingerprint),
                        text(info.id.as_str()),
                    ],
                ),
                (
                    "INSERT INTO sessions(id,tenant_id,info_json,updated) VALUES(?,?,?,?)".into(),
                    vec![
                        text(info.id.as_str()),
                        text(crate::caller::session_tenant(info)),
                        text(serde_json::to_string(info)?),
                        int(store_i64(info.time.updated)),
                    ],
                ),
                session_list_index_statement(info)?,
                conversation_search::dirty_session(info.id.as_str()),
            ])
            .await
    }

    pub(crate) async fn device_inbox(
        &self,
        peer: &str,
        root: &str,
        id: &str,
        by_session: bool,
    ) -> Result<Option<Receipt>> {
        let column = if by_session { "session" } else { "request" };
        let Some(row) = self.db.fetch_optional(&format!("SELECT session,request,fingerprint,result FROM device_inbox WHERE peer=? AND root=? AND {column}=?"),
            vec![text(peer),text(root),text(id)]).await? else { return Ok(None) };
        Ok(Some(Receipt {
            session_id: row.get_str("session")?,
            request_id: row.get_str("request")?,
            fingerprint: row.get_str("fingerprint")?,
            outcome: row
                .get_opt_str("result")?
                .map(decode_json)
                .transpose()?
                .unwrap_or(crate::device_build::Outcome::Pending),
        }))
    }

    pub(crate) async fn device_finish(&self, r: &Receipt) -> Result<()> {
        ensure!(r.outcome.terminal());
        self.db
            .execute(
                "UPDATE device_inbox SET result=? WHERE session=? AND request=? AND result IS NULL",
                vec![
                    text(serde_json::to_string(&r.outcome)?),
                    text(&r.session_id),
                    text(&r.request_id),
                ],
            )
            .await?;
        Ok(())
    }

    pub(crate) async fn device_reserve(&self, job: &Dispatch) -> Result<bool> {
        Ok(self
            .db
            .execute(
                "INSERT OR IGNORE INTO device_outbox(request,owner,target,payload) VALUES(?,?,?,?)",
                vec![
                    text(&job.id),
                    text(&job.owner),
                    text(&job.target),
                    text(serde_json::to_string(job)?),
                ],
            )
            .await?
            == 1)
    }

    pub(crate) async fn device_dispatch(&self, owner: &str, id: &str) -> Result<Option<Dispatch>> {
        self.db
            .fetch_optional(
                "SELECT payload FROM device_outbox WHERE owner=? AND request=?",
                vec![text(owner), text(id)],
            )
            .await?
            .map(|row| decode_json(row.get_str("payload")?))
            .transpose()
    }

    pub(crate) async fn device_pending(&self) -> Result<Vec<Dispatch>> {
        self.db
            .fetch_all(
                "SELECT payload FROM device_outbox WHERE notified=0 ORDER BY checked,request LIMIT 12",
                vec![],
            )
            .await?
            .into_iter()
            .map(|row| decode_json(row.get_str("payload")?))
            .collect()
    }

    pub(crate) async fn device_checked(&self, job: &Dispatch, notified: bool) -> Result<()> {
        self.db
            .execute(
                "UPDATE device_outbox SET checked=?,notified=? WHERE request=? AND notified=0",
                vec![int(crate::now_millis() as i64), int(notified as i64), text(&job.id)],
            )
            .await?;
        Ok(())
    }

    pub(crate) async fn device_ack(&self, job: &Dispatch, receipt: Receipt) -> Result<Dispatch> {
        ensure!(
            job.id == receipt.request_id
                && job.fingerprint == receipt.fingerprint
                && crate::device_build::valid_session(&receipt.session_id)
        );
        ensure!(job.receipt.as_ref().is_none_or(|r| r.session_id == receipt.session_id));
        let next = Dispatch {
            receipt: Some(receipt.clone()),
            ..job.clone()
        };
        self.db
            .execute(
                "UPDATE device_outbox SET payload=?,done=? WHERE request=? AND done=0 AND payload=?",
                vec![
                    text(serde_json::to_string(&next)?),
                    int(receipt.outcome.terminal() as i64),
                    text(&job.id),
                    text(serde_json::to_string(job)?),
                ],
            )
            .await?;
        self.device_dispatch(&job.owner, &job.id)
            .await?
            .ok_or_else(|| anyhow::anyhow!("missing request"))
    }
}
