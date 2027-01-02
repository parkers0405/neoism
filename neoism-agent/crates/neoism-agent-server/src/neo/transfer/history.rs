//! A personal pairing grants a read, not an election or write. No inbound
//! payload is accepted here: each participant pulls from its own saved links.
use super::*;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use futures::{stream, StreamExt};
use std::time::Duration;

const VIEW: &str = "ses_history";

pub(super) async fn serve(
    state: &AppState,
    id: &str,
    request: &str,
) -> anyhow::Result<Value> {
    anyhow::ensure!(id == VIEW, "Invalid history scope");
    let (previous, offset) = match request.split_once(':') {
        Some((key, offset)) if hex(key) => (key, offset.parse::<usize>()?),
        None if request == "initial" || hex(request) => (request, 0),
        _ => anyhow::bail!("Invalid history cursor"),
    };
    let (key, _guard) = owner_lock(state, None).await.map_err(unavailable)?;
    let raw = state.neo_history_export(&key).await?;
    anyhow::ensure!(raw.len() <= MAX_COPY, "History too large");
    let cursor = digest(&raw);
    let snapshot = if offset == 0 && previous == cursor {
        json!({"unchanged":cursor})
    } else if offset > 0 && previous != cursor {
        return Ok(status("busy"));
    } else {
        anyhow::ensure!(offset < raw.len() && offset % PAGE == 0, "Invalid page");
        let data = URL_SAFE_NO_PAD
            .encode(&raw.as_bytes()[offset..(offset + PAGE).min(raw.len())]);
        json!({"cursor":cursor,"offset":offset,"total":raw.len(),"data":data})
    };
    Ok(json!({"status":"checkpoint","session_id":id,"snapshot":snapshot}))
}

pub(super) fn resume(state: &AppState) {
    let weak = Arc::downgrade(&state.inner);
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(30));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            interval.tick().await;
            let Some(inner) = weak.upgrade() else { return };
            let state = AppState { inner };
            if state.is_retired() {
                return;
            }
            if !permitted(false).await {
                continue;
            }
            let Ok(sources) = link::sources().await else {
                continue;
            };
            stream::iter(sources)
                .for_each_concurrent(3, |source| {
                    let state = state.clone();
                    async move {
                        let _ = tokio::time::timeout(
                            Duration::from_secs(45),
                            refresh(&state, &source),
                        )
                        .await;
                    }
                })
                .await;
        }
    });
}

async fn refresh(state: &AppState, source: &str) -> anyhow::Result<()> {
    let store = &state.inner.store;
    let device = link::saved(source).await?;
    if !trusted_history_source(source).await {
        return Ok(());
    }
    let mut socket = match link::Link::connect(&device).await {
        Ok(socket) => socket,
        Err(err) => {
            // A verified rejection invalidates the view. Transport outages
            // must not erase an offline participant's last committed copy.
            if matches!(err.downcast_ref::<tokio_tungstenite::tungstenite::Error>(),
                Some(tokio_tungstenite::tungstenite::Error::Http(r)) if matches!(r.status().as_u16(), 401 | 403))
            {
                let _sync = BRIDGE.read().await;
                if permitted(false).await { store.hide_neo_history(source).await?; }
            }
            return Err(err);
        }
    };
    let previous = store.neo_history_cursor(source).await?;
    let mut cursor = previous.clone();
    let mut bytes = Vec::new();
    let mut total = 0;
    loop {
        if !permitted(false).await { return Ok(()); }
        let request = if bytes.is_empty() {
            cursor.clone()
        } else {
            format!("{cursor}:{}", bytes.len())
        };
        let reply = socket
            .request(VIEW, "history", &request, 20 + bytes.len() as u64)
            .await?;
        if reply["status"] == "pending" {
            let _sync = BRIDGE.read().await;
            if permitted(false).await { store.hide_neo_history(source).await?; }
            return Ok(());
        }
        let page = &reply["snapshot"];
        if bytes.is_empty() {
            if hex(&previous) && page["unchanged"] == previous {
                return Ok(());
            }
            cursor = page["cursor"].as_str().unwrap_or_default().to_owned();
            total = page["total"].as_u64().unwrap_or_default() as usize;
            anyhow::ensure!(
                hex(&cursor) && total > 0 && total <= MAX_COPY,
                "Invalid history"
            );
        }
        anyhow::ensure!(
            page["cursor"] == cursor
                && page["offset"] == bytes.len()
                && page["total"] == total,
            "History changed"
        );
        let block = URL_SAFE_NO_PAD.decode(page["data"].as_str().unwrap_or_default())?;
        anyhow::ensure!(
            block.len() == PAGE.min(total - bytes.len()),
            "Incomplete history"
        );
        bytes.extend(block);
        if bytes.len() == total {
            break;
        }
    }
    let raw = String::from_utf8(bytes)?;
    anyhow::ensure!(digest(&raw) == cursor, "History mismatch");
    let _sync = BRIDGE.read().await;
    if !state.is_retired() && trusted_history_source(source).await {
        store.save_neo_history(source, &cursor, &raw).await?;
    }
    Ok(())
}
