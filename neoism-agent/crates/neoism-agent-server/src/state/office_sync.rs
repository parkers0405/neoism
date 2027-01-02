//! Only native project chats publish. Inbound transcripts have no FK
//! to sessions, prompts, Cabinet, search, or the execution/event machinery.
use super::{cabinet, decode_json, int, text, AppState, Db, SessionStore};
use anyhow::{ensure, Context, Result};
use neoism_agent_core::{MessageInfo, MessageWithParts, Part};
use neoism_protocol::office_sync::*;
use serde_json::to_string as encode;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashSet};

type Projects = BTreeMap<String, String>;

impl SessionStore {
    pub(crate) async fn office_origin(&self) -> Option<String> {
        let row = self.db.fetch_optional("SELECT origin FROM office_identity WHERE slot=1", vec![]).await.ok()??;
        row.get_str("origin").ok().filter(|s| token(s))
    }

    pub(super) async fn init_office_sync(&self) -> Result<()> {
        if !self.table_has_column("session_cabinet", "appointment").await? {
            self.db
                .execute(
                    "ALTER TABLE session_cabinet ADD COLUMN appointment TEXT NOT NULL DEFAULT ''",
                    vec![],
                )
                .await?;
        }
        // A Governor's execution generation rotates even on profile edits. Never
        // use it as a public identifier, or confuse a reappointment with an edit.
        let mut schema: Vec<_> = [
            "UPDATE session_cabinet SET appointment=lower(hex(randomblob(16))) WHERE appointment=''",
            "CREATE TABLE IF NOT EXISTS office_identity(slot INTEGER PRIMARY KEY, origin TEXT NOT NULL)",
            "INSERT OR IGNORE INTO office_identity VALUES(1,lower(hex(randomblob(16))))",
            "CREATE TABLE IF NOT EXISTS office_sources(appointment TEXT PRIMARY KEY, directory TEXT NOT NULL,
                office TEXT NOT NULL, scan_position INTEGER NOT NULL DEFAULT -1, scan_id TEXT NOT NULL DEFAULT '', ready INTEGER NOT NULL DEFAULT 0)",
            "CREATE TABLE IF NOT EXISTS office_changes(rev INTEGER PRIMARY KEY AUTOINCREMENT,
                appointment TEXT NOT NULL, mid TEXT NOT NULL, UNIQUE(appointment,mid))",
            "CREATE INDEX IF NOT EXISTS office_delta ON office_changes(appointment,rev)",
            "CREATE TABLE IF NOT EXISTS office_sent(appointment TEXT NOT NULL,mid TEXT NOT NULL,PRIMARY KEY(appointment,mid))",
            "CREATE TABLE IF NOT EXISTS office_builds(session_id TEXT PRIMARY KEY, stream TEXT NOT NULL UNIQUE, directory TEXT NOT NULL)",
            "CREATE TABLE IF NOT EXISTS office_acks(peer TEXT NOT NULL,id TEXT NOT NULL,rev INTEGER NOT NULL,digest TEXT NOT NULL,PRIMARY KEY(peer,id))",
            "CREATE TABLE IF NOT EXISTS office_revocations(peer TEXT PRIMARY KEY)",
            "CREATE TABLE IF NOT EXISTS office_replicas(peer TEXT NOT NULL,id TEXT NOT NULL,entry TEXT NOT NULL,
                fingerprint TEXT NOT NULL,PRIMARY KEY(peer,id))",
            "CREATE TABLE IF NOT EXISTS office_records(peer TEXT NOT NULL,id TEXT NOT NULL,mid TEXT NOT NULL,
                created INTEGER NOT NULL,record TEXT NOT NULL,PRIMARY KEY(peer,id,mid))",
            "CREATE INDEX IF NOT EXISTS office_history ON office_records(peer,id,created,mid)",
            "CREATE TABLE IF NOT EXISTS office_commits(peer TEXT NOT NULL,id TEXT NOT NULL,previous INTEGER NOT NULL,
                PRIMARY KEY(peer,id,previous))",
        ].into_iter().map(|sql| (sql.to_owned(), vec![])).collect();
        // Keep only a dirty index, never a second copy of raw messages. This also
        // covers undo, deletes and edits that leave the session clock unchanged.
        for (op, row) in [("insert", "NEW"), ("update", "NEW"), ("delete", "OLD")] {
            schema.push((format!("CREATE TRIGGER IF NOT EXISTS office_build_{op} AFTER {op} ON messages BEGIN
                INSERT OR REPLACE INTO office_changes(appointment,mid)
                SELECT stream,{row}.id FROM office_builds WHERE session_id={row}.session_id AND {row}.tenant_id='local'; END"), vec![]));
            schema.push((format!("CREATE TRIGGER IF NOT EXISTS office_{op} AFTER {op} ON messages BEGIN
                INSERT OR REPLACE INTO office_changes(appointment,mid)
                SELECT c.appointment,{row}.id FROM session_cabinet c JOIN office_sources s ON s.appointment=c.appointment
                WHERE c.session_id={row}.session_id AND c.title_only=0 AND c.tenant='local'; END"), vec![]));
        }
        self.db.execute_transaction(schema).await
    }
}

fn token(s: &str) -> bool {
    (1..=128).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

fn hex(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
}

fn directory<'a>(projects: &'a Projects, office: &Office) -> Result<&'a str> {
    ensure!(
        token(&office.origin_id)
            && token(&office.appointment_id)
            && token(&office.session_id)
            && office.session_id.starts_with("ses_")
            && office.profile.valid()
            && !sensitive(&office.profile.name)
            && !sensitive(&office.profile.responsibility)
            && office.git_repo_key.strip_prefix("git:v1:").is_some_and(hex)
    );
    let mut dirs = projects.iter().filter(|(_, k)| **k == office.git_repo_key);
    let (dir, _) = dirs.next().context("missing project")?;
    ensure!(dirs.next().is_none() && std::path::Path::new(dir).is_absolute());
    Ok(dir)
}

fn same_stream(a: &Office, b: &Office) -> bool {
    a.id() == b.id() && a.kind == b.kind && a.git_repo_key == b.git_repo_key && a.session_id == b.session_id
}

// Opaque position in a compacting index. Old positions remain valid after an
// edit replaces a row. Replay identity is separately bound to the entire page.
fn position(office: &Office, revision: u64) -> Cursor {
    if revision == 0 {
        return Cursor::default();
    }
    let digest = format!("{:x}", Sha256::digest(format!("{}:{revision}", office.id())));
    Cursor { revision, digest }
}

fn sensitive(value: &str) -> bool {
    let lower = value.to_ascii_lowercase();
    crate::neo::visible(value) != value
        || [
            "-----begin ",
            "ghp_",
            "github_pat_",
            "neoism_daemon_token",
            "neoism-daemon-v1.",
            "authorization:",
            "personal access token",
            "refresh_token",
            "access_token",
        ]
        .iter()
        .any(|needle| lower.contains(needle))
        || lower.split_whitespace().any(|s| {
            s.split_once("://")
                .is_some_and(|(_, url)| url.split('/').next().is_some_and(|host| host.contains('@')))
        })
}

fn human_id(mid: &str) -> bool {
    token(mid) && !mid.starts_with("msg_peer_") && !mid.starts_with(crate::workflow::WORKFLOW_WAKE_MESSAGE_PREFIX)
}

fn visible(message: MessageWithParts, office: &Office, mid: &str) -> Option<Record> {
    let session = office.session_id.as_str();
    if !human_id(mid) {
        return None;
    }
    let (role, author, created, updated) = match message.info {
        MessageInfo::User(m)
            if m.session_id.as_str() == session
                && m.id.as_str() == mid
                && m.system.is_none()
                && (office.kind == Kind::Build || m.author.as_deref() != Some(neoism_agent_core::UserMessage::NEO_TASK_AUTHOR)) =>
        {
            (Role::User, m.author, m.time.created, m.time.created)
        }
        MessageInfo::Assistant(m)
            if m.session_id.as_str() == session
                && m.id.as_str() == mid
                && human_id(m.parent_id.as_str())
                && m.error.is_none() =>
        {
            (Role::Assistant, None, m.time.created, m.time.completed?)
        }
        _ => return None,
    };
    let mut body = String::new();
    for part in message.parts {
        match part {
            Part::Compaction(_) => return None,
            Part::Text(t)
                if t.synthetic != Some(true)
                    && t.session_id.as_str() == session
                    && t.message_id.as_str() == mid =>
            {
                if !body.is_empty() {
                    body.push('\n');
                }
                body.push_str(&t.text);
            }
            _ => (),
        }
    }
    if body.trim().is_empty() || sensitive(&body) {
        return None;
    }
    Some(Record {
        message_id: mid.into(),
        role,
        author: author.filter(|s| s.len() <= 256 && !s.contains(char::is_control) && !sensitive(s)),
        text: body,
        created_ms: created.try_into().ok()?,
        updated_ms: updated.max(created).try_into().ok()?,
        deleted: false,
    })
}

impl Db {
    async fn office_message(&self, session: &str, mid: &str) -> Result<Option<MessageWithParts>> {
        let row = self
            .fetch_optional(
                "SELECT message_json FROM messages WHERE session_id=? AND id=? AND tenant_id='local'",
                vec![text(session), text(mid)],
            )
            .await?;
        Ok(row
            .map(|m| m.get_str("message_json"))
            .transpose()?
            .and_then(|raw| serde_json::from_str(&raw).ok()))
    }

    async fn visible_record(&self, office: &Office, mid: &str) -> Result<Option<Record>> {
        let session = office.session_id.as_str();
        let Some(message) = self.office_message(session, mid).await? else {
            return Ok(None);
        };
        if let MessageInfo::Assistant(reply) = &message.info {
            let parent = reply.parent_id.as_str();
            if !self
                .office_message(session, parent)
                .await?
                .and_then(|m| visible(m, office, parent))
                .is_some_and(|r| r.role == Role::User)
            {
                return Ok(None);
            }
        }
        Ok(visible(message, office, mid))
    }

    async fn head(&self, office: &Office) -> Result<Cursor> {
        let rev = self
            .fetch_scalar_i64(
                "SELECT MAX(rev) FROM office_changes WHERE appointment=?",
                vec![text(&office.appointment_id)],
            )
            .await?;
        Ok(position(office, rev.try_into()?))
    }

    async fn bootstrap(&self, office: &Office) -> Result<()> {
        let id = &office.appointment_id;
        // Checkpoint existing history in small transactions. Concurrent changes
        // are already indexed by the triggers; never overwrite their positions.
        for _ in 0..8 {
            let Some(scan) = self
                .fetch_optional(
                    "SELECT scan_position,scan_id FROM office_sources WHERE appointment=? AND ready=0",
                    vec![text(id)],
                )
                .await?
            else {
                break;
            };
            let pos = scan.get_i64("scan_position")?;
            let last = scan.get_str("scan_id")?;
            let rows = self
                .fetch_all(
                    "SELECT id,position FROM messages WHERE session_id=?1 AND tenant_id='local'
                AND position>=?2 AND (position>?2 OR id>?3) ORDER BY position,id LIMIT ?4",
                    vec![text(&office.session_id), int(pos), text(&last), int(MAX_RECORDS as i64)],
                )
                .await?;
            let mut batch = Vec::new();
            let mut end = pos;
            let mut mid = last.clone();
            for row in &rows {
                end = row.get_i64("position")?;
                mid = row.get_str("id")?;
                batch.push((
                    "INSERT OR IGNORE INTO office_changes(appointment,mid) VALUES(?,?)".into(),
                    vec![text(id), text(&mid)],
                ));
            }
            batch.push(("UPDATE office_sources SET scan_position=?, scan_id=?, ready=? WHERE appointment=? AND scan_position=? AND scan_id=?".into(),
                vec![int(end),text(mid),int(i64::from(rows.len()<MAX_RECORDS)),text(id),int(pos),text(last)]));
            self.execute_transaction(batch).await?;
            if rows.len() < MAX_RECORDS {
                break;
            }
        }
        Ok(())
    }

    async fn office_page(&self, office: Office, after: Cursor, head: Cursor) -> Result<Page> {
        let mut page = Page {
            office,
            after,
            cursor: head.clone(),
            more: false,
            records: vec![],
        };
        if page.office.revoked {
            return Ok(page);
        }
        let id = &page.office.appointment_id;
        let rows = self
            .fetch_all(
                "SELECT rev,mid FROM office_changes WHERE appointment=? AND rev>? AND rev<=? ORDER BY rev LIMIT ?",
                vec![
                    text(id),
                    int(page.after.revision as i64),
                    int(head.revision as i64),
                    int(MAX_RECORDS as i64),
                ],
            )
            .await?;
        let overhead = encode(&page)?.len();
        let mut size = overhead;
        let mut sent = Vec::new();
        let mut end = page.after.revision;
        for row in rows {
            let mid = row.get_str("mid")?;
            let rev = row.get_i64("rev")? as u64;
            if mid != " " {
                let mut record = self.visible_record(&page.office, &mid).await?;
                if record
                    .as_ref()
                    .is_some_and(|r| encode(r).is_ok_and(|s| s.len() + overhead + 1 > MAX_PAGE_BYTES))
                {
                    record = None;
                }
                if record.is_none()
                    && self
                        .fetch_optional(
                            "SELECT mid FROM office_sent WHERE appointment=? AND mid=?",
                            vec![text(id), text(&mid)],
                        )
                        .await?
                        .is_some()
                {
                    record = Some(Record {
                        message_id: mid.clone(),
                        role: Role::User,
                        author: None,
                        text: String::new(),
                        created_ms: 0,
                        updated_ms: 0,
                        deleted: true,
                    });
                }
                if let Some(r) = record {
                    size += encode(&r)?.len() + 1;
                    if size > MAX_PAGE_BYTES {
                        break;
                    }
                    if !r.deleted {
                        sent.push((
                            "INSERT OR IGNORE INTO office_sent VALUES(?,?)".into(),
                            vec![text(id), text(mid)],
                        ));
                    }
                    page.records.push(r);
                }
            }
            end = rev;
        }
        ensure!(end > page.after.revision);
        if !sent.is_empty() {
            self.execute_transaction(sent).await?;
        }
        page.cursor = position(&page.office, end);
        page.more = end < head.revision;
        Ok(page)
    }

    async fn replica(&self, peer: &str, dir: &str, office: &Office) -> Result<(Cursor, String)> {
        let origin = self
            .fetch_optional("SELECT origin FROM office_identity WHERE slot=1", vec![])
            .await?
            .context("origin")?;
        ensure!(origin.get_str("origin")? != office.origin_id);
        let Some(row) = self
            .fetch_optional(
                "SELECT entry,fingerprint FROM office_replicas WHERE peer=? AND id=?",
                vec![text(peer), text(office.id())],
            )
            .await?
        else {
            return Ok(Default::default());
        };
        let entry: Entry = decode_json(row.get_str("entry")?)?;
        ensure!(
            entry.directory == dir
                && same_stream(&entry.office, office)
                && (!entry.office.revoked || office.revoked)
        );
        Ok((entry.cursor, row.get_str("fingerprint")?))
    }

    async fn apply_office(&self, peer: &str, dir: String, page: Page) -> Result<Cursor> {
        ensure!(
            page.records.len() <= MAX_RECORDS
                && page.cursor.revision > page.after.revision
                && page.cursor.revision <= i64::MAX as u64
                && hex(&page.cursor.digest)
                && (!page.office.revoked || (!page.more && page.records.is_empty()))
        );
        let json = encode(&page)?;
        ensure!(json.len() <= MAX_PAGE_BYTES);
        let fingerprint = format!("{:x}", Sha256::digest(json.as_bytes()));
        let (current, previous) = self.replica(peer, &dir, &page.office).await?;
        if current == page.cursor {
            ensure!(previous == fingerprint);
            return Ok(current);
        }
        ensure!(current == page.after);
        let id = page.office.id();
        // Every legal successor must claim the same unique predecessor, even
        // when two HTTP requests raced the read. A conflict rolls back ALL writes.
        let mut batch = vec![(
            // A racing revocation must fail the NOT NULL check inside the transaction.
            "INSERT INTO office_commits VALUES((SELECT ?1 WHERE NOT EXISTS (SELECT 1 FROM office_revocations WHERE peer=?1)),?2,?3)".into(),
            vec![text(peer), text(&id), int(current.revision as i64)],
        )];
        let mut seen = HashSet::new();
        for r in &page.records {
            ensure!(
                human_id(&r.message_id)
                    && seen.insert(&r.message_id)
                    && r.created_ms >= 0
                    && r.updated_ms >= r.created_ms
                    && !sensitive(&r.text)
                    && r.author
                        .as_ref()
                        .is_none_or(|s| s.len() <= 256 && !s.contains(char::is_control) && !sensitive(s))
            );
            if r.deleted {
                ensure!(r.text.is_empty());
                batch.push((
                    "DELETE FROM office_records WHERE peer=? AND id=? AND mid=?".into(),
                    vec![text(peer), text(&id), text(&r.message_id)],
                ));
            } else {
                batch.push((
                    "INSERT OR REPLACE INTO office_records VALUES(?,?,?,?,?)".into(),
                    vec![
                        text(peer),
                        text(&id),
                        text(&r.message_id),
                        int(r.created_ms),
                        text(encode(r)?),
                    ],
                ));
            }
        }
        let entry = Entry {
            directory: dir,
            office: page.office,
            cursor: page.cursor,
        };
        batch.push((
            "INSERT OR REPLACE INTO office_replicas VALUES(?,?,?,?)".into(),
            vec![text(peer), text(id), text(encode(&entry)?), text(fingerprint)],
        ));
        self.commit_replica(batch).await?;
        Ok(entry.cursor)
    }

    // A page can be queued behind other Turso writers while the operator
    // disables sync. Re-read consent after acquiring the writer and at commit.
    pub(super) async fn commit_replica(&self, batch: Vec<(String, Vec<super::SqlValue>)>) -> Result<()> {
        let _writer = self.lock_writer().await;
        let mut connection = self.database.connect()?;
        let tx = connection.transaction_with_behavior(turso::transaction::TransactionBehavior::Immediate).await?;
        ensure!(crate::office_sync::master().await == Some(true));
        for (sql, params) in batch {
            tx.execute(&sql, params).await?;
        }
        if crate::office_sync::master().await != Some(true) {
            tx.rollback().await?;
            anyhow::bail!("Sync disabled");
        }
        tx.commit().await?;
        Ok(())
    }

    async fn history(&self, peer: &str, entry: Entry, before: Option<String>) -> Result<Reply> {
        ensure!(!entry.office.revoked && before.as_deref().is_none_or(token));
        let id = entry.office.id();
        let check = || {
            self.fetch_optional(
                "SELECT entry FROM office_replicas WHERE peer=? AND id=?",
                vec![text(peer), text(&id)],
            )
        };
        ensure!(check().await?.context("unknown replica")?.get_str("entry")? == encode(&entry)?);
        let (time, mid) = if let Some(mid) = before {
            let time = self
                .fetch_scalar_i64(
                    "SELECT created FROM office_records WHERE peer=? AND id=? AND mid=?",
                    vec![text(peer), text(&id), text(&mid)],
                )
                .await?;
            (time, mid)
        } else {
            (i64::MAX, "~".into())
        };
        let rows = self.fetch_all("SELECT record FROM office_records WHERE peer=?1 AND id=?2 AND created<=?3 AND (created<?3 OR mid<?4)
            ORDER BY created DESC,mid DESC LIMIT ?5", vec![text(peer),text(&id),int(time),text(mid),int(MAX_RECORDS as i64+1)]).await?;
        let mut records = Vec::new();
        let mut size = 64;
        let mut more = false;
        for row in rows {
            let raw = row.get_str("record")?;
            size += raw.len() + 1;
            if size > MAX_PAGE_BYTES || records.len() == MAX_RECORDS {
                more = true;
                break;
            }
            records.push(decode_json(raw)?);
        }
        ensure!(check().await?.context("missing replica")?.get_str("entry")? == encode(&entry)?);
        records.reverse();
        Ok(Reply::History { records, more })
    }
}

impl AppState {
    pub(crate) async fn office_sync(&self, request: Request) -> Result<Reply> {
        let Request { peer, projects, op } = request;
        ensure!(hex(&peer));
        let store = &self.inner.store;
        let db = &store.db;
        // This operation is internal to the daemon. In particular, no list of
        // source IDs ever comes from the wire protocol. Revocations take
        // precedence even if a saved outgoing entry is temporarily stale.
        if let Operation::NeoSources { peers } = &op {
            ensure!(projects.is_empty() && peers.len() <= 256 && peers.iter().all(|s| hex(s)));
            let mut allowed: HashSet<_> = peers.iter().cloned().collect();
            for row in db.fetch_all("SELECT peer FROM office_revocations", vec![]).await? {
                allowed.remove(&row.get_str("peer")?);
            }
            *store.history_links.write().map_err(|_| anyhow::anyhow!("history links"))? = allowed;
            return Ok(Reply::Acked);
        }
        let revoked = || db.fetch_optional("SELECT peer FROM office_revocations WHERE peer=?", vec![text(&peer)]);
        if !matches!(op, Operation::Revoke) && revoked().await?.is_some() {
            ensure!(matches!(op, Operation::Replicas));
            return Ok(Reply::Replicas { entries: vec![] });
        }
        let result = match op {
            Operation::NeoSources { .. } => unreachable!(),
            Operation::NeoCursor | Operation::NeoExport { .. } | Operation::NeoApply { .. } => {
                use neoism_protocol::all_devices::{Feature, Policy};
                let cfg = neoism_agent_service_api::server_registry::config_directory().join("config.json");
                let content = tokio::fs::read_to_string(cfg).await?;
                ensure!(Policy::from_config(&neoism_protocol::jsonc_edit::parse_config(&content)?).allows(Feature::History));
                // Namespacing prevents a history-only source from ever being
                // used to authorize a leadership transfer or a checkpoint.
                let source = format!("link:{peer}");
                match op {
                    Operation::NeoCursor => Ok(Reply::NeoCursor { cursor: store.neo_history_cursor(&source).await? }),
                    Operation::NeoExport { cursor } => {
                        ensure!(cursor == "initial" || hex(&cursor));
                        let (key, _owner) = crate::neo::owner_lock(self, None).await
                            .map_err(|_| anyhow::anyhow!("Personal Neo unavailable"))?;
                        let body = self.neo_history_export(&key).await?;
                        ensure!(body.len() <= MAX_NEO_HISTORY);
                        let current = format!("{:x}", Sha256::digest(body.as_bytes()));
                        Ok(Reply::NeoExport { body: (current != cursor).then_some(body), cursor: current })
                    }
                    Operation::NeoApply { cursor, body } => {
                        ensure!(body.len() <= MAX_NEO_HISTORY && cursor == format!("{:x}", Sha256::digest(body.as_bytes())));
                        store.save_neo_history(&source, &cursor, &body).await?;
                        Ok(Reply::Acked)
                    }
                    _ => unreachable!(),
                }
            }
            Operation::Revoke => {
                db.execute("INSERT OR IGNORE INTO office_revocations VALUES(?)", vec![text(&peer)])
                    .await?;
                store.history_links.write().map_err(|_| anyhow::anyhow!("history links"))?.remove(&peer);
                db.execute("DELETE FROM neo_history_copies WHERE source=?", vec![text(format!("link:{peer}"))]).await?;
                return Ok(Reply::Acked);
            }
            Operation::Catalog | Operation::ProjectCatalog => Ok(Reply::Catalog {
                entries: self.office_catalog(&projects, matches!(op, Operation::ProjectCatalog)).await?,
            }),
            Operation::Pull { office, after } => {
                let dir = directory(&projects, &office)?;
                let head = self.source_head(dir, &office).await?;
                ensure!(after == position(&office, after.revision) && after.revision < head.revision);
                let page = db.office_page(office, after, head.clone()).await?;
                ensure!(self.source_head(dir, &page.office).await? == head);
                Ok(Reply::Page { page })
            }
            Operation::Ack { office, cursor } => {
                let head = self.source_head(directory(&projects, &office)?, &office).await?;
                ensure!(
                    cursor.revision > 0
                        && cursor.revision <= head.revision
                        && cursor == position(&office, cursor.revision)
                );
                db.commit_replica(vec![(
                    "INSERT INTO office_acks VALUES(?,?,?,?) ON CONFLICT(peer,id) DO UPDATE SET
                    rev=excluded.rev,digest=excluded.digest WHERE excluded.rev>office_acks.rev".into(),
                    vec![
                        text(&peer),
                        text(office.id()),
                        int(cursor.revision as i64),
                        text(cursor.digest),
                    ],
                )])
                .await?;
                Ok(Reply::Acked)
            }
            Operation::Cursor { office } => {
                let dir = directory(&projects, &office)?;
                let (cursor, _) = db.replica(&peer, dir, &office).await?;
                Ok(Reply::Cursor { cursor })
            }
            Operation::Apply { directory: dir, page } => {
                ensure!(directory(&projects, &page.office)? == dir);
                let cursor = db.apply_office(&peer, dir, page).await?;
                Ok(Reply::Cursor { cursor })
            }
            Operation::Replicas => {
                let mut entries = Vec::new();
                for row in db
                    .fetch_all(
                        "SELECT entry FROM office_replicas WHERE peer=? ORDER BY id",
                        vec![text(&peer)],
                    )
                    .await?
                {
                    let entry: Entry = decode_json(row.get_str("entry")?)?;
                    if !entry.office.revoked
                        && directory(&projects, &entry.office).is_ok_and(|d| d == entry.directory)
                    {
                        entries.push(entry);
                    }
                }
                Ok(Reply::Replicas { entries })
            }
            Operation::History { office, cursor, before } => {
                let dir = directory(&projects, &office)?;
                let entry = Entry {
                    directory: dir.into(),
                    office,
                    cursor,
                };
                db.history(&peer, entry, before).await
            }
        }?;
        ensure!(revoked().await?.is_none());
        Ok(result)
    }

    async fn native_build(&self, stream: &str, dir: &str, key: &str) -> Result<Option<Office>> {
        let store = &self.inner.store;
        let Some(row) = store.db.fetch_optional("SELECT b.session_id,i.origin FROM office_builds b
            JOIN sessions s ON s.id=b.session_id CROSS JOIN office_identity i
            WHERE b.stream=? AND b.directory=? AND s.tenant_id='local' AND i.slot=1
            AND NOT EXISTS(SELECT 1 FROM session_cabinet c WHERE c.session_id=b.session_id)",
            vec![text(stream),text(dir)]).await? else { return Ok(None) };
        let session_id = row.get_str("session_id")?;
        let Some(chat) = store.get_session(&session_id).await? else { return Ok(None) };
        if chat.id.as_str() != session_id || chat.directory != dir || chat.parent_id.is_some()
            || chat.workspace_id.is_some() || chat.time.archived.is_some() || chat.is_neo()
            || chat.agent.as_deref() != Some("build")
            || ["hidden", "externalAgent", "neoOwnerKey", "neoTargetWorkspaceId"].iter().any(|k| chat.extra.contains_key(*k))
        { return Ok(None); }
        if chat.extra.contains_key("neoSessionId") {
            // Independent Neo-created roots are scoped to their exact project,
            // unlike subagents. Resolve the persisted personal owner first.
            if chat.extra.get(crate::caller::DIRECTORY_PREFIXES_EXTRA_KEY) != Some(&serde_json::json!([dir]))
                || cabinet::managed(self, &chat).await.is_err() { return Ok(None); }
        } else if cabinet::check(self, &chat).await.is_err() { return Ok(None); }
        let title = chat.title.trim();
        let name = if title.is_empty() || sensitive(title) || title.chars().any(char::is_control) {
            "Build".to_owned()
        } else { title.chars().take(48).collect() };
        Ok(Some(Office {
            origin_id: row.get_str("origin")?, appointment_id: stream.into(), session_id,
            kind: Kind::Build, git_repo_key: key.into(), revoked: false,
            profile: neoism_protocol::agent::Minister { name, responsibility: String::new(), avatar: 1 },
        }))
    }

    async fn native_office(&self, appointment: &str, dir: &str, key: &str) -> Result<Option<Office>> {
        if appointment.starts_with("build_") { return self.native_build(appointment, dir, key).await; }
        let store = &self.inner.store;
        let Some(row) = store.db.fetch_optional("SELECT c.session_id,c.minister,c.governor,i.origin
            FROM session_cabinet c JOIN sessions s ON s.id=c.session_id CROSS JOIN office_identity i
            WHERE c.appointment=? AND c.directory=? AND c.title_only=0 AND c.tenant='local' AND s.tenant_id='local' AND i.slot=1",
            vec![text(appointment),text(dir)]).await? else { return Ok(None) };
        let session_id = row.get_str("session_id")?;
        let Some(chat) = store.get_session(&session_id).await? else {
            return Ok(None);
        };
        if chat.id.as_str() != session_id
            || chat.directory != dir
            || chat.extra.contains_key("hidden")
            || cabinet::check(self, &chat).await.is_err()
        {
            return Ok(None);
        }
        let profile: neoism_protocol::agent::Minister = decode_json(row.get_str("minister")?)?;
        if !profile.valid() || sensitive(&profile.name) || sensitive(&profile.responsibility) {
            return Ok(None);
        }
        Ok(Some(Office {
            origin_id: row.get_str("origin")?,
            appointment_id: appointment.into(),
            session_id,
            kind: if row.get_str("governor")?.is_empty() {
                Kind::Minister
            } else {
                Kind::Governor
            },
            git_repo_key: key.into(),
            profile,
            revoked: false,
        }))
    }

    async fn source_head(&self, dir: &str, office: &Office) -> Result<Cursor> {
        let db = &self.inner.store.db;
        let row = db
            .fetch_optional(
                "SELECT office FROM office_sources WHERE appointment=? AND directory=?",
                vec![text(&office.appointment_id), text(dir)],
            )
            .await?
            .context("unknown source")?;
        ensure!(decode_json::<Office>(row.get_str("office")?)? == *office);
        if !office.revoked {
            ensure!(
                self.native_office(&office.appointment_id, dir, &office.git_repo_key)
                    .await?
                    .as_ref()
                    == Some(office)
            );
        }
        db.head(office).await
    }

    async fn office_catalog(&self, projects: &Projects, builds: bool) -> Result<Vec<Entry>> {
        let db = &self.inner.store.db;
        let mut entries = Vec::new();
        // An inactive generation cannot be resurrected by a later unarchive,
        // unappointment or checkout change. No writes to Cabinet or sessions.
        if builds {
            for dir in projects.keys() {
                db.execute("INSERT OR IGNORE INTO office_builds(session_id,stream,directory)
                    SELECT i.session_id,'build_'||lower(hex(randomblob(16))),i.directory
                    FROM session_list_index i WHERE i.directory=? AND i.parent_id IS NULL
                    AND i.tenant_id='local' AND i.workspace_id IS NULL AND i.archived IS NULL
                    AND json_extract(i.summary_json,'$.agent')='build'
                    AND NOT EXISTS(SELECT 1 FROM session_cabinet c WHERE c.session_id=i.session_id)
                    AND NOT EXISTS(SELECT 1 FROM office_builds b WHERE b.session_id=i.session_id) LIMIT 128",
                    vec![text(dir)]).await?;
            }
        }
        // Include retired sources even after session_cabinet or sessions are
        // deleted. A missing grant never authorizes a tombstone or a new binding.
        let rows = db
            .fetch_all(
                "SELECT appointment,directory FROM office_sources UNION SELECT appointment,directory
            FROM session_cabinet WHERE tenant='local' AND title_only=0 AND appointment!=''
            UNION SELECT stream AS appointment,directory FROM office_builds",
                vec![],
            )
            .await?;
        for row in rows {
            let dir = row.get_str("directory")?;
            let Some(key) = projects.get(&dir) else { continue };
            let id = row.get_str("appointment")?;
            if !builds && id.starts_with("build_") { continue; }
            let old: Option<Office> = db
                .fetch_optional("SELECT office FROM office_sources WHERE appointment=?", vec![text(&id)])
                .await?
                .map(|r| decode_json(r.get_str("office")?))
                .transpose()?;
            let current = self.native_office(&id, &dir, key).await?;
            let office = match (&old, current) {
                (Some(o), _) if o.revoked => o.clone(),
                (Some(o), Some(n)) if same_stream(o, &n) => n,
                (Some(o), _) => Office {
                    revoked: true,
                    ..o.clone()
                },
                (None, Some(n)) => n,
                (None, None) => continue,
            };
            if !directory(projects, &office).is_ok_and(|d| d == dir) {
                continue;
            }
            if old.as_ref() != Some(&office) {
                db.execute_transaction(vec![
                    ("INSERT INTO office_sources(appointment,directory,office) VALUES(?,?,?) ON CONFLICT(appointment)
                        DO UPDATE SET office=excluded.office WHERE office_sources.office=?".into(),
                        vec![text(&id),text(&dir),text(encode(&office)?),text(encode(&old)?)]),
                    ("INSERT OR REPLACE INTO office_changes(appointment,mid) SELECT ?,' ' WHERE changes()=1".into(), vec![text(&id)]),
                ]).await?;
            }
            if office.revoked && office.kind == Kind::Build && old.as_ref() != Some(&office) {
                db.execute("DELETE FROM office_builds WHERE stream=?", vec![text(&id)]).await?;
            }
            if !office.revoked {
                db.bootstrap(&office).await?;
            }
            let cursor = self.source_head(&dir, &office).await?;
            entries.push(Entry {
                directory: dir,
                office,
                cursor,
            });
        }
        Ok(entries)
    }
}
