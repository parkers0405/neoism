use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use anyhow::Context;
use futures::FutureExt;
use neoism_agent_core::{
    ArtifactInfo, AuditEntry, EventPayload, Id, IdKind, MessageInfo, MessageWithParts,
    PermissionRequestInfo, PermissionRule, PromptRequest, QuestionRequestInfo,
    SessionInfo, SessionStatus, TodoInfo,
};
use neoism_agent_service_api::AgentServices;
use serde::de::DeserializeOwned;
use serde_json::{json, Value};
use tokio::sync::{mpsc, oneshot, Mutex, Notify, RwLock};
use turso::Value as SqlValue;

mod event_bus;
mod live_messages;

pub use event_bus::EventReceiver;
use event_bus::EventBus;

pub(crate) const EVENT_BROADCAST_CAPACITY: usize = 16_384;

#[derive(Clone)]
pub struct AppState {
    pub(crate) inner: Arc<InnerState>,
}

pub(crate) struct InnerState {
    pub(crate) wake_listener: std::sync::OnceLock<std::net::SocketAddr>,
    pub(crate) services: AgentServices,
    pub(crate) store: SessionStore,
    pub(crate) artifact_root: PathBuf,
    pub(crate) provider_service: Arc<dyn neoism_agent_plugin_api::ProviderService>,
    pub(crate) caller_policy: crate::caller::CallerPolicy,
    pub(crate) management_policy: crate::management::ManagementPolicy,
    pub(crate) management_lock: Mutex<()>,
    /// Serializes provider-native identity reconciliation without blocking management.
    pub(crate) external_catalog_import_lock: Mutex<()>,
    /// Per-root gate shared by provider-option discovery/mutation and ACP prompts.
    pub(crate) external_session_locks: Mutex<HashMap<String, Arc<Mutex<()>>>>,
    pub(crate) native_agents: crate::external_agent::native::NativeRegistry,
    pub(crate) utilities: Arc<crate::utility_runtime::UtilityRuntime>,
    pub(crate) workspace_runtimes: crate::workspace_runtime::WorkspaceRuntimeRegistry,
    pub(crate) scoped_plugin_runtimes:
        crate::scoped_plugin_runtime::ScopedPluginRuntimeRegistry,
    pub(crate) workspace_plugin_generations: Mutex<
        HashMap<crate::workspace_runtime::TenantRuntimeKey, (u64, BTreeSet<String>)>,
    >,
    pub(crate) statuses: RwLock<HashMap<String, SessionStatus>>,
    pub(crate) session_coordinator: crate::session_coordinator::SessionCoordinator,
    pub(crate) session_messaging: Mutex<crate::session_messaging::Traffic>,
    pub(crate) direct_prompt: Mutex<std::collections::HashMap<neoism_agent_core::Id, crate::session_messaging::DirectPrompt>>,
    pub(crate) composition_pauses: crate::tool_composition::ActivePauses,
    pub(crate) composition_background: crate::tool_composition::background::BackgroundRuns,
    pub(crate) pending_session_moves:
        Mutex<HashMap<String, crate::session_move::PendingSessionMove>>,
    /// Keyed completion-state mutation locks. The map lock is held only long
    /// enough to clone a child's lock; callers never await storage while
    /// holding it and never acquire the same child lock recursively.
    pub(crate) subtask_completion_locks: Mutex<HashMap<String, Arc<Mutex<()>>>>,
    /// Serializes each parent's list/check/enqueue reconciliation so sibling
    /// completions cannot race through queue dedupe.
    pub(crate) subtask_parent_locks: Mutex<HashMap<String, Arc<Mutex<()>>>>,
    pub(crate) neo_transfer: tokio::sync::RwLock<()>,
    pub(crate) execution_activity_locks: Mutex<HashMap<String, Arc<Mutex<()>>>>,
    pub(crate) execution_owner_id: String,
    pub(crate) background_jobs_revision: std::sync::atomic::AtomicU64,
    execution_lease_control: Arc<ExecutionLeaseControl>,
    execution_lease_handle: std::sync::Mutex<Option<tokio::task::JoinHandle<()>>>,
    pub(crate) permissions: RwLock<HashMap<String, PermissionRequestInfo>>,
    pub(crate) permission_waiters: RwLock<HashMap<String, PermissionPending>>,
    pub(crate) permission_approvals:
        RwLock<HashMap<(String, String), Vec<PermissionRule>>>,
    pub(crate) questions: RwLock<HashMap<String, QuestionRequestInfo>>,
    pub(crate) question_waiters: RwLock<HashMap<String, QuestionPending>>,
    pub(crate) todos: RwLock<HashMap<String, Vec<TodoInfo>>>,
    pub(crate) workflow_workspaces: RwLock<BTreeSet<String>>,
    pub(crate) workflow_reconcile: Mutex<()>,
    pub(crate) workflow_notify: Arc<Notify>,
    pub(crate) workflow_scheduler_started: AtomicBool,
    events: EventBus,
    pub(crate) cabinet_changes: tokio::sync::watch::Sender<()>,
    event_writer: std::sync::Mutex<Option<mpsc::UnboundedSender<EventPayload>>>,
    event_writer_handle: Mutex<Option<tokio::task::JoinHandle<Result<(), String>>>>,
    retired: AtomicBool,
    shutdown_lock: Mutex<Option<String>>,
    /// Shutdown waits for admitted transactional event writes before reopening is safe.
    event_commits: RwLock<()>,
    /// Wire-monotone sequence allocator for broadcast events, seeded from
    /// the durable log's high-water mark so live and replayed events share
    /// one cursor space.
    event_sequence: std::sync::atomic::AtomicU64,
    /// Serializes stamp+broadcast so subscribers observe sequences in
    /// broadcast order.
    event_order: std::sync::Mutex<live_messages::LiveMessages>,
}

struct ExecutionLeaseControl {
    stopping: AtomicBool,
    notify: Notify,
}

impl Drop for InnerState {
    fn drop(&mut self) {
        if let Some(handle) = self.event_writer_handle.get_mut().take() {
            handle.abort();
        }
        if let Ok(handle) = self.execution_lease_handle.get_mut() {
            if let Some(handle) = handle.take() {
                handle.abort();
            }
        }
    }
}

pub(crate) struct PermissionPending {
    pub(crate) request: PermissionRequestInfo,
    pub(crate) cancel: Option<Arc<AtomicBool>>,
    pub(crate) sender: oneshot::Sender<Result<Vec<PermissionRule>, String>>,
}

pub(crate) struct QuestionPending {
    pub(crate) sender: oneshot::Sender<Result<Vec<Vec<String>>, String>>,
}

#[derive(Clone, Debug)]
pub(crate) struct SessionRun {
    pub(crate) id: String,
    pub(crate) started_at: u64,
    pub(crate) cancel: Arc<AtomicBool>,
}

#[derive(Clone, Debug)]
pub(crate) struct SessionListPage {
    pub(crate) items: Vec<SessionInfo>,
    pub(crate) next_cursor: Option<String>,
}

#[derive(Clone, Debug)]
pub(crate) struct SessionListCursor {
    updated: u64,
    id: String,
}

impl SessionListCursor {
    pub(crate) fn decode(value: &str) -> anyhow::Result<Self> {
        let value = value
            .strip_prefix("v1:")
            .context("unsupported session cursor version")?;
        let (updated, id) = value.split_once(':').context("invalid session cursor")?;
        anyhow::ensure!(!id.is_empty(), "invalid session cursor");
        Ok(Self {
            updated: updated
                .parse()
                .context("invalid session cursor timestamp")?,
            id: id.to_string(),
        })
    }

    fn encode(updated: u64, id: &str) -> String {
        format!("v1:{updated}:{id}")
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ExecutionSubtaskRegistration {
    Inserted,
    AlreadyPresent,
    Rejected,
}

mod bookkeeping_recovery;
mod conversation_search;
mod event_retention;
mod event_storage;
mod hosting;
#[cfg(test)]
mod catalog_family_tests;
#[cfg(test)]
mod session_descendant_tests;
#[cfg(test)]
mod event_writer_lifecycle_tests;
#[cfg(test)]
mod run_handoff_tests;
mod run_recovery;
mod reviewed_intents;
#[cfg(feature = "reviewed-store-smoke")]
pub(crate) use reviewed_intents::FirstAssociation;
#[path = "tool_composition_checkpoint.rs"]
pub(crate) mod composition_checkpoints;
#[path = "tool_composition_wait.rs"]
pub(crate) mod composition_wait;
pub(crate) mod cabinet;
mod office_sync;
mod unsync;
mod device_jobs;
mod shared_neo;
mod neo_history;
mod neo_transfer;

#[derive(Clone)]
pub(crate) struct SessionStore {
    db: Db,
    // Refreshed only by the signed local daemon, never restored from a peer
    // message or a previous process. This is not an ownership credential.
    history_links: Arc<std::sync::RwLock<std::collections::HashSet<String>>>,
    persistent: bool,
    _search_worker: Option<Arc<conversation_search::SearchWorker>>,
    _event_compactor: Option<Arc<event_storage::Compactor>>,
    _event_retention: Option<Arc<event_retention::RetentionWorker>>,
}

pub(crate) struct WorkflowEventCheckpoint {
    activation_id: String,
    stream_key: String,
    name: String,
    epoch: i64,
    sequence: i64,
    pub(crate) cursor: Option<String>,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum WorkflowEventAdmission {
    Admitted(String),
    Duplicate,
    /// Stop reading this stream. This covers stale activation/checkpoint or capacity.
    Blocked,
}

pub(crate) struct PendingWorkflowEvent {
    pub(crate) run: crate::workflow::WorkflowRun,
    pub(crate) data: serde_json::Value,
    epoch: i64,
    stream_key: String,
}

fn workflow_event_stream_key(
    projection: &crate::workflow::WorkflowProjection,
    server: &str,
    name: &str,
    binding_digest: &[u8; 32],
) -> anyhow::Result<String> {
    use sha2::{Digest, Sha256};
    Ok(format!("{:x}", Sha256::digest(serde_json::to_vec(&(
        &projection.workspace_root, &projection.source_path, &projection.source_hash,
        server, name, binding_digest,
    ))?)))
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum TenantQueryScope<'a> {
    Tenant(&'a str),
    LocalAll,
}

/// Turso database access shared by the store. Reads may run concurrently,
/// while writes pass through one process-local gate so ordinary in-process
/// contention does not consume the store's bounded busy retry budget.
#[derive(Clone)]
struct Db {
    database: turso::Database,
    write_gate: Arc<Mutex<()>>,
    #[cfg(test)]
    fail_next_assistant_insert: Arc<AtomicBool>,
}

/// A database row represented as column names plus libSQL values.
struct DbRow {
    columns: Arc<Vec<String>>,
    values: Vec<SqlValue>,
}

impl DbRow {
    fn index(&self, name: &str) -> anyhow::Result<usize> {
        self.columns
            .iter()
            .position(|column| column == name)
            .with_context(|| format!("row has no column named `{name}`"))
    }

    fn value(&self, name: &str) -> anyhow::Result<&SqlValue> {
        let index = self.index(name)?;
        self.values
            .get(index)
            .with_context(|| format!("row has no value for column `{name}`"))
    }

    fn get_str(&self, name: &str) -> anyhow::Result<String> {
        match self.value(name)? {
            SqlValue::Text(value) => Ok(value.clone()),
            other => anyhow::bail!("column `{name}` is not text: {other:?}"),
        }
    }

    fn get_opt_str(&self, name: &str) -> anyhow::Result<Option<String>> {
        match self.value(name)? {
            SqlValue::Text(value) => Ok(Some(value.clone())),
            SqlValue::Null => Ok(None),
            other => anyhow::bail!("column `{name}` is not text or null: {other:?}"),
        }
    }

    fn get_i64(&self, name: &str) -> anyhow::Result<i64> {
        match self.value(name)? {
            SqlValue::Integer(value) => Ok(*value),
            other => anyhow::bail!("column `{name}` is not an integer: {other:?}"),
        }
    }

    fn get_opt_i64(&self, name: &str) -> anyhow::Result<Option<i64>> {
        match self.value(name)? {
            SqlValue::Integer(value) => Ok(Some(*value)),
            SqlValue::Null => Ok(None),
            other => {
                anyhow::bail!("column `{name}` is not an integer or null: {other:?}")
            }
        }
    }

    fn get_f64(&self, name: &str) -> anyhow::Result<f64> {
        match self.value(name)? {
            SqlValue::Real(value) => Ok(*value),
            SqlValue::Integer(value) => Ok(*value as f64),
            other => anyhow::bail!("column `{name}` is not numeric: {other:?}"),
        }
    }

    fn i64_at(&self, index: usize) -> anyhow::Result<i64> {
        match self.values.get(index) {
            Some(SqlValue::Integer(value)) => Ok(*value),
            Some(other) => anyhow::bail!("column {index} is not an integer: {other:?}"),
            None => anyhow::bail!("row has no column {index}"),
        }
    }
}

fn text(value: impl Into<String>) -> SqlValue {
    SqlValue::Text(value.into())
}

fn opt_text(value: Option<String>) -> SqlValue {
    value.map(SqlValue::Text).unwrap_or(SqlValue::Null)
}

fn int(value: i64) -> SqlValue {
    SqlValue::Integer(value)
}

/// Visible human queue mutations must not touch internal session_message notes
/// (bind `session_messaging::SYSTEM` for the `?`). Mirrors `is_internal_peer_note`.
const NOT_PEER_NOTE: &str = "COALESCE(json_extract(request_json, '$.system'), '') != ? AND COALESCE(json_extract(request_json, '$.messageId'), '') NOT GLOB 'msg_peer_*'";
const NEOISM_ROOT_INDEX_CONDITION: &str = "COALESCE(json_extract(i.summary_json, '$.sessionRole'), '') != 'neo' AND ((json_extract(i.summary_json, '$.externalAgent') IS NULL AND json_extract(i.summary_json, '$.extra.externalAgent') IS NULL) OR COALESCE(json_extract(i.summary_json, '$.externalAgent.historyState'), json_extract(i.summary_json, '$.extra.externalAgent.historyState')) = 'neoism_only')";

fn session_list_index_statement(
    info: &SessionInfo,
) -> anyhow::Result<(String, Vec<SqlValue>)> {
    let mut extra = BTreeMap::new();
    for key in [crate::caller::TENANT_EXTRA_KEY, "pinned", "sessionRole", "sessionScope", "neoOwner", "neoSessionId"] {
        if let Some(value) = info.extra.get(key) {
            extra.insert(key.to_string(), value.clone());
        }
    }
    if let Some(external) = info.extra.get("externalAgent") {
        // The compact root catalog needs the import state for visibility and
        // native UI labeling, but must not expose opaque provider session IDs.
        let mut summary = serde_json::Map::new();
        for key in [
            "provider",
            "runtime",
            "agent",
            "sourceHost",
            "sourceKey",
            "status",
            "historyState",
            "historyToolEvents",
            "historyIncompleteContent",
        ] {
            if let Some(value) = external.get(key) {
                summary.insert(key.into(), value.clone());
            }
        }
        extra.insert("externalAgent".into(), Value::Object(summary));
    }
    let summary = SessionInfo {
        id: info.id.clone(),
        slug: info.slug.clone(),
        project_id: info.project_id.clone(),
        workspace_id: info.workspace_id.clone(),
        directory: info.directory.clone(),
        path: info.path.clone(),
        parent_id: info.parent_id.clone(),
        title: info.title.clone(),
        agent: info.agent.clone(),
        model: info.model.clone(),
        version: info.version.clone(),
        time: info.time.clone(),
        permission: None,
        extra,
    };
    let summary_json = serde_json::to_string(&summary)?;
    Ok((
        r#"INSERT INTO session_list_index
           (session_id, directory, path, parent_id, title, updated, archived, tenant_id, workspace_id, summary_json)
           VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
           ON CONFLICT(session_id) DO UPDATE SET
             directory = excluded.directory,
             path = excluded.path,
             parent_id = excluded.parent_id,
             title = excluded.title,
             updated = excluded.updated,
             archived = excluded.archived,
             tenant_id = excluded.tenant_id,
             workspace_id = excluded.workspace_id,
             summary_json = excluded.summary_json
           WHERE excluded.updated >= session_list_index.updated"#
            .to_string(),
        vec![
            text(info.id.to_string()),
            text(&info.directory),
            opt_text(info.path.clone()),
            opt_text(info.parent_id.as_ref().map(ToString::to_string)),
            text(&info.title),
            int(store_i64(info.time.updated)),
            info.time.archived.map(int).unwrap_or(SqlValue::Null),
            text(crate::caller::session_tenant(info)),
            opt_text(info.workspace_id.as_ref().map(ToString::to_string)),
            text(summary_json),
        ],
    ))
}

fn session_list_info_from_row(row: &DbRow) -> anyhow::Result<SessionInfo> {
    if let Some(summary) = row
        .get_opt_str("summary_json")?
        .filter(|value| !value.is_empty())
    {
        return decode_json(summary);
    }
    // Legacy sidecars predate compact summary_json. Reconstruct the list
    // contract from indexed columns rather than reopening multi-megabyte
    // canonical conversation blobs on the latency-sensitive sidebar path.
    let session_id = row.get_str("session_id")?;
    let updated = row.get_i64("updated")?.max(0) as u64;
    let mut value = json!({
        "id": session_id,
        "slug": session_id,
        "projectId": "global",
        "directory": row.get_str("directory")?,
        "title": row.get_str("title")?,
        "version": env!("CARGO_PKG_VERSION"),
        "time": {
            "created": updated,
            "updated": updated,
            "archived": row.get_opt_i64("archived")?,
        },
        crate::caller::TENANT_EXTRA_KEY: row.get_str("tenant_id")?,
    });
    let object = value
        .as_object_mut()
        .expect("session list fallback is an object");
    for (key, value) in [
        ("path", row.get_opt_str("path")?),
        ("parentId", row.get_opt_str("parent_id")?),
        ("workspaceId", row.get_opt_str("workspace_id")?),
    ] {
        if let Some(value) = value {
            object.insert(key.to_string(), Value::String(value));
        }
    }
    decode_json(value.to_string())
}

async fn event_statements(
    event: &EventPayload,
    aggregate_id: &str,
    session_id: Option<String>,
    owner_id: Option<&str>,
) -> anyhow::Result<Vec<(String, Vec<SqlValue>)>> {
    let tenant_session_id = session_id.clone();
    let explicit_tenant_id = event
        .properties
        .get("tenantID")
        .and_then(Value::as_str)
        .map(ToOwned::to_owned);
    Ok(vec![
        (
            r#"
            INSERT INTO event_sequences (aggregate_id, seq, owner_id)
            VALUES (?, 0, ?)
            ON CONFLICT(aggregate_id) DO UPDATE SET
                seq = event_sequences.seq + 1,
                owner_id = COALESCE(event_sequences.owner_id, excluded.owner_id)
            "#
            .to_string(),
            vec![
                text(aggregate_id),
                opt_text(owner_id.map(ToOwned::to_owned)),
            ],
        ),
        (
            "INSERT INTO events (seq, event_id, tenant_id, kind, aggregate_id, aggregate_seq, owner_id, session_id, event_json, created) VALUES (?, ?, COALESCE(?, (SELECT tenant_id FROM sessions WHERE id = ?), 'local'), ?, ?, (SELECT seq FROM event_sequences WHERE aggregate_id = ?), ?, ?, ?, ?)".to_string(),
            vec![
                event.sequence.map(|seq| int(seq as i64)).unwrap_or(SqlValue::Null),
                text(event.id.to_string()),
                opt_text(explicit_tenant_id),
                opt_text(tenant_session_id),
                text(event.kind.clone()),
                text(aggregate_id),
                text(aggregate_id),
                opt_text(owner_id.map(ToOwned::to_owned)),
                opt_text(session_id),
                event_storage::encode_event_async(event).await?,
                int(store_i64(crate::now_millis())),
            ],
        ),
    ])
}

fn stored_event_session_id(event: &EventPayload) -> Option<&str> {
    event
        .properties
        .get("sessionID")
        .or_else(|| event.properties.get("sessionId"))
        .or_else(|| event.properties.get("session_id"))
        .and_then(Value::as_str)
}

/// Turso returns `Busy` immediately, so concurrent writers need a bounded retry.
async fn turso_busy_retry<T, F, Fut>(mut op: F) -> Result<T, turso::Error>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<T, turso::Error>>,
{
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    let mut delay = std::time::Duration::from_millis(2);
    loop {
        match op().await {
            Err(error)
                if turso_error_is_busy(&error)
                    && std::time::Instant::now() < deadline =>
            {
                tokio::time::sleep(delay).await;
                delay = (delay * 2).min(std::time::Duration::from_millis(100));
            }
            other => return other,
        }
    }
}

fn turso_error_is_busy(error: &turso::Error) -> bool {
    matches!(error, turso::Error::Busy(_) | turso::Error::BusySnapshot(_)) || {
        let message = error.to_string().to_ascii_lowercase();
        message.contains("locked") || message.contains("busy")
    }
}

impl Db {
    async fn lock_writer(&self) -> tokio::sync::OwnedMutexGuard<()> {
        self.write_gate.clone().lock_owned().await
    }

    async fn execute(&self, sql: &str, params: Vec<SqlValue>) -> anyhow::Result<u64> {
        let _writer = self.lock_writer().await;
        Ok(std::panic::AssertUnwindSafe(turso_busy_retry(|| {
            let params = params.clone();
            async move {
                let conn = self.database.connect()?;
                conn.execute(sql, params).await
            }
        }))
        .catch_unwind()
        .await
        .map_err(|_| anyhow::anyhow!("Saved agent state needs repair; restart Neoism to run recovery. Conversations are preserved."))??)
    }

    async fn fetch_all(
        &self,
        sql: &str,
        params: Vec<SqlValue>,
    ) -> anyhow::Result<Vec<DbRow>> {
        let started = std::time::Instant::now();
        let result = std::panic::AssertUnwindSafe(turso_busy_retry(|| {
            let params = params.clone();
            async move {
                let conn = self.database.connect()?;
                let mut rows = conn.query(sql, params).await?;
                let columns = Arc::new(rows.column_names());
                let mut out = Vec::new();
                while let Some(row) = rows.next().await? {
                    let values = (0..row.column_count())
                        .map(|index| row.get_value(index))
                        .collect::<Result<Vec<_>, _>>()?;
                    out.push(DbRow {
                        columns: columns.clone(),
                        values,
                    });
                }
                Ok(out)
            }
        }))
        .catch_unwind()
        .await
        .map_err(|_| anyhow::anyhow!("Saved agent state needs repair; restart Neoism to run recovery. Conversations are preserved."))?;
        let elapsed = started.elapsed();
        if elapsed >= std::time::Duration::from_millis(250) {
            // Include row stepping and retries, but never bind values or results:
            // these contain conversation text and potentially credentials.
            tracing::warn!(
                target: "neoism_agent::database",
                elapsed_ms = elapsed.as_millis() as u64,
                rows = result.as_ref().map_or(0, |rows| rows.len()),
                failed = result.is_err(),
                sql = %sql.chars().take(512).collect::<String>(),
                "slow agent database read"
            );
        }
        Ok(result?)
    }

    async fn fetch_optional(
        &self,
        sql: &str,
        params: Vec<SqlValue>,
    ) -> anyhow::Result<Option<DbRow>> {
        Ok(self.fetch_all(sql, params).await?.into_iter().next())
    }

    async fn fetch_scalar_i64(
        &self,
        sql: &str,
        params: Vec<SqlValue>,
    ) -> anyhow::Result<i64> {
        self.fetch_optional(sql, params)
            .await?
            .context("query returned no rows")?
            .i64_at(0)
    }

    async fn execute_transaction_with_results(
        &self,
        statements: Vec<(String, Vec<SqlValue>)>,
    ) -> anyhow::Result<Vec<u64>> {
        let _writer = self.lock_writer().await;
        #[cfg(test)]
        if self.fail_next_assistant_insert.load(Ordering::SeqCst) {
            let inserts_assistant = statements.iter().any(|(sql, params)| {
                if !sql.starts_with("INSERT INTO messages ") {
                    return false;
                }
                let Some(SqlValue::Text(message_json)) = params.get(3) else {
                    return false;
                };
                serde_json::from_str::<MessageWithParts>(message_json)
                    .is_ok_and(|message| matches!(message.info, MessageInfo::Assistant(_)))
            });
            if inserts_assistant
                && self.fail_next_assistant_insert.swap(false, Ordering::SeqCst)
            {
                anyhow::bail!("injected assistant insert failure");
            }
        }
        let run = || {
            turso_busy_retry(|| {
                let statements = statements.clone();
                async move {
                    let mut connection = self.database.connect()?;
                    let transaction = connection
                        .transaction_with_behavior(
                            turso::transaction::TransactionBehavior::Immediate,
                        )
                        .await?;
                    let mut results = Vec::with_capacity(statements.len());
                    for (sql, params) in statements {
                        results.push(transaction.execute(&sql, params).await?);
                    }
                    transaction.commit().await?;
                    Ok(results)
                }
            })
        };
        let result = std::panic::AssertUnwindSafe(run()).catch_unwind().await
            .map_err(|_| anyhow::anyhow!("Saved agent state needs repair; restart Neoism to run recovery. Conversations are preserved."))?;
        match result {
            Err(error)
                if conversation_search::is_registry_corruption(&error)
                    && statements
                        .iter()
                        .any(|(sql, _)| sql.contains("conversation_search_docs")) =>
            {
                // A stale pre-format-v2 row in the FTS registry fails every
                // write that touches the index (chat delete returned 500).
                // The index is a rebuildable projection: rebuild, retry once.
                tracing::warn!(%error, "conversation search index corrupt; rebuilding it");
                conversation_search::repair_fts_locked(self).await?;
                Ok(std::panic::AssertUnwindSafe(run()).catch_unwind().await
                    .map_err(|_| anyhow::anyhow!("Saved agent state needs repair; restart Neoism to run recovery. Conversations are preserved."))??)
            }
            result => Ok(result?),
        }
    }

    async fn execute_transaction(
        &self,
        statements: Vec<(String, Vec<SqlValue>)>,
    ) -> anyhow::Result<()> {
        self.execute_transaction_with_results(statements).await?;
        Ok(())
    }
}

#[derive(Clone, Debug)]
pub(crate) struct PersistedEvent {
    pub(crate) seq: i64,
    pub(crate) created: i64,
    pub(crate) payload: EventPayload,
}

impl AppState {
    fn default_runtime_tenant(&self) -> &str {
        self.services()
            .workspace_worker
            .as_ref()
            .map(|worker| worker.tenant_id())
            .unwrap_or("local")
    }

    fn runtime_key_for_request(
        &self,
        tenant_id: &str,
        directory: &str,
    ) -> Result<crate::workspace_runtime::TenantRuntimeKey, String> {
        if let Some(worker) = &self.services().workspace_worker {
            if !self.services().hosted
                || tenant_id != worker.tenant_id()
                || !worker.admits_path(std::path::Path::new(directory))
            {
                return Err("runtime request is outside the worker tenant/root".into());
            }
            return Ok(crate::workspace_runtime::TenantRuntimeKey {
                tenant_id: worker.tenant_id().into(),
                root: worker.root().to_owned(),
            });
        }
        Ok(crate::workspace_runtime::TenantRuntimeKey::new(
            tenant_id, directory,
        ))
    }

    pub(crate) async fn activate_scoped_agent_packages(
        &self,
        directory: &str,
        runtime: neoism_agent_plugin_api::RuntimeScope,
        configured: &BTreeMap<String, neoism_agent_core::PluginConfig>,
        grants: neoism_agent_plugin_api::CapabilityGrants,
    ) -> Result<Arc<neoism_agent_plugin_api::RegistrySnapshot>, String> {
        // Plugin-server launch is not protected by brokered ProcessSpawn grants.
        // Reject before package discovery or factory construction.
        if self.services().shared_control_plane() {
            return Err("native scoped plugins are unavailable on shared control".into());
        }
        if let Some(worker) = &self.services().workspace_worker {
            if !self.services().hosted
                || !worker.admits_path(std::path::Path::new(directory))
            {
                return Err("scoped plugin directory is outside the worker root".into());
            }
            match &runtime {
                neoism_agent_plugin_api::RuntimeScope::Workspace(workspace)
                | neoism_agent_plugin_api::RuntimeScope::Session { workspace, .. } => {
                    if !worker.admits_path(&workspace.root)
                        || (workspace.id != worker.workspace_id()
                            && crate::workspace_runtime::canonical_location(
                                &workspace.id,
                            ) != crate::workspace_runtime::canonical_location(
                                directory,
                            ))
                        || crate::workspace_runtime::canonical_location(directory)
                            != crate::workspace_runtime::canonical_location(
                                &workspace.root.to_string_lossy(),
                            )
                    {
                        return Err(
                            "scoped plugin workspace is outside its admitted directory"
                                .into(),
                        );
                    }
                }
                _ => {
                    if crate::workspace_runtime::canonical_location(directory)
                        != worker.root()
                    {
                        return Err(
                            "ambient worker plugins must use the bound root".into()
                        );
                    }
                }
            }
            if let neoism_agent_plugin_api::RuntimeScope::Session { session_id, .. } =
                &runtime
            {
                let session = self
                    .inner
                    .store
                    .get_session(session_id)
                    .await
                    .map_err(|error| error.to_string())?
                    .ok_or_else(|| "scoped plugin session not found".to_string())?;
                if !crate::caller::worker_session_admitted(worker, &session)
                    || crate::workspace_runtime::canonical_location(directory)
                        != crate::workspace_runtime::canonical_location(
                            &session.directory,
                        )
                    || !crate::caller::native_execution_allowed(
                        &crate::caller::session_execution_policy(
                            self.services(),
                            &session,
                        ),
                    )
                    || !crate::caller::services_allow_session_path(
                        self.services(),
                        &session,
                        std::path::Path::new(directory),
                    )
                {
                    return Err(
                        "scoped plugin session is outside the worker scope".into()
                    );
                }
            }
        }
        self.inner
            .scoped_plugin_runtimes
            .activate_packages(
                directory,
                runtime,
                configured,
                grants,
                Arc::clone(&self.inner.services.executables),
            )
            .await
    }

    pub(crate) async fn deactivate_scoped_agent_packages(
        &self,
        runtime: &neoism_agent_plugin_api::RuntimeScope,
    ) -> Result<(), neoism_agent_plugin_api::PluginRuntimeError> {
        self.inner.scoped_plugin_runtimes.deactivate(runtime).await
    }

    pub(crate) async fn activate_session_agent_packages(
        &self,
        directory: &str,
        session_id: &str,
    ) -> Result<Arc<neoism_agent_plugin_api::RegistrySnapshot>, String> {
        if self.services().shared_control_plane() {
            return Err(
                "native session packages are unavailable on shared control".into()
            );
        }
        self.runtime_key_for_request(self.default_runtime_tenant(), directory)?;
        let config_snapshot = crate::config::snapshot(self.services(), directory)
            .map_err(|error| error.to_string())?;
        let (config, _) =
            neoism_agent_builtins::plugin::config::load_snapshot(&config_snapshot)
                .map_err(|error| error.to_string())?;
        let (configured, _) =
            crate::config::installation_plugin_inputs(&config_snapshot, &config);
        self.activate_scoped_agent_packages(
            directory,
            neoism_agent_plugin_api::RuntimeScope::Session {
                workspace: neoism_agent_plugin_api::WorkspaceIdentity {
                    id: directory.to_string(),
                    root: std::path::PathBuf::from(directory),
                },
                session_id: session_id.to_string(),
            },
            &configured,
            crate::plugins::production_scoped_grants(
                std::sync::Arc::new(crate::plugins::PluginEventPublisher {
                    state: self.clone(),
                }),
                &config,
            ),
        )
        .await
    }

    pub(crate) async fn scoped_plugin_snapshots(
        &self,
        workspace_id: &str,
    ) -> Vec<Arc<neoism_agent_plugin_api::RegistrySnapshot>> {
        self.inner
            .scoped_plugin_runtimes
            .snapshots_for_workspace(workspace_id)
            .await
    }

    pub(crate) async fn put_artifact_blob(
        &self,
        tenant_id: &str,
        artifact_id: &str,
        bytes: &[u8],
    ) -> anyhow::Result<()> {
        if let Some(store) = self.inner.services.artifacts.as_ref() {
            anyhow::ensure!(
                tenant_id == "local"
                    || store.shared()
                    || self
                        .inner
                        .services
                        .workspace_worker
                        .as_ref()
                        .is_some_and(|worker| worker.tenant_id() == tenant_id
                            && worker.validate().is_ok()),
                "hosted artifacts require a shared artifact store"
            );
            store.put(tenant_id, artifact_id, bytes).await?;
            return Ok(());
        }
        anyhow::ensure!(
            tenant_id == "local"
                || self.inner.services.tenant_resolver.is_none()
                || self
                    .inner
                    .services
                    .workspace_worker
                    .as_ref()
                    .is_some_and(|worker| worker.tenant_id() == tenant_id
                        && worker.validate().is_ok()),
            "hosted artifacts require an injected shared artifact store"
        );
        tokio::fs::write(self.inner.artifact_root.join(artifact_id), bytes).await?;
        Ok(())
    }

    pub(crate) async fn get_artifact_blob(
        &self,
        tenant_id: &str,
        artifact_id: &str,
    ) -> anyhow::Result<Option<Vec<u8>>> {
        if let Some(store) = self.inner.services.artifacts.as_ref() {
            return Ok(store.get(tenant_id, artifact_id).await?);
        }
        anyhow::ensure!(
            tenant_id == "local"
                || self.inner.services.tenant_resolver.is_none()
                || self
                    .inner
                    .services
                    .workspace_worker
                    .as_ref()
                    .is_some_and(|worker| worker.tenant_id() == tenant_id
                        && worker.validate().is_ok()),
            "hosted artifacts require an injected shared artifact store"
        );
        match tokio::fs::read(self.inner.artifact_root.join(artifact_id)).await {
            Ok(bytes) => Ok(Some(bytes)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    pub(crate) async fn delete_artifact_blob(
        &self,
        tenant_id: &str,
        artifact_id: &str,
    ) -> anyhow::Result<()> {
        if let Some(store) = self.inner.services.artifacts.as_ref() {
            store.delete(tenant_id, artifact_id).await?;
            return Ok(());
        }
        anyhow::ensure!(
            tenant_id == "local"
                || self.inner.services.tenant_resolver.is_none()
                || self
                    .inner
                    .services
                    .workspace_worker
                    .as_ref()
                    .is_some_and(|worker| worker.tenant_id() == tenant_id
                        && worker.validate().is_ok()),
            "hosted artifacts require an injected shared artifact store"
        );
        match tokio::fs::remove_file(self.inner.artifact_root.join(artifact_id)).await {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error.into()),
        }
    }

    #[cfg(test)]
    pub(crate) fn execution_lease_running(&self) -> bool {
        self.inner
            .execution_lease_handle
            .lock()
            .expect("execution lease handle poisoned")
            .is_some()
    }
    pub async fn open_default(services: AgentServices) -> anyhow::Result<Self> {
        Self::open_default_with_recovery(services, false).await
    }

    /// Open the long-lived HTTP server state without making read-only routes
    /// wait for the durable subtask-outbox scan. The scan still starts
    /// automatically just after the serve loop becomes runnable; direct state
    /// opens retain blocking recovery for deterministic callers and tests.
    pub(crate) async fn open_default_for_server(
        services: AgentServices,
    ) -> anyhow::Result<Self> {
        Self::open_default_with_recovery(services, true).await
    }

    async fn open_default_with_recovery(
        services: AgentServices,
        defer_subtask_recovery: bool,
    ) -> anyhow::Result<Self> {
        let started = crate::perf::now();
        let store_started = crate::perf::now();
        let store = SessionStore::open_default().await?;
        tracing::info!(
            target: "neoism_agent::perf",
            store_open_ms = crate::perf::elapsed_ms(store_started),
            "default session store opened"
        );
        let artifact_root = PathBuf::from(crate::default_state_dir()).join("artifacts");
        let state = Self::from_store_with_recovery(
            store,
            artifact_root,
            services,
            crate::management::ManagementPolicy::from_env(),
            defer_subtask_recovery,
        )
        .await?;
        tracing::info!(
            target: "neoism_agent::perf",
            total_ms = crate::perf::elapsed_ms(started),
            "default app state opened"
        );
        Ok(state)
    }

    pub async fn open_database_with_services(
        path: impl Into<PathBuf>,
        services: AgentServices,
    ) -> anyhow::Result<Self> {
        let path = path.into();
        let artifact_root = path
            .parent()
            .unwrap_or_else(|| std::path::Path::new("."))
            .join("artifacts");
        let store = SessionStore::open(path).await?;
        Self::from_store(
            store,
            artifact_root,
            services,
            crate::management::ManagementPolicy::from_env(),
        )
        .await
    }

    pub async fn open_database_with_services_and_management(
        path: impl Into<PathBuf>,
        services: AgentServices,
        management_policy: crate::management::ManagementPolicy,
    ) -> anyhow::Result<Self> {
        let path = path.into();
        let artifact_root = path
            .parent()
            .unwrap_or_else(|| std::path::Path::new("."))
            .join("artifacts");
        let store = SessionStore::open(path).await?;
        Self::from_store(store, artifact_root, services, management_policy).await
    }

    #[cfg(test)]
    pub(crate) async fn open_database(path: impl Into<PathBuf>) -> anyhow::Result<Self> {
        Self::open_database_with_services(path, crate::standard_services()).await
    }

    async fn from_store(
        store: SessionStore,
        artifact_root: PathBuf,
        services: AgentServices,
        management_policy: crate::management::ManagementPolicy,
    ) -> anyhow::Result<Self> {
        Self::from_store_with_recovery(
            store,
            artifact_root,
            services,
            management_policy,
            false,
        )
        .await
    }

    async fn from_store_with_recovery(
        store: SessionStore,
        artifact_root: PathBuf,
        services: AgentServices,
        management_policy: crate::management::ManagementPolicy,
        defer_subtask_recovery: bool,
    ) -> anyhow::Result<Self> {
        let started = crate::perf::now();
        let services =
            services.with_builtin_mcp(Arc::new(crate::computer_use::ComputerUse));
        tokio::fs::create_dir_all(&artifact_root).await?;
        // Single ordered bus for every event (live deltas + committed edges).
        // Bound retained payloads by both event count and an 8 MiB estimated
        // heap budget; a fixed count cannot bound a full streaming burst.
        // Lagged subscribers disconnect so reconnect recovery reconciles lost
        // transient deltas rather than leaving an incomplete timeline.
        let events = EventBus::new(EVENT_BROADCAST_CAPACITY, 8 * 1024 * 1024);
        let (event_writer, mut event_reader) = mpsc::unbounded_channel();
        let provider_service: Arc<dyn neoism_agent_plugin_api::ProviderService> =
            Arc::new(neoism_agent_builtins::ProviderPlatform::new(
                services.provider_credentials.clone(),
            ));
        let caller_policy = if let Some(worker) = &services.workspace_worker {
            crate::caller::CallerPolicy::for_workspace_worker(
                services.tenant_resolver.clone(),
                worker.clone(),
            )
        } else if services.hosted {
            crate::caller::CallerPolicy::for_hosted(services.tenant_resolver.clone())
        } else {
            crate::caller::CallerPolicy::from_env_with_resolver(
                services.tenant_resolver.clone(),
            )
        };
        let utilities = crate::utility_runtime::UtilityRuntime::new(&services);
        let recovery_started = crate::perf::now();
        let phase_started = crate::perf::now();
        store.prepare_run_recovery().await?;
        let permission_approvals = store.list_permission_approvals().await?;
        tracing::info!(
            target: "neoism_agent::perf",
            phase_ms = crate::perf::elapsed_ms(phase_started),
            "startup permission approvals loaded"
        );
        let phase_started = crate::perf::now();
        let durable_permissions = store.list_pending_permissions().await?;
        tracing::info!(
            target: "neoism_agent::perf",
            phase_ms = crate::perf::elapsed_ms(phase_started),
            "startup pending permissions loaded"
        );
        let phase_started = crate::perf::now();
        let durable_questions = store.list_pending_questions().await?;
        tracing::info!(
            target: "neoism_agent::perf",
            phase_ms = crate::perf::elapsed_ms(phase_started),
            "startup pending questions loaded"
        );
        let phase_started = crate::perf::now();
        store.interrupt_stale_runs().await?;
        tracing::info!(
            target: "neoism_agent::perf",
            phase_ms = crate::perf::elapsed_ms(phase_started),
            "startup stale runs interrupted"
        );
        let phase_started = crate::perf::now();
        let event_sequence_seed = store.latest_event_sequence().await?;
        tracing::info!(
            target: "neoism_agent::perf",
            phase_ms = crate::perf::elapsed_ms(phase_started),
            "startup event sequence loaded"
        );
        let execution_owner_id = Id::ascending(IdKind::Event).to_string();
        let execution_lease_control = Arc::new(ExecutionLeaseControl {
            stopping: AtomicBool::new(false),
            notify: Notify::new(),
        });
        let phase_started = crate::perf::now();
        store
            .heartbeat_execution_owner(&execution_owner_id, crate::now_millis())
            .await?;
        tracing::info!(
            target: "neoism_agent::perf",
            phase_ms = crate::perf::elapsed_ms(phase_started),
            "startup execution owner registered"
        );
        tracing::info!(
            target: "neoism_agent::perf",
            recovery_ms = crate::perf::elapsed_ms(recovery_started),
            "startup recovery state loaded"
        );
        let state = Self {
            inner: Arc::new(InnerState {
                services,
                store,
                artifact_root,
                provider_service,
                caller_policy,
                wake_listener: Default::default(),
                management_policy,
                management_lock: Mutex::new(()),
                external_catalog_import_lock: Mutex::new(()),
                external_session_locks: Mutex::new(HashMap::new()),
                native_agents: Default::default(),
                utilities,
                workspace_runtimes: Default::default(),
                scoped_plugin_runtimes: Default::default(),
                workspace_plugin_generations: Mutex::new(HashMap::new()),
                statuses: RwLock::new(HashMap::new()),
                session_coordinator: Default::default(),
                session_messaging: Default::default(),
                direct_prompt: Default::default(),
                composition_pauses: Default::default(),
                composition_background: Default::default(),
                pending_session_moves: Mutex::new(HashMap::new()),
                subtask_completion_locks: Mutex::new(HashMap::new()),
                subtask_parent_locks: Mutex::new(HashMap::new()),
                neo_transfer: tokio::sync::RwLock::new(()),
                execution_activity_locks: Mutex::new(HashMap::new()),
                execution_owner_id,
                background_jobs_revision: std::sync::atomic::AtomicU64::new(0),
                execution_lease_control: execution_lease_control.clone(),
                execution_lease_handle: std::sync::Mutex::new(None),
                permissions: RwLock::new(
                    durable_permissions
                        .into_iter()
                        .map(|request| (request.id.clone(), request))
                        .collect(),
                ),
                permission_waiters: RwLock::new(HashMap::new()),
                permission_approvals: RwLock::new(permission_approvals),
                questions: RwLock::new(
                    durable_questions
                        .into_iter()
                        .map(|request| (request.id.clone(), request))
                        .collect(),
                ),
                question_waiters: RwLock::new(HashMap::new()),
                todos: RwLock::new(HashMap::new()),
                workflow_workspaces: RwLock::new(BTreeSet::new()),
                workflow_reconcile: Mutex::new(()),
                workflow_notify: Arc::new(Notify::new()),
                workflow_scheduler_started: AtomicBool::new(false),
                events,
                cabinet_changes: tokio::sync::watch::channel(()).0,
                event_writer: std::sync::Mutex::new(Some(event_writer)),
                event_writer_handle: Mutex::new(None),
                retired: AtomicBool::new(false),
                shutdown_lock: Mutex::new(None),
                event_commits: RwLock::new(()),
                event_sequence: std::sync::atomic::AtomicU64::new(event_sequence_seed),
                event_order: std::sync::Mutex::new(live_messages::LiveMessages::default()),
            }),
        };
        let weak_state = Arc::downgrade(&state.inner);
        let lease_control = execution_lease_control;
        let lease_handle = tokio::spawn(async move {
            loop {
                if lease_control.stopping.load(Ordering::SeqCst) {
                    break;
                }
                let Some(inner) = weak_state.upgrade() else {
                    break;
                };
                let now = crate::now_millis();
                let store = inner.store.clone();
                let owner_id = inner.execution_owner_id.clone();
                drop(inner);
                if let Err(error) = store.heartbeat_execution_owner(&owner_id, now).await
                {
                    tracing::warn!(%error, "failed to heartbeat execution activity owner");
                }
                let mut repaired = std::collections::HashSet::new();
                match store.reconcile_stale_execution_segment_roots(now.saturating_sub(15_000), &owner_id).await {
                    Ok(roots) => repaired.extend(roots),
                    Err(error) => tracing::warn!(%error, "failed to reconcile stale execution activity segments"),
                }
                match store.reconcile_stale_execution_subtask_roots(now.saturating_sub(15_000), &owner_id).await {
                    Ok(roots) => repaired.extend(roots),
                    Err(error) => tracing::warn!(%error, "failed to reconcile stale execution subtask owners"),
                }
                if !repaired.is_empty() {
                    if let Some(inner) = weak_state.upgrade() {
                        let state = AppState { inner };
                        for root in repaired {
                            crate::execution_activity::finish_if_quiescent(&state, &root).await;
                            crate::execution_activity::publish_snapshot(&state, &root).await;
                        }
                    }
                }
                tokio::select! {
                    _ = tokio::time::sleep(std::time::Duration::from_secs(5)) => {},
                    _ = lease_control.notify.notified() => {},
                }
            }
        });
        *state
            .inner
            .execution_lease_handle
            .lock()
            .expect("execution lease handle poisoned") = Some(lease_handle);
        let durable_store = state.inner.store.clone();
        let durable_state = Arc::downgrade(&state.inner);
        let writer_handle = tokio::spawn(async move {
            let mut failure = None;
            // Persistence only. Delivery happens synchronously in `publish` so
            // subscribers receive every event in publish order — a committed
            // part snapshot must never lag behind live deltas published after
            // it (out-of-order reasoning/tool rows in streaming timelines).
            while let Some(event) = event_reader.recv().await {
                match durable_store.append_event(&event).await {
                    Ok(()) => {
                        let tenant_id = durable_store
                            .tenant_for_event(&event)
                            .await
                            .unwrap_or_else(|_| "local".to_string());
                        // Never retain the state (and its sender) while waiting
                        // for the next event or doing durable IO.
                        let runtimes = if let Some(inner) = durable_state.upgrade() {
                            inner.workspace_runtimes.runtimes().await
                        } else {
                            Vec::new()
                        };
                        for runtime in runtimes {
                            if runtime.tenant_id == tenant_id {
                                crate::plugin::publish_event(&runtime.snapshot(), &event);
                            }
                        }
                    }
                    Err(error) => {
                        tracing::error!(event = %event.kind, %error, "failed to durably commit event");
                        failure.get_or_insert_with(|| error.to_string());
                    }
                }
            }
            failure.map_or(Ok(()), Err)
        });
        *state.inner.event_writer_handle.lock().await = Some(writer_handle);
        let resume_started = crate::perf::now();
        let phase_started = crate::perf::now();
        crate::device_build::resume(&state);
        if let Err(error) = crate::session_queue::resume_prompt_queues(state.clone()).await {
            tracing::warn!(%error, "Saved prompts could not be resumed; agent remains available");
        }
        if let Err(error) =
            crate::external_agent::reconcile_interrupted_nested_sessions(&state).await
        {
            tracing::warn!(%error, "failed to reconcile interrupted ACP nested tasks");
        }
        tracing::info!(
            target: "neoism_agent::perf",
            phase_ms = crate::perf::elapsed_ms(phase_started),
            "startup prompt queues resumed"
        );
        if defer_subtask_recovery {
            let recovery_state = state.clone();
            tokio::spawn(async move {
                // Let health and the first catalog request win scheduling and
                // database access. This compatibility scan can touch years of
                // session metadata, but it does not affect catalog validity.
                tokio::time::sleep(std::time::Duration::from_millis(250)).await;
                let phase_started = crate::perf::now();
                crate::session_actions::resume_pending_subtask_completions(
                    &recovery_state,
                )
                .await;
                tracing::info!(
                    target: "neoism_agent::perf",
                    phase_ms = crate::perf::elapsed_ms(phase_started),
                    "deferred startup subtask completions resumed"
                );
            });
        } else {
            let phase_started = crate::perf::now();
            crate::session_actions::resume_pending_subtask_completions(&state).await;
            tracing::info!(
                target: "neoism_agent::perf",
                phase_ms = crate::perf::elapsed_ms(phase_started),
                "startup subtask completions resumed"
            );
        }
        tracing::info!(
            target: "neoism_agent::perf",
            resume_ms = crate::perf::elapsed_ms(resume_started),
            total_ms = crate::perf::elapsed_ms(started),
            "startup queues resumed"
        );
        Ok(state)
    }

    pub fn services(&self) -> &AgentServices {
        &self.inner.services
    }

    pub(crate) fn is_retired(&self) -> bool {
        self.inner.retired.load(Ordering::SeqCst)
    }

    pub(crate) fn begin_shutdown(&self) {
        self.inner.retired.store(true, Ordering::SeqCst);
    }

    pub(crate) fn management_enabled(&self) -> bool {
        self.inner.management_policy.is_enabled()
    }

    pub(crate) fn start_session_list_backfill(&self) {
        let store = self.inner.store.clone();
        tokio::spawn(async move {
            // Yield the launch path completely: the HTTP serve loop and first
            // interactive requests get priority over legacy index hydration.
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            loop {
                match store.backfill_session_list_index().await {
                    Ok(()) => break,
                    Err(error) => {
                        tracing::warn!(%error, "session list index backfill retrying");
                        tokio::time::sleep(std::time::Duration::from_secs(5)).await;
                    }
                }
            }
        });
    }

    pub(crate) async fn plugin_snapshot(
        &self,
        directory: &str,
    ) -> crate::workspace_runtime::PluginGenerationLease {
        self.try_plugin_snapshot_for_tenant(self.default_runtime_tenant(), directory)
            .await
            .unwrap_or_else(|error| {
                tracing::error!(%error, %directory, "failed to construct plugin generation");
                crate::workspace_runtime::closed_snapshot()
            })
    }

    pub(crate) async fn try_plugin_snapshot_for_tenant(
        &self,
        tenant_id: &str,
        directory: &str,
    ) -> Result<crate::workspace_runtime::PluginGenerationLease, String> {
        let key = self.runtime_key_for_request(tenant_id, directory)?;
        let root = key.root.to_string_lossy();
        let instance_scopes =
            tenant_id == "local" || self.services().workspace_worker.is_some();
        let generation = if instance_scopes {
            if let Some(generation) = crate::workspace_runtime::active_generation(&root) {
                generation
            } else {
                self.try_workspace_runtime_for_tenant(tenant_id, &root)
                    .await?
                    .snapshot()
            }
        } else {
            self.try_workspace_runtime_for_tenant(tenant_id, &root)
                .await?
                .snapshot()
        };
        if instance_scopes && !self.services().shared_control_plane() {
            Ok(generation.with_lower_priority_scopes(
                self.inner.scoped_plugin_runtimes.ambient_snapshots().await,
            ))
        } else {
            Ok(generation)
        }
    }

    pub(crate) async fn plugin_snapshot_for_session(
        &self,
        directory: &str,
        session_id: &str,
    ) -> crate::workspace_runtime::PluginGenerationLease {
        self.try_plugin_snapshot_for_session_tenant(self.default_runtime_tenant(), directory, session_id)
            .await
            .unwrap_or_else(|error| {
                tracing::error!(%error, %directory, %session_id, "failed to construct session plugin generation");
                crate::workspace_runtime::closed_snapshot()
            })
    }

    pub(crate) async fn try_plugin_snapshot_for_session_tenant(
        &self,
        tenant_id: &str,
        directory: &str,
        session_id: &str,
    ) -> Result<crate::workspace_runtime::PluginGenerationLease, String> {
        // Validate logical session scope before any lazy native runtime initialization.
        let scope_directory = if let Some(worker) = &self.services().workspace_worker {
            self.runtime_key_for_request(tenant_id, directory)?;
            let session = self
                .inner
                .store
                .get_session(session_id)
                .await
                .map_err(|error| error.to_string())?
                .ok_or_else(|| "plugin session not found".to_string())?;
            if !crate::caller::worker_session_admitted(worker, &session)
                || crate::workspace_runtime::canonical_location(directory)
                    != crate::workspace_runtime::canonical_location(&session.directory)
                || !crate::caller::services_allow_session_path(
                    self.services(),
                    &session,
                    std::path::Path::new(directory),
                )
            {
                return Err("plugin session is outside the worker scope".into());
            }
            session.directory
        } else {
            directory.to_string()
        };
        let snapshot = self
            .try_plugin_snapshot_for_tenant(tenant_id, directory)
            .await?;
        if self.services().shared_control_plane()
            || (tenant_id != "local" && self.services().workspace_worker.is_none())
        {
            return Ok(snapshot);
        }
        let runtime = neoism_agent_plugin_api::RuntimeScope::Session {
            workspace: neoism_agent_plugin_api::WorkspaceIdentity {
                id: scope_directory.clone(),
                root: std::path::PathBuf::from(scope_directory),
            },
            session_id: session_id.to_string(),
        };
        match self.inner.scoped_plugin_runtimes.snapshot(&runtime).await {
            Some(session) => Ok(snapshot.with_lower_priority_scopes(vec![session])),
            None => Ok(snapshot),
        }
    }

    pub(crate) async fn refreshed_plugin_snapshot(
        &self,
        directory: &str,
    ) -> crate::workspace_runtime::PluginGenerationLease {
        let key = match self
            .runtime_key_for_request(self.default_runtime_tenant(), directory)
        {
            Ok(key) => key,
            Err(_) => return crate::workspace_runtime::closed_snapshot(),
        };
        if let Some(generation) =
            crate::workspace_runtime::active_generation(&key.root.to_string_lossy())
        {
            return if self.services().shared_control_plane() {
                generation
            } else {
                generation.with_lower_priority_scopes(
                    self.inner.scoped_plugin_runtimes.ambient_snapshots().await,
                )
            };
        }
        let runtime = match self.try_workspace_runtime(directory).await {
            Ok(runtime) => runtime,
            Err(_) => return crate::workspace_runtime::closed_snapshot(),
        };
        let _ = crate::workspace_runtime::refresh_plugins(&runtime, self).await;
        let snapshot = runtime.published_snapshot();
        self.reconcile_workspace_plugins(&runtime, &snapshot).await;
        if self.services().shared_control_plane() {
            snapshot
        } else {
            snapshot.with_lower_priority_scopes(
                self.inner.scoped_plugin_runtimes.ambient_snapshots().await,
            )
        }
    }

    /// Publish persisted configuration before replying to a mutation. Unlike a
    /// normal read, this deliberately bypasses both the request's generation
    /// pin and the registry's polling interval. Existing leases remain pinned;
    /// only subsequent requests and this mutation's response use the publication.
    pub(crate) async fn publish_config_mutation(
        &self,
        directory: &str,
    ) -> Result<crate::workspace_runtime::PluginGenerationLease, String> {
        let runtime = self.try_workspace_runtime(directory).await?;
        crate::workspace_runtime::refresh_plugins(&runtime, self).await?;
        let snapshot = runtime.published_snapshot();
        self.reconcile_workspace_plugins(&runtime, &snapshot).await;
        Ok(snapshot)
    }

    pub(crate) async fn workspace_runtime(
        &self,
        directory: &str,
    ) -> Result<Arc<crate::workspace_runtime::WorkspaceRuntime>, String> {
        self.try_workspace_runtime(directory).await
    }

    pub(crate) async fn workspace_runtime_for_tenant(
        &self,
        tenant_id: &str,
        directory: &str,
    ) -> Result<Arc<crate::workspace_runtime::WorkspaceRuntime>, String> {
        self.try_workspace_runtime_for_tenant(tenant_id, directory)
            .await
    }

    pub(crate) async fn try_workspace_runtime(
        &self,
        directory: &str,
    ) -> Result<Arc<crate::workspace_runtime::WorkspaceRuntime>, String> {
        self.try_workspace_runtime_for_tenant(self.default_runtime_tenant(), directory)
            .await
    }

    pub(crate) async fn try_workspace_runtime_for_tenant(
        &self,
        tenant_id: &str,
        directory: &str,
    ) -> Result<Arc<crate::workspace_runtime::WorkspaceRuntime>, String> {
        let key = self.runtime_key_for_request(tenant_id, directory)?;
        let (runtime, evicted) = self
            .inner
            .workspace_runtimes
            .acquire_for_tenant(&key.tenant_id, &key.root.to_string_lossy(), self)
            .await?;
        for stale in evicted {
            self.inner.workspace_plugin_generations.lock().await.remove(
                &crate::workspace_runtime::TenantRuntimeKey {
                    tenant_id: stale.tenant_id.clone(),
                    root: stale.root.clone(),
                },
            );
        }
        self.reconcile_semantic_service().await;
        let snapshot = runtime.published_snapshot();
        self.reconcile_workspace_plugins(&runtime, &snapshot).await;
        Ok(runtime)
    }

    pub(crate) async fn reconcile_workspace_plugins(
        &self,
        runtime: &Arc<crate::workspace_runtime::WorkspaceRuntime>,
        snapshot: &crate::workspace_runtime::PluginGenerationLease,
    ) {
        let enabled = snapshot
            .manifests
            .iter()
            .map(|manifest| manifest.id.clone())
            .collect::<BTreeSet<_>>();
        let mut generations = self.inner.workspace_plugin_generations.lock().await;
        if runtime.published_snapshot().generation != snapshot.generation {
            return;
        }
        let key = crate::workspace_runtime::TenantRuntimeKey {
            tenant_id: runtime.tenant_id.clone(),
            root: runtime.root.clone(),
        };
        if generations
            .get(&key)
            .is_some_and(|(generation, _)| *generation == snapshot.generation)
        {
            return;
        }
        generations.insert(key, (snapshot.generation, enabled.clone()));
        let any_semantic_enabled = generations.values().any(|(_, plugins)| {
            plugins.contains(neoism_agent_builtins::plugin::semantic::ID)
        });
        drop(generations);
        if !self.services().shared_control_plane()
            && (runtime.tenant_id == "local"
                || self.services().workspace_worker.is_some())
        {
            if let Ok(config_snapshot) =
                crate::config::snapshot(self.services(), &runtime.root.to_string_lossy())
            {
                if let Ok((config, _)) =
                    neoism_agent_builtins::plugin::config::load_snapshot(&config_snapshot)
                {
                    let (configured, _) = crate::config::installation_plugin_inputs(
                        &config_snapshot,
                        &config,
                    );
                    let grants = crate::plugins::production_scoped_grants(
                        std::sync::Arc::new(crate::plugins::PluginEventPublisher {
                            state: self.clone(),
                        }),
                        &config,
                    );
                    for scoped in [
                        neoism_agent_plugin_api::RuntimeScope::Global,
                        neoism_agent_plugin_api::RuntimeScope::User {
                            user_id: "installation".into(),
                        },
                    ] {
                        if let Err(error) = self
                            .activate_scoped_agent_packages(
                                &runtime.root.to_string_lossy(),
                                scoped,
                                &configured,
                                grants.clone(),
                            )
                            .await
                        {
                            tracing::warn!(%error, "scoped Agent package candidate rejected; retaining last-known-good generation");
                        }
                    }
                }
            }
        }
        let workflow = enabled.contains(neoism_agent_builtins::plugin::workflows::ID);
        snapshot.set_workflow_enabled(workflow, self.clone());
        if workflow {
            crate::workflow::workspace_enabled(self, runtime.root.clone()).await;
        } else {
            crate::workflow::workspace_disabled(self, &runtime.root).await;
        }
        if enabled.contains(neoism_agent_builtins::plugin::semantic::ID) {
            snapshot.enable_semantic(self.clone()).await;
            if let Some(memory) = self.inner.services.memory.as_ref() {
                memory.set_semantic_index(Some(Arc::new(
                    crate::semantic::AgentSemanticMemoryIndex::new(
                        self.inner.store.clone(),
                        snapshot.semantic_client(),
                    ),
                )));
            }
        } else {
            if !any_semantic_enabled {
                if let Some(memory) = self.inner.services.memory.as_ref() {
                    memory.set_semantic_index(None);
                }
            }
        }
    }

    async fn reconcile_semantic_service(&self) {
        let enabled = self
            .inner
            .workspace_plugin_generations
            .lock()
            .await
            .values()
            .any(|(_, plugins)| {
                plugins.contains(neoism_agent_builtins::plugin::semantic::ID)
            });
        if !enabled {
            if let Some(memory) = self.inner.services.memory.as_ref() {
                memory.set_semantic_index(None);
            }
        }
    }

    /// Stop state-owned subprocesses and background transport tasks.
    pub async fn shutdown(
        &self,
    ) -> Result<(), neoism_agent_plugin_api::PluginRuntimeError> {
        // Serialize the whole shutdown, including joins: a concurrent caller
        // must not return while another caller is still draining the writer.
        let mut shutdown_failure = self.inner.shutdown_lock.lock().await;
        if let Some(error) = shutdown_failure.as_ref() {
            return Err(neoism_agent_plugin_api::PluginRuntimeError::new(error.clone()));
        }
        {
            let mut sender = self
                .inner
                .event_writer
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            self.inner.retired.store(true, Ordering::SeqCst);
            // No sender clones escape this lock. Dropping it closes admission
            // without discarding anything already queued in the receiver.
            sender.take();
        }
        self.inner.events.close();
        if let Err(error) = self.inner.composition_background.shutdown().await {
            *shutdown_failure = Some(error.clone());
            return Err(neoism_agent_plugin_api::PluginRuntimeError::new(error));
        }
        let commits = self.inner.event_commits.write().await;
        let claimed_runs = self.inner.store.claimed_run_ids().await.map_err(|error| {
            neoism_agent_plugin_api::PluginRuntimeError::new(error.to_string())
        })?;
        self.inner.store.suspend_prompt_runs().await.map_err(|error| {
            neoism_agent_plugin_api::PluginRuntimeError::new(error.to_string())
        })?;
        drop(commits);
        for run in self
            .inner
            .session_coordinator
            .active_runs()
            .await
            .into_values()
        {
            run.cancel.store(true, Ordering::SeqCst);
        }
        // A replacement may reopen this database as soon as close returns.
        // Claimed model turns must stop writing before that ownership handoff.
        if tokio::time::timeout(std::time::Duration::from_secs(20), async {
            while self.inner.session_coordinator.active_runs().await.values()
                .any(|run| claimed_runs.contains(&run.id))
            {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        }).await.is_err() {
            let error = "model turns did not stop during shutdown".to_string();
            *shutdown_failure = Some(error.clone());
            return Err(neoism_agent_plugin_api::PluginRuntimeError::new(error));
        }
        {
            let _commits = self.inner.event_commits.write().await;
        }
        {
            let mut writer = self.inner.event_writer_handle.lock().await;
            let result = if let Some(handle) = writer.as_mut() {
                // Keep ownership in InnerState across the await, even if this
                // shutdown future is cancelled. Drop can still abort the task.
                handle.await.unwrap_or_else(|error| Err(error.to_string()))
            } else {
                Ok(())
            };
            writer.take();
            if let Err(error) = result {
                let error = format!("durable event writer failed: {error}");
                *shutdown_failure = Some(error.clone());
                return Err(neoism_agent_plugin_api::PluginRuntimeError::new(error));
            }
        }
        self.inner.native_agents.shutdown().await;
        if let Some(worker) = self.inner.store._event_compactor.as_ref() {
            worker.shutdown().await;
        }
        if let Some(worker) = self.inner.store._event_retention.as_ref() {
            worker.shutdown().await;
        }
        if let Some(worker) = self.inner.store._search_worker.as_ref() {
            worker.shutdown().await;
        }
        self.inner
            .execution_lease_control
            .stopping
            .store(true, Ordering::SeqCst);
        self.inner.execution_lease_control.notify.notify_waiters();
        let lease_handle = self
            .inner
            .execution_lease_handle
            .lock()
            .expect("execution lease handle poisoned")
            .take();
        if let Some(handle) = lease_handle {
            let _ = handle.await;
        }
        let mut errors = Vec::new();
        for runtime in self.inner.workspace_runtimes.close().await {
            if let Err(error) = runtime.teardown(self).await {
                tracing::error!(%error, root = %runtime.root.display(), "workspace runtime shutdown failed");
                errors.push(format!("{}: {error}", runtime.root.display()));
                self.inner
                    .workspace_runtimes
                    .retain_failed_shutdown(runtime)
                    .await;
            }
        }
        if let Err(error) = self.inner.workspace_runtimes.retry_quarantines().await {
            tracing::error!(%error, "plugin cleanup quarantine still contains live ownership");
            errors.push(format!("plugin cleanup quarantine: {error}"));
        }
        if let Err(error) = self.inner.scoped_plugin_runtimes.close().await {
            tracing::error!(%error, "scoped plugin runtime shutdown failed");
            errors.push(format!("scoped plugin runtime: {error}"));
        }
        self.inner.workspace_plugin_generations.lock().await.clear();
        if errors.is_empty() {
            Ok(())
        } else {
            Err(neoism_agent_plugin_api::PluginRuntimeError::new(
                errors.join("; "),
            ))
        }
    }

    pub fn subscribe(&self) -> EventReceiver {
        self.inner.events.subscribe()
    }

    /// Capture the live baseline and its subscription in one broadcast-order
    /// critical section. No IO or provider work occurs under this lock.
    pub(crate) fn subscribe_with_messages(
        &self,
    ) -> (EventReceiver, Vec<EventPayload>) {
        let messages = self
            .inner
            .event_order
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        (self.inner.events.subscribe(), messages.snapshot())
    }

    /// Stamp the wire sequence and broadcast, atomically with respect to
    /// other broadcasts so subscribers see sequences in send order. Events
    /// that were already stamped (transactional commits allocate before the
    /// write) keep their sequence.
    fn stamp_and_broadcast(&self, event: &mut EventPayload) {
        let mut messages = self
            .inner
            .event_order
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if self.inner.retired.load(Ordering::SeqCst) {
            return;
        }
        if event.sequence.is_none() {
            event.sequence = Some(
                self.inner
                    .event_sequence
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
                    + 1,
            );
        }
        messages.observe(event);
        let _ = self.inner.events.send(event.clone());
    }

    /// Allocate a wire sequence without broadcasting — for events persisted
    /// transactionally before their broadcast.
    pub(crate) fn allocate_event_sequence(&self, event: &mut EventPayload) {
        if event.sequence.is_none() {
            event.sequence = Some(
                self.inner
                    .event_sequence
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
                    + 1,
            );
        }
    }

    pub(crate) fn publish(&self, event: EventPayload) {
        // Broadcast in publish order while persisting alongside. Routing
        // delivery through the durable writer made committed events
        // (reasoning/tool part snapshots) lag behind live token deltas
        // published after them, so subscribers saw parts out of order.
        let sender = self
            .inner
            .event_writer
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let Some(sender) = sender.as_ref() else {
            return;
        };
        let mut event = event;
        self.stamp_and_broadcast(&mut event);
        if let Err(error) = sender.send(event) {
            tracing::error!(event = %error.0.kind, "durable event writer stopped");
        }
    }

    /// Broadcast transient stream progress without appending it to the durable
    /// event log. The complete message is persisted at semantic boundaries;
    /// writing every provider delta here stalls the provider and amplifies the
    /// growing message into thousands of database writes.
    pub(crate) fn publish_live(&self, event: EventPayload) {
        let mut event = event;
        self.stamp_and_broadcast(&mut event);
    }

    #[cfg(test)]
    pub(crate) async fn publish_persisted(
        &self,
        event: EventPayload,
    ) -> anyhow::Result<()> {
        let _commit = self.event_commit_guard().await?;
        let mut event = event;
        self.allocate_event_sequence(&mut event);
        self.inner.store.append_event(&event).await?;
        let tenant_id = self.inner.store.tenant_for_event(&event).await?;
        for runtime in self.inner.workspace_runtimes.runtimes().await {
            if runtime.tenant_id == tenant_id {
                crate::plugin::publish_event(&runtime.snapshot(), &event);
            }
        }
        let _ = self.inner.events.send(event);
        Ok(())
    }

    pub(crate) fn publish_committed(&self, event: EventPayload) {
        if self.inner.retired.load(Ordering::SeqCst) {
            return;
        }
        let state = self.clone();
        let hook_event = event.clone();
        tokio::spawn(async move {
            let tenant_id = state
                .inner
                .store
                .tenant_for_event(&hook_event)
                .await
                .unwrap_or_else(|_| "local".to_string());
            for runtime in state.inner.workspace_runtimes.runtimes().await {
                if runtime.tenant_id == tenant_id {
                    crate::plugin::publish_event(&runtime.snapshot(), &hook_event);
                }
            }
        });
        let mut event = event;
        self.stamp_and_broadcast(&mut event);
    }

    async fn event_commit_guard(&self) -> anyhow::Result<tokio::sync::RwLockReadGuard<'_, ()>> {
        anyhow::ensure!(
            !self.inner.retired.load(Ordering::SeqCst),
            "agent state is retired"
        );
        let guard = self.inner.event_commits.read().await;
        anyhow::ensure!(
            !self.inner.retired.load(Ordering::SeqCst),
            "agent state is retired"
        );
        Ok(guard)
    }

    pub(crate) async fn update_session_with_event(
        &self,
        info: &SessionInfo,
        event: EventPayload,
    ) -> anyhow::Result<()> {
        let _commit = self.event_commit_guard().await?;
        let mut event = event;
        self.allocate_event_sequence(&mut event);
        self.inner
            .store
            .commit_projection_event(
                vec![
                    (
                        "UPDATE sessions SET tenant_id = ?, info_json = ?, updated = ? WHERE id = ?"
                            .to_string(),
                        vec![
                            text(crate::caller::session_tenant(info)),
                            text(serde_json::to_string(info)?),
                            int(store_i64(info.time.updated)),
                            text(info.id.to_string()),
                        ],
                    ),
                    session_list_index_statement(info)?,
                    cabinet::invalidate_moved(info),
                    cabinet::retire_work(info),
                    conversation_search::dirty_session(info.id.as_str()),
                ],
                &event,
                None,
            )
            .await?;
        self.publish_committed(event);
        Ok(())
    }

    pub(crate) async fn append_message_with_event(
        &self,
        session_id: &str,
        message: &MessageWithParts,
        event: EventPayload,
    ) -> anyhow::Result<()> {
        self.append_queued_message_with_event(session_id, message, event, None).await
    }

    pub(crate) async fn append_queued_message_with_event(
        &self,
        session_id: &str,
        message: &MessageWithParts,
        event: EventPayload,
        queue_id: Option<&str>,
    ) -> anyhow::Result<()> {
        let _commit = self.event_commit_guard().await?;
        let mut event = event;
        self.allocate_event_sequence(&mut event);
        self.inner
            .store
            .commit_projection_event(
                vec![(
                    "INSERT INTO messages (id, tenant_id, session_id, message_json, created, position) VALUES (?, COALESCE((SELECT tenant_id FROM sessions WHERE id = ?), 'local'), ?, ?, ?, (SELECT COALESCE(MAX(position), -1) + 1 FROM messages WHERE session_id = ?))".to_string(),
                    vec![
                        text(message_id(message)),
                        text(session_id),
                        text(session_id),
                        text(serde_json::to_string(message)?),
                        int(store_i64(message_created(message))),
                        text(session_id),
                    ],
                ), conversation_search::dirty_message(&message_id(message)), (
                    "UPDATE prompt_queue SET saved_message_id = ? WHERE id = ? AND session_id = ?".to_string(),
                    vec![text(message_id(message)), text(queue_id.unwrap_or("")), text(session_id)],
                )],
                &event,
                None,
            )
            .await?;
        self.publish_committed(event);
        Ok(())
    }

    pub(crate) async fn update_message_with_event(
        &self,
        session_id: &str,
        message: &MessageWithParts,
        event: EventPayload,
    ) -> anyhow::Result<()> {
        let _commit = self.event_commit_guard().await?;
        let mut event = event;
        self.allocate_event_sequence(&mut event);
        self.inner
            .store
            .commit_projection_event(
                vec![
                    (
                        "UPDATE messages SET message_json = ? WHERE session_id = ? AND id = ?"
                            .to_string(),
                        vec![
                            text(serde_json::to_string(message)?),
                            text(session_id),
                            text(message_id(message)),
                        ],
                    ),
                    conversation_search::dirty_message(&message_id(message)),
                    (
                        "DELETE FROM message_embeddings WHERE message_id = ?".to_string(),
                        vec![text(message_id(message))],
                    ),
                ],
                &event,
                None,
            )
            .await?;
        self.publish_committed(event);
        Ok(())
    }

    pub(crate) async fn put_context_epoch_with_event(
        &self,
        session_id: &str,
        epoch: &crate::context_epoch::ContextEpoch,
        event: EventPayload,
    ) -> anyhow::Result<()> {
        let _commit = self.event_commit_guard().await?;
        let mut event = event;
        self.allocate_event_sequence(&mut event);
        self.inner
            .store
            .commit_projection_event(
                vec![(
                    r#"
                    INSERT INTO session_context_epochs
                        (session_id, baseline_json, snapshot_json, generation, baseline_seq, updated)
                    VALUES (?, ?, ?, ?, ?, ?)
                    ON CONFLICT(session_id) DO UPDATE SET
                        baseline_json = excluded.baseline_json,
                        snapshot_json = excluded.snapshot_json,
                        generation = excluded.generation,
                        updated = excluded.updated
                    "#
                    .to_string(),
                    vec![
                        text(session_id),
                        text(serde_json::to_string(&epoch.baseline)?),
                        text(serde_json::to_string(&epoch.snapshot)?),
                        int(store_i64(epoch.generation)),
                        int(store_i64(epoch.baseline_seq)),
                        int(store_i64(epoch.updated)),
                    ],
                )],
                &event,
                None,
            )
            .await?;
        self.publish_committed(event);
        Ok(())
    }

    pub(crate) async fn enqueue_prompt_with_event(
        &self,
        session_id: &str,
        request: &PromptRequest,
        delivery: &str,
        event: EventPayload,
        receipt: Option<(&str, &str)>,
    ) -> anyhow::Result<usize> {
        let _commit = self.event_commit_guard().await?;
        let mut projection = Vec::new();
        if let Some((id, digest)) = receipt {
            // Never ignore conflicts: a losing writer must roll back the queue and event too.
            projection.push((
                "INSERT INTO mobile_prompt_receipts (message_id, session_id, digest) VALUES (?, ?, ?)".into(),
                vec![text(id), text(session_id), text(digest)],
            ));
        }
        let mut event = event;
        self.allocate_event_sequence(&mut event);
        projection.push((
            "INSERT INTO prompt_queue (id, tenant_id, session_id, position, request_json, created, delivery) VALUES (?, COALESCE((SELECT tenant_id FROM sessions WHERE id = ?), 'local'), ?, (SELECT COALESCE(MAX(position), -1) + 1 FROM prompt_queue WHERE session_id = ?), ?, ?, ?)".to_string(),
            vec![
                text(Id::ascending(IdKind::Event).to_string()),
                text(session_id),
                text(session_id),
                text(session_id),
                text(serde_json::to_string(request)?),
                int(store_i64(crate::now_millis())),
                text(delivery),
            ],
        ));
        self.inner.store.commit_projection_event(projection, &event, None)
            .await?;
        self.publish_committed(event);
        Ok(0) // Queue size is a best-effort projection, not part of admission.
    }
}

impl SessionStore {
    pub(crate) async fn mobile_prompt_receipt(&self, id: &str) -> anyhow::Result<Option<(String, String)>> {
        self.db.fetch_optional(
            "SELECT session_id, digest FROM mobile_prompt_receipts WHERE message_id = ?1
             UNION ALL SELECT session_id, digest FROM neo_retired_receipts WHERE message_id = ?1",
            vec![text(id)],
        ).await?.map(|row| Ok((row.get_str("session_id")?, row.get_str("digest")?))).transpose()
    }

    pub(crate) async fn message_id_exists(&self, id: &str) -> anyhow::Result<bool> {
        Ok(self.db.fetch_optional("SELECT id FROM messages WHERE id = ?", vec![text(id)]).await?.is_some())
    }

    #[cfg(test)]
    pub(crate) fn fail_next_assistant_insert_for_test(&self) {
        self.db
            .fail_next_assistant_insert
            .store(true, Ordering::SeqCst);
    }

    #[cfg(test)]
    pub(crate) async fn lock_writer_for_test(&self) -> tokio::sync::OwnedMutexGuard<()> {
        self.db.write_gate.clone().lock_owned().await
    }
    async fn commit_projection_event(
        &self,
        mut projection: Vec<(String, Vec<SqlValue>)>,
        event: &EventPayload,
        owner_id: Option<&str>,
    ) -> anyhow::Result<()> {
        let aggregate_id = crate::sync::aggregate_id(event);
        let session_id = event
            .properties
            .get("sessionID")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned);
        projection.extend(event_statements(
            event,
            &aggregate_id,
            session_id,
            owner_id,
        ).await?);
        self.db.execute_transaction(projection).await
    }

    pub(crate) async fn open_default() -> anyhow::Result<Self> {
        let state_dir = PathBuf::from(crate::default_state_dir());
        std::fs::create_dir_all(&state_dir).with_context(|| {
            format!("failed to create state directory {}", state_dir.display())
        })?;
        Self::open(state_dir.join("agent.turso.db")).await
    }

    pub(crate) async fn open(path: PathBuf) -> anyhow::Result<Self> {
        let started = crate::perf::now();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).with_context(|| {
                format!("failed to create database directory {}", parent.display())
            })?;
        }

        let path = path
            .to_str()
            .context("turso database path is not valid UTF-8")?;
        let database_started = crate::perf::now();
        let database = turso::Builder::new_local(path)
            .experimental_index_method(true)
            .build()
            .await
            .with_context(|| format!("failed to open turso database {path}"))?;
        tracing::info!(
            target: "neoism_agent::perf",
            database_open_ms = crate::perf::elapsed_ms(database_started),
            "turso database opened"
        );
        let db = Db {
            database,
            write_gate: Arc::new(Mutex::new(())),
            #[cfg(test)]
            fail_next_assistant_insert: Arc::new(AtomicBool::new(false)),
        };
        let mut store = Self {
            db,
            persistent: !path.is_empty() && path != ":memory:",
            _search_worker: None,
            _event_compactor: None,
            _event_retention: None,
            history_links: Default::default(),
        };
        let migration_started = crate::perf::now();
        store.migrate().await?;
        bookkeeping_recovery::recover(&store.db).await?;
        conversation_search::migrate(&store.db).await?;
        store._search_worker = Some(Arc::new(conversation_search::spawn(store.db.clone())));
        store._event_compactor = Some(Arc::new(event_storage::spawn(store.db.clone())));
        store._event_retention = event_retention::spawn(store.db.clone()).map(Arc::new);
        tracing::info!(
            target: "neoism_agent::perf",
            migration_ms = crate::perf::elapsed_ms(migration_started),
            total_ms = crate::perf::elapsed_ms(started),
            "session store schema ready"
        );
        Ok(store)
    }

    async fn migrate(&self) -> anyhow::Result<()> {
        self.db.execute_transaction(vec![
            ("CREATE TABLE IF NOT EXISTS hosted_chat_directories (directory TEXT PRIMARY KEY, workspace_id TEXT NOT NULL UNIQUE)".into(), vec![]),
            ("CREATE TABLE IF NOT EXISTS hosted_chat_sessions (session_id TEXT PRIMARY KEY, workspace_id TEXT NOT NULL)".into(), vec![]),
            ("CREATE TABLE IF NOT EXISTS hosted_chat_revocations (session_id TEXT PRIMARY KEY, workspace_id TEXT NOT NULL)".into(), vec![]),
        ]).await?;
        self.db
            .execute(
                r#"
            CREATE TABLE IF NOT EXISTS sessions (
                id TEXT PRIMARY KEY,
                tenant_id TEXT NOT NULL DEFAULT 'local',
                info_json TEXT NOT NULL,
                updated INTEGER NOT NULL
            )
            "#,
                Vec::new(),
            )
            .await?;
        self.db.execute(composition_checkpoints::CREATE_TABLE, Vec::new()).await?;
        self.db.execute(composition_checkpoints::CREATE_DETACHED_TABLE, Vec::new()).await?;
        self.db.execute(composition_checkpoints::CREATE_WAIT_CHECKPOINT_TABLE, Vec::new()).await?;
        self.db.execute(composition_checkpoints::CREATE_SESSION_CHECKPOINT_TABLE, Vec::new()).await?;
        self.db.execute(reviewed_intents::CREATE, Vec::new()).await?;
        self.db.execute(composition_wait::CREATE_TABLE, Vec::new()).await?;
        self.db.execute("CREATE UNIQUE INDEX IF NOT EXISTS idx_sessions_neo_workspace ON sessions(json_extract(info_json, '$.neoWorkspace')) WHERE json_extract(info_json, '$.neoWorkspace') IS NOT NULL", Vec::new()).await?;
        self.db.execute("CREATE UNIQUE INDEX IF NOT EXISTS idx_sessions_neo_root_owner ON sessions(json_extract(info_json, '$.neoOwnerKey')) WHERE json_extract(info_json, '$.neoOwnerKey') IS NOT NULL", Vec::new()).await?;
        self.db.execute(shared_neo::CREATE, Vec::new()).await?;
        self.db.execute(neo_transfer::FENCES, Vec::new()).await?;
        self.db.execute(neo_transfer::COPIES, Vec::new()).await?;
        self.db.execute(unsync::ARCHIVE, Vec::new()).await?;
        self.db.execute(unsync::RECEIPTS, Vec::new()).await?;
        self.db.execute(neo_history::CREATE, Vec::new()).await?;
        self.db.execute("CREATE INDEX IF NOT EXISTS idx_sessions_neo_owner ON sessions(json_extract(info_json, '$.neoSessionId')) WHERE json_extract(info_json, '$.neoSessionId') IS NOT NULL", Vec::new()).await?;
        // List metadata lives in a compact sidecar. Creating it is constant
        // time even for legacy databases whose session JSON is many gigabytes.
        self.db
            .execute_transaction(vec![
                (
                    r#"CREATE TABLE IF NOT EXISTS schema_migrations (
                        version INTEGER PRIMARY KEY,
                        name TEXT NOT NULL,
                        applied_at INTEGER NOT NULL
                    )"#
                    .to_string(),
                    Vec::new(),
                ),
                (
                    r#"CREATE TABLE IF NOT EXISTS data_migrations (
                        name TEXT PRIMARY KEY,
                        state TEXT NOT NULL,
                        cursor_updated INTEGER,
                        cursor_id TEXT,
                        rows_done INTEGER NOT NULL DEFAULT 0,
                        updated_at INTEGER NOT NULL,
                        error TEXT
                    )"#
                    .to_string(),
                    Vec::new(),
                ),
                (
                    r#"CREATE TABLE IF NOT EXISTS session_list_index (
                        session_id TEXT PRIMARY KEY,
                        directory TEXT NOT NULL,
                        path TEXT,
                        parent_id TEXT,
                        title TEXT NOT NULL,
                        updated INTEGER NOT NULL,
                        archived INTEGER,
                        tenant_id TEXT NOT NULL DEFAULT 'local',
                        workspace_id TEXT,
                        summary_json TEXT
                    )"#
                    .to_string(),
                    Vec::new(),
                ),
                (
                    "CREATE INDEX IF NOT EXISTS idx_session_list_roots_directory_updated ON session_list_index(directory, updated DESC, session_id DESC) WHERE parent_id IS NULL"
                        .to_string(),
                    Vec::new(),
                ),
                (
                    "CREATE INDEX IF NOT EXISTS idx_session_list_roots_updated ON session_list_index(updated DESC, session_id DESC) WHERE parent_id IS NULL"
                        .to_string(),
                    Vec::new(),
                ),
                (
                    "INSERT OR IGNORE INTO schema_migrations (version, name, applied_at) VALUES (1, 'session-list-index', ?)"
                        .to_string(),
                    vec![int(store_i64(crate::now_millis()))],
                ),
                (
                    "INSERT OR IGNORE INTO data_migrations (name, state, rows_done, updated_at) VALUES ('session-list-index-v1', 'pending', 0, ?)"
                        .to_string(),
                    vec![int(store_i64(crate::now_millis()))],
                ),
            ])
            .await?;
        if !self.schema_migration_applied(3).await? {
            if !self
                .table_has_column("session_list_index", "summary_json")
                .await?
            {
                self.db
                    .execute(
                        "ALTER TABLE session_list_index ADD COLUMN summary_json TEXT",
                        Vec::new(),
                    )
                    .await?;
            }
            self.db
                .execute(
                    "INSERT OR IGNORE INTO schema_migrations (version, name, applied_at) VALUES (3, 'session-list-summary', ?)",
                    vec![int(store_i64(crate::now_millis()))],
                )
                .await?;
        }
        // Install after the summary-column migration for older databases. This
        // partial index keeps global pin discovery proportional to pinned roots.
        self.db.execute(
            "CREATE INDEX IF NOT EXISTS idx_session_list_pinned_roots_updated ON session_list_index(updated DESC, session_id DESC) WHERE parent_id IS NULL AND json_type(summary_json, '$.pinned') = 'true'",
            Vec::new(),
        ).await?;
        // Canonical JSON expression indexes work immediately on legacy stores;
        // the list sidecar may still be awaiting its resumable backfill.
        self.db.execute(
            "CREATE INDEX IF NOT EXISTS idx_sessions_catalog_parent ON sessions(json_extract(info_json, '$.parentId'))",
            Vec::new(),
        ).await?;
        self.db.execute(
            "CREATE INDEX IF NOT EXISTS idx_session_list_parent_updated ON session_list_index(parent_id, updated DESC)",
            Vec::new(),
        ).await?;
        self.db.execute(
            "CREATE INDEX IF NOT EXISTS idx_sessions_catalog_execution_root ON sessions(json_extract(info_json, '$.executionRootSessionID'))",
            Vec::new(),
        ).await?;
        if !self.schema_migration_applied(4).await? {
            self.db
                .execute_transaction(vec![
                    (
                        r#"CREATE TABLE IF NOT EXISTS skill_versions (
                            version_id TEXT PRIMARY KEY,
                            skill_id TEXT NOT NULL,
                            scope TEXT NOT NULL,
                            revision TEXT NOT NULL,
                            bundle_json TEXT NOT NULL,
                            created_at INTEGER NOT NULL
                        )"#
                        .to_string(),
                        Vec::new(),
                    ),
                    (
                        "CREATE INDEX IF NOT EXISTS idx_skill_versions_skill_created ON skill_versions(skill_id, created_at DESC, version_id DESC)".to_string(),
                        Vec::new(),
                    ),
                    (
                        "INSERT INTO schema_migrations (version, name, applied_at) VALUES (4, 'skill-versions', ?)".to_string(),
                        vec![int(store_i64(crate::now_millis()))],
                    ),
                ])
                .await?;
        }
        self.db
            .execute(
                r#"
            CREATE TABLE IF NOT EXISTS execution_session_activity (
                root_session_id TEXT NOT NULL,
                execution_id TEXT NOT NULL,
                session_id TEXT NOT NULL,
                completed_ms INTEGER NOT NULL,
                PRIMARY KEY (root_session_id, execution_id, session_id)
            )
            "#,
                Vec::new(),
            )
            .await?;
        self.db
            .execute(
                r#"
            CREATE TABLE IF NOT EXISTS execution_activity (
                root_session_id TEXT PRIMARY KEY,
                execution_id TEXT NOT NULL,
                root_message_id TEXT NOT NULL,
                completed_ms INTEGER NOT NULL,
                revision INTEGER NOT NULL,
                family_revision INTEGER NOT NULL DEFAULT 0,
                finished INTEGER NOT NULL DEFAULT 0,
                updated INTEGER NOT NULL
            )
            "#,
                Vec::new(),
            )
            .await?;
        self.db
            .execute(
                r#"
            CREATE TABLE IF NOT EXISTS execution_activity_segments (
                segment_id TEXT PRIMARY KEY,
                root_session_id TEXT NOT NULL,
                execution_id TEXT NOT NULL,
                owner_instance_id TEXT NOT NULL,
                session_id TEXT NOT NULL,
                started_at INTEGER NOT NULL
            )
            "#,
                Vec::new(),
            )
            .await?;
        if !self.schema_migration_applied(2).await? {
            // Additive migrations for databases created by the first execution
            // timer implementation. Column checks replace ignored ALTER errors,
            // and the data copy runs only once instead of on every launch.
            if !self
                .table_has_column("execution_activity", "family_revision")
                .await?
            {
                self.db
                    .execute(
                        "ALTER TABLE execution_activity ADD COLUMN family_revision INTEGER NOT NULL DEFAULT 0",
                        Vec::new(),
                    )
                    .await?;
            }
            for (column, definition) in [
                ("session_id", "TEXT NOT NULL DEFAULT ''"),
                ("execution_id", "TEXT NOT NULL DEFAULT ''"),
                ("owner_instance_id", "TEXT NOT NULL DEFAULT ''"),
            ] {
                if !self
                    .table_has_column("execution_activity_segments", column)
                    .await?
                {
                    self.db
                        .execute(
                            &format!(
                                "ALTER TABLE execution_activity_segments ADD COLUMN {column} {definition}"
                            ),
                            Vec::new(),
                        )
                        .await?;
                }
            }
            self.db
                .execute_transaction(vec![
                    (
                        "UPDATE execution_activity_segments SET execution_id = COALESCE((SELECT execution_id FROM execution_activity WHERE execution_activity.root_session_id = execution_activity_segments.root_session_id), '') WHERE execution_id = ''".to_string(),
                        Vec::new(),
                    ),
                    (
                        "UPDATE execution_activity_segments SET session_id = root_session_id WHERE session_id = ''".to_string(),
                        Vec::new(),
                    ),
                    (
                        "INSERT OR IGNORE INTO execution_session_activity (root_session_id, execution_id, session_id, completed_ms) SELECT root_session_id, execution_id, root_session_id, completed_ms FROM execution_activity".to_string(),
                        Vec::new(),
                    ),
                    (
                        "INSERT OR IGNORE INTO execution_session_activity (root_session_id, execution_id, session_id, completed_ms) SELECT root_session_id, execution_id, session_id, 0 FROM execution_activity_segments".to_string(),
                        Vec::new(),
                    ),
                    (
                        "INSERT INTO schema_migrations (version, name, applied_at) VALUES (2, 'execution-activity-v2', ?)".to_string(),
                        vec![int(store_i64(crate::now_millis()))],
                    ),
                ])
                .await?;
        }
        self.db
            .execute(
                r#"
            CREATE TABLE IF NOT EXISTS execution_activity_owners (
                owner_instance_id TEXT PRIMARY KEY,
                heartbeat_at INTEGER NOT NULL
            )
            "#,
                Vec::new(),
            )
            .await?;
        self.db
            .execute(
                r#"
            CREATE TABLE IF NOT EXISTS execution_subtasks (
                execution_id TEXT NOT NULL,
                child_session_id TEXT NOT NULL,
                root_session_id TEXT NOT NULL,
                parent_session_id TEXT NOT NULL,
                owner_instance_id TEXT NOT NULL DEFAULT '',
                status TEXT NOT NULL,
                started_at INTEGER NOT NULL,
                PRIMARY KEY (execution_id, child_session_id)
            )
            "#,
                Vec::new(),
            )
            .await?;
        if !self
            .table_has_column("execution_subtasks", "owner_instance_id")
            .await?
        {
            self.db
                .execute(
                    "ALTER TABLE execution_subtasks ADD COLUMN owner_instance_id TEXT NOT NULL DEFAULT ''",
                    Vec::new(),
                )
                .await?;
        }
        self.db
            .execute(
                r#"
            CREATE TABLE IF NOT EXISTS interaction_requests (
                id TEXT PRIMARY KEY,
                tenant_id TEXT NOT NULL DEFAULT 'local',
                kind TEXT NOT NULL,
                session_id TEXT NOT NULL,
                payload_json TEXT NOT NULL,
                state TEXT NOT NULL,
                response_json TEXT,
                created INTEGER NOT NULL,
                updated INTEGER NOT NULL
            )
            "#,
                Vec::new(),
            )
            .await?;
        self.db
            .execute_transaction(vec![
                (
                    r#"CREATE TABLE IF NOT EXISTS session_control (
                        session_id TEXT PRIMARY KEY,
                        tenant_id TEXT NOT NULL,
                        controller_subject TEXT NOT NULL,
                        actor_type TEXT NOT NULL,
                        lease_expires_at INTEGER NOT NULL,
                        revision INTEGER NOT NULL,
                        updated INTEGER NOT NULL,
                        FOREIGN KEY(session_id) REFERENCES sessions(id) ON DELETE CASCADE
                    )"#
                    .to_string(),
                    Vec::new(),
                ),
                (
                    r#"CREATE TABLE IF NOT EXISTS session_participants (
                        session_id TEXT NOT NULL,
                        tenant_id TEXT NOT NULL,
                        subject TEXT NOT NULL,
                        actor_type TEXT NOT NULL,
                        first_seen_at INTEGER NOT NULL,
                        last_seen_at INTEGER NOT NULL,
                        PRIMARY KEY (session_id, subject),
                        FOREIGN KEY(session_id) REFERENCES sessions(id) ON DELETE CASCADE
                    )"#
                    .to_string(),
                    Vec::new(),
                ),
                (
                    "CREATE INDEX IF NOT EXISTS idx_session_participants_tenant_session ON session_participants(tenant_id, session_id)".to_string(),
                    Vec::new(),
                ),
            ])
            .await?;
        self.db
            .execute(
                r#"
            CREATE TABLE IF NOT EXISTS artifacts (
                id TEXT PRIMARY KEY,
                filename TEXT NOT NULL,
                media_type TEXT NOT NULL,
                size INTEGER NOT NULL,
                sha256 TEXT NOT NULL,
                session_id TEXT,
                tenant_id TEXT NOT NULL DEFAULT 'local',
                created INTEGER NOT NULL
            )
            "#,
                Vec::new(),
            )
            .await?;
        self.db
            .execute(
                r#"
            CREATE TABLE IF NOT EXISTS audit_log (
                id TEXT PRIMARY KEY,
                tenant_id TEXT NOT NULL,
                subject TEXT,
                method TEXT NOT NULL,
                path TEXT NOT NULL,
                status INTEGER NOT NULL,
                created INTEGER NOT NULL
            )
            "#,
                Vec::new(),
            )
            .await?;
        // Existing stores predate actor-level audit identity.
        let _ = self
            .db
            .execute("ALTER TABLE audit_log ADD COLUMN subject TEXT", Vec::new())
            .await;
        self.db
            .execute(
                r#"
            CREATE TABLE IF NOT EXISTS workflows (
                activation_id TEXT PRIMARY KEY,
                workflow_id TEXT NOT NULL,
                workspace_root TEXT NOT NULL,
                source_path TEXT NOT NULL,
                source_hash TEXT NOT NULL,
                definition_json TEXT NOT NULL,
                active INTEGER NOT NULL,
                activated_at INTEGER NOT NULL,
                last_scheduled_at INTEGER,
                updated INTEGER NOT NULL,
                UNIQUE(workflow_id, workspace_root)
            )
            "#,
                Vec::new(),
            )
            .await?;
        self.db
            .execute(
                r#"
            CREATE TABLE IF NOT EXISTS workflow_runs (
                id TEXT PRIMARY KEY,
                activation_id TEXT NOT NULL,
                workflow_id TEXT NOT NULL,
                scheduled_at INTEGER NOT NULL,
                started_at INTEGER,
                finished_at INTEGER,
                session_id TEXT,
                status TEXT NOT NULL,
                trigger TEXT NOT NULL,
                error TEXT,
                created INTEGER NOT NULL,
                UNIQUE(activation_id, scheduled_at)
            )
            "#,
                Vec::new(),
            )
            .await?;
        for (column, definition) in [
            ("attempt", "INTEGER NOT NULL DEFAULT 1"),
            ("root_run_id", "TEXT NOT NULL DEFAULT ''"),
            ("retry_of", "TEXT"),
            ("next_attempt_at", "INTEGER"),
            ("lease_owner", "TEXT"),
            ("lease_expires_at", "INTEGER"),
            ("shell_result_json", "TEXT"),
            ("compose_result_json", "TEXT"),
        ] {
            if !self.table_has_column("workflow_runs", column).await? {
                self.db
                    .execute(
                        &format!(
                            "ALTER TABLE workflow_runs ADD COLUMN {column} {definition}"
                        ),
                        Vec::new(),
                    )
                    .await?;
            }
        }
        self.db
            .execute(
                "UPDATE workflow_runs SET root_run_id = id WHERE root_run_id = ''",
                Vec::new(),
            )
            .await?;
        self.db.execute(
            "INSERT OR IGNORE INTO schema_migrations (version, name, applied_at) VALUES (5, 'workflow-run-administration', ?)",
            vec![int(store_i64(crate::now_millis()))],
        ).await?;
        if !self.table_has_column("workflows", "event_epoch").await? {
            self.db.execute(
                "ALTER TABLE workflows ADD COLUMN event_epoch INTEGER NOT NULL DEFAULT 0",
                Vec::new(),
            ).await?;
        }
        if !self.table_has_column("workflows", "scheduled_action_approval").await? {
            self.db.execute(
                "ALTER TABLE workflows ADD COLUMN scheduled_action_approval TEXT",
                Vec::new(),
            ).await?;
        }
        if !self.table_has_column("workflows", "rune_prompt_origin").await? {
            self.db.execute("ALTER TABLE workflows ADD COLUMN rune_prompt_origin TEXT", Vec::new()).await?;
        }
        self.db.execute_transaction(vec![
            (r#"CREATE TABLE IF NOT EXISTS workflow_event_checkpoints (
                activation_id TEXT NOT NULL, stream_key TEXT NOT NULL,
                sequence INTEGER NOT NULL, cursor TEXT,
                PRIMARY KEY (activation_id, stream_key)
            )"#.into(), Vec::new()),
            (r#"CREATE TABLE IF NOT EXISTS workflow_event_deliveries (
                activation_id TEXT NOT NULL, stream_key TEXT NOT NULL,
                event_id TEXT NOT NULL, run_id TEXT NOT NULL UNIQUE,
                admission_epoch INTEGER NOT NULL, event_name TEXT NOT NULL,
                event_timestamp TEXT NOT NULL, data_json TEXT NOT NULL,
                PRIMARY KEY (activation_id, stream_key, event_id)
            )"#.into(), Vec::new()),
        ]).await?;
        self.db
            .execute(
                r#"
            CREATE TABLE IF NOT EXISTS messages (
                id TEXT PRIMARY KEY,
                tenant_id TEXT NOT NULL DEFAULT 'local',
                session_id TEXT NOT NULL,
                message_json TEXT NOT NULL,
                created INTEGER NOT NULL,
                position INTEGER NOT NULL,
                FOREIGN KEY(session_id) REFERENCES sessions(id) ON DELETE CASCADE
            )
            "#,
                Vec::new(),
            )
            .await?;
        self.db.execute(
            "CREATE TABLE IF NOT EXISTS session_messaging_settings (session_id TEXT PRIMARY KEY REFERENCES sessions(id) ON DELETE CASCADE, enabled INTEGER NOT NULL DEFAULT 0)",
            Vec::new(),
        ).await?;
        self.init_cabinet().await?;
        self.init_office_sync().await?;
        // One row per ancestor request (session_message send or explicit task
        // follow-up). Each row authorizes exactly one upward reply from the child.
        self.db.execute(
            "CREATE TABLE IF NOT EXISTS session_message_reply_grants (grant_id TEXT PRIMARY KEY, child_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE, requester_id TEXT NOT NULL, reply_message_id TEXT)",
            Vec::new(),
        ).await?;
        self.db.execute(
            "CREATE INDEX IF NOT EXISTS session_message_reply_grants_child ON session_message_reply_grants(child_id, requester_id, reply_message_id)",
            Vec::new(),
        ).await?;
        self.db
            .execute(
                r#"
            CREATE TABLE IF NOT EXISTS permission_approvals (
                tenant_id TEXT NOT NULL DEFAULT 'local',
                project_id TEXT NOT NULL,
                rules_json TEXT NOT NULL,
                updated INTEGER NOT NULL,
                PRIMARY KEY (tenant_id, project_id)
            )
            "#,
                Vec::new(),
            )
            .await?;
        if !self
            .table_has_column("permission_approvals", "tenant_id")
            .await?
        {
            self.db
                .execute_transaction(vec![
                    (
                        "ALTER TABLE permission_approvals RENAME TO permission_approvals_legacy"
                            .to_string(),
                        Vec::new(),
                    ),
                    (
                        "CREATE TABLE permission_approvals (tenant_id TEXT NOT NULL, project_id TEXT NOT NULL, rules_json TEXT NOT NULL, updated INTEGER NOT NULL, PRIMARY KEY (tenant_id, project_id))"
                            .to_string(),
                        Vec::new(),
                    ),
                    (
                        "INSERT INTO permission_approvals (tenant_id, project_id, rules_json, updated) SELECT 'local', project_id, rules_json, updated FROM permission_approvals_legacy"
                            .to_string(),
                        Vec::new(),
                    ),
                    ("DROP TABLE permission_approvals_legacy".to_string(), Vec::new()),
                ])
                .await?;
        }
        self.db
            .execute(
                r#"
            CREATE TABLE IF NOT EXISTS prompt_queue (
                id TEXT PRIMARY KEY,
                tenant_id TEXT NOT NULL DEFAULT 'local',
                session_id TEXT NOT NULL,
                position INTEGER NOT NULL,
                request_json TEXT NOT NULL,
                created INTEGER NOT NULL,
                FOREIGN KEY(session_id) REFERENCES sessions(id) ON DELETE CASCADE
            )
            "#,
                Vec::new(),
            )
            .await?;
        self.db
            .execute(
                r#"
            CREATE TABLE IF NOT EXISTS mobile_prompt_receipts (
                message_id TEXT PRIMARY KEY,
                session_id TEXT NOT NULL,
                digest TEXT NOT NULL,
                FOREIGN KEY(session_id) REFERENCES sessions(id) ON DELETE CASCADE
            )
            "#,
                Vec::new(),
            )
            .await?;
        self.init_device_jobs().await?;
        self.db
            .execute(
                r#"
            CREATE TABLE IF NOT EXISTS events (
                seq INTEGER PRIMARY KEY AUTOINCREMENT,
                event_id TEXT NOT NULL,
                tenant_id TEXT NOT NULL DEFAULT 'local',
                kind TEXT NOT NULL,
                aggregate_id TEXT,
                aggregate_seq INTEGER,
                owner_id TEXT,
                session_id TEXT,
                event_json TEXT NOT NULL,
                created INTEGER NOT NULL
            )
            "#,
                Vec::new(),
            )
            .await?;
        if !self.schema_migration_applied(6).await? {
            for (table, column) in [
                ("sessions", "tenant_id"),
                ("messages", "tenant_id"),
                ("prompt_queue", "tenant_id"),
                ("interaction_requests", "tenant_id"),
                ("events", "tenant_id"),
            ] {
                if !self.table_has_column(table, column).await? {
                    self.db
                        .execute(
                            &format!(
                                "ALTER TABLE {table} ADD COLUMN {column} TEXT NOT NULL DEFAULT 'local'"
                            ),
                            Vec::new(),
                        )
                        .await?;
                }
            }
            self.db
                .execute_transaction(vec![
                    (
                        "UPDATE sessions SET tenant_id = COALESCE((SELECT tenant_id FROM session_list_index WHERE session_id = sessions.id), 'local')".to_string(),
                        Vec::new(),
                    ),
                    (
                        "UPDATE messages SET tenant_id = COALESCE((SELECT tenant_id FROM sessions WHERE id = messages.session_id), 'local')".to_string(),
                        Vec::new(),
                    ),
                    (
                        "UPDATE prompt_queue SET tenant_id = COALESCE((SELECT tenant_id FROM sessions WHERE id = prompt_queue.session_id), 'local')".to_string(),
                        Vec::new(),
                    ),
                    (
                        "UPDATE interaction_requests SET tenant_id = COALESCE((SELECT tenant_id FROM sessions WHERE id = interaction_requests.session_id), 'local')".to_string(),
                        Vec::new(),
                    ),
                    (
                        "UPDATE events SET tenant_id = COALESCE((SELECT tenant_id FROM sessions WHERE id = events.session_id), 'local')".to_string(),
                        Vec::new(),
                    ),
                    (
                        "CREATE INDEX IF NOT EXISTS idx_sessions_tenant_updated ON sessions(tenant_id, updated DESC)".to_string(),
                        Vec::new(),
                    ),
                    (
                        "CREATE INDEX IF NOT EXISTS idx_messages_tenant_session_position ON messages(tenant_id, session_id, position)".to_string(),
                        Vec::new(),
                    ),
                    (
                        "CREATE INDEX IF NOT EXISTS idx_events_tenant_seq ON events(tenant_id, seq)".to_string(),
                        Vec::new(),
                    ),
                    (
                        "INSERT INTO schema_migrations (version, name, applied_at) VALUES (6, 'core-tenant-ownership', ?)".to_string(),
                        vec![int(store_i64(crate::now_millis()))],
                    ),
                ])
                .await?;
        }
        self.db
            .execute(
                r#"
            CREATE TABLE IF NOT EXISTS event_sequences (
                aggregate_id TEXT PRIMARY KEY,
                seq INTEGER NOT NULL,
                owner_id TEXT
            )
            "#,
                Vec::new(),
            )
            .await?;
        self.db.execute(event_retention::SCHEMA, Vec::new()).await?;
        self.db
            .execute(
                r#"
            CREATE TABLE IF NOT EXISTS session_runs (
                id TEXT PRIMARY KEY,
                session_id TEXT NOT NULL,
                status TEXT NOT NULL,
                created INTEGER NOT NULL,
                updated INTEGER NOT NULL,
                error_json TEXT,
                FOREIGN KEY(session_id) REFERENCES sessions(id) ON DELETE CASCADE
            )
            "#,
                Vec::new(),
            )
            .await?;
        self.db
            .execute(
                r#"
            CREATE TABLE IF NOT EXISTS session_run_inputs (
                run_id TEXT PRIMARY KEY,
                admission_id TEXT NOT NULL UNIQUE,
                request_json TEXT NOT NULL,
                delivery TEXT NOT NULL,
                saved_message_id TEXT,
                FOREIGN KEY(run_id) REFERENCES session_runs(id) ON DELETE CASCADE
            )
            "#,
                Vec::new(),
            )
            .await?;
        self.db
            .execute(
                r#"
            CREATE TABLE IF NOT EXISTS session_run_claims (
                session_id TEXT PRIMARY KEY REFERENCES sessions(id) ON DELETE CASCADE,
                run_id TEXT NOT NULL,
                request_json TEXT NOT NULL,
                attempts INTEGER NOT NULL DEFAULT 0
            )
            "#,
                Vec::new(),
            )
            .await?;
        self.db
            .execute(
                r#"
            CREATE TABLE IF NOT EXISTS session_context_epochs (
                session_id TEXT PRIMARY KEY,
                baseline_json TEXT NOT NULL,
                snapshot_json TEXT NOT NULL,
                generation INTEGER NOT NULL,
                baseline_seq INTEGER NOT NULL,
                updated INTEGER NOT NULL,
                FOREIGN KEY(session_id) REFERENCES sessions(id) ON DELETE CASCADE
            )
            "#,
                Vec::new(),
            )
            .await?;
        self.ensure_prompt_queue_columns().await?;
        self.db
            .execute(
                r#"
            CREATE INDEX IF NOT EXISTS idx_events_missing_aggregate
            ON events(seq)
            WHERE aggregate_id IS NULL OR aggregate_seq IS NULL
            "#,
                Vec::new(),
            )
            .await?;
        self.db
            .execute(
                "CREATE INDEX IF NOT EXISTS idx_sessions_updated ON sessions(updated)",
                Vec::new(),
            )
            .await?;
        self.db
            .execute(
                "CREATE INDEX IF NOT EXISTS idx_messages_session_position ON messages(session_id, position)",
                Vec::new(),
            )
            .await?;
        self.db
            .execute(
                "CREATE INDEX IF NOT EXISTS idx_prompt_queue_session_position ON prompt_queue(session_id, position)",
                Vec::new(),
            )
            .await?;
        self.db
            .execute(
                "CREATE INDEX IF NOT EXISTS idx_events_seq ON events(seq)",
                Vec::new(),
            )
            .await?;
        self.db
            .execute(
                "CREATE UNIQUE INDEX IF NOT EXISTS idx_events_event_id ON events(event_id)",
                Vec::new(),
            )
            .await?;
        self.db
            .execute(
                "CREATE INDEX IF NOT EXISTS idx_events_session_seq ON events(session_id, seq)",
                Vec::new(),
            )
            .await?;
        self.db
            .execute(
                "CREATE INDEX IF NOT EXISTS idx_events_aggregate_seq ON events(aggregate_id, aggregate_seq)",
                Vec::new(),
            )
            .await?;
        self.db
            .execute(
                "CREATE INDEX IF NOT EXISTS idx_session_runs_session_updated ON session_runs(session_id, updated)",
                Vec::new(),
            )
            .await?;
        self.db
            .execute(
                "CREATE INDEX IF NOT EXISTS idx_workflows_active ON workflows(active, updated)",
                Vec::new(),
            )
            .await?;
        self.db
            .execute(
                "CREATE INDEX IF NOT EXISTS idx_workflow_runs_history ON workflow_runs(activation_id, scheduled_at DESC)",
                Vec::new(),
            )
            .await?;
        self.db.execute(
            "CREATE INDEX IF NOT EXISTS idx_workflow_runs_retry_due ON workflow_runs(status, next_attempt_at)",
            Vec::new(),
        ).await?;
        self.migrate_semantic().await?;
        self.migrate_memory_semantic().await?;
        Ok(())
    }

    /// Vector-embedding mirror of `messages` for semantic search. Rows
    /// with a NULL embedding are tombstones for messages with no searchable
    /// text, so the indexer doesn't retry them forever.
    async fn migrate_semantic(&self) -> anyhow::Result<()> {
        self.db
            .execute(
                r#"
            CREATE TABLE IF NOT EXISTS message_embeddings (
                message_id TEXT PRIMARY KEY,
                tenant_id TEXT NOT NULL DEFAULT 'local',
                session_id TEXT NOT NULL,
                created INTEGER NOT NULL,
                model TEXT NOT NULL,
                embedding BLOB
            )
            "#,
                Vec::new(),
            )
            .await?;
        if !self
            .table_has_column("message_embeddings", "tenant_id")
            .await?
        {
            self.db
                .execute(
                    "ALTER TABLE message_embeddings ADD COLUMN tenant_id TEXT NOT NULL DEFAULT 'local'",
                    Vec::new(),
                )
                .await?;
            self.db
                .execute(
                    "UPDATE message_embeddings SET tenant_id = COALESCE((SELECT tenant_id FROM sessions WHERE id = message_embeddings.session_id), 'local')",
                    Vec::new(),
                )
                .await?;
        }
        self.db
            .execute(
                "CREATE INDEX IF NOT EXISTS idx_message_embeddings_tenant_session ON message_embeddings(tenant_id, session_id)",
                Vec::new(),
            )
            .await?;
        Ok(())
    }

    pub(crate) fn semantic_search_supported(&self) -> bool {
        true
    }

    /// Messages that still need an embedding for `model` — new messages plus
    /// anything indexed under a different model (a model switch re-indexes).
    /// Sessions with an active run are skipped so streamed messages are only
    /// embedded once they've stopped changing.
    pub(crate) async fn messages_missing_embeddings(
        &self,
        model: &str,
        session_ids: &[String],
        limit: usize,
    ) -> anyhow::Result<Vec<PendingEmbedding>> {
        if session_ids.is_empty() {
            return Ok(Vec::new());
        }
        let placeholders = vec!["?"; session_ids.len()].join(", ");
        let sql = format!(
            "SELECT m.session_id, m.id, m.created, m.message_json \
             FROM messages m \
             LEFT JOIN message_embeddings e \
               ON e.message_id = m.id AND (e.model = ? OR e.model = 'none') \
             WHERE e.message_id IS NULL AND m.session_id IN ({placeholders}) \
               AND m.session_id NOT IN (SELECT session_id FROM session_runs WHERE status IN ('running', 'retry')) \
             ORDER BY m.created DESC LIMIT ?"
        );
        let mut params = vec![text(model)];
        params.extend(session_ids.iter().cloned().map(text));
        params.push(int(limit.clamp(1, 256) as i64));
        let rows = self.db.fetch_all(&sql, params).await?;
        rows.into_iter()
            .map(|row| {
                Ok(PendingEmbedding {
                    session_id: row.get_str("session_id")?,
                    message_id: row.get_str("id")?,
                    created: row.get_i64("created")?,
                    message_json: row.get_str("message_json")?,
                })
            })
            .collect()
    }

    pub(crate) async fn upsert_message_embedding(
        &self,
        message_id: &str,
        session_id: &str,
        created: i64,
        model: &str,
        vector_json: &str,
    ) -> anyhow::Result<()> {
        self.db
            .execute(
                r#"
            INSERT INTO message_embeddings (message_id, tenant_id, session_id, created, model, embedding)
            VALUES (?, COALESCE((SELECT tenant_id FROM sessions WHERE id = ?), 'local'), ?, ?, ?, vector32(?))
            ON CONFLICT(message_id) DO UPDATE SET
                model = excluded.model,
                embedding = excluded.embedding
            "#,
                vec![
                    text(message_id),
                    text(session_id),
                    text(session_id),
                    int(created),
                    text(model),
                    text(vector_json),
                ],
            )
            .await?;
        Ok(())
    }

    /// Mark a message as having nothing to embed (no searchable text or
    /// undecodable JSON) so the indexer stops picking it up.
    pub(crate) async fn tombstone_message_embedding(
        &self,
        message_id: &str,
        session_id: &str,
        created: i64,
    ) -> anyhow::Result<()> {
        self.db
            .execute(
                r#"
            INSERT INTO message_embeddings (message_id, tenant_id, session_id, created, model, embedding)
            VALUES (?, COALESCE((SELECT tenant_id FROM sessions WHERE id = ?), 'local'), ?, ?, 'none', NULL)
            ON CONFLICT(message_id) DO UPDATE SET model = 'none', embedding = NULL
            "#,
                vec![
                    text(message_id),
                    text(session_id),
                    text(session_id),
                    int(created),
                ],
            )
            .await?;
        Ok(())
    }

    /// Rank indexed messages by cosine distance to an embedded query.
    /// Exact scan — fine at chat-history scale.
    pub(crate) async fn semantic_search(
        &self,
        scope: TenantQueryScope<'_>,
        query_vector_json: &str,
        model: &str,
        session_id: Option<&str>,
        limit: usize,
    ) -> anyhow::Result<Vec<SemanticSearchHit>> {
        self.semantic_search_in_directory(scope, query_vector_json, model, session_id, None, limit)
            .await
    }

    /// Apply exact project membership before ranking/limiting vector candidates.
    pub(crate) async fn semantic_search_in_directory(
        &self,
        scope: TenantQueryScope<'_>,
        query_vector_json: &str,
        model: &str,
        session_id: Option<&str>,
        directory: Option<&str>,
        limit: usize,
    ) -> anyhow::Result<Vec<SemanticSearchHit>> {
        let limit = limit.clamp(1, 50) as i64;
        let (sql, mut params) = match (scope, session_id) {
            (TenantQueryScope::Tenant(tenant), Some(session)) => (
                "SELECT e.session_id, e.message_id, m.message_json, \
                  vector_distance_cos(e.embedding, vector32(?)) AS distance \
                   FROM message_embeddings e JOIN messages m ON m.id = e.message_id \
                   WHERE e.model = ? AND e.embedding IS NOT NULL AND e.session_id = ? AND e.tenant_id = ? \
                  ORDER BY distance ASC LIMIT ?",
                vec![
                    text(query_vector_json),
                    text(model),
                    text(session),
                    text(tenant),
                    int(limit),
                ],
            ),
            (TenantQueryScope::Tenant(tenant), None) => (
                "SELECT e.session_id, e.message_id, m.message_json, \
                  vector_distance_cos(e.embedding, vector32(?)) AS distance \
                   FROM message_embeddings e JOIN messages m ON m.id = e.message_id \
                   WHERE e.model = ? AND e.embedding IS NOT NULL AND e.tenant_id = ? \
                  ORDER BY distance ASC LIMIT ?",
                vec![text(query_vector_json), text(model), text(tenant), int(limit)],
            ),
            (TenantQueryScope::LocalAll, Some(session)) => (
                "SELECT e.session_id, e.message_id, m.message_json, \
                  vector_distance_cos(e.embedding, vector32(?)) AS distance \
                  FROM message_embeddings e JOIN messages m ON m.id = e.message_id \
                  WHERE e.model = ? AND e.embedding IS NOT NULL AND e.session_id = ? \
                  ORDER BY distance ASC LIMIT ?",
                vec![text(query_vector_json), text(model), text(session), int(limit)],
            ),
            (TenantQueryScope::LocalAll, None) => (
                "SELECT e.session_id, e.message_id, m.message_json, \
                  vector_distance_cos(e.embedding, vector32(?)) AS distance \
                  FROM message_embeddings e JOIN messages m ON m.id = e.message_id \
                  WHERE e.model = ? AND e.embedding IS NOT NULL \
                  ORDER BY distance ASC LIMIT ?",
                vec![text(query_vector_json), text(model), int(limit)],
            ),
        };
        // Directory is a selection constraint, not an authorization grant.
        // Keep the tenant/session predicates and filter before the SQL LIMIT.
        let sql = if let Some(directory) = directory {
            params.insert(params.len() - 1, text(directory));
            sql.replacen(
                "ORDER BY",
                "AND EXISTS (SELECT 1 FROM sessions s WHERE s.id = e.session_id \
                 AND json_extract(s.info_json, '$.directory') = ?) ORDER BY",
                1,
            )
        } else {
            sql.to_string()
        };
        let rows = self.db.fetch_all(&sql, params).await?;
        let mut hits = Vec::new();
        for row in rows {
            let json = row.get_str("message_json")?;
            let Ok(message) = serde_json::from_str::<MessageWithParts>(&json) else {
                continue;
            };
            let (role, created, content) = search_document(&message);
            let excerpt: String = content.replace('\n', " ").chars().take(200).collect();
            hits.push(SemanticSearchHit {
                session_id: row.get_str("session_id")?,
                message_id: row.get_str("message_id")?,
                role,
                created,
                excerpt,
                distance: row.get_f64("distance")?,
                score: 0.0,
                session: None,
            });
        }
        Ok(hits)
    }

    /// Vector-embedding mirror of host-provided memory documents. Keyed by the
    /// adapter's stable document key;
    /// `content_hash` detects edits so recall re-embeds only changed files.
    /// Same turso-only gating as `message_embeddings`.
    async fn migrate_memory_semantic(&self) -> anyhow::Result<()> {
        self.db
            .execute(
                r#"
            CREATE TABLE IF NOT EXISTS memory_embeddings (
                path TEXT PRIMARY KEY,
                root TEXT NOT NULL,
                content_hash TEXT NOT NULL,
                model TEXT NOT NULL,
                updated INTEGER NOT NULL,
                embedding BLOB
            )
            "#,
                Vec::new(),
            )
            .await?;
        self.db
            .execute(
                "CREATE INDEX IF NOT EXISTS idx_memory_embeddings_root ON memory_embeddings(root)",
                Vec::new(),
            )
            .await?;
        Ok(())
    }

    /// (path, content_hash) for every indexed memory file under `root` and
    /// `model` — recall diffs this against the files on disk to find what
    /// needs (re)embedding.
    pub(crate) async fn memory_embedding_hashes(
        &self,
        root: &str,
        model: &str,
    ) -> anyhow::Result<Vec<(String, String)>> {
        let rows = self
            .db
            .fetch_all(
                "SELECT path, content_hash FROM memory_embeddings \
                 WHERE root = ? AND model = ? AND embedding IS NOT NULL",
                vec![text(root), text(model)],
            )
            .await?;
        rows.into_iter()
            .map(|row| Ok((row.get_str("path")?, row.get_str("content_hash")?)))
            .collect()
    }

    pub(crate) async fn upsert_memory_embedding(
        &self,
        path: &str,
        root: &str,
        content_hash: &str,
        model: &str,
        updated: i64,
        vector_json: &str,
    ) -> anyhow::Result<()> {
        self.db
            .execute(
                r#"
            INSERT INTO memory_embeddings (path, root, content_hash, model, updated, embedding)
            VALUES (?, ?, ?, ?, ?, vector32(?))
            ON CONFLICT(path) DO UPDATE SET
                root = excluded.root,
                content_hash = excluded.content_hash,
                model = excluded.model,
                updated = excluded.updated,
                embedding = excluded.embedding
            "#,
                vec![
                    text(path),
                    text(root),
                    text(content_hash),
                    text(model),
                    int(updated),
                    text(vector_json),
                ],
            )
            .await?;
        Ok(())
    }

    /// Drop index rows for memory files that no longer exist on disk.
    pub(crate) async fn delete_memory_embedding(&self, path: &str) -> anyhow::Result<()> {
        self.db
            .execute(
                "DELETE FROM memory_embeddings WHERE path = ?",
                vec![text(path)],
            )
            .await?;
        Ok(())
    }

    /// Rank indexed memory files by cosine distance to an embedded query.
    /// Exact scan — memory stores are tens of files, not millions.
    pub(crate) async fn memory_semantic_search(
        &self,
        roots: &[String],
        query_vector_json: &str,
        model: &str,
        limit: usize,
    ) -> anyhow::Result<Vec<(String, f64)>> {
        if roots.is_empty() {
            return Ok(Vec::new());
        }
        let placeholders = vec!["?"; roots.len()].join(", ");
        let sql = format!(
            "SELECT path, vector_distance_cos(embedding, vector32(?)) AS distance \
             FROM memory_embeddings \
             WHERE model = ? AND embedding IS NOT NULL AND root IN ({placeholders}) \
             ORDER BY distance ASC LIMIT ?"
        );
        let mut params = vec![text(query_vector_json), text(model)];
        params.extend(roots.iter().map(|root| text(root)));
        params.push(int(limit.clamp(1, 100) as i64));
        let rows = self.db.fetch_all(&sql, params).await?;
        rows.into_iter()
            .map(|row| Ok((row.get_str("path")?, row.get_f64("distance")?)))
            .collect()
    }

    /// Relevance-ranked transcript search over Turso's persistent full-text index.
    pub(crate) async fn search_messages(
        &self,
        scope: TenantQueryScope<'_>,
        query: &str,
        session_id: Option<&str>,
        limit: usize,
    ) -> anyhow::Result<Vec<MessageSearchHit>> {
        self.search_messages_in_directory(scope, query, session_id, None, limit)
            .await
    }

    /// Exact project selection is applied to canonical roots before counting hits.
    pub(crate) async fn search_messages_in_directory(
        &self,
        scope: TenantQueryScope<'_>,
        query: &str,
        session_id: Option<&str>,
        directory: Option<&str>,
        limit: usize,
    ) -> anyhow::Result<Vec<MessageSearchHit>> {
        self.search_index(scope, query, session_id, directory, limit, false, None)
            .await
    }

    /// Ranked transcript or conversation retrieval shared by the navigator and tools.
    pub(crate) async fn search_index(
        &self,
        scope: TenantQueryScope<'_>,
        query: &str,
        session_id: Option<&str>,
        directory: Option<&str>,
        limit: usize,
        conversations: bool,
        claims: Option<&crate::caller::CallerClaims>,
    ) -> anyhow::Result<Vec<MessageSearchHit>> {
        let started = crate::perf::now();
        let result = conversation_search::search(
            &self.db, scope, query, session_id, directory, limit.clamp(1, 100),
            conversations, claims,
        )
        .await;
        tracing::debug!(
            target: "neoism_agent::search",
            duration_ms = crate::perf::elapsed_ms(started),
            hits = result.as_ref().map_or(0, Vec::len),
            conversations,
            failed = result.is_err(),
            error = result.as_ref().err().map(|error| error.to_string()),
            directory,
            "conversation search completed"
        );
        result
    }

    pub(crate) async fn search_result_sessions(&self, ids: &[String]) -> anyhow::Result<HashMap<String, SessionInfo>> {
        if ids.is_empty() { return Ok(HashMap::new()); }
        let placeholders = vec!["?"; ids.len()].join(",");
        let rows = self.db.fetch_all(
            &format!("SELECT info_json FROM sessions WHERE id IN ({placeholders})"),
            ids.iter().map(text).collect(),
        ).await?;
        let mut sessions = rows.into_iter().map(|row| decode_json(row.get_str("info_json")?)).collect::<anyhow::Result<Vec<SessionInfo>>>()?;
        self.hydrate_host_associations(&mut sessions).await?;
        Ok(sessions.into_iter().map(|session| (session.id.to_string(), session)).collect())
    }

    pub(crate) async fn search_indexing(&self) -> anyhow::Result<bool> {
        conversation_search::indexing(&self.db).await
    }

    #[cfg(test)]
    pub(crate) async fn flush_search_index(&self) -> anyhow::Result<()> {
        conversation_search::flush(&self.db).await
    }

    async fn ensure_prompt_queue_columns(&self) -> anyhow::Result<()> {
        if !self.table_has_column("prompt_queue", "saved_message_id").await? {
            self.db.execute("ALTER TABLE prompt_queue ADD COLUMN saved_message_id TEXT", Vec::new()).await?;
        }
        if !self.table_has_column("prompt_queue", "kind").await? {
            self.db.execute("ALTER TABLE prompt_queue ADD COLUMN kind TEXT NOT NULL DEFAULT 'prompt'", Vec::new()).await?;
        }
        self.db.execute("CREATE UNIQUE INDEX IF NOT EXISTS idx_prompt_queue_pending_compact ON prompt_queue(session_id) WHERE kind = 'compact'", Vec::new()).await?;
        if !self.table_has_column("prompt_queue", "delivery").await? {
            self.db
                .execute(
                    "ALTER TABLE prompt_queue ADD COLUMN delivery TEXT NOT NULL DEFAULT 'queue'",
                    Vec::new(),
                )
                .await?;
        }
        Ok(())
    }

    async fn table_has_column(&self, table: &str, column: &str) -> anyhow::Result<bool> {
        let rows = self
            .db
            .fetch_all(&format!("PRAGMA table_info({table})"), Vec::new())
            .await?;
        for row in rows {
            if row.get_str("name")? == column {
                return Ok(true);
            }
        }
        Ok(false)
    }

    async fn schema_migration_applied(&self, version: i64) -> anyhow::Result<bool> {
        Ok(self
            .db
            .fetch_optional(
                "SELECT version FROM schema_migrations WHERE version = ?",
                vec![int(version)],
            )
            .await?
            .is_some())
    }

    /// Exact `catalog_activity::families` membership for one key, without loading
    /// conversation blobs or relying on the asynchronously backfilled list index.
    /// Hints can name a root outside the parent tree; ancestors are needed to
    /// reject overridden descendants and to preserve orphan/cycle behavior.
    pub(crate) async fn catalog_family_members(&self, root: &str) -> anyhow::Result<std::collections::HashSet<String>> {
        // Turso does not support recursive CTEs. Walk indexed frontiers in
        // bounded batches instead; UNION/visited sets terminate corrupt cycles.
        const COLUMNS: &str = "id, json_extract(info_json, '$.parentId') AS parent_id, CASE WHEN json_type(info_json, '$.executionRootSessionID') = 'text' THEN json_extract(info_json, '$.executionRootSessionID') END AS execution_root";
        let mut rows = self.db.fetch_all(
            &format!("SELECT {COLUMNS} FROM sessions WHERE id = ? UNION SELECT {COLUMNS} FROM sessions WHERE json_extract(info_json, '$.executionRootSessionID') = ?"),
            vec![text(root), text(root)],
        ).await?;
        let mut graph = HashMap::new();
        let mut candidates = std::collections::HashSet::new();
        for row in rows.drain(..) {
            let id = row.get_str("id")?;
            candidates.insert(id.clone());
            graph.insert(id, (row.get_opt_str("parent_id")?, row.get_opt_str("execution_root")?));
        }
        let mut frontier = vec![root.to_string()];
        let mut expanded = std::collections::HashSet::new();
        while !frontier.is_empty() {
            let batch = std::mem::take(&mut frontier);
            // Equality seeks use the expression index; Turso scans for IN.
            // Small compounds bound planner/VM stack usage as well.
            for chunk in batch.chunks(16) {
                let query = vec![
                    format!("SELECT {COLUMNS} FROM sessions WHERE json_extract(info_json, '$.parentId') = ?");
                    chunk.len()
                ].join(" UNION ALL ");
                let children = self.db.fetch_all(
                    &query,
                    chunk.iter().map(text).collect(),
                ).await?;
                for row in children {
                    let id = row.get_str("id")?;
                    candidates.insert(id.clone());
                    if expanded.insert(id.clone()) { frontier.push(id.clone()); }
                    graph.insert(id, (row.get_opt_str("parent_id")?, row.get_opt_str("execution_root")?));
                }
            }
        }
        let mut attempted = std::collections::HashSet::new();
        loop {
            let parents: std::collections::HashSet<_> = graph.values()
                .filter_map(|(parent, _)| parent.as_ref())
                .filter(|parent| !graph.contains_key(*parent) && !attempted.contains(*parent))
                .cloned().collect();
            if parents.is_empty() { break; }
            let parents: Vec<_> = parents.into_iter().collect();
            for chunk in parents.chunks(128) {
                let placeholders = vec!["?"; chunk.len()].join(",");
                let ancestors = self.db.fetch_all(
                    &format!("SELECT {COLUMNS} FROM sessions WHERE id IN ({placeholders})"),
                    chunk.iter().map(text).collect(),
                ).await?;
                for row in ancestors {
                    graph.insert(row.get_str("id")?, (row.get_opt_str("parent_id")?, row.get_opt_str("execution_root")?));
                }
            }
            attempted.extend(parents);
        }
        let mut family = std::collections::HashSet::new();
        for id in candidates {
            let mut current = id.as_str();
            let mut visited = std::collections::HashSet::new();
            while visited.insert(current) {
                let Some(parent) = graph.get(current).and_then(|(parent, _)| parent.as_deref()) else { break };
                if !graph.contains_key(parent) { break; }
                current = parent;
            }
            let resolved = graph.get(&id).and_then(|(_, hint)| hint.as_deref()).unwrap_or(current);
            if resolved == root { family.insert(id); }
        }
        Ok(family)
    }

    /// Parent-descendant closure, including the requested key even if its row
    /// is absent. Unlike catalogue membership, execution-root hints do not
    /// affect this graph. Read only IDs via the canonical parent index: the
    /// list sidecar may still be backfilling, and unrelated session/hosting
    /// hydration must not gate a session-scoped event subscription.
    pub(crate) async fn session_descendant_ids(
        &self,
        root: &str,
    ) -> anyhow::Result<std::collections::HashSet<String>> {
        let mut family = std::collections::HashSet::from([root.to_string()]);
        let mut frontier = vec![root.to_string()];
        // Turso does not support recursive CTEs. Bound each indexed frontier
        // query, and enqueue only newly discovered IDs to terminate cycles.
        while !frontier.is_empty() {
            let batch = std::mem::take(&mut frontier);
            // Small compounds also bound Turso planner/VM stack usage.
            for chunk in batch.chunks(16) {
                // Turso does not use this expression index for IN. Keep
                // each frontier edge an indexed equality seek via UNION ALL.
                let query = vec![
                    "SELECT id FROM sessions WHERE json_extract(info_json, '$.parentId') = ?";
                    chunk.len()
                ].join(" UNION ALL ");
                let children = self.db.fetch_all(
                    &query,
                    chunk.iter().map(text).collect(),
                ).await?;
                for row in children {
                    let id = row.get_str("id")?;
                    if family.insert(id.clone()) {
                        frontier.push(id);
                    }
                }
            }
        }
        Ok(family)
    }

    /// Routing metadata for the catalog SSE baseline. Completed sidecars contain
    /// compact summaries, not saved context/tool snapshots. Older databases may
    /// still be backfilling: retain the canonical fallback until that completes.
    pub(crate) async fn list_catalog_sessions(&self) -> anyhow::Result<Vec<SessionInfo>> {
        if !self.session_list_index_ready().await? {
            return self.list_sessions().await;
        }
        let rows = self.db.fetch_all(
            "SELECT session_id, directory, path, parent_id, title, updated, archived, tenant_id, workspace_id, summary_json FROM session_list_index ORDER BY updated DESC",
            vec![],
        ).await?;
        let mut sessions = rows.iter().map(session_list_info_from_row)
            .collect::<anyhow::Result<Vec<_>>>()?;
        // Existing summaries deliberately omit most extra fields. Recover only
        // explicit execution-root hints via their expression index, including
        // empty-string hints; never reopen every canonical JSON blob.
        let hints = self.db.fetch_all(
            "SELECT id, json_extract(info_json, '$.executionRootSessionID') AS root FROM sessions WHERE json_extract(info_json, '$.executionRootSessionID') >= '' AND json_type(info_json, '$.executionRootSessionID') = 'text'",
            vec![],
        ).await?;
        let hints: HashMap<_, _> = hints.into_iter().map(|row| {
            Ok((row.get_str("id")?, row.get_str("root")?))
        }).collect::<anyhow::Result<_>>()?;
        for session in &mut sessions {
            if let Some(root) = hints.get(session.id.as_str()) {
                session.extra.insert(crate::execution_activity::EXECUTION_ROOT_KEY.into(), json!(root));
            }
        }
        self.hydrate_host_associations(&mut sessions).await?;
        Ok(sessions)
    }

    /// A lifecycle/status invalidation needs one compact metadata row, not its
    /// multi-megabyte saved context. Canonical existence and root hints are read
    /// in the same statement; fall back safely for an unbackfilled legacy row.
    pub(crate) async fn catalog_session(&self, id: &str) -> anyhow::Result<Option<SessionInfo>> {
        let row = self.db.fetch_optional(
            "SELECT i.session_id, i.directory, i.path, i.parent_id, i.title, i.updated, i.archived, i.tenant_id, i.workspace_id, i.summary_json, CASE WHEN json_type(s.info_json, '$.executionRootSessionID') = 'text' THEN json_extract(s.info_json, '$.executionRootSessionID') END AS execution_root FROM sessions s JOIN session_list_index i ON i.session_id = s.id WHERE s.id = ?",
            vec![text(id)],
        ).await?;
        let Some(row) = row else { return self.get_session(id).await; };
        let mut session = session_list_info_from_row(&row)?;
        if let Some(root) = row.get_opt_str("execution_root")? {
            session.extra.insert(crate::execution_activity::EXECUTION_ROOT_KEY.into(), json!(root));
        }
        self.hydrate_host_associations(std::slice::from_mut(&mut session)).await?;
        Ok(Some(session))
    }

    /// Load only one parent's canonical children. Callers which need completion
    /// records or authorization extras must retain full rows, not list summaries.
    pub(crate) async fn list_child_sessions(
        &self,
        parent_id: &str,
    ) -> anyhow::Result<Vec<SessionInfo>> {
        // The JSON expression index is not used by the engine: that query
        // parsed every stored session (~145 ms, and it held the database so
        // concurrent requests stalled). The list sidecar's indexed parent_id
        // finds the children; only their rows are decoded.
        let rows = if self.session_list_index_ready().await? {
            self.db.fetch_all(
                "SELECT s.info_json FROM session_list_index i JOIN sessions s ON s.id = i.session_id WHERE i.parent_id = ? ORDER BY i.updated DESC",
                vec![text(parent_id)],
            ).await?
        } else {
            self.db.fetch_all(
                "SELECT info_json FROM sessions WHERE json_extract(info_json, '$.parentId') = ? ORDER BY updated DESC",
                vec![text(parent_id)],
            ).await?
        };
        let mut sessions = rows
            .into_iter()
            .map(|row| decode_json(row.get_str("info_json")?))
            .collect::<anyhow::Result<Vec<SessionInfo>>>()?;
        self.hydrate_host_associations(&mut sessions).await?;
        Ok(sessions)
    }

    pub(crate) async fn neo_session(&self, scope: &str) -> anyhow::Result<Option<SessionInfo>> {
        let row = self.db.fetch_optional("SELECT info_json FROM sessions WHERE json_extract(info_json, '$.neoOwnerKey') = ?", vec![text(scope)]).await?;
        row.map(|row| decode_json(row.get_str("info_json")?)).transpose()
    }

    pub(crate) async fn list_task_sessions(&self, parent_id: &str) -> anyhow::Result<Vec<SessionInfo>> {
        let mut sessions = self.list_child_sessions(parent_id).await?;
        let rows = self.db.fetch_all("SELECT info_json FROM sessions WHERE json_extract(info_json, '$.neoSessionId') = ?", vec![text(parent_id)]).await?;
        for row in rows {
            sessions.push(decode_json(row.get_str("info_json")?)?);
        }
        Ok(sessions)
    }

    pub(crate) async fn list_sessions(&self) -> anyhow::Result<Vec<SessionInfo>> {
        let rows = self
            .db
            .fetch_all(
                "SELECT info_json FROM sessions ORDER BY updated DESC",
                Vec::new(),
            )
            .await?;
        let mut sessions = rows
            .into_iter()
            .map(|row| decode_json(row.get_str("info_json")?))
            .collect::<anyhow::Result<Vec<SessionInfo>>>()?;
        self.hydrate_host_associations(&mut sessions).await?;
        Ok(sessions)
    }

    pub(crate) async fn messaging_chats(&self, source: &SessionInfo, limit: usize) -> anyhow::Result<Vec<SessionInfo>> {
        let tenant = crate::caller::session_tenant(source);
        let rows = self.db.fetch_all(
            &format!("SELECT s.id FROM sessions s LEFT JOIN session_messaging_settings m ON m.session_id = s.id WHERE COALESCE(m.enabled, 1) = 1 AND s.id != ?2 AND {} AND json_extract(info_json, '$.parentId') IS NULL AND json_extract(info_json, '$.time.archived') IS NULL ORDER BY updated DESC LIMIT ?3", hosting::tenant_predicate("s", "id", "?1")),
            vec![text(tenant), text(source.id.as_str()), int(limit as i64)],
        ).await?;
        let mut chats = Vec::new();
        for row in rows {
            // A hosting association can change the effective tenant/workspace.
            // Never expose catalog entries using the raw storage tenant alone.
            if let Some(session) = self.get_session(&row.get_str("id")?).await? {
                if session.parent_id.is_none() && crate::session_messaging::can_share(source, &session) {
                    chats.push(session);
                }
            }
        }
        Ok(chats)
    }

    pub(crate) async fn configure_session_messaging(&self, id: &str, enabled: bool) -> anyhow::Result<()> {
        // Consent is separate from mutable session snapshots, so an unrelated
        // run's stale update cannot undo revocation. The JSON flag is display-only.
        self.db.execute_transaction(vec![
            ("INSERT INTO session_messaging_settings(session_id, enabled) VALUES (?, ?) ON CONFLICT(session_id) DO UPDATE SET enabled = excluded.enabled".into(), vec![text(id), int(i64::from(enabled))]),
            ("UPDATE sessions SET info_json = json_set(info_json, '$.sessionMessaging.enabled', json(?)) WHERE id = ?".into(), vec![text(if enabled {"true"} else {"false"}), text(id)]),
        ]).await?;
        Ok(())
    }

    pub(crate) async fn session_messaging_enabled(&self, id: &str) -> anyhow::Result<bool> {
        Ok(self.db.fetch_optional("SELECT enabled FROM session_messaging_settings WHERE session_id = ?", vec![text(id)]).await?
            .is_none_or(|row| row.get_i64("enabled").ok() == Some(1)))
    }

    /// Records that `requester_id` asked `child_id` something. Re-granting the
    /// same `grant_id` (an idempotent retry) is a no-op.
    pub(crate) async fn grant_session_message_reply(&self, child_id: &str, requester_id: &str, grant_id: &str) -> anyhow::Result<()> {
        self.db.execute_transaction(vec![
            ("UPDATE session_message_reply_grants SET reply_message_id = 'superseded' WHERE child_id = ?1 AND requester_id = ?2 AND reply_message_id IS NULL AND NOT EXISTS (SELECT 1 FROM session_message_reply_grants WHERE grant_id = ?3)".into(), vec![text(child_id), text(requester_id), text(grant_id)]),
            ("INSERT OR IGNORE INTO session_message_reply_grants(grant_id, child_id, requester_id) VALUES (?, ?, ?)".into(), vec![text(grant_id), text(child_id), text(requester_id)]),
        ]).await?;
        Ok(())
    }

    /// Spends one outstanding request for this reply. A grant already spent by
    /// the same `reply_message_id` still authorizes it, so retries stay safe.
    pub(crate) async fn consume_session_message_reply(&self, child_id: &str, requester_id: &str, reply_message_id: &str) -> anyhow::Result<bool> {
        if self.db.fetch_optional(
            "SELECT 1 FROM session_message_reply_grants WHERE child_id = ? AND requester_id = ? AND reply_message_id = ?",
            vec![text(child_id), text(requester_id), text(reply_message_id)],
        ).await?.is_some() {
            return Ok(true);
        }
        Ok(self.db.execute(
            "UPDATE session_message_reply_grants SET reply_message_id = ?1 WHERE child_id = ?2 AND requester_id = ?3 AND reply_message_id IS NULL AND grant_id GLOB 'reply_request_*'",
            vec![text(reply_message_id), text(child_id), text(requester_id)],
        ).await? > 0)
    }

    /// Returns a grant spent by a reply that was never enqueued.
    pub(crate) async fn release_session_message_reply(&self, child_id: &str, reply_message_id: &str) -> anyhow::Result<()> {
        self.db.execute(
            "UPDATE session_message_reply_grants SET reply_message_id = NULL WHERE child_id = ? AND reply_message_id = ?",
            vec![text(child_id), text(reply_message_id)],
        ).await?;
        Ok(())
    }

    pub(crate) async fn expire_session_message_replies(&self, child_id: &str) -> anyhow::Result<()> {
        self.db.execute("UPDATE session_message_reply_grants SET reply_message_id = 'completed' WHERE child_id = ? AND reply_message_id IS NULL", vec![text(child_id)]).await?;
        Ok(())
    }

    pub(crate) async fn messaging_inbox(&self, id: &str, limit: usize) -> anyhow::Result<Vec<MessageWithParts>> {
        let rows = self.db.fetch_all(
            "SELECT message_json FROM messages WHERE session_id = ? AND id GLOB 'msg_peer_*' ORDER BY position DESC LIMIT ?",
            vec![text(id), int(limit as i64)],
        ).await?;
        rows.into_iter().rev().map(|row| decode_json(row.get_str("message_json")?)).collect()
    }

    pub(crate) async fn list_root_sessions_page(
        &self,
        scope: TenantQueryScope<'_>,
        exact_directory: bool,
        exclude_pinned: bool,
        directory: Option<&str>,
        path: Option<&str>,
        start: Option<u64>,
        search: Option<&str>,
        cursor: Option<&SessionListCursor>,
        limit: Option<usize>,
    ) -> anyhow::Result<SessionListPage> {
        let limit = limit.unwrap_or(50).clamp(1, 200);
        let mut clauses = vec![
            "i.parent_id IS NULL".to_string(),
            NEOISM_ROOT_INDEX_CONDITION.to_string(),
        ];
        let mut params = Vec::new();
        if let TenantQueryScope::Tenant(tenant) = scope {
            clauses.push(hosting::tenant_predicate("i", "session_id", "?1"));
            params.push(text(tenant));
        }
        if exclude_pinned {
            // Match the global pin query exactly, including missing/false flags.
            // Apply before LIMIT so globally displayed pins cannot starve a page.
            clauses.push("json_type(i.summary_json, '$.pinned') IS NOT 'true'".to_string());
        }
        if let Some(directory) = directory {
            if exact_directory {
                // Apply saved-project membership before ordering/LIMIT. Newer
                // namespace-associated chats must not consume this project's page.
                clauses.push("i.directory = ?".to_string());
                params.push(text(directory));
            } else {
                clauses.push("(i.directory = ? OR i.session_id IN (SELECT h.session_id FROM hosted_chat_sessions h JOIN hosted_chat_directories d ON d.workspace_id = h.workspace_id WHERE d.directory = ?))".to_string());
                params.push(text(directory));
                params.push(text(directory));
            }
        }
        if let Some(path) = path {
            clauses.push("i.path = ?".to_string());
            params.push(text(path));
        }
        if let Some(start) = start {
            clauses.push("i.updated >= ?".to_string());
            params.push(int(store_i64(start)));
        }
        if let Some(search) = search.filter(|value| !value.is_empty()) {
            clauses.push("LOWER(i.title) LIKE ?".to_string());
            params.push(text(format!("%{}%", search.to_lowercase())));
        }
        if let Some(cursor) = cursor {
            clauses.push(
                "(i.updated < ? OR (i.updated = ? AND i.session_id < ?))".to_string(),
            );
            params.push(int(store_i64(cursor.updated)));
            params.push(int(store_i64(cursor.updated)));
            params.push(text(&cursor.id));
        }
        params.push(int((limit + 1) as i64));
        let rows = self
            .db
            .fetch_all(
                &format!(
                    "SELECT i.session_id, i.directory, i.path, i.parent_id, i.title, i.updated, i.archived, i.tenant_id, i.workspace_id, i.summary_json FROM session_list_index i WHERE {} ORDER BY i.updated DESC, i.session_id DESC LIMIT ?",
                    clauses.join(" AND ")
                ),
                params,
            )
            .await?;
        let has_more = rows.len() > limit;
        let mut items = Vec::with_capacity(rows.len().min(limit));
        let mut last_key = None;
        for row in rows.into_iter().take(limit) {
            last_key = Some((
                row.get_i64("updated")?.max(0) as u64,
                row.get_str("session_id")?,
            ));
            items.push(session_list_info_from_row(&row)?);
        }
        self.hydrate_host_associations(&mut items).await?;
        Ok(SessionListPage {
            next_cursor: has_more.then(|| {
                let (updated, id) = last_key.expect("a page with more rows has an item");
                SessionListCursor::encode(updated, &id)
            }),
            items,
        })
    }

    /// Discover from compact root metadata, never session/history JSON. Authorization
    /// must precede aggregation: even MAX(updated) can disclose a denied chat.
    pub(crate) async fn session_projects(
        &self,
        scope: TenantQueryScope<'_>,
        claims: Option<&crate::caller::CallerClaims>,
    ) -> anyhow::Result<Vec<(String, u64)>> {
        let mut params = Vec::new();
        let tenant = if let TenantQueryScope::Tenant(tenant) = scope {
            params.push(text(tenant));
            format!(" AND {}", hosting::tenant_predicate("i", "session_id", "?1"))
        } else {
            String::new()
        };
        // Without caller claims or hosting overlays there is nothing to hydrate
        // or authorize per root. Aggregate in SQL instead of decoding every chat.
        // Hosted associations can canonicalize the returned session directory;
        // retain the root-list hydration path when any such overlays exist.
        if claims.is_none()
            && self.db.fetch_optional("SELECT session_id FROM hosted_chat_sessions LIMIT 1", Vec::new()).await?.is_none()
        {
            let rows = self.db.fetch_all(
                &format!("SELECT i.directory, MAX(i.updated) AS updated FROM session_list_index i WHERE i.parent_id IS NULL AND {NEOISM_ROOT_INDEX_CONDITION}{tenant} AND (json_type(i.summary_json, '$.externalAgent') IS NULL OR json_extract(i.summary_json, '$.externalAgent.historyState') = 'neoism_only') GROUP BY i.directory ORDER BY updated DESC, i.directory ASC"),
                params,
            ).await?;
            return rows.into_iter().map(|row| Ok((
                row.get_str("directory")?, row.get_i64("updated")?.max(0) as u64,
            ))).collect();
        }
        // No LIMIT: a crowded project must never starve an older project.
        // Existing partial root indexes cover this scan; no messages are joined.
        let rows = self.db.fetch_all(
            &format!("SELECT i.session_id, i.directory, i.path, i.parent_id, i.title, i.updated, i.archived, i.tenant_id, i.workspace_id, i.summary_json FROM session_list_index i WHERE i.parent_id IS NULL AND {NEOISM_ROOT_INDEX_CONDITION}{tenant}"),
            params,
        ).await?;
        let mut sessions = rows.iter().map(session_list_info_from_row)
            .collect::<anyhow::Result<Vec<_>>>()?;
        self.hydrate_host_associations(&mut sessions).await?;
        let mut directories = BTreeMap::<String, u64>::new();
        for session in sessions {
            if !crate::external_agent::catalog::is_neoism_owned_root(&session)
                || claims.is_some_and(|claims| !crate::caller::allows_session(claims, &session))
            {
                continue;
            }
            // Only the directory returned on the saved session forms a group.
            // Hosting namespace aliases can match a scoped list query, but are
            // not saved directories and would create duplicate empty groups.
            let updated = directories.entry(session.directory).or_default();
            *updated = (*updated).max(session.time.updated);
        }
        let mut items: Vec<_> = directories.into_iter().collect();
        items.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        Ok(items)
    }

    /// All pinned roots, independent of recent-page limits. Filter the compact
    /// index in SQL so unpinned roots are never decoded or hydrated.
    pub(crate) async fn pinned_root_sessions(
        &self,
        scope: TenantQueryScope<'_>,
        claims: Option<&crate::caller::CallerClaims>,
    ) -> anyhow::Result<Vec<SessionInfo>> {
        let mut params = Vec::new();
        let tenant = if let TenantQueryScope::Tenant(tenant) = scope {
            params.push(text(tenant));
            format!(" AND {}", hosting::tenant_predicate("i", "session_id", "?1"))
        } else {
            String::new()
        };
        let rows = self.db.fetch_all(
            &format!("SELECT i.session_id, i.directory, i.path, i.parent_id, i.title, i.updated, i.archived, i.tenant_id, i.workspace_id, i.summary_json FROM session_list_index i WHERE i.parent_id IS NULL AND json_type(i.summary_json, '$.pinned') = 'true' AND {NEOISM_ROOT_INDEX_CONDITION}{tenant} ORDER BY i.updated DESC, i.session_id DESC"),
            params,
        ).await?;
        let mut sessions = rows.iter().map(session_list_info_from_row)
            .collect::<anyhow::Result<Vec<_>>>()?;
        self.hydrate_host_associations(&mut sessions).await?;
        sessions.retain(|session| {
            crate::external_agent::catalog::is_neoism_owned_root(session)
                && claims.is_none_or(|claims| crate::caller::allows_session(claims, session))
        });
        Ok(sessions)
    }

    pub(crate) async fn session_list_index_ready(&self) -> anyhow::Result<bool> {
        Ok(self
            .db
            .fetch_optional(
                "SELECT state FROM data_migrations WHERE name = 'session-list-index-v1'",
                Vec::new(),
            )
            .await?
            .is_some_and(|row| {
                row.get_str("state").is_ok_and(|state| state == "complete")
            }))
    }

    /// Decode only sessions carrying a particular flattened `extra` key.
    /// Startup completion recovery uses this instead of parsing every stored
    /// session (whose context snapshots can be several megabytes each).
    pub(crate) async fn list_sessions_with_extra_key(
        &self,
        key: &str,
    ) -> anyhow::Result<Vec<SessionInfo>> {
        let rows = self
            .db
            .fetch_all(
                "SELECT info_json FROM sessions WHERE info_json LIKE ? ORDER BY updated DESC",
                vec![text(format!("%\"{key}\"%"))],
            )
            .await?;
        let mut sessions = rows
            .into_iter()
            .map(|row| decode_json(row.get_str("info_json")?))
            .collect::<anyhow::Result<Vec<SessionInfo>>>()?;
        self.hydrate_host_associations(&mut sessions).await?;
        Ok(sessions)
    }

    pub(crate) async fn insert_session(&self, info: &SessionInfo) -> anyhow::Result<()> {
        self.insert_session_with_minister(info, None).await
    }

    pub(crate) async fn insert_session_with_minister(
        &self,
        info: &SessionInfo,
        minister: Option<&neoism_agent_service_api::Minister>,
    ) -> anyhow::Result<()> {
        let mut writes = vec![
            (
                "INSERT INTO sessions (id, tenant_id, info_json, updated) VALUES (?, ?, ?, ?)".into(),
                vec![
                    text(info.id.to_string()),
                    text(crate::caller::session_tenant(info)),
                    text(serde_json::to_string(info)?),
                    int(store_i64(info.time.updated)),
                ],
            ),
            session_list_index_statement(info)?,
            conversation_search::dirty_session(info.id.as_str()),
        ];
        if let Some(profile) = minister {
            // A new root cannot have an existing office. Any conflict must roll
            // back the session and both projections, never update another chat.
            writes.push((
                "INSERT INTO session_cabinet (session_id, directory, minister, governor, tenant, title_only, appointment)
                 VALUES (?, ?, ?, '', 'local', 0, lower(hex(randomblob(16))))".into(),
                vec![text(info.id.as_str()), text(&info.directory), text(serde_json::to_string(profile)?)],
            ));
        }
        self.db.execute_transaction(writes).await
    }

    pub(crate) async fn upsert_workflow(
        &self,
        projection: &crate::workflow::WorkflowProjection,
    ) -> anyhow::Result<()> {
        self.write_workflow_projection(projection, None, None).await
    }

    pub(crate) async fn activate_scheduled_workflow_action(
        &self,
        projection: &crate::workflow::WorkflowProjection,
        identity: &str,
    ) -> anyhow::Result<()> {
        anyhow::ensure!(projection.active && projection.definition.action.is_some());
        self.write_workflow_projection(projection, Some(identity), None).await
    }

    pub(crate) async fn pin_rune_prompt(&self, projection: &crate::workflow::WorkflowProjection, origin: &str) -> anyhow::Result<()> {
        anyhow::ensure!(projection.active && projection.definition.action.is_none());
        self.write_workflow_projection(projection, None, Some(origin)).await
    }

    #[cfg(unix)]
    pub(crate) async fn save_paused_prompt(&self, projection: &crate::workflow::WorkflowProjection, previous_hash: &str) -> anyhow::Result<()> {
        anyhow::ensure!(!projection.active && !projection.definition.active && projection.definition.action.is_none());
        // Keep any Rune marker so discovery cannot reactivate the edited source.
        let changed = self.db.execute(
            "UPDATE workflows SET source_hash = ?, definition_json = ?, updated = ?, last_scheduled_at = NULL,
                scheduled_action_approval = NULL, event_epoch = event_epoch + 1
             WHERE activation_id = ? AND workspace_root = ? AND workflow_id = ? AND source_path = ? AND source_hash = ? AND active = 0",
            vec![text(&projection.source_hash), text(serde_json::to_string(&projection.definition)?), int(store_i64(projection.updated)),
                text(&projection.activation_id), text(&projection.workspace_root), text(&projection.workflow_id),
                text(&projection.source_path), text(previous_hash)],
        ).await?;
        anyhow::ensure!(changed == 1, "Paused workflow binding changed");
        Ok(())
    }

    /// The marker survives pause and invalidation, so ordinary source discovery cannot
    /// reactivate a changed source from its frontmatter. Epochs fence in-flight claims.
    pub(crate) async fn rune_prompt_pin(&self, activation: &str) -> anyhow::Result<Option<(i64, String)>> {
        self.db.fetch_optional("SELECT event_epoch, rune_prompt_origin FROM workflows WHERE activation_id = ? AND rune_prompt_origin IS NOT NULL", vec![text(activation)]).await?
            .map(|row| Ok((row.get_i64("event_epoch")?, row.get_str("rune_prompt_origin")?))).transpose()
    }

    pub(crate) async fn invalidate_rune_prompt(&self, activation: &str, epoch: i64) -> anyhow::Result<bool> {
        Ok(self.db.execute("UPDATE workflows SET active = 0, event_epoch = event_epoch + 1, updated = ? WHERE activation_id = ? AND active = 1 AND event_epoch = ? AND rune_prompt_origin IS NOT NULL",
            vec![int(store_i64(crate::now_millis())), text(activation), int(epoch)]).await? > 0)
    }

    async fn write_workflow_projection(
        &self,
        projection: &crate::workflow::WorkflowProjection,
        scheduled_action_approval: Option<&str>,
        rune_prompt_origin: Option<&str>,
    ) -> anyhow::Result<()> {
        let changed = self.db
            .execute(
                r#"INSERT INTO workflows
                (activation_id, workflow_id, workspace_root, source_path, source_hash,
                 definition_json, active, activated_at, last_scheduled_at, updated, scheduled_action_approval, rune_prompt_origin)
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
                ON CONFLICT(activation_id) DO UPDATE SET
                  event_epoch = workflows.event_epoch + CASE WHEN
                    workflows.active <> excluded.active OR workflows.source_hash <> excluded.source_hash
                    OR workflows.source_path <> excluded.source_path
                     OR workflows.definition_json <> excluded.definition_json
                      OR excluded.scheduled_action_approval IS NOT NULL OR excluded.rune_prompt_origin IS NOT NULL THEN 1 ELSE 0 END,
                  source_path = excluded.source_path,
                  source_hash = excluded.source_hash,
                  definition_json = excluded.definition_json,
                  active = excluded.active,
                   scheduled_action_approval = excluded.scheduled_action_approval,
                   rune_prompt_origin = excluded.rune_prompt_origin,
                   last_scheduled_at = CASE WHEN excluded.rune_prompt_origin IS NOT NULL THEN NULL ELSE workflows.last_scheduled_at END,
                   activated_at = CASE WHEN excluded.scheduled_action_approval IS NOT NULL OR excluded.rune_prompt_origin IS NOT NULL
                     THEN excluded.activated_at ELSE workflows.activated_at END,
                   updated = excluded.updated
                 WHERE workflows.rune_prompt_origin IS NULL OR excluded.rune_prompt_origin IS NOT NULL"#,
                vec![
                    text(&projection.activation_id),
                    text(&projection.workflow_id),
                    text(&projection.workspace_root),
                    text(&projection.source_path),
                    text(&projection.source_hash),
                    text(serde_json::to_string(&projection.definition)?),
                    int(i64::from(projection.active)),
                    int(store_i64(projection.activated_at)),
                    projection
                        .last_scheduled_at
                        .map(|value| int(store_i64(value)))
                        .unwrap_or(SqlValue::Null),
                    int(store_i64(projection.updated)),
                    scheduled_action_approval.map(text).unwrap_or(SqlValue::Null),
                    rune_prompt_origin.map(text).unwrap_or(SqlValue::Null),
                ],
            )
            .await?;
        anyhow::ensure!(changed > 0, "A Rune-pinned workflow requires explicit reactivation in Rune");
        Ok(())
    }

    pub(crate) async fn set_workflow_active(
        &self,
        activation_id: &str,
        active: bool,
        updated: u64,
    ) -> anyhow::Result<bool> {
        Ok(self
            .db
            .execute(
                "UPDATE workflows SET event_epoch = event_epoch + CASE WHEN active <> ? OR scheduled_action_approval IS NOT NULL THEN 1 ELSE 0 END, active = ?, updated = ?, scheduled_action_approval = NULL WHERE activation_id = ? AND (rune_prompt_origin IS NULL OR ? = 0)",
                vec![
                    int(i64::from(active)),
                    int(i64::from(active)),
                    int(store_i64(updated)),
                    text(activation_id),
                    int(i64::from(active)),
                ],
            )
            .await?
            > 0)
    }

    pub(crate) async fn scheduled_workflow_action_grant(
        &self,
        projection: &crate::workflow::WorkflowProjection,
    ) -> anyhow::Result<Option<(i64, String)>> {
        let row = self.db.fetch_optional(
            "SELECT event_epoch, scheduled_action_approval FROM workflows WHERE activation_id = ? AND active = 1 AND source_path = ? AND source_hash = ? AND scheduled_action_approval IS NOT NULL",
            vec![text(&projection.activation_id), text(&projection.source_path), text(&projection.source_hash)],
        ).await?;
        row.map(|row| Ok((row.get_i64("event_epoch")?, row.get_str("scheduled_action_approval")?))).transpose()
    }

    pub(crate) async fn get_workflow(
        &self,
        activation_id: &str,
    ) -> anyhow::Result<Option<crate::workflow::WorkflowProjection>> {
        let row = self
            .db
            .fetch_optional(
                "SELECT * FROM workflows WHERE activation_id = ?",
                vec![text(activation_id)],
            )
            .await?;
        row.map(decode_workflow_projection).transpose()
    }

    pub(crate) async fn list_active_workflows(
        &self,
    ) -> anyhow::Result<Vec<crate::workflow::WorkflowProjection>> {
        self.db
            .fetch_all(
                "SELECT * FROM workflows WHERE active = 1 ORDER BY workflow_id",
                Vec::new(),
            )
            .await?
            .into_iter()
            .map(decode_workflow_projection)
            .collect()
    }

    pub(crate) async fn list_workflows(
        &self,
    ) -> anyhow::Result<Vec<crate::workflow::WorkflowProjection>> {
        self.db
            .fetch_all("SELECT * FROM workflows ORDER BY workflow_id", Vec::new())
            .await?
            .into_iter()
            .map(decode_workflow_projection)
            .collect()
    }

    pub(crate) async fn claim_workflow_run(
        &self,
        run: &crate::workflow::WorkflowRun,
        concurrency: &crate::workflow::WorkflowConcurrencyPolicy,
    ) -> anyhow::Result<bool> {
        if concurrency.mode == crate::workflow::WorkflowConcurrencyMode::Replace {
            let results = self.db.execute_transaction_with_results(vec![
                (workflow_run_insert_sql(None), workflow_run_insert_params(run, None)),
                (
                    "UPDATE workflow_runs SET status = 'replaced', finished_at = ?, lease_owner = NULL, lease_expires_at = NULL WHERE activation_id = ? AND id <> ? AND status IN ('queued', 'running') AND changes() > 0".to_string(),
                    vec![int(store_i64(crate::now_millis())), text(&run.activation_id), text(&run.id)],
                ),
            ]).await?;
            return Ok(results.first().copied().unwrap_or_default() > 0);
        }
        Ok(self.db.execute(
                r#"INSERT OR IGNORE INTO workflow_runs
                (id, activation_id, workflow_id, scheduled_at, started_at, finished_at,
                  session_id, status, trigger, error, created, attempt, root_run_id, retry_of,
                  next_attempt_at, lease_owner, lease_expires_at)
                SELECT ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?
                WHERE NOT EXISTS (
                  SELECT 1 FROM workflow_runs
                  WHERE activation_id = ? AND status IN ('queued', 'running')
                  LIMIT 1 OFFSET ?
                )"#,
                workflow_run_insert_params(run, Some(concurrency.max_running)),
            ).await? > 0)
    }

    /// Internal-only checkpoint. The caller must first authenticate and validate the
    /// configured HTTP endpoint and discover this push event on that connection.
    #[allow(dead_code)]
    pub(crate) async fn workflow_event_checkpoint(
        &self,
        projection: &crate::workflow::WorkflowProjection,
        server: &str,
        event: &crate::mcp_events::EventType,
        binding_digest: &[u8; 32],
    ) -> anyhow::Result<Option<WorkflowEventCheckpoint>> {
        anyhow::ensure!(projection.definition.action.is_none(), "MCP events require a prompt workflow");
        anyhow::ensure!(event.supports_push() && !event.name.trim().is_empty()
            && event.name.len() <= 512, "invalid workflow push event type");
        anyhow::ensure!(!server.is_empty() && server.len() <= 128 && server.trim() == server,
            "invalid configured event server name");
        let stream_key = workflow_event_stream_key(projection, server, &event.name, binding_digest)?;
        let row = self.db.fetch_optional(
            r#"SELECT w.event_epoch, COALESCE(c.sequence, 0) AS sequence, c.cursor
               FROM workflows w LEFT JOIN workflow_event_checkpoints c
                 ON c.activation_id = w.activation_id AND c.stream_key = ?
               WHERE w.activation_id = ? AND w.workspace_root = ? AND w.source_path = ?
                 AND w.source_hash = ? AND w.definition_json = ? AND w.active = 1"#,
            vec![text(&stream_key), text(&projection.activation_id), text(&projection.workspace_root),
                text(&projection.source_path), text(&projection.source_hash),
                text(serde_json::to_string(&projection.definition)?)],
        ).await?;
        row.map(|row| Ok(WorkflowEventCheckpoint {
            activation_id: projection.activation_id.clone(), stream_key,
            name: event.name.clone(), epoch: row.get_i64("event_epoch")?,
            sequence: row.get_i64("sequence")?, cursor: row.get_opt_str("cursor")?,
        })).transpose()
    }

    /// Admit a single delivery. No write is made on a stale lease, duplicate, or
    /// capacity denial. The caller must not read ahead after a capacity denial.
    /// `event_pending` is consumed only by the explicitly bound dispatcher.
    #[allow(dead_code)]
    pub(crate) async fn admit_workflow_event(
        &self,
        checkpoint: &mut WorkflowEventCheckpoint,
        event: &crate::mcp_events::Event,
    ) -> anyhow::Result<WorkflowEventAdmission> {
        anyhow::ensure!(event.name == checkpoint.name, "unrelated workflow event");
        anyhow::ensure!(!event.event_id.is_empty() && event.event_id.len() <= 4096,
            "invalid workflow event identity");
        anyhow::ensure!(event.cursor.as_ref().is_none_or(|cursor| cursor.len() <= 4096),
            "invalid workflow replay cursor");
        anyhow::ensure!(event.timestamp.len() <= 128, "invalid workflow event timestamp");
        let payload = serde_json::to_string(&event.data)?;
        anyhow::ensure!(payload.len() <= 16 * 1024, "workflow event payload exceeds 16 KiB");
        let now = store_i64(crate::now_millis());
        let id = format!("wfr_event_{now}_{}", crate::slug());
        let sequence = checkpoint.sequence.checked_add(1).context("workflow event checkpoint exhausted")?;
        // Missing/null event cursors mean no replay position was supplied. Keep the
        // last committed non-null cursor, and still advance the commit sequence.
        let cursor = event.cursor.clone().or_else(|| checkpoint.cursor.clone());
        let activation = &checkpoint.activation_id;
        let stream = &checkpoint.stream_key;
        let results = self.db.execute_transaction_with_results(vec![
            (r#"INSERT INTO workflow_runs
                (id, activation_id, workflow_id, scheduled_at, status, trigger, created, root_run_id)
                SELECT ?, w.activation_id, w.workflow_id,
                    MAX(?, COALESCE((SELECT MAX(r.scheduled_at) + 1 FROM workflow_runs r
                        WHERE r.activation_id = w.activation_id), 0)),
                    'event_pending', 'mcpEvent', ?, ?
                FROM workflows w WHERE w.activation_id = ? AND w.active = 1 AND w.event_epoch = ?
                  AND COALESCE((SELECT c.sequence FROM workflow_event_checkpoints c
                    WHERE c.activation_id = w.activation_id AND c.stream_key = ?), 0) = ?
                  AND NOT EXISTS (SELECT 1 FROM workflow_event_deliveries d
                    WHERE d.activation_id = w.activation_id AND d.stream_key = ? AND d.event_id = ?)
                  AND NOT EXISTS (SELECT 1 FROM workflow_runs r WHERE r.activation_id = w.activation_id
                    AND r.status IN ('queued', 'running'))
                  AND NOT EXISTS (SELECT 1 FROM workflow_runs r JOIN workflow_event_deliveries prior ON prior.run_id = r.id
                    WHERE r.activation_id = w.activation_id AND r.status = 'event_pending'
                      AND prior.admission_epoch = w.event_epoch AND prior.stream_key = ?)
                  AND NOT EXISTS (SELECT 1 FROM workflow_event_deliveries d
                    WHERE d.activation_id = w.activation_id LIMIT 1 OFFSET 1024)"#.into(),
                vec![text(&id), int(now), int(now), text(&id), text(activation), int(checkpoint.epoch),
                    text(stream), int(checkpoint.sequence), text(stream), text(&event.event_id), text(stream)]),
            (r#"INSERT INTO workflow_event_deliveries
                (activation_id, stream_key, event_id, run_id, admission_epoch, event_name, event_timestamp, data_json)
                SELECT ?, ?, ?, ?, ?, ?, ?, ? WHERE changes() = 1"#.into(),
                vec![text(activation), text(stream), text(&event.event_id), text(&id),
                    int(checkpoint.epoch), text(&event.name), text(&event.timestamp), text(payload)]),
            (r#"INSERT INTO workflow_event_checkpoints (activation_id, stream_key, sequence, cursor)
                SELECT ?, ?, ?, ? WHERE changes() = 1
                ON CONFLICT(activation_id, stream_key) DO UPDATE SET sequence = excluded.sequence, cursor = excluded.cursor"#.into(),
                vec![text(activation), text(stream), int(sequence), opt_text(cursor.clone())]),
        ]).await?;
        if results.first() == Some(&1) {
            checkpoint.sequence = sequence;
            checkpoint.cursor = cursor;
            return Ok(WorkflowEventAdmission::Admitted(id));
        }
        // Distinguish replay duplicates from backpressure without ever checkpointing a
        // repeated event. A stale reader must stop even if this delivery is a duplicate.
        let duplicate = self.db.fetch_optional(
            r#"SELECT 1 AS found FROM workflow_event_deliveries d
                JOIN workflows w ON w.activation_id = d.activation_id
                JOIN workflow_event_checkpoints c ON c.activation_id = d.activation_id AND c.stream_key = d.stream_key
               WHERE d.activation_id = ? AND d.stream_key = ? AND d.event_id = ?
                 AND w.active = 1 AND w.event_epoch = ? AND c.sequence = ?"#,
            vec![text(activation), text(stream), text(&event.event_id), int(checkpoint.epoch), int(checkpoint.sequence)],
        ).await?.is_some();
        Ok(if duplicate { WorkflowEventAdmission::Duplicate } else { WorkflowEventAdmission::Blocked })
    }

    pub(crate) async fn pending_workflow_event(
        &self,
        projection: &crate::workflow::WorkflowProjection,
        server: &str,
        name: &str,
        digest: &[u8; 32],
    ) -> anyhow::Result<Option<PendingWorkflowEvent>> {
        let stream_key = workflow_event_stream_key(projection, server, name, digest)?;
        let row = self.db.fetch_optional(
            r#"SELECT r.*, d.data_json, d.admission_epoch FROM workflow_event_deliveries d
               JOIN workflow_runs r ON r.id = d.run_id JOIN workflows w ON w.activation_id = d.activation_id
               WHERE w.activation_id = ? AND w.source_hash = ? AND w.active = 1
                 AND d.stream_key = ? AND d.admission_epoch = w.event_epoch
                 AND r.status = 'event_pending' AND r.trigger = 'mcpEvent' LIMIT 1"#,
            vec![text(&projection.activation_id), text(&projection.source_hash), text(&stream_key)],
        ).await?;
        row.map(|row| {
            let data = serde_json::from_str(&row.get_str("data_json")?)?;
            let epoch = row.get_i64("admission_epoch")?;
            Ok(PendingWorkflowEvent { run: decode_workflow_run(row)?, data, epoch, stream_key })
        }).transpose()
    }

    /// Commit the only provider submission authorization with its stable session
    /// and user message. A crash after commit is ambiguous and is never retried.
    pub(crate) async fn submit_workflow_event(
        &self,
        pending: &PendingWorkflowEvent,
        session: &SessionInfo,
        message: &MessageWithParts,
    ) -> anyhow::Result<bool> {
        let sid = session.id.as_str();
        let mid = message_id(message);
        let results = self.db.execute_transaction_with_results(vec![
            (r#"UPDATE workflow_runs SET status = 'running', session_id = ?, started_at = ?
                WHERE id = ? AND trigger = 'mcpEvent' AND status = 'event_pending'
                  AND EXISTS (SELECT 1 FROM workflows w JOIN workflow_event_deliveries d
                        ON d.activation_id = w.activation_id WHERE d.run_id = workflow_runs.id
                        AND w.active = 1 AND w.event_epoch = ? AND d.admission_epoch = w.event_epoch AND d.stream_key = ?)
                  AND NOT EXISTS (SELECT 1 FROM workflow_runs other WHERE other.activation_id = workflow_runs.activation_id
                        AND other.status IN ('queued', 'running'))"#.into(),
                vec![text(sid), int(store_i64(crate::now_millis())), text(&pending.run.id), int(pending.epoch), text(&pending.stream_key)]),
            ("INSERT INTO sessions (id, tenant_id, info_json, updated) SELECT ?, 'local', ?, ? WHERE changes() = 1".into(),
                vec![text(sid), text(serde_json::to_string(session)?), int(store_i64(session.time.updated))]),
            ("INSERT INTO messages (id, tenant_id, session_id, message_json, created, position) SELECT ?, 'local', ?, ?, ?, 0 WHERE changes() = 1".into(),
                vec![text(&mid), text(sid), text(serde_json::to_string(message)?), int(store_i64(message_created(message)))]),
        ]).await?;
        Ok(results.first() == Some(&1))
    }

    pub(crate) async fn finish_workflow_event(
        &self,
        run: &crate::workflow::WorkflowRun,
        session_id: &str,
        reply: Option<&MessageWithParts>,
    ) -> anyhow::Result<bool> {
        let (status, error) = if reply.is_some() { ("completed", None) } else {
            ("failed", Some("restricted event prompt did not complete".into()))
        };
        let mut statements = vec![("UPDATE workflow_runs SET status = ?, finished_at = ?, error = ? WHERE id = ? AND session_id = ? AND trigger = 'mcpEvent' AND status = 'running'".into(),
            vec![text(status), int(store_i64(crate::now_millis())), opt_text(error), text(&run.id), text(session_id)])];
        if let Some(reply) = reply {
            let mid = message_id(reply);
            statements.push(("INSERT INTO messages (id, tenant_id, session_id, message_json, created, position) SELECT ?, 'local', ?, ?, ?, (SELECT COALESCE(MAX(position), -1) + 1 FROM messages WHERE session_id = ?) WHERE changes() = 1".into(),
                vec![text(mid), text(session_id), text(serde_json::to_string(reply)?), int(store_i64(message_created(reply))), text(session_id)]));
        }
        let results = self.db.execute_transaction_with_results(statements).await?;
        Ok(results.first() == Some(&1))
    }

    /// Atomically records a scheduled occurrence and advances its durable
    /// cursor. A restart can therefore observe both writes or neither, never a
    /// queued occurrence with a stale cursor. The cursor advances even when an
    /// overlapping run suppresses the insert, preserving scheduler coalescing.
    pub(crate) async fn claim_scheduled_workflow_run(
        &self,
        run: &crate::workflow::WorkflowRun,
        concurrency: &crate::workflow::WorkflowConcurrencyPolicy,
    ) -> anyhow::Result<bool> {
        self.claim_scheduled_workflow_run_inner(run, concurrency, None, false).await
    }

    pub(crate) async fn claim_scheduled_workflow_action(
        &self,
        run: &crate::workflow::WorkflowRun,
        concurrency: &crate::workflow::WorkflowConcurrencyPolicy,
        epoch: i64,
    ) -> anyhow::Result<bool> {
        anyhow::ensure!(concurrency.mode == crate::workflow::WorkflowConcurrencyMode::Forbid);
        self.claim_scheduled_workflow_run_inner(run, concurrency, Some(epoch), false).await
    }

    pub(crate) async fn claim_scheduled_rune_prompt(&self, run: &crate::workflow::WorkflowRun, concurrency: &crate::workflow::WorkflowConcurrencyPolicy, epoch: i64) -> anyhow::Result<bool> {
        anyhow::ensure!(concurrency.mode == crate::workflow::WorkflowConcurrencyMode::Forbid);
        self.claim_scheduled_workflow_run_inner(run, concurrency, Some(epoch), true).await
    }

    async fn claim_scheduled_workflow_run_inner(
        &self,
        run: &crate::workflow::WorkflowRun,
        concurrency: &crate::workflow::WorkflowConcurrencyPolicy,
        action_epoch: Option<i64>,
        rune: bool,
    ) -> anyhow::Result<bool> {
        let mut insert = if concurrency.mode
            == crate::workflow::WorkflowConcurrencyMode::Replace
        {
            r#"INSERT OR IGNORE INTO workflow_runs
                (id, activation_id, workflow_id, scheduled_at, started_at, finished_at,
                 session_id, status, trigger, error, created, attempt, root_run_id, retry_of,
                 next_attempt_at, lease_owner, lease_expires_at)
                SELECT ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?"#.to_owned()
        } else {
            r#"INSERT OR IGNORE INTO workflow_runs
                (id, activation_id, workflow_id, scheduled_at, started_at, finished_at,
                 session_id, status, trigger, error, created, attempt, root_run_id, retry_of,
                 next_attempt_at, lease_owner, lease_expires_at)
                SELECT ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?
                WHERE NOT EXISTS (SELECT 1 FROM workflow_runs WHERE activation_id = ? AND status IN ('queued', 'running') LIMIT 1 OFFSET ?)"#.to_string()
        };
        let mut insert_params = workflow_run_insert_params(
            run,
            (concurrency.mode != crate::workflow::WorkflowConcurrencyMode::Replace)
                .then_some(concurrency.max_running),
        );
        let mut advance = r#"UPDATE workflows
                SET last_scheduled_at = CASE WHEN last_scheduled_at IS NULL OR last_scheduled_at < ? THEN ? ELSE last_scheduled_at END,
                    updated = ? WHERE activation_id = ?"#.to_string();
        let slot = int(store_i64(run.scheduled_at));
        let mut advance_params = vec![slot.clone(), slot.clone(), int(store_i64(crate::now_millis())), text(&run.activation_id)];
        if let Some(epoch) = action_epoch {
            let grant = if rune { " AND active = 1 AND event_epoch = ? AND rune_prompt_origin IS NOT NULL" } else {
                " AND active = 1 AND event_epoch = ? AND scheduled_action_approval IS NOT NULL AND rune_prompt_origin IS NULL"
            };
            insert.push_str(" AND EXISTS (SELECT 1 FROM workflows WHERE activation_id = ?");
            insert.push_str(grant);
            insert.push_str(" AND (last_scheduled_at IS NULL OR last_scheduled_at < ?))");
            insert_params.extend([text(&run.activation_id), int(epoch), slot]);
            advance.push_str(grant);
            advance_params.push(int(epoch));
        } else {
            insert.push_str(if concurrency.mode == crate::workflow::WorkflowConcurrencyMode::Replace { " WHERE" } else { " AND" });
            insert.push_str(" EXISTS (SELECT 1 FROM workflows WHERE activation_id = ? AND rune_prompt_origin IS NULL)");
            insert_params.push(text(&run.activation_id));
            advance.push_str(" AND rune_prompt_origin IS NULL");
        }
        let mut statements = vec![(insert, insert_params)];
        let result_index = 0;
        if concurrency.mode == crate::workflow::WorkflowConcurrencyMode::Replace {
            statements.push(("UPDATE workflow_runs SET status = 'replaced', finished_at = ?, lease_owner = NULL, lease_expires_at = NULL WHERE activation_id = ? AND id <> ? AND status IN ('queued', 'running') AND changes() > 0".to_string(), vec![int(store_i64(crate::now_millis())), text(&run.activation_id), text(&run.id)]));
        }
        statements.push((advance, advance_params));
        let results = self.db.execute_transaction_with_results(statements).await?;
        Ok(results.get(result_index).copied().unwrap_or_default() > 0)
    }

    pub(crate) async fn update_workflow_run(
        &self,
        run_id: &str,
        status: &str,
        session_id: Option<&str>,
        error: Option<&str>,
        finished: bool,
    ) -> anyhow::Result<bool> {
        let now = crate::now_millis();
        let updated = self.db
            .execute(
                "UPDATE workflow_runs SET status = ?, session_id = COALESCE(?, session_id), started_at = COALESCE(started_at, ?), finished_at = ?, error = ?, lease_owner = CASE WHEN ? THEN NULL ELSE lease_owner END, lease_expires_at = CASE WHEN ? THEN NULL ELSE lease_expires_at END WHERE id = ? AND status NOT IN ('replaced')",
                vec![
                    text(status),
                    session_id.map(text).unwrap_or(SqlValue::Null),
                    int(store_i64(now)),
                    finished.then(|| int(store_i64(now))).unwrap_or(SqlValue::Null),
                    error.map(text).unwrap_or(SqlValue::Null),
                    int(i64::from(finished)),
                    int(i64::from(finished)),
                    text(run_id),
                ],
            )
            .await?;
        Ok(updated > 0)
    }

    pub(crate) async fn start_workflow_shell_run(
        &self,
        run: &crate::workflow::WorkflowRun,
    ) -> anyhow::Result<bool> {
        let Some(owner) = run.lease_owner.as_deref() else {
            return Ok(false);
        };
        let now = int(store_i64(crate::now_millis()));
        Ok(self.db.execute(
            "UPDATE workflow_runs SET status = 'running', started_at = ? WHERE id = ? AND status = 'queued' AND trigger = ? AND trigger IN ('manual', 'scheduledShell', 'manualCompose', 'scheduledCompose') AND lease_owner = ? AND lease_expires_at > ?",
            vec![now.clone(), text(&run.id), text(&run.trigger), text(owner), now],
        ).await? > 0)
    }

    pub(crate) async fn finish_workflow_shell_run(
        &self,
        run: &crate::workflow::WorkflowRun,
    ) -> anyhow::Result<bool> {
        let Some(owner) = run.lease_owner.as_deref() else {
            return Ok(false);
        };
        let result = run
            .shell_result
            .as_ref()
            .map(serde_json::to_string)
            .transpose()?;
        let compose = run.compose_result.as_ref().map(serde_json::to_string).transpose()?;
        Ok(self.db.execute(
            "UPDATE workflow_runs SET status = ?, finished_at = ?, error = ?, shell_result_json = ?, compose_result_json = ?, lease_owner = NULL, lease_expires_at = NULL WHERE id = ? AND status = 'running' AND lease_owner = ?",
            vec![text(&run.status), int(store_i64(run.finished_at.unwrap_or_else(crate::now_millis))),
                run.error.as_deref().map(text).unwrap_or(SqlValue::Null),
                result.as_deref().map(text).unwrap_or(SqlValue::Null), compose.as_deref().map(text).unwrap_or(SqlValue::Null), text(&run.id), text(owner)],
        ).await? > 0)
    }

    pub(crate) async fn list_workflow_runs(
        &self,
        activation_id: &str,
        limit: usize,
    ) -> anyhow::Result<Vec<crate::workflow::WorkflowRun>> {
        self.db
            .fetch_all(
                "SELECT * FROM workflow_runs WHERE activation_id = ? ORDER BY scheduled_at DESC LIMIT ?",
                vec![text(activation_id), int(limit.min(200) as i64)],
            )
            .await?
            .into_iter()
            .map(decode_workflow_run)
            .collect()
    }

    pub(crate) async fn get_workflow_run(
        &self,
        run_id: &str,
    ) -> anyhow::Result<Option<crate::workflow::WorkflowRun>> {
        self.db
            .fetch_optional(
                "SELECT * FROM workflow_runs WHERE id = ?",
                vec![text(run_id)],
            )
            .await?
            .map(decode_workflow_run)
            .transpose()
    }

    pub(crate) async fn schedule_workflow_retry(
        &self,
        failed: &crate::workflow::WorkflowRun,
        retry: &crate::workflow::WorkflowRun,
    ) -> anyhow::Result<bool> {
        let results = self.db.execute_transaction_with_results(vec![
            (
                "UPDATE workflow_runs SET status = ?, session_id = COALESCE(?, session_id), finished_at = ?, error = ?, lease_owner = NULL, lease_expires_at = NULL WHERE id = ? AND status IN ('queued', 'running')".to_string(),
                vec![text(&failed.status), opt_text(failed.session_id.clone()), int(store_i64(failed.finished_at.unwrap_or_else(crate::now_millis))), opt_text(failed.error.clone()), text(&failed.id)],
            ),
            (workflow_run_conditional_insert_sql(), workflow_run_insert_params(retry, None)),
        ]).await?;
        Ok(results.first().copied().unwrap_or_default() > 0
            && results.get(1).copied().unwrap_or_default() > 0)
    }

    pub(crate) async fn list_due_workflow_retries(
        &self,
        now: u64,
    ) -> anyhow::Result<Vec<crate::workflow::WorkflowRun>> {
        self.db.fetch_all(
            "SELECT r.* FROM workflow_runs r JOIN workflows w ON w.activation_id = r.activation_id WHERE w.active = 1 AND w.rune_prompt_origin IS NULL AND r.status = 'retry_waiting' AND r.next_attempt_at <= ? ORDER BY r.next_attempt_at, r.created",
            vec![int(store_i64(now))],
        ).await?.into_iter().map(decode_workflow_run).collect()
    }

    pub(crate) async fn next_workflow_retry_at(&self) -> anyhow::Result<Option<u64>> {
        Ok(self.db.fetch_optional(
            "SELECT MIN(r.next_attempt_at) AS next_attempt_at FROM workflow_runs r JOIN workflows w ON w.activation_id = r.activation_id WHERE w.active = 1 AND w.rune_prompt_origin IS NULL AND r.status = 'retry_waiting' AND r.next_attempt_at IS NOT NULL",
            Vec::new(),
        ).await?.and_then(|row| row.get_opt_i64("next_attempt_at").ok().flatten()).map(|value| value.max(0) as u64))
    }

    pub(crate) async fn claim_workflow_retry(
        &self,
        run: &crate::workflow::WorkflowRun,
        concurrency: &crate::workflow::WorkflowConcurrencyPolicy,
        lease_owner: &str,
        lease_expires_at: u64,
    ) -> anyhow::Result<bool> {
        let now = crate::now_millis();
        if concurrency.mode == crate::workflow::WorkflowConcurrencyMode::Replace {
            let results = self.db.execute_transaction_with_results(vec![
                ("UPDATE workflow_runs SET status = 'queued', next_attempt_at = NULL, lease_owner = ?, lease_expires_at = ? WHERE id = ? AND status = 'retry_waiting' AND next_attempt_at <= ?".to_string(), vec![text(lease_owner), int(store_i64(lease_expires_at)), text(&run.id), int(store_i64(now))]),
                ("UPDATE workflow_runs SET status = 'replaced', finished_at = ?, lease_owner = NULL, lease_expires_at = NULL WHERE activation_id = ? AND id <> ? AND status IN ('queued', 'running') AND changes() > 0".to_string(), vec![int(store_i64(now)), text(&run.activation_id), text(&run.id)]),
            ]).await?;
            return Ok(results.first().copied().unwrap_or_default() > 0);
        }
        Ok(self.db.execute(
            r#"UPDATE workflow_runs SET status = 'queued', next_attempt_at = NULL, lease_owner = ?, lease_expires_at = ?
               WHERE id = ? AND status = 'retry_waiting' AND next_attempt_at <= ?
               AND NOT EXISTS (SELECT 1 FROM workflow_runs WHERE activation_id = ? AND status IN ('queued', 'running') LIMIT 1 OFFSET ?)"#,
            vec![text(lease_owner), int(store_i64(lease_expires_at)), text(&run.id), int(store_i64(now)), text(&run.activation_id), int(i64::from(concurrency.max_running.saturating_sub(1)))],
        ).await? > 0)
    }

    pub(crate) async fn defer_workflow_retry(
        &self,
        run_id: &str,
        next_attempt_at: u64,
    ) -> anyhow::Result<()> {
        self.db.execute(
            "UPDATE workflow_runs SET next_attempt_at = ? WHERE id = ? AND status = 'retry_waiting'",
            vec![int(store_i64(next_attempt_at)), text(run_id)],
        ).await?;
        Ok(())
    }

    pub(crate) async fn list_unfinished_workflow_runs(
        &self,
    ) -> anyhow::Result<Vec<crate::workflow::WorkflowRun>> {
        self.db
            .fetch_all(
                "SELECT * FROM workflow_runs WHERE status IN ('queued', 'running') ORDER BY scheduled_at",
                Vec::new(),
            )
            .await?
            .into_iter()
            .map(decode_workflow_run)
            .collect()
    }

    pub(crate) async fn update_session(&self, info: &SessionInfo) -> anyhow::Result<()> {
        self.db
            .execute_transaction(vec![
                (
                    "UPDATE sessions SET tenant_id = ?, info_json = ?, updated = ? WHERE id = ?"
                        .to_string(),
                    vec![
                        text(crate::caller::session_tenant(info)),
                        text(serde_json::to_string(info)?),
                        int(store_i64(info.time.updated)),
                        text(info.id.to_string()),
                    ],
                ),
                session_list_index_statement(info)?,
                cabinet::invalidate_moved(info),
                cabinet::retire_work(info),
                conversation_search::dirty_session(info.id.as_str()),
            ])
            .await?;
        Ok(())
    }

    pub(crate) async fn clear_context_epoch(
        &self,
        session_id: &str,
    ) -> anyhow::Result<()> {
        self.db
            .execute(
                "DELETE FROM session_context_epochs WHERE session_id = ?",
                vec![text(session_id)],
            )
            .await?;
        Ok(())
    }

    pub(crate) async fn get_context_epoch(
        &self,
        session_id: &str,
    ) -> anyhow::Result<Option<crate::context_epoch::ContextEpoch>> {
        let row = self
            .db
            .fetch_optional(
                "SELECT baseline_json, snapshot_json, generation, baseline_seq, updated FROM session_context_epochs WHERE session_id = ?",
                vec![text(session_id)],
            )
            .await?;
        row.map(|row| {
            Ok(crate::context_epoch::ContextEpoch {
                baseline: decode_json(row.get_str("baseline_json")?)?,
                snapshot: decode_json(row.get_str("snapshot_json")?)?,
                generation: row.get_i64("generation")?.max(1) as u64,
                baseline_seq: row.get_i64("baseline_seq")?.max(0) as u64,
                updated: row.get_i64("updated")?.max(0) as u64,
            })
        })
        .transpose()
    }

    pub(crate) async fn message_sequence(&self, session_id: &str) -> anyhow::Result<u64> {
        Ok(self
            .db
            .fetch_scalar_i64(
                "SELECT COALESCE(MAX(position), 0) FROM messages WHERE session_id = ?",
                vec![text(session_id)],
            )
            .await?
            .max(0) as u64)
    }

    pub(crate) async fn get_session(
        &self,
        session_id: &str,
    ) -> anyhow::Result<Option<SessionInfo>> {
        let row = self
            .db
            .fetch_optional(
                "SELECT info_json FROM sessions WHERE id = ?",
                vec![text(session_id)],
            )
            .await?;
        let mut session: Option<SessionInfo> = row
            .map(|row| decode_json(row.get_str("info_json")?))
            .transpose()?;
        if let Some(session) = session.as_mut() {
            self.hydrate_host_associations(std::slice::from_mut(session))
                .await?;
        }
        Ok(session)
    }

    pub(crate) async fn get_session_for_tenant(
        &self,
        tenant_id: &str,
        session_id: &str,
    ) -> anyhow::Result<Option<SessionInfo>> {
        let row = self
            .db
            .fetch_optional(
                "SELECT info_json FROM sessions WHERE id = ? AND (tenant_id = ? OR (tenant_id = 'local' AND id IN (SELECT session_id FROM hosted_chat_sessions WHERE 'workspace:' || workspace_id = ?)) OR (? = 'local' AND id IN (SELECT session_id FROM hosted_chat_revocations WHERE 'workspace:' || workspace_id = sessions.tenant_id)))",
                vec![text(session_id), text(tenant_id), text(tenant_id), text(tenant_id)],
            )
            .await?;
        let mut session: Option<SessionInfo> = row
            .map(|row| decode_json(row.get_str("info_json")?))
            .transpose()?;
        if let Some(session) = session.as_mut() {
            self.hydrate_host_associations(std::slice::from_mut(session))
                .await?;
        }
        // A local row may be authoritatively associated without rewriting its
        // history tenant. Never let that lookup override explicit foreign ownership.
        if tenant_id != "local"
            && session.as_ref().is_some_and(|session| {
                crate::caller::session_tenant(session) != tenant_id
            })
        {
            return Ok(None);
        }
        Ok(session)
    }

    #[cfg(test)]
    pub(crate) async fn replace_execution_activity(
        &self,
        snapshot: &neoism_agent_core::ExecutionActivitySnapshot,
    ) -> anyhow::Result<()> {
        self.db
            .execute_transaction_with_results(vec![
                (
                    "DELETE FROM execution_activity_segments WHERE root_session_id = ?".to_string(),
                    vec![text(&snapshot.root_session_id)],
                ),
                (
                    r#"INSERT INTO execution_activity
                    (root_session_id, execution_id, root_message_id, completed_ms, revision, family_revision, finished, updated)
                    VALUES (?, ?, ?, ?, ?, 1, ?, ?)
                    ON CONFLICT(root_session_id) DO UPDATE SET
                      execution_id = excluded.execution_id,
                      root_message_id = excluded.root_message_id,
                      completed_ms = excluded.completed_ms,
                      revision = excluded.revision,
                      family_revision = execution_activity.family_revision + 1,
                      finished = excluded.finished,
                      updated = excluded.updated"#
                        .to_string(),
                    vec![
                        text(&snapshot.root_session_id),
                        text(&snapshot.execution_id),
                        text(&snapshot.root_message_id),
                        int(store_i64(snapshot.completed_ms)),
                        int(store_i64(snapshot.revision)),
                        int(i64::from(snapshot.finished)),
                        int(store_i64(crate::now_millis())),
                    ],
                ),
            ])
            .await?;
        Ok(())
    }

    pub(crate) async fn admit_execution_activity(
        &self,
        root_session_id: &str,
        execution_id: &str,
        root_message_id: &str,
        allowed_run_id: &str,
    ) -> anyhow::Result<Option<neoism_agent_core::ExecutionActivitySnapshot>> {
        self.admit_execution_activity_with_admission(
            root_session_id, execution_id, root_message_id, allowed_run_id, None,
        ).await
    }

    /// The admitting worker's pending rows belong to the incoming turn.
    /// Other family queues, live runs, segments and subtasks remain blockers.
    pub(crate) async fn admit_execution_activity_with_admission(
        &self,
        root_session_id: &str,
        execution_id: &str,
        root_message_id: &str,
        allowed_run_id: &str,
        admitting_session: Option<&str>,
    ) -> anyhow::Result<Option<neoism_agent_core::ExecutionActivitySnapshot>> {
        let now = crate::now_millis();
        self.db.execute_transaction(vec![
            (
                r#"UPDATE execution_activity SET
                     execution_id = CASE WHEN root_message_id = ? THEN execution_id ELSE ? END,
                     root_message_id = ?,
                     completed_ms = CASE WHEN root_message_id = ? THEN completed_ms ELSE 0 END,
                     revision = CASE WHEN root_message_id = ? THEN revision ELSE revision + 1 END,
                     family_revision = CASE WHEN root_message_id = ? THEN family_revision ELSE family_revision + 1 END,
                     finished = CASE WHEN root_message_id = ? THEN finished ELSE 0 END,
                     updated = ?
                   WHERE root_session_id = ? AND (root_message_id = ? OR (
                     finished = 1
                     AND NOT EXISTS (SELECT 1 FROM execution_activity_segments s WHERE s.root_session_id = ? AND s.execution_id = execution_activity.execution_id)
                     AND NOT EXISTS (SELECT 1 FROM execution_subtasks t WHERE t.execution_id = execution_activity.execution_id AND t.status = 'outstanding')
                     AND NOT EXISTS (SELECT 1 FROM session_runs r WHERE r.status = 'running' AND r.id <> ? AND (r.session_id = ? OR r.session_id IN (SELECT child_session_id FROM execution_subtasks WHERE execution_id = execution_activity.execution_id)))
                      AND NOT EXISTS (SELECT 1 FROM prompt_queue q WHERE (? = 0 OR q.session_id <> ?) AND (q.session_id = ? OR q.session_id IN (SELECT child_session_id FROM execution_subtasks WHERE execution_id = execution_activity.execution_id)))
                    ))"#.to_string(),
                vec![text(root_message_id), text(execution_id), text(root_message_id), text(root_message_id), text(root_message_id), text(root_message_id), text(root_message_id), int(store_i64(now)), text(root_session_id), text(root_message_id), text(root_session_id), text(allowed_run_id), text(root_session_id), int(i64::from(admitting_session.is_some())), text(admitting_session.unwrap_or_default()), text(root_session_id)],
            ),
            (
                "INSERT OR IGNORE INTO execution_activity (root_session_id, execution_id, root_message_id, completed_ms, revision, family_revision, finished, updated) SELECT ?, ?, ?, 0, 1, 1, 0, ? WHERE NOT EXISTS (SELECT 1 FROM session_runs r WHERE r.session_id = ? AND r.status = 'running' AND r.id <> ?)".to_string(),
                vec![text(root_session_id), text(execution_id), text(root_message_id), int(store_i64(now)), text(root_session_id), text(allowed_run_id)],
            ),
            (
                "DELETE FROM execution_session_activity WHERE root_session_id = ? AND execution_id <> (SELECT execution_id FROM execution_activity WHERE root_session_id = ?)".to_string(),
                vec![text(root_session_id), text(root_session_id)],
            ),
            (
                "INSERT OR IGNORE INTO execution_session_activity (root_session_id, execution_id, session_id, completed_ms) SELECT root_session_id, execution_id, root_session_id, 0 FROM execution_activity WHERE root_session_id = ?".to_string(),
                vec![text(root_session_id)],
            ),
        ]).await?;
        let snapshot = self.get_execution_activity(root_session_id).await?;
        Ok(snapshot.filter(|snapshot| snapshot.root_message_id == root_message_id))
    }

    /// Current execution rows only: no session listing or transcript hydration.
    pub(crate) async fn execution_activity_summaries(
        &self,
    ) -> anyhow::Result<Vec<crate::execution_activity::ExecutionSummary>> {
        self.db.fetch_all(
            "SELECT root_session_id, execution_id, revision, finished FROM execution_activity ORDER BY root_session_id",
            vec![],
        ).await?.into_iter().map(|row| Ok(crate::execution_activity::ExecutionSummary {
            root_session_id: row.get_str("root_session_id")?,
            execution_id: row.get_str("execution_id")?,
            revision: row.get_i64("revision")?.max(0) as u64,
            finished: row.get_i64("finished")? != 0,
        })).collect()
    }

    pub(crate) async fn get_execution_activity(
        &self,
        root_session_id: &str,
    ) -> anyhow::Result<Option<neoism_agent_core::ExecutionActivitySnapshot>> {
        let Some(row) = self
            .db
            .fetch_optional(
                "SELECT * FROM execution_activity WHERE root_session_id = ?",
                vec![text(root_session_id)],
            )
            .await?
        else {
            return Ok(None);
        };
        let segment_rows = self
            .db
            .fetch_all(
                "SELECT segment_id, session_id, started_at FROM execution_activity_segments WHERE root_session_id = ? AND execution_id = ?",
                vec![text(root_session_id), text(row.get_str("execution_id")?)],
            )
            .await?;
        let mut active_segments = std::collections::BTreeMap::new();
        let mut session_activities = std::collections::BTreeMap::new();
        for activity in self.db.fetch_all(
            "SELECT session_id, completed_ms FROM execution_session_activity WHERE root_session_id = ? AND execution_id = ?",
            vec![text(root_session_id), text(row.get_str("execution_id")?)],
        ).await? {
            session_activities.insert(
                activity.get_str("session_id")?,
                neoism_agent_core::ProviderActivitySnapshot {
                    completed_ms: activity.get_i64("completed_ms")?.max(0) as u64,
                    active_segments: std::collections::BTreeMap::new(),
                },
            );
        }
        for segment in segment_rows {
            let segment_id = segment.get_str("segment_id")?;
            let started_at = segment.get_i64("started_at")?.max(0) as u64;
            active_segments.insert(segment_id.clone(), started_at);
            session_activities
                .entry(segment.get_str("session_id")?)
                .or_insert_with(neoism_agent_core::ProviderActivitySnapshot::default)
                .active_segments
                .insert(segment_id, started_at);
        }
        Ok(Some(neoism_agent_core::ExecutionActivitySnapshot {
            execution_id: row.get_str("execution_id")?,
            root_session_id: row.get_str("root_session_id")?,
            root_message_id: row.get_str("root_message_id")?,
            completed_ms: row.get_i64("completed_ms")?.max(0) as u64,
            active_segments,
            session_activities,
            revision: row.get_i64("revision")?.max(0) as u64,
            finished: row.get_i64("finished")? != 0,
        }))
    }

    pub(crate) async fn insert_execution_segment(
        &self,
        root_session_id: &str,
        execution_id: &str,
        segment_id: &str,
        owner_instance_id: &str,
        session_id: &str,
        started_at: u64,
    ) -> anyhow::Result<bool> {
        let results = self.db
            .execute_transaction_with_results(vec![
                (
                    "INSERT OR IGNORE INTO execution_activity_segments (segment_id, root_session_id, execution_id, owner_instance_id, session_id, started_at) SELECT ?, ?, ?, ?, ?, ? WHERE EXISTS (SELECT 1 FROM execution_activity WHERE root_session_id = ? AND execution_id = ? AND finished = 0)".to_string(),
                    vec![text(segment_id), text(root_session_id), text(execution_id), text(owner_instance_id), text(session_id), int(store_i64(started_at)), text(root_session_id), text(execution_id)],
                ),
                (
                    "UPDATE execution_activity SET revision = revision + 1, updated = ? WHERE root_session_id = ? AND execution_id = ? AND changes() > 0".to_string(),
                    vec![int(store_i64(crate::now_millis())), text(root_session_id), text(execution_id)],
                ),
                (
                    "INSERT OR IGNORE INTO execution_session_activity (root_session_id, execution_id, session_id, completed_ms) SELECT ?, ?, ?, 0 WHERE EXISTS (SELECT 1 FROM execution_activity_segments WHERE segment_id = ? AND root_session_id = ? AND execution_id = ?)".to_string(),
                    vec![text(root_session_id), text(execution_id), text(session_id), text(segment_id), text(root_session_id), text(execution_id)],
                ),
            ])
            .await?;
        Ok(results.first().copied().unwrap_or(0) > 0)
    }

    pub(crate) async fn finish_execution_segment(
        &self,
        root_session_id: &str,
        execution_id: &str,
        segment_id: &str,
        ended_at: u64,
    ) -> anyhow::Result<bool> {
        let results = self.db
            .execute_transaction_with_results(vec![
                (
                    "INSERT OR IGNORE INTO execution_session_activity (root_session_id, execution_id, session_id, completed_ms) SELECT root_session_id, execution_id, session_id, 0 FROM execution_activity_segments WHERE segment_id = ? AND root_session_id = ? AND execution_id = ?".to_string(),
                    vec![text(segment_id), text(root_session_id), text(execution_id)],
                ),
                (
                    "UPDATE execution_session_activity SET completed_ms = completed_ms + MAX(0, ? - (SELECT started_at FROM execution_activity_segments WHERE segment_id = ? AND root_session_id = ? AND execution_id = ?)) WHERE root_session_id = ? AND execution_id = ? AND session_id = (SELECT session_id FROM execution_activity_segments WHERE segment_id = ? AND root_session_id = ? AND execution_id = ?) AND EXISTS (SELECT 1 FROM execution_activity_segments WHERE segment_id = ? AND root_session_id = ? AND execution_id = ?)".to_string(),
                    vec![int(store_i64(ended_at)), text(segment_id), text(root_session_id), text(execution_id), text(root_session_id), text(execution_id), text(segment_id), text(root_session_id), text(execution_id), text(segment_id), text(root_session_id), text(execution_id)],
                ),
                (
                    "UPDATE execution_activity SET completed_ms = completed_ms + MAX(0, ? - (SELECT started_at FROM execution_activity_segments WHERE segment_id = ? AND root_session_id = ? AND execution_id = ?)), revision = revision + 1, updated = ? WHERE root_session_id = ? AND execution_id = ? AND changes() > 0 AND EXISTS (SELECT 1 FROM execution_activity_segments WHERE segment_id = ? AND root_session_id = ? AND execution_id = ?)".to_string(),
                    vec![int(store_i64(ended_at)), text(segment_id), text(root_session_id), text(execution_id), int(store_i64(ended_at)), text(root_session_id), text(execution_id), text(segment_id), text(root_session_id), text(execution_id)],
                ),
                (
                    "DELETE FROM execution_activity_segments WHERE segment_id = ? AND root_session_id = ? AND execution_id = ? AND changes() > 0".to_string(),
                    vec![text(segment_id), text(root_session_id), text(execution_id)],
                ),
            ])
            .await?;
        Ok(results.get(1).copied().unwrap_or(0) > 0)
    }

    pub(crate) async fn mark_execution_finished(
        &self,
        root_session_id: &str,
        execution_id: &str,
    ) -> anyhow::Result<bool> {
        self.mark_execution_finished_with_admission(root_session_id, execution_id, None).await
    }

    pub(crate) async fn mark_execution_finished_with_admission(
        &self,
        root_session_id: &str,
        execution_id: &str,
        admitting_session: Option<&str>,
    ) -> anyhow::Result<bool> {
        Ok(self
            .db
            .execute(
                r#"UPDATE execution_activity
                   SET finished = 1, revision = revision + 1, updated = ?
                   WHERE root_session_id = ? AND execution_id = ? AND finished = 0
                     AND NOT EXISTS (
                       SELECT 1 FROM execution_activity_segments
                       WHERE root_session_id = ? AND execution_id = ?
                     )
                     AND NOT EXISTS (
                       SELECT 1 FROM execution_subtasks
                       WHERE execution_id = ? AND status = 'outstanding'
                     )
                     AND NOT EXISTS (
                       SELECT 1 FROM session_runs
                       WHERE status = 'running' AND (
                         session_id = ? OR session_id IN (
                           SELECT child_session_id FROM execution_subtasks
                           WHERE execution_id = ?
                         )
                       )
                     )
                     AND NOT EXISTS (
                        SELECT 1 FROM prompt_queue
                        WHERE (? = 0 OR session_id <> ?) AND (session_id = ? OR session_id IN (
                          SELECT child_session_id FROM execution_subtasks
                          WHERE execution_id = ?
                        ))
                      )"#,
                vec![
                    int(store_i64(crate::now_millis())),
                    text(root_session_id),
                    text(execution_id),
                    text(root_session_id),
                    text(execution_id),
                    text(execution_id),
                    text(root_session_id),
                    text(execution_id),
                    int(i64::from(admitting_session.is_some())),
                    text(admitting_session.unwrap_or_default()),
                    text(root_session_id),
                    text(execution_id),
                ],
            )
            .await?
            > 0)
    }

    pub(crate) async fn register_execution_subtask(
        &self,
        execution_id: &str,
        root_session_id: &str,
        parent_session_id: &str,
        child_session_id: &str,
        owner_instance_id: &str,
        started_at: u64,
    ) -> anyhow::Result<ExecutionSubtaskRegistration> {
        let results = self.db
            .execute_transaction_with_results(vec![
                (
                r#"INSERT OR IGNORE INTO execution_subtasks
                (execution_id, child_session_id, root_session_id, parent_session_id, owner_instance_id, status, started_at)
                SELECT ?, ?, ?, ?, ?, 'outstanding', ?
                WHERE EXISTS (
                    SELECT 1 FROM execution_activity
                    WHERE root_session_id = ? AND execution_id = ? AND finished = 0
                )"#
                        .to_string(),
                vec![
                    text(execution_id),
                    text(child_session_id),
                    text(root_session_id),
                    text(parent_session_id),
                    text(owner_instance_id),
                    int(store_i64(started_at)),
                    text(root_session_id),
                    text(execution_id),
                ]),
                (
                    "UPDATE execution_activity SET family_revision = family_revision + 1, updated = ? WHERE root_session_id = ? AND execution_id = ? AND changes() > 0".to_string(),
                    vec![int(store_i64(crate::now_millis())), text(root_session_id), text(execution_id)],
                ),
            ])
            .await?;
        if results.first().copied().unwrap_or(0) > 0 {
            return Ok(ExecutionSubtaskRegistration::Inserted);
        }
        if self
            .execution_subtask_status(execution_id, child_session_id)
            .await?
            .is_some()
        {
            Ok(ExecutionSubtaskRegistration::AlreadyPresent)
        } else {
            Ok(ExecutionSubtaskRegistration::Rejected)
        }
    }

    pub(crate) async fn execution_subtask_status(
        &self,
        execution_id: &str,
        child_session_id: &str,
    ) -> anyhow::Result<Option<String>> {
        self.db
            .fetch_optional(
                "SELECT status FROM execution_subtasks WHERE execution_id = ? AND child_session_id = ?",
                vec![text(execution_id), text(child_session_id)],
            )
            .await?
            .map(|row| row.get_str("status"))
            .transpose()
    }

    pub(crate) async fn finish_execution_subtask(
        &self,
        execution_id: &str,
        child_session_id: &str,
        status: &str,
    ) -> anyhow::Result<bool> {
        let results = self.db.execute_transaction_with_results(vec![
            (
                "UPDATE execution_subtasks SET status = ? WHERE execution_id = ? AND child_session_id = ? AND status = 'outstanding'".to_string(),
                vec![text(status), text(execution_id), text(child_session_id)],
            ),
            (
                "UPDATE execution_activity SET family_revision = family_revision + 1, updated = ? WHERE execution_id = ? AND changes() > 0".to_string(),
                vec![int(store_i64(crate::now_millis())), text(execution_id)],
            ),
        ]).await?;
        Ok(results.first().copied().unwrap_or(0) > 0)
    }

    pub(crate) async fn reopen_execution_subtask(
        &self,
        execution_id: &str,
        root_session_id: &str,
        parent_session_id: &str,
        child_session_id: &str,
        owner_instance_id: &str,
        started_at: u64,
    ) -> anyhow::Result<bool> {
        let results = self
            .db
            .execute_transaction_with_results(vec![
                (
                    "UPDATE execution_subtasks SET root_session_id = ?, parent_session_id = ?, owner_instance_id = ?, status = 'outstanding', started_at = ? WHERE execution_id = ? AND child_session_id = ? AND status IN ('completed', 'failed') AND EXISTS (SELECT 1 FROM execution_activity WHERE root_session_id = ? AND execution_id = ? AND finished = 0)".to_string(),
                    vec![text(root_session_id), text(parent_session_id), text(owner_instance_id), int(store_i64(started_at)), text(execution_id), text(child_session_id), text(root_session_id), text(execution_id)],
                ),
                (
                    "UPDATE execution_activity SET family_revision = family_revision + 1, updated = ? WHERE root_session_id = ? AND execution_id = ? AND changes() > 0".to_string(),
                    vec![int(store_i64(crate::now_millis())), text(root_session_id), text(execution_id)],
                ),
            ])
            .await?;
        Ok(results.first().copied().unwrap_or(0) > 0)
    }

    pub(crate) async fn list_execution_subtasks(
        &self,
        execution_id: &str,
    ) -> anyhow::Result<Vec<neoism_agent_core::SubtaskLifecycleSnapshot>> {
        self.db
            .fetch_all(
                "SELECT child_session_id, parent_session_id, status, started_at FROM execution_subtasks WHERE execution_id = ? ORDER BY started_at ASC, child_session_id ASC",
                vec![text(execution_id)],
            )
            .await?
            .into_iter()
            .map(|row| {
                Ok(neoism_agent_core::SubtaskLifecycleSnapshot {
                    session_id: row.get_str("child_session_id")?,
                    parent_session_id: row.get_str("parent_session_id")?,
                    status: row.get_str("status")?,
                    started_at: Some(row.get_i64("started_at")?.max(0) as u64),
                })
            })
            .collect()
    }

    pub(crate) async fn heartbeat_execution_owner(
        &self,
        owner_instance_id: &str,
        heartbeat_at: u64,
    ) -> anyhow::Result<()> {
        self.db
            .execute(
                "INSERT INTO execution_activity_owners (owner_instance_id, heartbeat_at) VALUES (?, ?) ON CONFLICT(owner_instance_id) DO UPDATE SET heartbeat_at = excluded.heartbeat_at",
                vec![text(owner_instance_id), int(store_i64(heartbeat_at))],
            )
            .await?;
        Ok(())
    }

    pub(crate) async fn reconcile_stale_execution_segments(
        &self,
        stale_before: u64,
        live_owner_instance_id: &str,
    ) -> anyhow::Result<usize> {
        Ok(self.reconcile_stale_execution_segment_roots(stale_before, live_owner_instance_id).await?.len())
    }

    async fn reconcile_stale_execution_segment_roots(
        &self,
        stale_before: u64,
        live_owner_instance_id: &str,
    ) -> anyhow::Result<Vec<String>> {
        let rows = self
            .db
            .fetch_all(
                r#"SELECT s.segment_id, s.root_session_id, s.execution_id,
                           s.owner_instance_id, s.session_id, s.started_at,
                          COALESCE(o.heartbeat_at, s.started_at) AS heartbeat_at
                   FROM execution_activity_segments s
                   LEFT JOIN execution_activity_owners o
                     ON o.owner_instance_id = s.owner_instance_id
                   WHERE s.owner_instance_id <> ?
                     AND (o.owner_instance_id IS NULL OR o.heartbeat_at < ?)"#,
                vec![text(live_owner_instance_id), int(store_i64(stale_before))],
            )
            .await?;
        let mut reconciled = Vec::new();
        for row in rows {
            let segment = row.get_str("segment_id")?;
            let root = row.get_str("root_session_id")?;
            let execution = row.get_str("execution_id")?;
            let owner = row.get_str("owner_instance_id")?;
            let session = row.get_str("session_id")?;
            let started = row.get_i64("started_at")?.max(0) as u64;
            let ended = row.get_i64("heartbeat_at")?.max(0) as u64;
            let results = self
                .db
                .execute_transaction_with_results(vec![
                    (
                        "INSERT OR IGNORE INTO execution_session_activity (root_session_id, execution_id, session_id, completed_ms) SELECT root_session_id, execution_id, session_id, 0 FROM execution_activity_segments WHERE segment_id = ? AND root_session_id = ? AND execution_id = ?".to_string(),
                        vec![text(&segment), text(&root), text(&execution)],
                    ),
                    (
                        "UPDATE execution_session_activity SET completed_ms = completed_ms + MAX(0, ? - ?) WHERE root_session_id = ? AND execution_id = ? AND session_id = ? AND EXISTS (SELECT 1 FROM execution_activity_segments s LEFT JOIN execution_activity_owners o ON o.owner_instance_id = s.owner_instance_id WHERE s.segment_id = ? AND s.root_session_id = ? AND s.execution_id = ? AND s.owner_instance_id = ? AND s.owner_instance_id <> ? AND (o.owner_instance_id IS NULL OR o.heartbeat_at < ?))".to_string(),
                        vec![int(store_i64(ended.max(started))), int(store_i64(started)), text(&root), text(&execution), text(&session), text(&segment), text(&root), text(&execution), text(&owner), text(live_owner_instance_id), int(store_i64(stale_before))],
                    ),
                    (
                        "UPDATE execution_activity SET completed_ms = completed_ms + MAX(0, ? - ?), revision = revision + 1, updated = ? WHERE root_session_id = ? AND execution_id = ? AND changes() > 0 AND EXISTS (SELECT 1 FROM execution_activity_segments s LEFT JOIN execution_activity_owners o ON o.owner_instance_id = s.owner_instance_id WHERE s.segment_id = ? AND s.root_session_id = ? AND s.execution_id = ? AND s.owner_instance_id = ? AND s.owner_instance_id <> ? AND (o.owner_instance_id IS NULL OR o.heartbeat_at < ?))".to_string(),
                        vec![int(store_i64(ended.max(started))), int(store_i64(started)), int(store_i64(ended.max(started))), text(&root), text(&execution), text(&segment), text(&root), text(&execution), text(&owner), text(live_owner_instance_id), int(store_i64(stale_before))],
                    ),
                    (
                        "DELETE FROM execution_activity_segments WHERE segment_id = ? AND root_session_id = ? AND execution_id = ? AND owner_instance_id = ? AND changes() > 0".to_string(),
                        vec![text(&segment), text(&root), text(&execution), text(&owner)],
                    ),
                ])
                .await?;
            if results.get(1).copied().unwrap_or(0) > 0 { reconciled.push(root); }
        }
        Ok(reconciled)
    }

    pub(crate) async fn reconcile_stale_execution_subtasks(
        &self,
        stale_before: u64,
        live_owner_instance_id: &str,
    ) -> anyhow::Result<usize> {
        Ok(self.reconcile_stale_execution_subtask_roots(stale_before, live_owner_instance_id).await?.len())
    }

    async fn reconcile_stale_execution_subtask_roots(
        &self,
        stale_before: u64,
        live_owner_instance_id: &str,
    ) -> anyhow::Result<Vec<String>> {
        let rows = self
            .db
            .fetch_all(
                r#"SELECT task.execution_id, task.child_session_id, task.root_session_id
                   FROM execution_subtasks task
                   LEFT JOIN execution_activity_owners owner
                     ON owner.owner_instance_id = task.owner_instance_id
                   WHERE task.status = 'outstanding'
                     AND task.owner_instance_id <> ?
                      AND (owner.owner_instance_id IS NULL OR owner.heartbeat_at < ?)"#,
                vec![text(live_owner_instance_id), int(store_i64(stale_before))],
            )
            .await?;
        let mut reconciled = Vec::new();
        for row in rows {
            let execution_id = row.get_str("execution_id")?;
            let child_session_id = row.get_str("child_session_id")?;
            let results = self
                .db
                .execute_transaction_with_results(vec![
                    (
                        "UPDATE execution_subtasks SET status = 'failed' WHERE execution_id = ? AND child_session_id = ? AND status = 'outstanding' AND owner_instance_id <> ? AND NOT EXISTS (SELECT 1 FROM execution_activity_owners owner WHERE owner.owner_instance_id = execution_subtasks.owner_instance_id AND owner.heartbeat_at >= ?)".to_string(),
                        vec![text(&execution_id), text(&child_session_id), text(live_owner_instance_id), int(store_i64(stale_before))],
                    ),
                    (
                        "UPDATE execution_activity SET family_revision = family_revision + 1, updated = ? WHERE execution_id = ? AND changes() > 0".to_string(),
                        vec![int(store_i64(crate::now_millis())), text(&execution_id)],
                    ),
                ])
                .await?;
            if results.first().copied().unwrap_or(0) > 0 {
                reconciled.push(row.get_str("root_session_id")?);
            }
        }
        Ok(reconciled)
    }

    /// Read timer segments and branch lifecycle in one SQL statement so a
    /// reconnect cannot combine revisions from different database moments.
    pub(crate) async fn get_session_runtime_snapshot(
        &self,
        root_session_id: &str,
    ) -> anyhow::Result<neoism_agent_core::SessionRuntimeSnapshot> {
        let rows = self
            .db
            .fetch_all(
                r#"WITH current AS (
                       SELECT execution_id, root_session_id, root_message_id,
                              completed_ms, revision, family_revision, finished
                       FROM execution_activity WHERE root_session_id = ?
                   )
                   SELECT current.*, 0 AS row_order, 'execution' AS row_kind,
                          NULL AS item_id, NULL AS item_parent, NULL AS item_status,
                          NULL AS item_started_at, NULL AS item_completed_ms
                   FROM current
                   UNION ALL
                   SELECT current.*, 1, 'segment', seg.segment_id, seg.session_id, NULL,
                          seg.started_at, NULL
                   FROM current JOIN execution_activity_segments seg
                     ON seg.root_session_id = current.root_session_id
                    AND seg.execution_id = current.execution_id
                   UNION ALL
                   SELECT current.*, 2, 'activity', activity.session_id, NULL, NULL,
                          NULL, activity.completed_ms
                   FROM current JOIN execution_session_activity activity
                     ON activity.root_session_id = current.root_session_id
                    AND activity.execution_id = current.execution_id
                   UNION ALL
                   SELECT current.*, 3, 'task', task.child_session_id,
                          task.parent_session_id, task.status, task.started_at, NULL
                   FROM current JOIN execution_subtasks task
                     ON task.execution_id = current.execution_id
                   ORDER BY row_order, item_started_at, item_id"#,
                vec![text(root_session_id)],
            )
            .await?;
        let Some(first) = rows.first() else {
            return Ok(neoism_agent_core::SessionRuntimeSnapshot {
                root_session_id: root_session_id.to_string(),
                family_revision: 0,
                branches: Vec::new(),
                execution: None,
                running_background_tasks: None,
                background_jobs_epoch: None,
                background_jobs_revision: None,
            });
        };
        let execution_id = first.get_str("execution_id")?;
        let mut active_segments = std::collections::BTreeMap::new();
        let mut session_activities = std::collections::BTreeMap::new();
        let mut branches = std::collections::BTreeMap::new();
        for row in &rows {
            match row.get_str("row_kind")?.as_str() {
                "segment" => {
                    let segment_id = row.get_str("item_id")?;
                    let started_at = row
                        .get_opt_i64("item_started_at")?
                        .unwrap_or_default()
                        .max(0) as u64;
                    active_segments.insert(segment_id.clone(), started_at);
                    if let Some(session_id) = row.get_opt_str("item_parent")? {
                        session_activities
                            .entry(session_id)
                            .or_insert_with(
                                neoism_agent_core::ProviderActivitySnapshot::default,
                            )
                            .active_segments
                            .insert(segment_id, started_at);
                    }
                }
                "activity" => {
                    let session_id = row.get_str("item_id")?;
                    session_activities
                        .entry(session_id)
                        .or_insert_with(
                            neoism_agent_core::ProviderActivitySnapshot::default,
                        )
                        .completed_ms = row
                        .get_opt_i64("item_completed_ms")?
                        .unwrap_or_default()
                        .max(0) as u64;
                }
                "task" => {
                    let child_session_id = row.get_str("item_id")?;
                    branches.entry(child_session_id.clone()).or_insert(
                        neoism_agent_core::SubtaskLifecycleSnapshot {
                            session_id: child_session_id,
                            parent_session_id: row
                                .get_opt_str("item_parent")?
                                .unwrap_or_default(),
                            status: row.get_opt_str("item_status")?.unwrap_or_default(),
                            started_at: row
                                .get_opt_i64("item_started_at")?
                                .map(|value| value.max(0) as u64),
                        },
                    );
                }
                _ => {}
            }
        }
        Ok(neoism_agent_core::SessionRuntimeSnapshot {
            root_session_id: first.get_str("root_session_id")?,
            family_revision: first.get_i64("family_revision")?.max(0) as u64,
            branches: branches.into_values().collect(),
            execution: Some(neoism_agent_core::ExecutionActivitySnapshot {
                execution_id,
                root_session_id: first.get_str("root_session_id")?,
                root_message_id: first.get_str("root_message_id")?,
                completed_ms: first.get_i64("completed_ms")?.max(0) as u64,
                active_segments,
                session_activities,
                revision: first.get_i64("revision")?.max(0) as u64,
                finished: first.get_i64("finished")? != 0,
            }),
            running_background_tasks: None,
            background_jobs_epoch: None,
            background_jobs_revision: None,
        })
    }

    pub(crate) async fn delete_session(&self, session_id: &str) -> anyhow::Result<bool> {
        let now = crate::now_millis();
        let mut statements = vec![
            (
                "UPDATE execution_session_activity SET completed_ms = completed_ms + COALESCE((SELECT SUM(MAX(0, ? - started_at)) FROM execution_activity_segments s WHERE s.session_id = ? AND s.root_session_id = execution_session_activity.root_session_id AND s.execution_id = execution_session_activity.execution_id), 0) WHERE session_id = ? AND EXISTS (SELECT 1 FROM execution_activity_segments s WHERE s.session_id = ? AND s.root_session_id = execution_session_activity.root_session_id AND s.execution_id = execution_session_activity.execution_id)".to_string(),
                vec![int(store_i64(now)), text(session_id), text(session_id), text(session_id)],
            ),
            (
                "UPDATE execution_activity SET completed_ms = completed_ms + COALESCE((SELECT SUM(MAX(0, ? - started_at)) FROM execution_activity_segments s WHERE s.session_id = ? AND s.root_session_id = execution_activity.root_session_id AND s.execution_id = execution_activity.execution_id), 0), revision = revision + 1, updated = ? WHERE EXISTS (SELECT 1 FROM execution_activity_segments s WHERE s.session_id = ? AND s.root_session_id = execution_activity.root_session_id AND s.execution_id = execution_activity.execution_id)".to_string(),
                vec![int(store_i64(now)), text(session_id), int(store_i64(now)), text(session_id)],
            ),
            ("DELETE FROM execution_activity_segments WHERE session_id = ?".to_string(), vec![text(session_id)]),
            ("DELETE FROM execution_session_activity WHERE session_id = ?".to_string(), vec![text(session_id)]),
            ("UPDATE execution_activity SET family_revision = family_revision + 1, updated = ? WHERE EXISTS (SELECT 1 FROM execution_subtasks t WHERE t.child_session_id = ? AND t.execution_id = execution_activity.execution_id)".to_string(), vec![int(store_i64(now)), text(session_id)]),
            ("DELETE FROM execution_subtasks WHERE child_session_id = ?".to_string(), vec![text(session_id)]),
            ("DELETE FROM execution_subtasks WHERE root_session_id = ?".to_string(), vec![text(session_id)]),
            ("DELETE FROM execution_activity_segments WHERE root_session_id = ?".to_string(), vec![text(session_id)]),
            ("DELETE FROM execution_session_activity WHERE root_session_id = ?".to_string(), vec![text(session_id)]),
            ("DELETE FROM execution_activity WHERE root_session_id = ?".to_string(), vec![text(session_id)]),
            ("DELETE FROM execution_activity_owners WHERE NOT EXISTS (SELECT 1 FROM execution_activity_segments s WHERE s.owner_instance_id = execution_activity_owners.owner_instance_id) AND NOT EXISTS (SELECT 1 FROM execution_subtasks t WHERE t.owner_instance_id = execution_activity_owners.owner_instance_id AND t.status = 'outstanding')".to_string(), Vec::new()),
        ];
        for table in [
            "messages",
            "prompt_queue",
            "mobile_prompt_receipts",
            "session_runs",
            "session_context_epochs",
            "session_cabinet",
            "message_embeddings",
            "composition_checkpoints",
            "composition_detached_checkpoints",
            "composition_detached_wait_checkpoints",
            "composition_detached_session_checkpoints",
            "composition_reviewed_intents_v1",
            "composition_waits",
        ] {
            statements.push((
                format!("DELETE FROM {table} WHERE session_id = ?"),
                vec![text(session_id)],
            ));
        }
        statements.extend(conversation_search::delete_session(session_id));
        statements.push((
            "DELETE FROM session_list_index WHERE session_id = ?".to_string(),
            vec![text(session_id)],
        ));
        statements.push((
            "DELETE FROM sessions WHERE id = ?".to_string(),
            vec![text(session_id)],
        ));
        let results = self.db.execute_transaction_with_results(statements).await?;
        Ok(results.last().copied().unwrap_or(0) > 0)
    }

    async fn backfill_session_list_index(&self) -> anyhow::Result<()> {
        const BATCH_SIZE: i64 = 16;
        loop {
            let migration = self
                .db
                .fetch_optional(
                    "SELECT state, cursor_updated, cursor_id FROM data_migrations WHERE name = 'session-list-index-v1'",
                    Vec::new(),
                )
                .await?;
            let Some(migration) = migration else {
                return Ok(());
            };
            if migration.get_str("state")? == "complete" {
                return Ok(());
            }
            let cursor_updated = migration.get_opt_i64("cursor_updated")?;
            let cursor_id = migration.get_opt_str("cursor_id")?;
            let (sql, params) = match (cursor_updated, cursor_id.as_deref()) {
                (Some(updated), Some(id)) => (
                    "SELECT id, info_json, updated FROM sessions WHERE updated < ? OR (updated = ? AND id < ?) ORDER BY updated DESC, id DESC LIMIT ?",
                    vec![int(updated), int(updated), text(id), int(BATCH_SIZE)],
                ),
                _ => (
                    "SELECT id, info_json, updated FROM sessions ORDER BY updated DESC, id DESC LIMIT ?",
                    vec![int(BATCH_SIZE)],
                ),
            };
            let rows = self.db.fetch_all(sql, params).await?;
            if rows.is_empty() {
                self.db
                    .execute(
                        "UPDATE data_migrations SET state = 'complete', updated_at = ?, error = NULL WHERE name = 'session-list-index-v1'",
                        vec![int(store_i64(crate::now_millis()))],
                    )
                    .await?;
                return Ok(());
            }
            let batch_len = rows.len();
            let last_updated =
                rows.last().expect("non-empty batch").get_i64("updated")?;
            let last_id = rows.last().expect("non-empty batch").get_str("id")?;
            let payloads = rows
                .into_iter()
                .map(|row| Ok((row.get_str("id")?, row.get_str("info_json")?)))
                .collect::<anyhow::Result<Vec<_>>>()?;
            let decoded = tokio::task::spawn_blocking(move || {
                payloads
                    .into_iter()
                    .map(|(id, raw)| (id, decode_json::<SessionInfo>(raw)))
                    .collect::<Vec<_>>()
            })
            .await
            .context("session list index decoder task failed")?;
            let mut statements = Vec::with_capacity(batch_len + 1);
            let mut skipped = 0usize;
            for (session_id, decoded) in decoded {
                match decoded {
                    Ok(info) => statements.push(session_list_index_statement(&info)?),
                    Err(error) => {
                        skipped += 1;
                        tracing::warn!(%session_id, %error, "skipping malformed legacy session during list-index backfill");
                    }
                }
            }
            statements.push((
                "UPDATE data_migrations SET state = 'running', cursor_updated = ?, cursor_id = ?, rows_done = rows_done + ?, updated_at = ?, error = ? WHERE name = 'session-list-index-v1'".to_string(),
                vec![
                    int(last_updated),
                    text(last_id),
                    int(batch_len as i64),
                    int(store_i64(crate::now_millis())),
                    (skipped > 0).then(|| text(format!("skipped {skipped} malformed rows"))).unwrap_or(SqlValue::Null),
                ],
            ));
            self.db.execute_transaction(statements).await?;
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
    }

    /// Select the last initiating prompt, not the last user-role record. Shell
    /// results, child completions and passive inbox notes continue the same turn.
    /// A Neo wake can target an ordinary chat with no task owner.
    pub(crate) async fn latest_neo_completion(&self, session_id: &str) -> anyhow::Result<bool> {
        let row = self.db.fetch_optional(
            "WITH prompts AS (
                SELECT id, session_id, position, message_json,
                    CASE WHEN id GLOB 'msg_peer_*' AND json_extract(message_json, '$.info.system') = ?2
                         AND json_valid(json_extract(message_json, '$.parts[0].text'))
                    THEN json_extract(json_extract(message_json, '$.parts[0].text'), '$.wake') END AS wake
                FROM messages WHERE session_id = ?1
                AND json_extract(message_json, '$.info.role') = 'user'
                AND instr(coalesce(json_extract(message_json, '$.info.system'), ''), ?3) = 0
                AND instr(coalesce(json_extract(message_json, '$.info.system'), ''), ?4) = 0
             ), latest AS (
                SELECT * FROM prompts WHERE wake IS NOT 0
                ORDER BY position DESC LIMIT 1
             )
             SELECT 1 AS matched FROM latest m JOIN sessions s ON s.id = m.session_id
             WHERE (m.wake = 1 AND (json_extract(m.message_json, '$.info.author') = 'Neo'
                OR (m.id GLOB 'msg_peer_gov_*' AND json_extract(m.message_json, '$.info.author') = 'Governor')))
             OR (json_extract(s.info_json, '$.neoSessionId') IS NOT NULL
                AND (json_extract(m.message_json, '$.info.author') = ?5
                  OR json_extract(s.info_json, '$.subtaskNotifyOnIdle.generation') = m.id
                  OR json_extract(s.info_json, '$.subtaskCompletions[#-1].generation') = m.id))",
            // Idle can be projected before the completion receipt is written.
            // The server stamps this reserved author on the exact delegated
            // generation. Older tasks have only the matching generation ID.
            vec![text(session_id), text(crate::session_messaging::SYSTEM),
                 text(crate::background_job::BACKGROUND_TASK_COMPLETION_SYSTEM_MARKER),
                 text(crate::session_actions::SUBTASK_COMPLETION_SYSTEM_MARKER),
                 text(neoism_agent_core::UserMessage::NEO_TASK_AUTHOR)],
        ).await?;
        Ok(row.is_some())
    }

    /// Title repair needs the first user turn, not every tool/result payload in
    /// the conversation. The session/position index stops at the first match.
    pub(crate) async fn first_user_message(&self, session_id: &str) -> anyhow::Result<Option<MessageWithParts>> {
        let row = self.db.fetch_optional(
            "SELECT message_json FROM messages WHERE session_id = ? AND json_extract(message_json, '$.info.role') = 'user' ORDER BY position ASC LIMIT 1",
            vec![text(session_id)],
        ).await?;
        row.map(|row| decode_json(row.get_str("message_json")?)).transpose()
    }

    pub(crate) async fn latest_user_message(&self, session_id: &str) -> anyhow::Result<Option<MessageWithParts>> {
        let row = self.db.fetch_optional(
            "SELECT message_json FROM messages WHERE session_id = ? AND json_extract(message_json, '$.info.role') = 'user' ORDER BY position DESC LIMIT 1",
            vec![text(session_id)],
        ).await?;
        row.map(|row| decode_json(row.get_str("message_json")?)).transpose()
    }

    // Project metadata only, including messages before the current compaction boundary.
    pub(crate) async fn image_references(&self, session_id: &str, offset: usize) -> anyhow::Result<Vec<serde_json::Value>> {
        let rows = self.db.fetch_all(
            "SELECT json_object('reference', m.id || ':' || json_extract(p.value, '$.id'),
                     'mime', substr(json_extract(p.value, '$.mime'),1,64),
                     'filename', substr(json_extract(p.value, '$.filename'),1,160),
                     'source', CASE WHEN m.id GLOB 'msg_peer_*' THEN 'peer' ELSE 'prompt' END) AS item
             FROM messages m, json_each(m.message_json, '$.parts') p
             WHERE m.session_id = ? AND json_extract(m.message_json, '$.info.role') = 'user'
               AND json_extract(p.value, '$.type') = 'file'
               AND json_extract(p.value, '$.mime') GLOB 'image/*'
             ORDER BY m.position DESC, p.key ASC LIMIT 21 OFFSET CAST(? AS INTEGER)",
            vec![text(session_id), text(&offset.to_string())],
        ).await?;
        rows.into_iter().map(|row| decode_json(row.get_str("item")?)).collect()
    }

    pub(crate) async fn latest_image_message(&self, session_id: &str) -> anyhow::Result<Option<MessageWithParts>> {
        let row = self.db.fetch_optional(
            "SELECT message_json FROM messages WHERE session_id = ?
             AND json_extract(message_json, '$.info.role') = 'user'
             AND id NOT GLOB 'msg_peer_*'
             AND EXISTS (SELECT 1 FROM json_each(message_json, '$.parts') p
                         WHERE json_extract(p.value, '$.type') = 'file'
                         AND json_extract(p.value, '$.mime') GLOB 'image/*')
             ORDER BY position DESC LIMIT 1",
            vec![text(session_id)],
        ).await?;
        row.map(|row| decode_json(row.get_str("message_json")?)).transpose()
    }

    pub(crate) async fn list_messages(
        &self,
        session_id: &str,
    ) -> anyhow::Result<Vec<MessageWithParts>> {
        let rows = self
            .db
            .fetch_all(
                "SELECT message_json FROM messages WHERE session_id = ? ORDER BY position ASC, created ASC",
                vec![text(session_id)],
            )
            .await?;
        rows.into_iter()
            .map(|row| decode_json(row.get_str("message_json")?))
            .collect()
    }

    /// Walk the position index backwards and stop at the latest completed
    /// compaction (including its protected tail), instead of decoding history
    /// that the provider will immediately discard. UI/history reads stay uncut.
    pub(crate) async fn list_context_messages(
        &self,
        session_id: &str,
    ) -> anyhow::Result<Vec<MessageWithParts>> {
        const PAGE_SIZE: usize = 32;
        let mut messages = Vec::new();
        let mut cursor = None;
        loop {
            let mut page = self
                .list_messages_page(session_id, cursor.as_deref(), Some(PAGE_SIZE), true)
                .await?;
            let exhausted = page.len() < PAGE_SIZE;
            cursor = page.last().map(crate::session_helpers::message_id_of);
            page.reverse();
            page.append(&mut messages);
            messages = page;
            if let Some(start) = crate::session_context::context_history_start(&messages)
            {
                messages.drain(..start);
                return Ok(messages);
            }
            if exhausted {
                return Ok(messages);
            }
        }
    }

    /// Page through a session's messages without decoding the whole
    /// transcript. `cursor` is the id of a message (its info id) or of any
    /// part inside one; results are the `limit` messages immediately older
    /// than it (`order_desc`) or newer than it (ascending). The cursor and
    /// limit are pushed into SQL so "load older" reads only the page it
    /// needs instead of the entire session every time.
    pub(crate) async fn list_messages_page(
        &self,
        session_id: &str,
        cursor: Option<&str>,
        limit: Option<usize>,
        order_desc: bool,
    ) -> anyhow::Result<Vec<MessageWithParts>> {
        let cursor_position = match cursor.filter(|cursor| !cursor.is_empty()) {
            Some(cursor) => self.message_position(session_id, cursor).await?,
            None => None,
        };
        let direction = if order_desc { "DESC" } else { "ASC" };
        // For desc we want messages older than the cursor (lower position);
        // for asc, newer (higher position). A cursor we couldn't resolve
        // behaves as no cursor — same as the old in-memory path.
        let cursor_clause = match (cursor_position, order_desc) {
            (Some(_), true) => " AND position < ?",
            (Some(_), false) => " AND position > ?",
            (None, _) => "",
        };
        let limit_clause = match limit.filter(|limit| *limit > 0) {
            Some(limit) => format!(" LIMIT {}", limit as i64),
            None => String::new(),
        };
        let sql = format!(
            "SELECT message_json FROM messages WHERE session_id = ?{cursor_clause} \
             ORDER BY position {direction}{limit_clause}"
        );
        let mut params = vec![text(session_id)];
        if let Some(position) = cursor_position {
            params.push(int(position));
        }
        let rows = self.db.fetch_all(&sql, params).await?;
        rows.into_iter()
            .map(|row| decode_json(row.get_str("message_json")?))
            .collect()
    }

    /// Resolve a history cursor to its row `position`. Tries the message id
    /// (primary key) first, then falls back to matching a part id embedded in
    /// the message JSON — without decoding rows into structs.
    async fn message_position(
        &self,
        session_id: &str,
        cursor: &str,
    ) -> anyhow::Result<Option<i64>> {
        let by_message_id = self
            .db
            .fetch_optional(
                "SELECT position FROM messages WHERE session_id = ? AND id = ? LIMIT 1",
                vec![text(session_id), text(cursor)],
            )
            .await?;
        if let Some(row) = by_message_id {
            return Ok(Some(row.get_i64("position")?));
        }
        let pattern = format!("%\"id\":\"{}\"%", escape_like(cursor));
        let by_part_id = self
            .db
            .fetch_optional(
                "SELECT position FROM messages WHERE session_id = ? AND message_json LIKE ? ESCAPE '\\' \
                 ORDER BY position ASC LIMIT 1",
                vec![text(session_id), text(pattern)],
            )
            .await?;
        by_part_id.map(|row| row.get_i64("position")).transpose()
    }

    pub(crate) async fn append_message(
        &self,
        session_id: &str,
        message: &MessageWithParts,
    ) -> anyhow::Result<()> {
        self.db
            .execute_transaction(vec![
                (
                    "INSERT INTO messages (id, tenant_id, session_id, message_json, created, position) VALUES (?, COALESCE((SELECT tenant_id FROM sessions WHERE id = ?), 'local'), ?, ?, ?, (SELECT COALESCE(MAX(position), -1) + 1 FROM messages WHERE session_id = ?))".into(),
                    vec![
                        text(message_id(message)),
                        text(session_id),
                        text(session_id),
                        text(serde_json::to_string(message)?),
                        int(store_i64(message_created(message))),
                        text(session_id),
                    ],
                ),
                conversation_search::dirty_message(&message_id(message)),
            ])
            .await?;
        Ok(())
    }

    pub(crate) async fn get_message(
        &self,
        session_id: &str,
        message_id: &str,
    ) -> anyhow::Result<Option<MessageWithParts>> {
        let row = self
            .db
            .fetch_optional(
                "SELECT message_json FROM messages WHERE session_id = ? AND id = ?",
                vec![text(session_id), text(message_id)],
            )
            .await?;
        row.map(|row| decode_json(row.get_str("message_json")?))
            .transpose()
    }

    pub(crate) async fn update_message(
        &self,
        session_id: &str,
        message: &MessageWithParts,
    ) -> anyhow::Result<bool> {
        let results = self.db.execute_transaction_with_results(vec![
            (
                "UPDATE messages SET message_json = ? WHERE session_id = ? AND id = ?".into(),
                vec![text(serde_json::to_string(message)?), text(session_id), text(message_id(message))],
            ),
            conversation_search::dirty_message(&message_id(message)),
            (
                "DELETE FROM message_embeddings WHERE message_id = ? AND session_id = ?".into(),
                vec![text(message_id(message)), text(session_id)],
            ),
        ]).await?;
        Ok(results.first().copied().unwrap_or(0) > 0)
    }

    pub(crate) async fn delete_message(
        &self,
        session_id: &str,
        message_id: &str,
    ) -> anyhow::Result<bool> {
        if self.db.fetch_optional("SELECT id FROM messages WHERE session_id = ? AND id = ?", vec![text(session_id), text(message_id)]).await?.is_none() {
            return Ok(false);
        }
        let mut statements = vec![
            (
                "DELETE FROM messages WHERE session_id = ? AND id = ?".into(),
                vec![text(session_id), text(message_id)],
            ),
            (
                "DELETE FROM message_embeddings WHERE message_id = ? AND session_id = ?".into(),
                vec![text(message_id), text(session_id)],
            ),
        ];
        statements.extend(conversation_search::delete_message(message_id));
        let results = self.db.execute_transaction_with_results(statements).await?;
        Ok(results.first().copied().unwrap_or(0) > 0)
    }

    /// Delete a message tail with one writer acquisition/commit, not one per
    /// message. Resolve IDs inside the transaction so callers only publish
    /// removals for rows actually deleted, including with missing/foreign IDs.
    pub(crate) async fn delete_messages(
        &self,
        session_id: &str,
        message_ids: &[String],
    ) -> anyhow::Result<Vec<String>> {
        if message_ids.is_empty() {
            return Ok(Vec::new());
        }
        let _writer = self.db.lock_writer().await;
        let deleted = turso_busy_retry(|| async {
            let mut connection = self.db.database.connect()?;
            let transaction = connection
                .transaction_with_behavior(
                    turso::transaction::TransactionBehavior::Immediate,
                )
                .await?;
            let mut deleted = Vec::new();
            // Stay well below SQLite's bind limit regardless of transcript size.
            for chunk in message_ids.chunks(128) {
                let placeholders = vec!["?"; chunk.len()].join(",");
                let mut params = vec![text(session_id)];
                params.extend(chunk.iter().map(text));
                let mut rows = transaction.query(
                    &format!("SELECT id FROM messages WHERE session_id = ? AND id IN ({placeholders})"),
                    params,
                ).await?;
                let mut ids = Vec::new();
                while let Some(row) = rows.next().await? {
                    ids.push(row.get::<String>(0)?);
                }
                drop(rows);
                if ids.is_empty() {
                    continue;
                }
                let placeholders = vec!["?"; ids.len()].join(",");
                let mut params = vec![text(session_id)];
                params.extend(ids.iter().map(text));
                // Native FTS is maintained by deletes from the docs table.
                // Keep the session/title document (message_id = '') untouched.
                for table in ["conversation_search_docs", "conversation_search_dirty", "message_embeddings"] {
                    transaction.execute(
                        &format!("DELETE FROM {table} WHERE session_id = ? AND message_id IN ({placeholders})"),
                        params.clone(),
                    ).await?;
                }
                transaction.execute(
                    &format!("DELETE FROM messages WHERE session_id = ? AND id IN ({placeholders})"),
                    params,
                ).await?;
                deleted.extend(ids);
            }
            transaction.commit().await?;
            Ok(deleted)
        }).await?;
        Ok(deleted)
    }

    /// Remove every transcript message for a session. Used by session import to
    /// make re-importing a bundle idempotent (the prior transcript is replaced
    /// rather than appended to).
    pub(crate) async fn delete_session_messages(
        &self,
        session_id: &str,
    ) -> anyhow::Result<usize> {
        let mut statements = vec![
            (
                "DELETE FROM messages WHERE session_id = ?".into(),
                vec![text(session_id)],
            ),
            (
                "DELETE FROM message_embeddings WHERE session_id = ?".into(),
                vec![text(session_id)],
            ),
        ];
        statements.extend(conversation_search::delete_session(session_id));
        statements.push(conversation_search::dirty_session(session_id));
        let results = self.db.execute_transaction_with_results(statements).await?;
        Ok(results.first().copied().unwrap_or(0) as usize)
    }

    pub(crate) async fn list_permission_approvals(
        &self,
    ) -> anyhow::Result<HashMap<(String, String), Vec<PermissionRule>>> {
        let rows = self
            .db
            .fetch_all(
                "SELECT tenant_id, project_id, rules_json FROM permission_approvals",
                Vec::new(),
            )
            .await?;
        rows.into_iter()
            .map(|row| {
                Ok((
                    (row.get_str("tenant_id")?, row.get_str("project_id")?),
                    decode_json(row.get_str("rules_json")?)?,
                ))
            })
            .collect()
    }

    pub(crate) async fn save_permission_approvals(
        &self,
        tenant_id: &str,
        project_id: &str,
        rules: &[PermissionRule],
    ) -> anyhow::Result<()> {
        self.db
            .execute(
                r#"
            INSERT INTO permission_approvals (tenant_id, project_id, rules_json, updated)
            VALUES (?, ?, ?, ?)
            ON CONFLICT(tenant_id, project_id) DO UPDATE SET
                rules_json = excluded.rules_json,
                updated = excluded.updated
            "#,
                vec![
                    text(tenant_id),
                    text(project_id),
                    text(serde_json::to_string(rules)?),
                    int(store_i64(crate::now_millis())),
                ],
            )
            .await?;
        Ok(())
    }

    /// Compact controls are typed rows, never synthetic PromptRequests. The partial
    /// unique index makes pending admission idempotent even across concurrent callers.
    pub(crate) async fn enqueue_compact(&self, session_id: &str) -> anyhow::Result<bool> {
        Ok(self.db.execute(
            "INSERT OR IGNORE INTO prompt_queue (id, tenant_id, session_id, position, request_json, created, delivery, kind) VALUES (?, COALESCE((SELECT tenant_id FROM sessions WHERE id = ?), 'local'), ?, -1, '{}', ?, 'queue', 'compact')",
            vec![text(Id::ascending(IdKind::Event).to_string()), text(session_id), text(session_id), int(store_i64(crate::now_millis()))],
        ).await? > 0)
    }

    pub(crate) async fn compaction_queued(&self, session_id: &str) -> anyhow::Result<bool> {
        Ok(self.db.fetch_scalar_i64("SELECT COUNT(*) FROM prompt_queue WHERE session_id = ? AND kind = 'compact'", vec![text(session_id)]).await? > 0)
    }

    pub(crate) async fn pending_compact_id(&self, session_id: &str) -> anyhow::Result<Option<String>> {
        self.db.fetch_optional("SELECT id FROM prompt_queue WHERE session_id = ? AND kind = 'compact'", vec![text(session_id)]).await?.map(|row| row.get_str("id")).transpose()
    }

    pub(crate) async fn remove_compact_control(&self, id: &str) -> anyhow::Result<()> {
        self.db.execute("DELETE FROM prompt_queue WHERE id = ? AND kind = 'compact'", vec![text(id)]).await?;
        Ok(())
    }

    pub(crate) async fn take_queued_compact(&self, session_id: &str) -> anyhow::Result<bool> {
        Ok(self.db.execute("DELETE FROM prompt_queue WHERE session_id = ? AND kind = 'compact'", vec![text(session_id)]).await? > 0)
    }

    pub(crate) async fn enqueue_prompt_with_delivery(
        &self,
        session_id: &str,
        request: &PromptRequest,
        delivery: &str,
    ) -> anyhow::Result<usize> {
        if !matches!(delivery, "steer" | "queue" | "continue") {
            anyhow::bail!("unsupported prompt delivery {delivery}");
        }
        let position = self
            .db
            .fetch_scalar_i64(
                "SELECT COALESCE(MAX(position), -1) + 1 FROM prompt_queue WHERE session_id = ?",
                vec![text(session_id)],
            )
            .await?;
        self.db
            .execute(
                "INSERT INTO prompt_queue (id, tenant_id, session_id, position, request_json, created, delivery) VALUES (?, COALESCE((SELECT tenant_id FROM sessions WHERE id = ?), 'local'), ?, ?, ?, ?, ?)",
                vec![
                    text(Id::ascending(IdKind::Event).to_string()),
                    text(session_id),
                    text(session_id),
                    int(position),
                    text(serde_json::to_string(request)?),
                    int(store_i64(crate::now_millis())),
                    text(delivery),
                ],
            )
            .await?;
        Ok(self.queued_prompt_count(session_id).await.unwrap_or(1))
    }

    /// Peek a durable admission. The saved marker is written atomically with
    /// the user turn, so only that admission may recover post-save initialization.
    pub(crate) async fn peek_prompt_admission(
        &self,
        session_id: &str,
        active: bool,
    ) -> anyhow::Result<Option<(String, PromptRequest, String, bool)>> {
        let sql = if active {
            "SELECT id, request_json, delivery, saved_message_id FROM prompt_queue WHERE session_id = ? AND kind = 'prompt' AND delivery IN ('steer', 'continue') ORDER BY position, created, id LIMIT 1"
        } else {
            "SELECT id, request_json, delivery, saved_message_id FROM prompt_queue WHERE session_id = ? AND kind = 'prompt' ORDER BY position, created, id LIMIT 1"
        };
        let Some(row) = self.db.fetch_optional(sql, vec![text(session_id)]).await? else {
            return Ok(None);
        };
        let id = row.get_str("id")?;
        let mut request: PromptRequest = decode_json(row.get_str("request_json")?)?;
        if request.message_id.is_none() {
            request.message_id = Some(Id::ascending(IdKind::Message));
            self.db.execute("UPDATE prompt_queue SET request_json = ? WHERE id = ? AND request_json = ?", vec![text(serde_json::to_string(&request)?), text(&id), text(row.get_str("request_json")?)]).await?;
            let Some(current) = self.db.fetch_optional("SELECT request_json FROM prompt_queue WHERE id = ?", vec![text(&id)]).await? else {
                return Ok(None);
            };
            request = decode_json(current.get_str("request_json")?)?;
        }
        let saved = row.get_opt_str("saved_message_id")?.is_some();
        Ok(Some((id, request, row.get_str("delivery")?, saved)))
    }

    pub(crate) async fn prompt_admission_saved(&self, id: &str) -> anyhow::Result<Option<bool>> {
        let row = self.db.fetch_optional("SELECT saved_message_id FROM prompt_queue WHERE id = ? AND kind = 'prompt'", vec![text(id)]).await?;
        row.map(|row| Ok(row.get_opt_str("saved_message_id")?.is_some())).transpose()
    }

    /// Attach an existing runtime user turn to this exact retained admission.
    /// The caller must hold the prompt-admission guard and first authorize
    /// recovery against the pending child-completion outbox. This does not
    /// insert a message, change queue order/delivery, or create another row.
    pub(crate) async fn recover_saved_subtask_completion_admission(
        &self,
        id: &str,
        session_id: &str,
        request: &PromptRequest,
    ) -> anyhow::Result<()> {
        let message_id = request.message_id.as_ref()
            .ok_or_else(|| anyhow::anyhow!("Completion recovery requires a message id"))?;
        let changed = self.db.execute(
            "UPDATE prompt_queue SET saved_message_id = ? WHERE id = ? AND session_id = ? AND kind = 'prompt' AND delivery = 'continue' AND request_json = ? AND (saved_message_id IS NULL OR saved_message_id = ?) AND EXISTS (SELECT 1 FROM messages WHERE id = ? AND session_id = ?)",
            vec![
                text(message_id.as_str()), text(id), text(session_id),
                text(serde_json::to_string(request)?), text(message_id.as_str()),
                text(message_id.as_str()), text(session_id),
            ],
        ).await?;
        anyhow::ensure!(changed == 1, "Completion recovery admission was cancelled or changed");
        Ok(())
    }

    pub(crate) async fn handoff_prompt_admission(&self, id: &str, session_id: &str, run_id: &str) -> anyhow::Result<()> {
        let now = store_i64(crate::now_millis());
        // Preserve the exact admitted input before removing it from the visible
        // queue. This is recovery evidence, not permission to replay effects.
        // Every write is conditional on the admission still belonging to this
        // session; a cancelled/duplicate handoff must not revive a finished run.
        let changed = self.db.execute_transaction_with_results(vec![
            ("INSERT INTO session_runs (id, session_id, status, created, updated, error_json) SELECT ?, session_id, 'running', ?, ?, NULL FROM prompt_queue WHERE id = ? AND session_id = ? AND kind = 'prompt' ON CONFLICT(id) DO NOTHING".to_string(), vec![text(run_id), int(now), int(now), text(id), text(session_id)]),
            ("INSERT INTO session_run_inputs (run_id, admission_id, request_json, delivery, saved_message_id) SELECT ?, q.id, q.request_json, q.delivery, q.saved_message_id FROM prompt_queue q JOIN session_runs r ON r.id = ? AND r.session_id = q.session_id AND r.status = 'running' WHERE q.id = ? AND q.session_id = ? AND q.kind = 'prompt'".to_string(), vec![text(run_id), text(run_id), text(id), text(session_id)]),
            ("DELETE FROM prompt_queue WHERE id = ? AND session_id = ? AND kind = 'prompt' AND EXISTS (SELECT 1 FROM session_run_inputs WHERE run_id = ? AND admission_id = prompt_queue.id)".to_string(), vec![text(id), text(session_id), text(run_id)]),
        ]).await?;
        anyhow::ensure!(changed.get(2) == Some(&1), "Prompt admission was cancelled or handed off");
        Ok(())
    }

    pub(crate) async fn acknowledge_prompt_admission(&self, id: &str) -> anyhow::Result<()> {
        self.db.execute("DELETE FROM prompt_queue WHERE id = ? AND kind = 'prompt'", vec![text(id)]).await?;
        Ok(())
    }

    pub(crate) async fn list_queued_prompt_entries(
        &self,
        session_id: &str,
    ) -> anyhow::Result<Vec<(PromptRequest, String)>> {
        let rows = self
            .db
            .fetch_all(
                "SELECT request_json, delivery FROM prompt_queue WHERE session_id = ? AND kind = 'prompt' ORDER BY position ASC, created ASC, id ASC",
                vec![text(session_id)],
            )
            .await?;
        rows.into_iter()
            .map(|row| {
                Ok((
                    decode_json(row.get_str("request_json")?)?,
                    row.get_str("delivery")?,
                ))
            })
            .collect()
    }

    pub(crate) async fn queued_prompt_count(
        &self,
        session_id: &str,
    ) -> anyhow::Result<usize> {
        let count = self
            .db
            .fetch_scalar_i64(
                "SELECT COUNT(*) FROM prompt_queue WHERE session_id = ?",
                vec![text(session_id)],
            )
            .await?;
        Ok(count.max(0) as usize)
    }

    pub(crate) async fn user_queued_prompt_count(
        &self,
        session_id: &str,
    ) -> anyhow::Result<usize> {
        let count = self
            .db
            .fetch_scalar_i64(
                &format!("SELECT COUNT(*) FROM prompt_queue WHERE session_id = ? AND delivery != 'continue' AND {NOT_PEER_NOTE}"),
                vec![text(session_id), text(crate::session_messaging::SYSTEM)],
            )
            .await?;
        Ok(count.max(0) as usize)
    }

    pub(crate) async fn pop_user_queued_prompt(
        &self,
        session_id: &str,
    ) -> anyhow::Result<Option<PromptRequest>> {
        let Some(row) = self
            .db
            .fetch_optional(
                &format!("SELECT id, request_json FROM prompt_queue WHERE session_id = ? AND kind = 'prompt' AND delivery != 'continue' AND {NOT_PEER_NOTE} ORDER BY position ASC, created ASC, id ASC LIMIT 1"),
                vec![text(session_id), text(crate::session_messaging::SYSTEM)],
            )
            .await?
        else {
            return Ok(None);
        };
        let id = row.get_str("id")?;
        let request = decode_json(row.get_str("request_json")?)?;
        self.db
            .execute("DELETE FROM prompt_queue WHERE id = ?", vec![text(id)])
            .await?;
        Ok(Some(request))
    }

    pub(crate) async fn pop_queued_prompt_with_delivery(
        &self,
        session_id: &str,
        delivery: Option<&str>,
    ) -> anyhow::Result<Option<(PromptRequest, String)>> {
        let (sql, parameters) = if let Some(delivery) = delivery {
            (
                "SELECT id, request_json, delivery FROM prompt_queue WHERE session_id = ? AND kind = 'prompt' AND delivery = ? ORDER BY position ASC, created ASC LIMIT 1",
                vec![text(session_id), text(delivery)],
            )
        } else {
            (
                "SELECT id, request_json, delivery FROM prompt_queue WHERE session_id = ? AND kind = 'prompt' ORDER BY position ASC, created ASC LIMIT 1",
                vec![text(session_id)],
            )
        };
        let Some(row) = self.db.fetch_optional(sql, parameters).await? else {
            return Ok(None);
        };
        let id = row.get_str("id")?;
        let request = decode_json(row.get_str("request_json")?)?;
        let delivery = row.get_str("delivery")?;
        self.db
            .execute("DELETE FROM prompt_queue WHERE id = ?", vec![text(id)])
            .await?;
        Ok(Some((request, delivery)))
    }

    /// Put a popped prompt back at the FRONT of the queue, preserving its
    /// delivery tag. Used when a drain worker pops a prompt but a run
    /// claims the session before the prompt can be appended — the prompt
    /// must survive (durably) and go out first once the run finishes.
    pub(crate) async fn requeue_prompt_front_with_delivery(
        &self,
        session_id: &str,
        request: &PromptRequest,
        delivery: &str,
    ) -> anyhow::Result<usize> {
        if !matches!(delivery, "steer" | "queue" | "continue") {
            anyhow::bail!("unsupported prompt delivery {delivery}");
        }
        let position = self
            .db
            .fetch_scalar_i64(
                "SELECT COALESCE(MIN(position), 1) - 1 FROM prompt_queue WHERE session_id = ?",
                vec![text(session_id)],
            )
            .await?;
        self.db
            .execute(
                "INSERT INTO prompt_queue (id, tenant_id, session_id, position, request_json, created, delivery) VALUES (?, COALESCE((SELECT tenant_id FROM sessions WHERE id = ?), 'local'), ?, ?, ?, ?, ?)",
                vec![
                    text(Id::ascending(IdKind::Event).to_string()),
                    text(session_id),
                    text(session_id),
                    int(position),
                    text(serde_json::to_string(request)?),
                    int(store_i64(crate::now_millis())),
                    text(delivery),
                ],
            )
            .await?;
        Ok(self.queued_prompt_count(session_id).await.unwrap_or(1))
    }

    pub(crate) async fn clear_queued_prompts(
        &self,
        session_id: &str,
    ) -> anyhow::Result<usize> {
        let affected = self
            .db
            .execute(
                "DELETE FROM prompt_queue WHERE session_id = ?",
                vec![text(session_id)],
            )
            .await?;
        Ok(affected as usize)
    }

    pub(crate) async fn clear_user_queued_prompts(
        &self,
        session_id: &str,
    ) -> anyhow::Result<usize> {
        let affected = self
            .db
            .execute(
                &format!("DELETE FROM prompt_queue WHERE session_id = ? AND delivery != 'continue' AND {NOT_PEER_NOTE}"),
                vec![text(session_id), text(crate::session_messaging::SYSTEM)],
            )
            .await?;
        Ok(affected as usize)
    }

    pub(crate) async fn queued_session_ids(&self) -> anyhow::Result<Vec<String>> {
        let rows = self
            .db
            .fetch_all(
                "SELECT DISTINCT session_id FROM prompt_queue ORDER BY session_id",
                Vec::new(),
            )
            .await?;
        rows.into_iter()
            .map(|row| row.get_str("session_id"))
            .collect()
    }

    pub(crate) async fn append_event(&self, event: &EventPayload) -> anyhow::Result<()> {
        self.append_event_with_owner(event, None).await
    }

    pub(crate) async fn tenant_for_event(
        &self,
        event: &EventPayload,
    ) -> anyhow::Result<String> {
        if let Some(tenant_id) = event.properties.get("tenantID").and_then(Value::as_str)
        {
            return Ok(tenant_id.to_string());
        }
        let Some(session_id) = stored_event_session_id(event) else {
            return Ok("local".to_string());
        };
        Ok(self
            .db
            .fetch_optional(
                "SELECT tenant_id FROM sessions WHERE id = ?",
                vec![text(session_id)],
            )
            .await?
            .map(|row| row.get_str("tenant_id"))
            .transpose()?
            .unwrap_or_else(|| "local".to_string()))
    }

    pub(crate) async fn append_event_with_owner(
        &self,
        event: &EventPayload,
        owner_id: Option<&str>,
    ) -> anyhow::Result<()> {
        let aggregate_id = crate::sync::aggregate_id(event);
        let session_id = stored_event_session_id(event).map(ToString::to_string);
        self.db
            .execute_transaction(event_statements(
                event,
                &aggregate_id,
                session_id,
                owner_id,
            ).await?)
            .await?;
        Ok(())
    }

    pub(crate) async fn list_events_after(
        &self,
        scope: TenantQueryScope<'_>,
        since: i64,
        limit: usize,
        session_id: Option<&str>,
    ) -> anyhow::Result<Vec<PersistedEvent>> {
        // Replay is cursor-paged; bounding decoded pages also bounds memory
        // when a small stored blob expands into a large historical snapshot.
        let limit = limit.clamp(1, 128) as i64;
        let (sql, params) = match (scope, session_id) {
            (TenantQueryScope::Tenant(tenant), Some(session)) => (
                "SELECT seq FROM events WHERE tenant_id = ? AND seq > ? AND session_id = ? ORDER BY seq ASC LIMIT ?",
                vec![text(tenant), int(since), text(session), int(limit)],
            ),
            (TenantQueryScope::Tenant(tenant), None) => (
                "SELECT seq FROM events WHERE tenant_id = ? AND seq > ? ORDER BY seq ASC LIMIT ?",
                vec![text(tenant), int(since), int(limit)],
            ),
            (TenantQueryScope::LocalAll, Some(session)) => (
                    "SELECT seq FROM events WHERE seq > ? AND session_id = ? ORDER BY seq ASC LIMIT ?",
                vec![int(since), text(session), int(limit)],
            ),
            (TenantQueryScope::LocalAll, None) => (
                    "SELECT seq FROM events WHERE seq > ? ORDER BY seq ASC LIMIT ?",
                    vec![int(since), int(limit)],
            ),
        };
        let candidates = self.db.fetch_all(sql, params).await?;
        let tenant = match scope {
            TenantQueryScope::Tenant(tenant) => Some(tenant.to_owned()),
            TenantQueryScope::LocalAll => None,
        };
        let mut rows = Vec::with_capacity(candidates.len());
        let mut decoded_bytes = 0usize;
        let mut stored_bytes = 0usize;
        for candidate in candidates {
            // Materialize only one stored payload at a time. Revalidate scope
            // on the point read, rather than retaining an unbounded raw page.
            let row = self.db.fetch_optional(
                "SELECT seq, created, event_json FROM events WHERE seq = ? AND (? IS NULL OR tenant_id = ?) AND (? IS NULL OR session_id = ?)",
                vec![int(candidate.get_i64("seq")?), opt_text(tenant.clone()), opt_text(tenant.clone()), opt_text(session_id.map(str::to_owned)), opt_text(session_id.map(str::to_owned))],
            ).await?;
            let Some(row) = row else { continue };
            let stored = row.value("event_json")?;
            let bytes = event_storage::decoded_len(stored)?;
            let retained = match stored {
                SqlValue::Text(json) => json.len(),
                SqlValue::Blob(blob) => blob.len(),
                _ => unreachable!("decoded_len validates event storage types"),
            };
            if !rows.is_empty()
                && (decoded_bytes.saturating_add(bytes) > 8 * 1024 * 1024
                    || stored_bytes.saturating_add(retained) > 8 * 1024 * 1024)
            {
                break;
            }
            decoded_bytes = decoded_bytes.saturating_add(bytes);
            stored_bytes = stored_bytes.saturating_add(retained);
            rows.push(row);
            if decoded_bytes >= 8 * 1024 * 1024 || stored_bytes >= 8 * 1024 * 1024 {
                break;
            }
        }
        tokio::task::spawn_blocking(move || {
            let mut events = Vec::with_capacity(rows.len());
            let mut decoded_bytes = 0usize;
            for row in rows {
                let stored = row.value("event_json")?;
                let bytes = event_storage::decoded_len(stored)?;
                if !events.is_empty()
                    && decoded_bytes.saturating_add(bytes) > 8 * 1024 * 1024
                {
                    break;
                }
                events.push(PersistedEvent {
                    seq: row.get_i64("seq")?,
                    created: row.get_i64("created")?,
                    payload: event_storage::decode_event(stored)?,
                });
                decoded_bytes = decoded_bytes.saturating_add(bytes);
            }
            Ok(events)
        })
        .await
        .context("event replay decoder stopped")?
    }

    pub(crate) async fn latest_event_sequence(&self) -> anyhow::Result<u64> {
        let stored = self
            .db
            .fetch_scalar_i64(
                "SELECT COALESCE((SELECT seq FROM events ORDER BY seq DESC LIMIT 1), 0)",
                vec![],
            )
            .await?;
        // Retention may have pruned the newest rows; never reuse a sequence.
        let high_water = event_retention::journal_state(&self.db).await?.high_water;
        Ok(stored.max(high_water).max(0) as u64)
    }

    /// Every sequence `<=` this value may have been pruned from the journal.
    pub(crate) async fn event_replay_floor(&self) -> anyhow::Result<u64> {
        Ok(event_retention::journal_state(&self.db).await?.replay_floor.max(0) as u64)
    }

    /// Raw journal rows with incompressible payloads, for maintenance tests.
    #[cfg(test)]
    pub(crate) async fn insert_test_events(
        &self,
        sequences: std::ops::RangeInclusive<i64>,
        created: i64,
        payload_bytes: usize,
    ) -> anyhow::Result<()> {
        let mut state = 0x9e37_79b9_7f4a_7c15u64;
        for seq in sequences {
            let mut filler = String::with_capacity(payload_bytes);
            while filler.len() < payload_bytes {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                filler.push_str(&format!("{state:016x}"));
            }
            let json = format!(
                r#"{{"id":"evt_{seq}","type":"session.updated","properties":{{"sessionID":"ses_t","pad":"{filler}"}}}}"#
            );
            self.db
                .execute(
                    "INSERT INTO events (seq, event_id, tenant_id, kind, aggregate_id, aggregate_seq, owner_id, session_id, event_json, created) VALUES (?, ?, 'local', 'session.updated', 'agg', ?, NULL, 'ses_t', ?, ?)",
                    vec![int(seq), text(format!("evt_{seq}")), int(seq), text(json), int(created)],
                )
                .await?;
        }
        Ok(())
    }

    /// Offline maintenance owns the database exclusively; stop the workers.
    pub(crate) async fn stop_background_workers(&self) {
        if let Some(worker) = &self._search_worker {
            worker.shutdown().await;
        }
        if let Some(worker) = &self._event_compactor {
            worker.shutdown().await;
        }
        if let Some(worker) = &self._event_retention {
            worker.shutdown().await;
        }
    }

    /// Offline maintenance: prune every journal row older than `window`.
    pub(crate) async fn prune_event_journal(
        &self,
        window: std::time::Duration,
    ) -> anyhow::Result<u64> {
        event_retention::prune_all(&self.db, event_retention::cutoff_ms(window)).await
    }

    pub(crate) async fn append_skill_version(
        &self,
        skill_id: &str,
        scope: crate::management::ResourceScope,
        root: &std::path::Path,
        revision: &str,
        bundle: &crate::management::SkillWriteRequest,
    ) -> anyhow::Result<crate::management::SkillVersion> {
        static VERSION_SEQUENCE: std::sync::atomic::AtomicU64 =
            std::sync::atomic::AtomicU64::new(0);
        let created_at = crate::now_millis();
        let sequence = VERSION_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let version = crate::management::SkillVersion {
            id: format!(
                "{}sv_{created_at}_{sequence}_{}",
                crate::management::skill_version_root_prefix(root),
                revision
                    .trim_start_matches("sha256:")
                    .chars()
                    .take(12)
                    .collect::<String>()
            ),
            skill_id: skill_id.to_string(),
            scope,
            revision: revision.to_string(),
            created_at,
            bundle: bundle.clone(),
        };
        self.db.execute(
            "INSERT INTO skill_versions (version_id, skill_id, scope, revision, bundle_json, created_at) VALUES (?, ?, ?, ?, ?, ?)",
            vec![
                text(&version.id), text(skill_id), text(match scope { crate::management::ResourceScope::Installation => "installation", crate::management::ResourceScope::Workspace => "workspace" }),
                text(revision), text(serde_json::to_string(bundle)?), int(store_i64(created_at)),
            ],
        ).await?;
        Ok(version)
    }

    pub(crate) async fn list_skill_versions(
        &self,
        skill_id: &str,
    ) -> anyhow::Result<Vec<crate::management::SkillVersion>> {
        self.db.fetch_all(
            "SELECT version_id, skill_id, scope, revision, bundle_json, created_at FROM skill_versions WHERE skill_id = ? ORDER BY created_at DESC, version_id DESC",
            vec![text(skill_id)],
        ).await?.into_iter().map(skill_version_from_row).collect()
    }

    pub(crate) async fn get_skill_version(
        &self,
        skill_id: &str,
        version_id: &str,
    ) -> anyhow::Result<Option<crate::management::SkillVersion>> {
        self.db.fetch_optional(
            "SELECT version_id, skill_id, scope, revision, bundle_json, created_at FROM skill_versions WHERE skill_id = ? AND version_id = ?",
            vec![text(skill_id), text(version_id)],
        ).await?.map(skill_version_from_row).transpose()
    }

    pub(crate) async fn insert_artifact(
        &self,
        artifact: &ArtifactInfo,
        tenant_id: &str,
    ) -> anyhow::Result<()> {
        self.db
            .execute(
                "INSERT INTO artifacts (id, filename, media_type, size, sha256, session_id, tenant_id, created) VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
                vec![
                    text(&artifact.id),
                    text(&artifact.filename),
                    text(&artifact.media_type),
                    int(i64::try_from(artifact.size).unwrap_or(i64::MAX)),
                    text(&artifact.sha256),
                    opt_text(artifact.session_id.clone()),
                    text(tenant_id),
                    int(store_i64(artifact.created)),
                ],
            )
            .await?;
        Ok(())
    }

    pub(crate) async fn get_artifact(
        &self,
        scope: TenantQueryScope<'_>,
        id: &str,
    ) -> anyhow::Result<Option<ArtifactInfo>> {
        let (sql, params) = match scope {
            TenantQueryScope::Tenant(tenant_id) => (
                "SELECT id, filename, media_type, size, sha256, session_id, created FROM artifacts WHERE tenant_id = ? AND id = ?",
                vec![text(tenant_id), text(id)],
            ),
            TenantQueryScope::LocalAll => (
                "SELECT id, filename, media_type, size, sha256, session_id, created FROM artifacts WHERE id = ?",
                vec![text(id)],
            ),
        };
        self.db
            .fetch_optional(sql, params)
            .await?
            .map(artifact_from_row)
            .transpose()
    }

    pub(crate) async fn list_artifacts(
        &self,
        session_id: Option<&str>,
        tenant_id: Option<&str>,
    ) -> anyhow::Result<Vec<ArtifactInfo>> {
        // Hosted continuity includes local artifacts linked to adopted sessions,
        // never unattached artifacts. Route-level authorization still verifies
        // each artifact's hydrated session ownership and directory capability.
        let (sql, params) = match (session_id, tenant_id) {
            (Some(session_id), Some(tenant_id)) => (
                "SELECT id, filename, media_type, size, sha256, session_id, created FROM artifacts WHERE session_id = ? AND (((tenant_id = ? OR (tenant_id = 'local' AND session_id IN (SELECT session_id FROM hosted_chat_sessions WHERE 'workspace:' || workspace_id = ?))) AND NOT EXISTS (SELECT 1 FROM hosted_chat_revocations WHERE session_id = artifacts.session_id AND 'workspace:' || workspace_id = ?)) OR (? = 'local' AND session_id IN (SELECT session_id FROM hosted_chat_revocations WHERE 'workspace:' || workspace_id = artifacts.tenant_id))) ORDER BY created DESC",
                vec![text(session_id), text(tenant_id), text(tenant_id), text(tenant_id), text(tenant_id)],
            ),
            (Some(session_id), None) => (
                "SELECT id, filename, media_type, size, sha256, session_id, created FROM artifacts WHERE session_id = ? ORDER BY created DESC",
                vec![text(session_id)],
            ),
            (None, Some(tenant_id)) => (
                "SELECT id, filename, media_type, size, sha256, session_id, created FROM artifacts WHERE ((tenant_id = ? OR (tenant_id = 'local' AND session_id IN (SELECT session_id FROM hosted_chat_sessions WHERE 'workspace:' || workspace_id = ?))) AND NOT EXISTS (SELECT 1 FROM hosted_chat_revocations WHERE session_id = artifacts.session_id AND 'workspace:' || workspace_id = ?)) OR (? = 'local' AND session_id IN (SELECT session_id FROM hosted_chat_revocations WHERE 'workspace:' || workspace_id = artifacts.tenant_id)) ORDER BY created DESC",
                vec![text(tenant_id), text(tenant_id), text(tenant_id), text(tenant_id)],
            ),
            (None, None) => (
                "SELECT id, filename, media_type, size, sha256, session_id, created FROM artifacts ORDER BY created DESC",
                Vec::new(),
            ),
        };
        let rows = self.db.fetch_all(sql, params).await?;
        rows.into_iter().map(artifact_from_row).collect()
    }

    pub(crate) async fn artifact_tenant(
        &self,
        id: &str,
    ) -> anyhow::Result<Option<String>> {
        let row = self
            .db
            .fetch_optional(
                "SELECT tenant_id FROM artifacts WHERE id = ?",
                vec![text(id)],
            )
            .await?;
        row.map(|row| row.get_str("tenant_id")).transpose()
    }

    pub(crate) async fn delete_artifact(
        &self,
        scope: TenantQueryScope<'_>,
        id: &str,
    ) -> anyhow::Result<()> {
        let (sql, params) = match scope {
            TenantQueryScope::Tenant(tenant_id) => (
                "DELETE FROM artifacts WHERE tenant_id = ? AND id = ?",
                vec![text(tenant_id), text(id)],
            ),
            TenantQueryScope::LocalAll => {
                ("DELETE FROM artifacts WHERE id = ?", vec![text(id)])
            }
        };
        self.db.execute(sql, params).await?;
        Ok(())
    }

    pub(crate) async fn append_audit(&self, entry: &AuditEntry) -> anyhow::Result<()> {
        self.db
            .execute(
                "INSERT INTO audit_log (id, tenant_id, subject, method, path, status, created) VALUES (?, ?, ?, ?, ?, ?, ?)",
                vec![
                    text(&entry.id),
                    text(&entry.tenant_id),
                    entry.subject.as_deref().map(text).unwrap_or(SqlValue::Null),
                    text(&entry.method),
                    text(&entry.path),
                    int(entry.status.into()),
                    int(store_i64(entry.created)),
                ],
            )
            .await?;
        Ok(())
    }

    pub(crate) async fn list_audit(
        &self,
        tenant_id: &str,
        limit: usize,
    ) -> anyhow::Result<Vec<AuditEntry>> {
        let rows = self
            .db
            .fetch_all(
                "SELECT id, tenant_id, subject, method, path, status, created FROM audit_log WHERE tenant_id = ? ORDER BY created DESC LIMIT ?",
                vec![text(tenant_id), int(limit.min(1000) as i64)],
            )
            .await?;
        rows.into_iter()
            .map(|row| {
                Ok(AuditEntry {
                    id: row.get_str("id")?,
                    tenant_id: row.get_str("tenant_id")?,
                    subject: row.get_opt_str("subject")?,
                    method: row.get_str("method")?,
                    path: row.get_str("path")?,
                    status: row.get_i64("status")?.clamp(0, u16::MAX as i64) as u16,
                    created: row.get_i64("created")?.max(0) as u64,
                })
            })
            .collect()
    }

    pub(crate) async fn save_permission_request(
        &self,
        request: &PermissionRequestInfo,
    ) -> anyhow::Result<()> {
        self.save_interaction_request(
            &request.id,
            "permission",
            &request.session_id,
            serde_json::to_string(request)?,
        )
        .await
    }

    pub(crate) async fn save_question_request(
        &self,
        request: &QuestionRequestInfo,
    ) -> anyhow::Result<()> {
        self.save_interaction_request(
            &request.id,
            "question",
            &request.session_id,
            serde_json::to_string(request)?,
        )
        .await
    }

    async fn save_interaction_request(
        &self,
        id: &str,
        kind: &str,
        session_id: &str,
        payload_json: String,
    ) -> anyhow::Result<()> {
        let now = store_i64(crate::now_millis());
        self.db
            .execute(
                r#"
                INSERT INTO interaction_requests (id, tenant_id, kind, session_id, payload_json, state, response_json, created, updated)
                VALUES (?, COALESCE((SELECT tenant_id FROM sessions WHERE id = ?), 'local'), ?, ?, ?, 'pending', NULL, ?, ?)
                ON CONFLICT(id) DO NOTHING
                "#,
                vec![
                    text(id),
                    text(session_id),
                    text(kind),
                    text(session_id),
                    text(payload_json),
                    int(now),
                    int(now),
                ],
            )
            .await?;
        Ok(())
    }

    pub(crate) async fn session_control(
        &self,
        tenant_id: &str,
        session_id: &str,
    ) -> anyhow::Result<Option<crate::session_control::SessionControl>> {
        self.db
            .fetch_optional(
                "SELECT controller_subject, actor_type, lease_expires_at, revision, updated FROM session_control WHERE tenant_id = ? AND session_id = ?",
                vec![text(tenant_id), text(session_id)],
            )
            .await?
            .map(|row| {
                Ok(crate::session_control::SessionControl {
                    session_id: session_id.to_string(),
                    controller_subject: row.get_str("controller_subject")?,
                    actor_type: row.get_str("actor_type")?,
                    lease_expires_at: row.get_i64("lease_expires_at")?.max(0) as u64,
                    revision: row.get_i64("revision")?.max(0) as u64,
                    updated: row.get_i64("updated")?.max(0) as u64,
                })
            })
            .transpose()
    }

    pub(crate) async fn claim_session_control(
        &self,
        tenant_id: &str,
        session_id: &str,
        subject: &str,
        actor_type: &str,
        lease_expires_at: u64,
        expected_revision: Option<u64>,
    ) -> anyhow::Result<Option<crate::session_control::SessionControl>> {
        let now = crate::now_millis();
        let affected = match expected_revision {
            Some(0) => self
                .db
                .execute(
                    "INSERT OR IGNORE INTO session_control (session_id, tenant_id, controller_subject, actor_type, lease_expires_at, revision, updated) VALUES (?, ?, ?, ?, ?, 1, ?)",
                    vec![text(session_id), text(tenant_id), text(subject), text(actor_type), int(store_i64(lease_expires_at)), int(store_i64(now))],
                )
                .await?,
            Some(revision) => self
                .db
                .execute(
                    "UPDATE session_control SET controller_subject = ?, actor_type = ?, lease_expires_at = ?, revision = revision + 1, updated = ? WHERE tenant_id = ? AND session_id = ? AND revision = ?",
                    vec![text(subject), text(actor_type), int(store_i64(lease_expires_at)), int(store_i64(now)), text(tenant_id), text(session_id), int(store_i64(revision))],
                )
                .await?,
            None => self
                .db
                .execute(
                    r#"INSERT INTO session_control
                        (session_id, tenant_id, controller_subject, actor_type, lease_expires_at, revision, updated)
                        VALUES (?, ?, ?, ?, ?, 1, ?)
                        ON CONFLICT(session_id) DO UPDATE SET
                            tenant_id = excluded.tenant_id,
                            controller_subject = excluded.controller_subject,
                            actor_type = excluded.actor_type,
                            lease_expires_at = excluded.lease_expires_at,
                            revision = session_control.revision + 1,
                            updated = excluded.updated
                        WHERE session_control.tenant_id = excluded.tenant_id"#,
                    vec![text(session_id), text(tenant_id), text(subject), text(actor_type), int(store_i64(lease_expires_at)), int(store_i64(now))],
                )
                .await?,
        };
        if affected == 0 {
            return Ok(None);
        }
        self.record_session_participant(tenant_id, session_id, subject, actor_type)
            .await?;
        self.session_control(tenant_id, session_id).await
    }

    pub(crate) async fn release_session_control(
        &self,
        tenant_id: &str,
        session_id: &str,
        subject: &str,
        expected_revision: Option<u64>,
    ) -> anyhow::Result<bool> {
        let (sql, params) = if let Some(revision) = expected_revision {
            (
                "DELETE FROM session_control WHERE tenant_id = ? AND session_id = ? AND controller_subject = ? AND revision = ?",
                vec![text(tenant_id), text(session_id), text(subject), int(store_i64(revision))],
            )
        } else {
            (
                "DELETE FROM session_control WHERE tenant_id = ? AND session_id = ? AND controller_subject = ?",
                vec![text(tenant_id), text(session_id), text(subject)],
            )
        };
        Ok(self.db.execute(sql, params).await? > 0)
    }

    pub(crate) async fn record_session_participant(
        &self,
        tenant_id: &str,
        session_id: &str,
        subject: &str,
        actor_type: &str,
    ) -> anyhow::Result<()> {
        let now = store_i64(crate::now_millis());
        self.db
            .execute(
                r#"INSERT INTO session_participants
                    (session_id, tenant_id, subject, actor_type, first_seen_at, last_seen_at)
                    VALUES (?, ?, ?, ?, ?, ?)
                    ON CONFLICT(session_id, subject) DO UPDATE SET
                        actor_type = excluded.actor_type,
                        last_seen_at = excluded.last_seen_at
                    WHERE session_participants.tenant_id = excluded.tenant_id"#,
                vec![
                    text(session_id),
                    text(tenant_id),
                    text(subject),
                    text(actor_type),
                    int(now),
                    int(now),
                ],
            )
            .await?;
        Ok(())
    }

    pub(crate) async fn list_session_participants(
        &self,
        tenant_id: &str,
        session_id: &str,
    ) -> anyhow::Result<Vec<crate::session_control::SessionParticipant>> {
        let rows = self
            .db
            .fetch_all(
                "SELECT subject, actor_type, first_seen_at, last_seen_at FROM session_participants WHERE tenant_id = ? AND session_id = ? ORDER BY first_seen_at ASC, subject ASC",
                vec![text(tenant_id), text(session_id)],
            )
            .await?;
        rows.into_iter()
            .map(|row| {
                Ok(crate::session_control::SessionParticipant {
                    subject: row.get_str("subject")?,
                    actor_type: row.get_str("actor_type")?,
                    first_seen_at: row.get_i64("first_seen_at")?.max(0) as u64,
                    last_seen_at: row.get_i64("last_seen_at")?.max(0) as u64,
                })
            })
            .collect()
    }

    pub(crate) async fn resolve_interaction(
        &self,
        id: &str,
        state: &str,
        response: Value,
    ) -> anyhow::Result<bool> {
        let affected = self
            .db
            .execute(
                "UPDATE interaction_requests SET state = ?, response_json = ?, updated = ? WHERE id = ? AND state = 'pending'",
                vec![
                    text(state),
                    text(response.to_string()),
                    int(store_i64(crate::now_millis())),
                    text(id),
                ],
            )
            .await?;
        Ok(affected > 0)
    }

    pub(crate) async fn cancel_session_interactions(
        &self,
        session_id: &str,
    ) -> anyhow::Result<u64> {
        self.db
            .execute(
                "UPDATE interaction_requests SET state = 'cancelled', response_json = ?, updated = ? WHERE session_id = ? AND state = 'pending'",
                vec![
                    text(json!({ "reason": "session cancelled" }).to_string()),
                    int(store_i64(crate::now_millis())),
                    text(session_id),
                ],
            )
            .await
    }

    pub(crate) async fn interaction_session_id(
        &self,
        request_id: &str,
    ) -> anyhow::Result<Option<String>> {
        let row = self
            .db
            .fetch_optional(
                "SELECT session_id FROM interaction_requests WHERE id = ?",
                vec![text(request_id)],
            )
            .await?;
        row.map(|row| row.get_str("session_id")).transpose()
    }

    pub(crate) async fn list_pending_permissions(
        &self,
    ) -> anyhow::Result<Vec<PermissionRequestInfo>> {
        self.list_pending_interactions("permission").await
    }

    pub(crate) async fn list_pending_questions(
        &self,
    ) -> anyhow::Result<Vec<QuestionRequestInfo>> {
        self.list_pending_interactions("question").await
    }

    async fn list_pending_interactions<T: DeserializeOwned>(
        &self,
        kind: &str,
    ) -> anyhow::Result<Vec<T>> {
        let rows = self
            .db
            .fetch_all(
                "SELECT payload_json FROM interaction_requests WHERE kind = ? AND state = 'pending' ORDER BY created ASC",
                vec![text(kind)],
            )
            .await?;
        rows.into_iter()
            .map(|row| decode_json(row.get_str("payload_json")?))
            .collect()
    }

    pub(crate) async fn start_run(
        &self,
        run_id: &str,
        session_id: &str,
    ) -> anyhow::Result<()> {
        let now = store_i64(crate::now_millis());
        self.db
            .execute(
                r#"
            INSERT INTO session_runs (id, session_id, status, created, updated, error_json)
            VALUES (?, ?, 'running', ?, ?, NULL)
            ON CONFLICT(id) DO UPDATE SET
                status = 'running',
                updated = excluded.updated,
                error_json = NULL
            "#,
                vec![text(run_id), text(session_id), int(now), int(now)],
            )
            .await?;
        Ok(())
    }

    pub(crate) async fn finish_run(
        &self,
        run_id: &str,
        status: &str,
        error: Option<Value>,
    ) -> anyhow::Result<()> {
        // Shutdown suspension wins over later cancellation cleanup. A terminal
        // commit releases only this generation's claim, never a successor's.
        self.db.execute_transaction(vec![
            ("DELETE FROM session_run_claims WHERE run_id = ? AND EXISTS (SELECT 1 FROM session_runs WHERE id = ? AND status != 'suspended')".into(), vec![text(run_id), text(run_id)]),
            ("UPDATE session_runs SET status = ?, updated = ?, error_json = ? WHERE id = ? AND status != 'suspended'".into(), vec![text(status), int(store_i64(crate::now_millis())), opt_text(error.map(|value| value.to_string())), text(run_id)]),
        ]).await?;
        Ok(())
    }

    /// Interrupt store run rows for sessions that provably have no live run.
    /// Callers must hold the family's execution keyed lock and have verified
    /// the coordinator (the sole in-memory authority) shows no active run for
    /// any of these sessions — run starts serialize on the same lock, so a
    /// 'running'/'retry' row here is a leak from an interrupted teardown.
    pub(crate) async fn interrupt_abandoned_runs(
        &self,
        session_ids: &[String],
    ) -> anyhow::Result<u64> {
        if session_ids.is_empty() {
            return Ok(0);
        }
        let placeholders = vec!["?"; session_ids.len()].join(", ");
        let mut params = vec![
            int(store_i64(crate::now_millis())),
            text(
                json!({ "message": "Run abandoned without teardown; reconciled at quiescence" })
                    .to_string(),
            ),
        ];
        params.extend(
            session_ids
                .iter()
                .map(|session_id| text(session_id.clone())),
        );
        let affected = self
            .db
            .execute(
                &format!(
                    "UPDATE session_runs \
                     SET status = 'interrupted', updated = ?, error_json = ? \
                     WHERE status IN ('running', 'retry') AND session_id IN ({placeholders})"
                ),
                params,
            )
            .await?;
        Ok(affected)
    }

    #[cfg(test)]
    pub(crate) async fn session_run_statuses(
        &self,
        session_id: &str,
    ) -> anyhow::Result<Vec<(String, String)>> {
        let rows = self
            .db
            .fetch_all(
                "SELECT id, status FROM session_runs WHERE session_id = ? ORDER BY created",
                vec![text(session_id)],
            )
            .await?;
        rows.into_iter()
            .map(|row| Ok((row.get_str("id")?, row.get_str("status")?)))
            .collect()
    }

    pub(crate) async fn interrupt_stale_runs(&self) -> anyhow::Result<u64> {
        let affected = self
            .db
            .execute(
                r#"
            UPDATE session_runs
            SET status = 'interrupted',
                updated = ?,
                error_json = ?
            WHERE status IN ('running', 'retry')
            "#,
                vec![
                    int(store_i64(crate::now_millis())),
                    text(
                        json!({ "message": "Server restarted before run completed" })
                            .to_string(),
                    ),
                ],
            )
            .await?;
        Ok(affected)
    }

    #[cfg(test)]
    pub(crate) async fn close(&self) {}
}

fn skill_version_from_row(row: DbRow) -> anyhow::Result<crate::management::SkillVersion> {
    let scope = match row.get_str("scope")?.as_str() {
        "installation" => crate::management::ResourceScope::Installation,
        "workspace" => crate::management::ResourceScope::Workspace,
        value => anyhow::bail!("invalid skill version scope `{value}`"),
    };
    Ok(crate::management::SkillVersion {
        id: row.get_str("version_id")?,
        skill_id: row.get_str("skill_id")?,
        scope,
        revision: row.get_str("revision")?,
        created_at: row.get_i64("created_at")?.max(0) as u64,
        bundle: decode_json(row.get_str("bundle_json")?)?,
    })
}

fn artifact_from_row(row: DbRow) -> anyhow::Result<ArtifactInfo> {
    Ok(ArtifactInfo {
        id: row.get_str("id")?,
        filename: row.get_str("filename")?,
        media_type: row.get_str("media_type")?,
        size: row.get_i64("size")?.max(0) as u64,
        sha256: row.get_str("sha256")?,
        session_id: row.get_opt_str("session_id")?,
        created: row.get_i64("created")?.max(0) as u64,
        download_url: String::new(),
    })
}

fn decode_json<T: DeserializeOwned>(raw: String) -> anyhow::Result<T> {
    serde_json::from_str(&raw).context("failed to decode persisted JSON")
}

fn decode_workflow_projection(
    row: DbRow,
) -> anyhow::Result<crate::workflow::WorkflowProjection> {
    Ok(crate::workflow::WorkflowProjection {
        activation_id: row.get_str("activation_id")?,
        workflow_id: row.get_str("workflow_id")?,
        workspace_root: row.get_str("workspace_root")?,
        source_path: row.get_str("source_path")?,
        source_hash: row.get_str("source_hash")?,
        definition: decode_json(row.get_str("definition_json")?)?,
        active: row.get_i64("active")? != 0,
        activated_at: row.get_i64("activated_at")?.max(0) as u64,
        last_scheduled_at: row
            .get_opt_i64("last_scheduled_at")?
            .map(|v| v.max(0) as u64),
        updated: row.get_i64("updated")?.max(0) as u64,
    })
}

fn decode_workflow_run(row: DbRow) -> anyhow::Result<crate::workflow::WorkflowRun> {
    Ok(crate::workflow::WorkflowRun {
        id: row.get_str("id")?,
        activation_id: row.get_str("activation_id")?,
        workflow_id: row.get_str("workflow_id")?,
        scheduled_at: row.get_i64("scheduled_at")?.max(0) as u64,
        started_at: row.get_opt_i64("started_at")?.map(|v| v.max(0) as u64),
        finished_at: row.get_opt_i64("finished_at")?.map(|v| v.max(0) as u64),
        session_id: row.get_opt_str("session_id")?,
        status: row.get_str("status")?,
        trigger: row.get_str("trigger")?,
        error: row.get_opt_str("error")?,
        created: row.get_i64("created")?.max(0) as u64,
        attempt: row.get_i64("attempt")?.max(1) as u32,
        root_run_id: row.get_str("root_run_id")?,
        retry_of: row.get_opt_str("retry_of")?,
        next_attempt_at: row
            .get_opt_i64("next_attempt_at")?
            .map(|value| value.max(0) as u64),
        lease_owner: row.get_opt_str("lease_owner")?,
        lease_expires_at: row
            .get_opt_i64("lease_expires_at")?
            .map(|value| value.max(0) as u64),
        shell_result: row
            .get_opt_str("shell_result_json")?
            .as_deref()
            .map(serde_json::from_str)
            .transpose()?,
        compose_result: row.get_opt_str("compose_result_json")?.as_deref().map(serde_json::from_str).transpose()?,
    })
}

fn workflow_run_insert_sql(_: Option<u32>) -> String {
    r#"INSERT OR IGNORE INTO workflow_runs
       (id, activation_id, workflow_id, scheduled_at, started_at, finished_at,
        session_id, status, trigger, error, created, attempt, root_run_id, retry_of,
        next_attempt_at, lease_owner, lease_expires_at)
       VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)"#
        .to_string()
}

fn workflow_run_conditional_insert_sql() -> String {
    r#"INSERT OR IGNORE INTO workflow_runs
       (id, activation_id, workflow_id, scheduled_at, started_at, finished_at,
        session_id, status, trigger, error, created, attempt, root_run_id, retry_of,
        next_attempt_at, lease_owner, lease_expires_at)
       SELECT ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ? WHERE changes() > 0"#
        .to_string()
}

fn workflow_run_insert_params(
    run: &crate::workflow::WorkflowRun,
    max_running: Option<u32>,
) -> Vec<SqlValue> {
    let mut params = vec![
        text(&run.id),
        text(&run.activation_id),
        text(&run.workflow_id),
        int(store_i64(run.scheduled_at)),
        run.started_at
            .map(|value| int(store_i64(value)))
            .unwrap_or(SqlValue::Null),
        run.finished_at
            .map(|value| int(store_i64(value)))
            .unwrap_or(SqlValue::Null),
        opt_text(run.session_id.clone()),
        text(&run.status),
        text(&run.trigger),
        opt_text(run.error.clone()),
        int(store_i64(run.created)),
        int(i64::from(run.attempt)),
        text(&run.root_run_id),
        opt_text(run.retry_of.clone()),
        run.next_attempt_at
            .map(|value| int(store_i64(value)))
            .unwrap_or(SqlValue::Null),
        opt_text(run.lease_owner.clone()),
        run.lease_expires_at
            .map(|value| int(store_i64(value)))
            .unwrap_or(SqlValue::Null),
    ];
    if let Some(max_running) = max_running {
        params.push(text(&run.activation_id));
        params.push(int(i64::from(max_running.saturating_sub(1))));
    }
    params
}

fn message_id(message: &MessageWithParts) -> String {
    match &message.info {
        MessageInfo::User(message) => message.id.to_string(),
        MessageInfo::Assistant(message) => message.id.to_string(),
    }
}

fn message_created(message: &MessageWithParts) -> u64 {
    match &message.info {
        MessageInfo::User(message) => message.time.created,
        MessageInfo::Assistant(message) => message.time.created,
    }
}

#[cfg(test)]
pub(crate) fn store_i64_for_test(value: u64) -> i64 {
    store_i64(value)
}

fn store_i64(value: u64) -> i64 {
    value.min(i64::MAX as u64) as i64
}

/// One row of `search_messages` output: where the match lives plus an excerpt
/// with `>>`/`<<` markers around the first matched term.
#[derive(Debug, Clone, serde::Serialize)]
pub(crate) struct MessageSearchHit {
    pub(crate) session_id: String,
    pub(crate) message_id: String,
    pub(crate) role: String,
    pub(crate) created: u64,
    pub(crate) excerpt: String,
    pub(crate) score: f64,
}

/// A message the semantic indexer still needs to embed.
#[derive(Debug, Clone)]
pub(crate) struct PendingEmbedding {
    pub(crate) session_id: String,
    pub(crate) message_id: String,
    pub(crate) created: i64,
    pub(crate) message_json: String,
}

/// One semantic search result; `distance` is cosine distance (lower = closer).
#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SemanticSearchHit {
    pub(crate) session_id: String,
    pub(crate) message_id: String,
    pub(crate) role: String,
    pub(crate) created: u64,
    pub(crate) excerpt: String,
    pub(crate) distance: f64,
    /// BM25 relevance for lexical hits; vector-only hits leave this at zero.
    pub(crate) score: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) session: Option<SessionInfo>,
}

/// Flatten a message into `(role, created, searchable text)` for transcript
/// search and the semantic embedding indexer. Parts are inspected as JSON so
/// new part variants degrade to "not indexed" instead of breaking
/// compilation or persistence.
pub(crate) fn search_document(message: &MessageWithParts) -> (String, u64, String) {
    let role = match &message.info {
        MessageInfo::User(_) => "user",
        MessageInfo::Assistant(_) => "assistant",
    };
    let created = message_created(message);
    let mut chunks: Vec<String> = Vec::new();
    for part in &message.parts {
        let Ok(value) = serde_json::to_value(part) else {
            continue;
        };
        if let Some(text) = value.get("text").and_then(|text| text.as_str()) {
            let trimmed = text.trim();
            if !trimmed.is_empty() {
                chunks.push(trimmed.to_string());
            }
        }
        // Tool outputs live under state.output on completed tool parts.
        // Cap their contribution so one huge output can't bloat the index.
        if let Some(output) = value
            .get("state")
            .and_then(|state| state.get("output"))
            .and_then(|output| output.as_str())
        {
            let trimmed = output.trim();
            if !trimmed.is_empty() {
                chunks.push(trimmed.chars().take(2000).collect());
            }
        }
    }
    (role.to_string(), created, chunks.join("\n"))
}

/// Escape a value for use inside a SQL `LIKE` pattern (with `ESCAPE '\'`).
/// Ids contain `_`, which is a `LIKE` wildcard, so it must be escaped or
/// `prt_abc` would also match `prtXabc`.
fn escape_like(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        if matches!(ch, '\\' | '%' | '_') {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

/// Build a `>>match<<` excerpt around a match for the search tool and UI.
fn like_excerpt(content: &str, start: usize, len: usize) -> String {
    const CONTEXT: usize = 90;
    let end = (start + len).min(content.len());
    let mut window_start = start.saturating_sub(CONTEXT);
    while !content.is_char_boundary(window_start) {
        window_start -= 1;
    }
    let mut window_end = (end + CONTEXT).min(content.len());
    while !content.is_char_boundary(window_end) {
        window_end += 1;
    }
    let mut excerpt = String::new();
    if window_start > 0 {
        excerpt.push_str(" ... ");
    }
    excerpt.push_str(&content[window_start..start]);
    excerpt.push_str(">>");
    excerpt.push_str(&content[start..end]);
    excerpt.push_str("<<");
    excerpt.push_str(&content[end..window_end]);
    if window_end < content.len() {
        excerpt.push_str(" ... ");
    }
    excerpt.replace('\n', " ")
}

#[cfg(test)]
mod worker_plugin_lookup_tests {
    use super::*;

    #[tokio::test]
    async fn worker_convenience_lookup_registers_agents_and_shares_bound_root_for_subdirectories(
    ) {
        use neoism_agent_service_api::{
            WorkspaceWorkerBinding, WorkspaceWorkerBootstrap, WorkspaceWorkerSigningKey,
            WorkspaceWorkerTenantResolver,
        };
        let container = std::env::temp_dir().join(format!(
            "neoism-worker-agent-lookup-{}",
            neoism_agent_core::new_session_id()
        ));
        let root = container.join("workspace");
        std::fs::create_dir_all(root.join("child")).unwrap();
        let root = std::fs::canonicalize(root).unwrap();
        let child = root.join("child");
        let binding = WorkspaceWorkerBinding::new(
            WorkspaceWorkerBootstrap {
                version: 1,
                tenant_id: "bound-tenant".into(),
                workspace_id: "bound-workspace".into(),
                runtime_id: "current-runtime".into(),
                runtime_generation: 4,
                root: root.clone(),
                expires_at: neoism_agent_service_api::workspace_worker::unix_now()
                    .unwrap()
                    + 600,
            },
            WorkspaceWorkerSigningKey::new([6u8; 32])
                .unwrap()
                .verification_key(),
        )
        .unwrap();
        let services = crate::standard_services()
            .with_tenant_resolver(Arc::new(WorkspaceWorkerTenantResolver::new(
                binding.clone(),
            )))
            .with_provider_credentials(Arc::new(
                neoism_agent_service_api::WorkspaceWorkerProviderCredentialStore::new(
                    binding.clone(),
                    container.join("provider-auth.json"),
                )
                .unwrap(),
            ))
            .with_mcp_credentials(Arc::new(
                neoism_agent_service_api::WorkspaceWorkerMcpCredentialStore::new(
                    binding.clone(),
                    container.join("mcp-auth.json"),
                )
                .unwrap(),
            ))
            .for_workspace_worker(binding);
        let state =
            AppState::open_database_with_services(container.join("state.db"), services)
                .await
                .unwrap();
        let root_runtime = state
            .workspace_runtime(&root.to_string_lossy())
            .await
            .unwrap();
        let child_runtime = state
            .workspace_runtime(&child.to_string_lossy())
            .await
            .unwrap();
        assert!(Arc::ptr_eq(&root_runtime, &child_runtime));
        assert_eq!(root_runtime.tenant_id, "bound-tenant");
        assert_eq!(root_runtime.root, root);
        assert!(state
            .try_workspace_runtime_for_tenant("local", &root.to_string_lossy())
            .await
            .is_err());
        assert!(state
            .workspace_runtime(&root.parent().unwrap().to_string_lossy())
            .await
            .is_err());
        for (directory, agent) in [(&root, "build"), (&child, "explore")] {
            let snapshot = state.plugin_snapshot(&directory.to_string_lossy()).await;
            let agents =
                crate::plugins::agent_catalog(&snapshot, &directory.to_string_lossy())
                    .unwrap();
            assert!(
                agents.get(agent).is_some(),
                "missing worker agent source for {agent}"
            );
            drop(snapshot);
            let request =
                serde_json::from_value(serde_json::json!({"agent": agent})).unwrap();
            let session = crate::session_routes::create_session_in_directory(
                &state,
                &directory.to_string_lossy(),
                request,
                BTreeMap::new(),
            )
            .await
            .unwrap();
            assert_eq!(session.directory, directory.to_string_lossy());
            assert_eq!(session.workspace_id.as_deref(), Some("bound-workspace"));
            assert_eq!(crate::caller::session_tenant(&session), "bound-tenant");
            let snapshot = state
                .plugin_snapshot_for_session(&session.directory, session.id.as_str())
                .await;
            assert!(crate::plugins::agent_catalog(&snapshot, &session.directory)
                .unwrap()
                .get(agent)
                .is_some());
        }
        assert_eq!(state.inner.workspace_runtimes.runtimes().await.len(), 1);
        state.shutdown().await.unwrap();
        drop(state);
        let _ = std::fs::remove_dir_all(container);
    }

    #[tokio::test]
    async fn shared_control_rejects_scoped_packages_before_discovery() {
        let root = std::env::temp_dir().join(format!(
            "neoism-shared-scoped-denial-{}",
            neoism_agent_core::new_session_id()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let state = AppState::open_database_with_services(
            root.join("state.db"),
            crate::standard_services().for_hosted_control_plane(),
        )
        .await
        .unwrap();
        let result = state
            .activate_scoped_agent_packages(
                "/must-not-be-discovered",
                neoism_agent_plugin_api::RuntimeScope::Global,
                &BTreeMap::new(),
                neoism_agent_plugin_api::CapabilityGrants::default(),
            )
            .await;
        assert!(result.err().unwrap().contains("shared control"));
        state.shutdown().await.unwrap();
        drop(state);
        let _ = std::fs::remove_dir_all(root);
    }
}
