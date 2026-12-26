//! A reference is a locator, not a capability. Keep no independent byte cache:
//! deleting the message or its backing upload invalidates lookup.
use crate::{artifact_routes::MAX_ARTIFACT_BYTES, state::AppState};
use anyhow::{ensure, Context};
use base64::{engine::general_purpose::STANDARD, Engine};
use neoism_agent_core::{FilePart, MessageInfo, Part};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

pub(crate) fn reference(file: &FilePart) -> String {
    format!("{}:{}", file.message_id, file.id)
}

pub(crate) async fn list(state: &AppState, sid: &str, offset: usize) -> anyhow::Result<Value> {
    let mut images = state.inner.store.image_references(sid, offset).await?;
    let next = (images.len() > 20).then(|| offset.saturating_add(20));
    images.truncate(20);
    Ok(json!({"images":images,"next_offset":next}))
}

pub(crate) async fn lookup(state: &AppState, sid: &str, key: &str) -> anyhow::Result<FilePart> {
    let missing = "Image not available in this session";
    let (mid, pid) = key.split_once(':').context(missing)?;
    let message = state.inner.store.get_message(sid, mid).await?.context(missing)?;
    ensure!(matches!(message.info, MessageInfo::User(u) if u.session_id.as_str() == sid && u.id.as_str() == mid), missing);
    message.parts.into_iter().find_map(|part| match part {
        Part::File(file) if file.session_id.as_str() == sid && file.message_id.as_str() == mid
            && file.id.as_str() == pid && file.mime.starts_with("image/") => Some(file),
        _ => None,
    }).context(missing)
}

pub(crate) async fn resolve(state: &AppState, sid: &str, key: &str) -> anyhow::Result<(String, Vec<u8>)> {
    let file = lookup(state, sid, key).await?;
    let bytes = received(state, sid, &file).await?;
    Ok((file.mime, bytes))
}

pub(crate) async fn received(state: &AppState, sid: &str, file: &FilePart) -> anyhow::Result<Vec<u8>> {
    let missing = "Missing or unsupported image attachment";
    ensure!(file.session_id.as_str() == sid, missing);
    let mime = file.mime.as_str();
    let bytes = if let Some(data) = file.url.strip_prefix(&format!("data:{mime};base64,")) {
        ensure!(data.len() <= MAX_ARTIFACT_BYTES.div_ceil(3) * 4, missing);
        STANDARD.decode(data).context(missing)?
    } else {
        let id = file.url.strip_prefix("/v2/artifacts/").and_then(|s| s.strip_suffix("/content"))
            .filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-'))
            .context(missing)?;
        let store = &state.inner.store;
        let session = store.get_session(sid).await?.context(missing)?;
        // No caller retention claims in a background tool. Fail closed for hosted uploads.
        ensure!(!state.services().hosted && crate::neo::legacy_owned(&session), missing);
        let tenant = store.artifact_tenant(id).await?.context(missing)?;
        ensure!(tenant == "local" || tenant == crate::caller::session_tenant(&session), missing);
        let artifact = store.get_artifact(crate::state::TenantQueryScope::Tenant(&tenant), id).await?.context(missing)?;
        ensure!(artifact.session_id.as_deref() == Some(sid) && artifact.media_type == mime
            && artifact.size <= MAX_ARTIFACT_BYTES as u64, missing);
        let bytes = state.get_artifact_blob(&tenant, id).await?.context(missing)?;
        ensure!(bytes.len() as u64 == artifact.size && format!("{:x}", Sha256::digest(&bytes)) == artifact.sha256, missing);
        bytes
    };
    ensure!(bytes.len() <= MAX_ARTIFACT_BYTES && crate::artifact_routes::matches_media(mime, &bytes) && mime.starts_with("image/"), missing);
    Ok(bytes)
}