//! Local restore only. No peer requests, revocations or sync tombstones.
use anyhow::{Context, Result, ensure};
use neoism_agent_service_api::server_registry::{ConfigGroup, config_directory, state_for};
use std::{fs, io, path::Path, time::Duration};
use tokio::sync::RwLock;

pub(super) static BRIDGE: RwLock<()> = RwLock::const_new(());

fn regular(path: &Path) -> Result<bool> {
    match path.symlink_metadata() {
        Ok(meta) => {
            ensure!(meta.is_file(), "Unexpected file type at {}", path.display());
            Ok(true)
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
    }
}

fn lock(path: &Path) -> Result<fs::File> {
    regular(path)?;
    let mut opts = fs::File::options();
    opts.write(true).create(true).truncate(false);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::custom_flags(&mut opts, libc::O_NOFOLLOW | libc::O_NONBLOCK);
    let file = opts.open(path)?;
    file.try_lock()?;
    Ok(file)
}

async fn restore_chats() -> Result<()> {
    let (url, client) = super::store::Local::bridge("/v2/office-sync/unsync")?;
    let auth = crate::server::mint_system_agent_credential()
        .map_err(|_| anyhow::anyhow!("Local agent credentials unavailable"))?;
    let mut response = client.post(url).bearer_auth(auth).timeout(Duration::from_secs(60))
        .send().await.context("Local agent unavailable. Keep All Devices off and retry Unsync")?;
    let status = response.status();
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        ensure!(body.len() + chunk.len() <= 8192, "Oversized local restore reply");
        body.extend_from_slice(&chunk);
    }
    let reply: serde_json::Value = serde_json::from_slice(&body)
        .context("Invalid local restore reply. Check the local agent version and retry")?;
    if status == reqwest::StatusCode::CONFLICT {
        if let Some(reason) = reply["message"].as_str() {
            anyhow::bail!("{reason}");
        }
    }
    ensure!(status == reqwest::StatusCode::OK && reply == serde_json::json!({"status":"restored"}),
        "Local agent did not confirm restoration ({status}). Keep All Devices off and retry");
    Ok(())
}

pub(crate) async fn unsync() -> Result<()> {
    // Pausing prevents new exchanges but a last local catalog read may still be
    // finishing. Queue behind it rather than making the user press Unsync twice.
    // Never queue a second restore or block an enabled computer's readers.
    static RESTORE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let single = RESTORE.try_lock().context("Unsync is already running on this computer")?;
    crate::portable_settings::require_disabled(&config_directory().join("config.json"))?;
    let guard = tokio::time::timeout(Duration::from_secs(5), BRIDGE.write()).await
        .context("Sync is still busy. Wait for it to finish and retry Unsync")?;
    // A socket closing must not drop the locks while project recovery continues
    // on its blocking thread. The marker also survives a daemon restart.
    tokio::spawn(async move {
        let _single = single;
        let _exclusive = guard;
        let root = config_directory();
        let path = root.join("config.json");
        let pending = root.join("all-devices.pending");
        let restoring = root.join("all-devices.restoring");
        let state = state_for(&root);
        fs::create_dir_all(&state)?;
        let _config = lock(&state.join("config.lock")).context("Settings busy. Save and retry Unsync")?;
        crate::portable_settings::require_disabled(&path)?;
        let owner_dir = ConfigGroup::State.directory(&root);
        let pin = owner_dir.join("personal-neo.json");
        let _owner = lock(&pin.with_extension("lock")).context("Personal Neo is changing. Retry Unsync")?;
        let pinned = regular(&pin)?;
        if !regular(&pending)? {
            fs::File::create_new(&pending)?.sync_all()?;
        }
        // The enrollment marker exists throughout normal operation. This
        // separate latch survives a crash or a partial restore until retry.
        if !regular(&restoring)? {
            fs::File::create_new(&restoring)?.sync_all()?;
        }
        #[cfg(unix)]
        fs::File::open(&root)?.sync_all()?;
        // Neither Rune file lock is needed by the agent's Turso transaction.
        // Do not change preferences, files or authority hints on a refused transfer.
        restore_chats().await?;
        crate::portable_settings::unsync(&path).await.context("Cannot restore local preferences. Retry Unsync")?;
        crate::project_sync::unsync().await.context("Cannot restore project files. Resolve conflicts and retry Unsync")?;
        crate::portable_settings::require_disabled(&path)?;
        if pinned {
            fs::remove_file(&pin).context("Unable to reset the personal Neo owner. Retry Unsync")?;
        }
        ensure!(!regular(&pin)?, "Personal Neo changed. Retry Unsync");
        fs::remove_file(&restoring).context("Cannot clear restore state. Retry with All Devices off")?;
        #[cfg(unix)]
        fs::File::open(&root)?.sync_all()?;
        fs::remove_file(&pending).context("Cannot finish local Unsync. Retry with All Devices off")?;
        #[cfg(unix)]
        fs::File::open(&root)?.sync_all()?;
        Ok(())
    }).await.context("Local restore interrupted. Keep All Devices off and retry")?
}
