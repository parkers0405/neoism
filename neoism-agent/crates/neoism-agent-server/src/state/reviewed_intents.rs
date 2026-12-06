//! Private store mode. No conversion from other tables and no executable catalog.
//! Pending -> associated -> taken (deleted); lookup never returns a snapshot.
use super::{composition_checkpoints::{HAS_ROOM, SESSION_STAMP}, run_recovery::{fresh_interactive_claim_params, FRESH_INTERACTIVE_CLAIM}, text, AppState, SqlValue};
use crate::tool_composition::PreparedRemote;
use anyhow::{ensure, Context, Result};
use neoism_agent_composition::{validate_checkpoint, Limits, MAX_CHECKPOINT_BYTES};
use neoism_agent_core::{PermissionRule, UserModel};
use rand::{rngs::OsRng, RngCore};

pub(super) const CREATE: &str = "CREATE TABLE IF NOT EXISTS composition_reviewed_intents_v1 (
    session_id TEXT NOT NULL, id TEXT NOT NULL, directory TEXT NOT NULL, scope TEXT NOT NULL,
    origin_run TEXT NOT NULL, snapshot BLOB NOT NULL, operation BLOB UNIQUE,
    CHECK(operation IS NULL OR (typeof(operation) = 'blob' AND length(operation) = 32)),
    PRIMARY KEY(session_id, id))";
const SAVE: &str = "INSERT INTO composition_reviewed_intents_v1 (session_id,id,directory,scope,origin_run,snapshot)
    SELECT ?,?,?,?,?,? WHERE";
const MATCH: &str = "session_id=? AND id=? AND directory=? AND scope=? AND origin_run<>?";
const PENDING: &str = "SELECT snapshot FROM composition_reviewed_intents_v1 WHERE operation IS NULL";
const CLAIM: &str = "UPDATE composition_reviewed_intents_v1 SET operation=? WHERE operation IS NULL AND snapshot=?";
const LOOKUP: &str = "SELECT operation, snapshot FROM composition_reviewed_intents_v1 WHERE 1=1";
const UNAVAILABLE: &str = "reviewed checkpoint unavailable for this operation";

// Only the winning conditional write produces this (non-Clone) value. A
// recovery read cannot recreate it.
pub(crate) struct FirstAssociation([u8; 32]);

#[cfg(feature = "reviewed-local")]
impl FirstAssociation {
    pub(crate) fn key(&self) -> [u8; 32] { self.0 }
}

fn validate(bytes: &[u8], limits: &Limits) -> Result<()> {
    ensure!(bytes.len() <= MAX_CHECKPOINT_BYTES, "reviewed snapshot too large");
    validate_checkpoint(bytes, &[], limits).map_err(anyhow::Error::msg)
}

fn random<const N: usize>() -> Result<[u8; N]> {
    let mut bytes = [0; N];
    OsRng.try_fill_bytes(&mut bytes).map_err(|_| anyhow::anyhow!("operation randomness unavailable"))?;
    Ok(bytes)
}

fn scope(prepared: &PreparedRemote, id: &str) -> Vec<SqlValue> {
    let (owner, active, metadata) = prepared.store_scope();
    vec![text(owner.session.as_str()), text(id), text(&owner.directory), text(metadata), text(active)]
}

fn fenced(statement: &str) -> String {
    format!("{statement} AND ({SESSION_STAMP})=? AND EXISTS ({FRESH_INTERACTIVE_CLAIM})")
}

// Capture the stamp BEFORE rechecking owner/grants. If either changes between
// the check and the final statement, the conditional statement cannot succeed.
async fn fence(prepared: &PreparedRemote, state: &AppState) -> Result<Vec<SqlValue>> {
    ensure!(state.inner.store.persistent, "reviewed intents require persistent storage");
    let (owner, active, _) = prepared.store_scope();
    let session = owner.session.as_str();
    let row = state.inner.store.db.fetch_optional(SESSION_STAMP, vec![text(session)]).await?;
    let Some(SqlValue::Text(stamp)) = row.and_then(|r| r.values.into_iter().next()) else {
        anyhow::bail!(UNAVAILABLE);
    };
    prepared.check_store_stamp(state, &stamp)?;
    let mut params = vec![text(session), text(stamp)];
    params.extend(fresh_interactive_claim_params(session, active));
    Ok(params)
}

#[allow(dead_code)] // Internal capability methods only; no compose/HTTP dispatch path.
impl PreparedRemote {
    pub(crate) async fn save_reviewed(self, state: &AppState, rules: &[PermissionRule], model: &UserModel,
        snapshot: Vec<u8>, limits: &Limits) -> Result<String> {
        validate(&snapshot, limits)?;
        let guard = fence(&self, state).await?;
        self.recheck(state, rules, model).await?;
        let id = format!("{:032x}", u128::from_be_bytes(random()?));
        let mut params = scope(&self, &id);
        params.push(SqlValue::Blob(snapshot));
        let session = params[0].clone();
        params.extend((0..5).map(|_| session.clone()));
        params.extend(guard);
        ensure!(state.inner.store.db.execute(&fenced(&format!("{SAVE} {HAS_ROOM}")), params).await? == 1, UNAVAILABLE);
        Ok(id)
    }

    /// One conditional write commits the pre-submission identity. No DELETE,
    /// no return of executable bytes and no second identity on ambiguous commit.
    pub(crate) async fn associate_reviewed(&self, state: &AppState, rules: &[PermissionRule], model: &UserModel,
        id: &str, limits: &Limits) -> Result<FirstAssociation> {
        let db = &state.inner.store.db;
        let guard = fence(&self, state).await?;
        let params = scope(&self, id);
        let mut preflight = params.clone();
        preflight.extend(guard.iter().cloned());
        let row = db.fetch_optional(&fenced(&format!("{PENDING} AND {MATCH}")), preflight).await?;
        let Some(SqlValue::Blob(bytes)) = row.and_then(|r| r.values.into_iter().next()) else {
            anyhow::bail!(UNAVAILABLE);
        };
        validate(&bytes, limits)?;
        self.recheck(state, rules, model).await?;
        self.check_claim_provider().await?;
        self.recheck(state, rules, model).await?;
        let key = random::<32>()?;
        let mut update = vec![SqlValue::Blob(key.to_vec()), SqlValue::Blob(bytes)];
        update.extend(params);
        update.extend(guard);
        ensure!(db.execute(&fenced(&format!("{CLAIM} AND {MATCH}")), update).await? == 1, UNAVAILABLE);
        Ok(FirstAssociation(key))
    }

    /// At-most-once local handoff. Losing the response after this conditional
    /// delete loses the result; it does not make the operation pending again.
    #[cfg(feature = "reviewed-local")]
    pub(crate) async fn take_reviewed(&self, state: &AppState, rules: &[PermissionRule], model: &UserModel,
        id: &str, key: [u8; 32]) -> Result<()> {
        let guard = fence(self, state).await?;
        self.recheck(state, rules, model).await?;
        let mut params = vec![SqlValue::Blob(key.to_vec())];
        params.extend(scope(self, id));
        params.extend(guard);
        let sql = fenced(&format!("DELETE FROM composition_reviewed_intents_v1 WHERE operation=? AND {MATCH}"));
        ensure!(state.inner.store.db.execute(&sql, params).await? == 1, UNAVAILABLE);
        Ok(())
    }

    /// Lookup only: no creation on miss, no arguments or submit transport.
    pub(crate) async fn lookup_reviewed(&self, state: &AppState, rules: &[PermissionRule], model: &UserModel,
        id: &str, limits: &Limits) -> Result<Option<[u8; 32]>> {
        let guard = fence(self, state).await?;
        self.recheck(state, rules, model).await?;
        let mut params = scope(self, id);
        params.extend(guard);
        let row = state.inner.store.db.fetch_optional(&fenced(&format!("{LOOKUP} AND {MATCH}")), params).await?;
        let row = row.context(UNAVAILABLE)?;
        match row.values.as_slice() {
            [operation, SqlValue::Blob(snapshot)] => {
                validate(snapshot, limits)?;
                match operation {
                    SqlValue::Null => Ok(None),
                    SqlValue::Blob(key) => Ok(Some(key.as_slice().try_into().context("invalid reviewed operation identity")?)),
                    _ => anyhow::bail!(UNAVAILABLE),
                }
            }
            _ => anyhow::bail!(UNAVAILABLE),
        }
    }
}