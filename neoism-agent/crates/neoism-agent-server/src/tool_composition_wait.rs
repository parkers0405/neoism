//! SQLite-backed absolute deadline, not a background job. An accepted record
//! determines the same result even when no process is running at its deadline.
use super::{int, text, AppState, SqlValue};
use neoism_agent_composition::{DurableHostCall, ToolDescriptor};
use neoism_agent_core::{Id, PermissionAction, PermissionRule};
use rand::{rngs::OsRng, RngCore};
use serde_json::{json, Value};
use std::sync::{atomic::{AtomicBool, Ordering}, LazyLock};
use std::time::Duration;

pub(crate) const NAME: &str = "durable_wait_until";
pub(crate) const PATH: &str = "neoism.durable_wait_until";
const TARGET: &str = "local_deadline";
const MAX_AHEAD_MS: i64 = 300_000;
const RETENTION_MS: i64 = 600_000;
const UNAVAILABLE: &str = "durable wait is missing, cancelled, expired, or out of scope";

pub(crate) static INPUT_SCHEMA: LazyLock<Value> = LazyLock::new(|| json!({
    "type": "object", "additionalProperties": false, "required": ["deadlineMs"],
    "properties": {"deadlineMs": {"type": "integer", "minimum": 1, "maximum": 9007199254740991_i64}}
}));

pub(crate) fn descriptor() -> ToolDescriptor {
    ToolDescriptor {
        path: PATH.into(),
        description: "Durable local compose only. Wait until a UTC Unix millisecond deadline in the next five minutes. Requires an explicit durable_wait_until / local_deadline allow rule.".into(),
        signature: format!("{PATH}(input: {{ deadlineMs: number }}): Promise<{{ operationId: string; deadlineMs: number }}>"),
    }
}

pub(crate) fn explicitly_allowed(rules: &[PermissionRule]) -> bool {
    let rule = crate::permission::evaluate(NAME, TARGET, rules);
    rule.permission == NAME && rule.pattern == TARGET && rule.action == PermissionAction::Allow
}

pub(crate) fn ensure_available(state: &AppState) -> Result<(), String> {
    super::composition_checkpoints::ensure_available(state)?;
    if !state.inner.store.persistent {
        return Err("durable wait requires a persistent local session database".into());
    }
    Ok(())
}

pub(super) const CREATE_TABLE: &str = "CREATE TABLE IF NOT EXISTS composition_waits (
    session_id TEXT NOT NULL, id TEXT NOT NULL, tenant_id TEXT NOT NULL, directory TEXT NOT NULL,
    deadline_ms INTEGER NOT NULL, expires_ms INTEGER NOT NULL, PRIMARY KEY (session_id, id)
)";

fn now() -> Result<i64, String> {
    i64::try_from(crate::now_millis()).ok().filter(|now| *now > 0)
        .ok_or_else(|| "durable wait requires a valid UTC clock".into())
}

fn valid_id(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn scope(session: &Id, id: &str, tenant: &str, directory: &str) -> Vec<SqlValue> {
    vec![text(session.as_str()), text(id), text(tenant), text(directory)]
}

pub(crate) async fn start(
    state: &AppState, session: &Id, tenant: &str, directory: &str, input: Value,
    cancel: &AtomicBool,
) -> Result<DurableHostCall, String> {
    // SillyScript exports JavaScript numbers as JSON doubles, even for integers.
    let deadline = input.as_object().filter(|object| object.len() == 1)
        .and_then(|object| object.get("deadlineMs")).and_then(Value::as_f64)
        .filter(|deadline| deadline.fract() == 0.0 && (1.0..=9_007_199_254_740_991.0).contains(deadline))
        .map(|deadline| deadline as i64)
        .ok_or("durable wait requires only an integer deadlineMs (UTC Unix milliseconds)")?;
    let started = now()?;
    if deadline <= started || deadline - started > MAX_AHEAD_MS {
        return Err("deadlineMs must be in the next five minutes".into());
    }
    let expires = deadline + RETENTION_MS;
    let mut random = [0; 16];
    OsRng.try_fill_bytes(&mut random).map_err(|_| "could not generate durable wait ID")?;
    let id = format!("{:032x}", u128::from_be_bytes(random));
    let db = &state.inner.store.db;
    db.execute("DELETE FROM composition_waits WHERE expires_ms <= ?", vec![int(started)])
        .await.map_err(|_| "could not prune expired durable waits")?;
    if cancel.load(Ordering::SeqCst) {
        return Err("durable wait submission aborted".into());
    }
    // The bounds and existence check are part of the write, not a racy read.
    let mut params = scope(session, &id, tenant, directory);
    params.extend([int(deadline), int(expires), text(session.as_str()), text(tenant), text(session.as_str())]);
    let inserted = db.execute(
        "INSERT INTO composition_waits (session_id, id, tenant_id, directory, deadline_ms, expires_ms)
         SELECT ?, ?, ?, ?, ?, ? WHERE EXISTS (SELECT 1 FROM sessions WHERE id = ? AND tenant_id = ?)
         AND (SELECT COUNT(*) FROM composition_waits WHERE session_id = ?) < 64
         AND (SELECT COUNT(*) FROM composition_waits) < 4096",
        params,
    ).await.map_err(|_| "could not persist durable wait")?;
    if inserted != 1 {
        return Err("durable wait storage limit reached or conversation unavailable".into());
    }
    Ok(DurableHostCall { handle: id.clone(), result: Box::pin(observe(id, deadline, expires)) })
}

pub(crate) async fn reattach(
    state: &AppState, session: &Id, tenant: &str, directory: &str, id: &str,
) -> Result<Value, String> {
    if !valid_id(id) {
        return Err(UNAVAILABLE.into());
    }
    let row = state.inner.store.db.fetch_optional(
        "SELECT deadline_ms, expires_ms FROM composition_waits
         WHERE session_id = ? AND id = ? AND tenant_id = ? AND directory = ?",
        scope(session, id, tenant, directory),
    ).await.map_err(|_| "could not read durable wait")?;
    let row = row.ok_or(UNAVAILABLE)?;
    let [SqlValue::Integer(deadline), SqlValue::Integer(expires)] = row.values.as_slice() else {
        return Err(UNAVAILABLE.into());
    };
    observe(id.to_owned(), *deadline, *expires).await
}

async fn observe(id: String, deadline: i64, expires: i64) -> Result<Value, String> {
    loop {
        let current = now()?;
        if current >= expires {
            return Err(UNAVAILABLE.into());
        }
        if current >= deadline {
            return Ok(json!({"operationId": id, "deadlineMs": deadline}));
        }
        // Do not turn the UTC deadline into a relative delay across resumes.
        tokio::time::sleep(Duration::from_millis((deadline - current).min(1000) as u64)).await;
    }
}

pub(crate) async fn cancel(
    state: &AppState, session: &Id, tenant: &str, directory: &str, id: &str,
) {
    if valid_id(id) {
        let _ = state.inner.store.db.execute(
            "DELETE FROM composition_waits WHERE session_id = ? AND id = ? AND tenant_id = ? AND directory = ?",
            scope(session, id, tenant, directory),
        ).await;
    }
}

#[cfg(test)]
pub(crate) async fn first_id(state: &AppState, session: &Id) -> Option<String> {
    let row = state.inner.store.db.fetch_optional(
        "SELECT id FROM composition_waits WHERE session_id = ? ORDER BY id LIMIT 1",
        vec![text(session.as_str())],
    ).await.unwrap()?;
    match row.values.into_iter().next() {
        Some(SqlValue::Text(id)) => Some(id),
        _ => panic!("invalid stored durable wait ID"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn wait_result_is_derived_from_the_deadline_and_expires() {
        let current = now().unwrap();
        let deadline = current - 1_000;
        assert_eq!(observe("id".into(), deadline, current + 60_000).await.unwrap(),
            json!({"operationId": "id", "deadlineMs": deadline}));
        assert_eq!(observe("id".into(), deadline, current).await.unwrap_err(), UNAVAILABLE);
    }
}