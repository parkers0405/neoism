//! Optional display identity, never an authority or a reason to expand a catalog.
use super::{local_bind_target, AgentAuthority, AgentInner, CatalogKeys};
pub(crate) use neoism_agent_service_api::git_identity::from_config;
use std::{
    fs,
    io::Read,
    path::{Path, PathBuf},
    sync::OnceLock,
    time::{Duration, SystemTime},
};

pub(super) fn lookup(
    inner: &AgentInner,
    dirs: Vec<String>,
) -> futures::future::BoxFuture<'static, CatalogKeys> {
    static SLOTS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);
    let local = local_bind_target(&inner.agent_server).is_some();
    let authority = inner.host.authority.lock().clone();
    Box::pin(async move {
        if !local
            || dirs.is_empty()
            || matches!(authority, AgentAuthority::RestrictedPeer)
        {
            return CatalogKeys::new();
        }
        // Bound even abandoned blocking work (e.g. a disconnected volume).
        let work = async move {
            let permit = SLOTS.acquire().await.ok()?;
            tokio::task::spawn_blocking(move || {
                let _permit = permit;
                let scope = match authority {
                    AgentAuthority::Workspace(_, root) => Some(root.canonicalize().ok()?),
                    _ => None,
                };
                let mut keys = CatalogKeys::new();
                for dir in dirs {
                    if let Some(key) = directory_key(Path::new(&dir), scope.as_deref()) {
                        keys.insert(dir, key);
                    }
                }
                Some(keys)
            })
            .await
            .ok()?
        };
        tokio::time::timeout(Duration::from_millis(200), work)
            .await
            .ok()
            .flatten()
            .unwrap_or_default()
    })
}

fn directory_key(dir: &Path, scope: Option<&Path>) -> Option<String> {
    if !dir.is_absolute() || dir.as_os_str().len() > 4096 {
        return None;
    }
    let dir = dir.canonicalize().ok()?;
    if !dir.is_dir() {
        return None;
    }
    for root in dir.ancestors().take(32) {
        if scope.is_some_and(|s| !root.starts_with(s)) {
            return None;
        }
        let git = root.join(".git");
        let meta = match git.symlink_metadata() {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            result => result.ok()?,
        };
        // Never follow a checkout-provided pointer into another project.
        if !meta.is_dir() || !git.join("HEAD").symlink_metadata().ok()?.is_file() {
            return None;
        }
        return config_key(git.join("config"));
    }
    None
}

fn config_key(path: PathBuf) -> Option<String> {
    const MAX: u64 = 256 * 1024;
    type Stamp = (SystemTime, u64, u64);
    type Cache = std::collections::HashMap<PathBuf, (Stamp, Option<String>)>;
    static CACHE: OnceLock<parking_lot::Mutex<Cache>> = OnceLock::new();
    let meta = path.symlink_metadata().ok()?;
    if !meta.is_file() || meta.len() > MAX {
        return None;
    }
    #[cfg(unix)]
    let inode = std::os::unix::fs::MetadataExt::ino(&meta);
    #[cfg(not(unix))]
    let inode = 0;
    let stamp = (meta.modified().ok()?, meta.len(), inode);
    let cache = CACHE.get_or_init(Default::default);
    if let Some((old, key)) = cache.lock().get(&path) {
        if *old == stamp {
            return key.clone();
        }
    }
    let mut text = String::new();
    let mut options = fs::File::options();
    options.read(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::custom_flags(
        &mut options,
        libc::O_NOFOLLOW | libc::O_NONBLOCK,
    );
    if options
        .open(&path)
        .ok()?
        .take(MAX + 1)
        .read_to_string(&mut text)
        .ok()?
        > MAX as usize
    {
        return None;
    }
    let key = from_config(&text);
    let mut cache = cache.lock();
    if cache.len() >= 512 {
        cache.clear();
    }
    cache.insert(path, (stamp, key.clone()));
    key
}
