//! Optional display identity, never an authority or a reason to expand a catalog.
use super::{local_bind_target, AgentAuthority, AgentInner, CatalogKeys};
use sha2::{Digest, Sha256};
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

// Accept only unambiguous repository-local declarations. Do not load includes,
// global configuration, credential helpers or URL rewrite rules.
pub(crate) fn from_config(text: &str) -> Option<String> {
    let mut origin = false;
    let mut fetch = false;
    let mut result = None;
    for line in text.lines().map(str::trim) {
        if line.is_empty() || line.starts_with(['#', ';']) {
            continue;
        }
        if line.ends_with('\\') {
            return None;
        }
        if line.starts_with('[') {
            let header = line.strip_prefix('[')?.strip_suffix(']')?.trim();
            let kind = header.split([' ', '\t', '.']).next()?;
            if ["include", "includeIf", "url"]
                .iter()
                .any(|k| kind.eq_ignore_ascii_case(k))
            {
                return None;
            }
            let subsection = header[kind.len()..].trim();
            origin = kind.eq_ignore_ascii_case("remote")
                && matches!(subsection, "\"origin\"" | ".origin");
        } else if origin {
            let (name, value) = line.split_once('=')?;
            if !name.trim().eq_ignore_ascii_case("url")
                && !name.trim().eq_ignore_ascii_case("pushurl")
            {
                continue;
            }
            let value = value.trim();
            let url = value
                .strip_prefix('"')
                .and_then(|s| s.strip_suffix('"'))
                .unwrap_or(value);
            let key = remote_key(url)?;
            fetch |= name.trim().eq_ignore_ascii_case("url");
            if result.as_ref().is_some_and(|old| old != &key) {
                return None;
            }
            result = Some(key);
        }
    }
    result.filter(|_| fetch)
}

fn remote_key(raw: &str) -> Option<String> {
    if raw.contains(['?', '#', '\\', '"'])
        || raw.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return None;
    }
    let (host, port, path) = if let Some((_, rest)) = raw.split_once("://") {
        let url = url::Url::parse(raw).ok()?;
        let default = match url.scheme() {
            "https" => 443,
            "ssh" => 22,
            _ => return None,
        };
        let port = match url.port() {
            Some(0) => return None,
            Some(p) if p != default => format!(":{}:{p}", url.scheme()),
            _ => String::new(),
        };
        let (authority, path) = rest.split_once('/')?;
        if authority.is_empty() || authority.ends_with(':') {
            return None;
        }
        (url.domain()?.to_ascii_lowercase(), port, path)
    } else {
        let (authority, path) = raw.split_once(':')?;
        if authority.contains('/') || authority.matches('@').count() > 1 {
            return None;
        }
        (
            authority.rsplit('@').next()?.to_ascii_lowercase(),
            String::new(),
            path.strip_prefix('/').unwrap_or(path),
        )
    };
    let path = path.trim_end_matches('/');
    let path = path.strip_suffix(".git").unwrap_or(path);
    if !host.contains('.')
        || host.parse::<std::net::IpAddr>().is_ok()
        || host.split('.').any(|s| {
            s.is_empty() || !s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
        || !path.contains('/')
        || path.split('/').any(|s| {
            matches!(s, "" | "." | "..")
                || !s
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-._~".contains(&b))
        })
    {
        return None;
    }
    // Preserve case-sensitive namespaces and distinguish non-default services.
    let digest = Sha256::digest(format!("{host}{port}/{path}"));
    Some(format!("git:v1:{digest:x}"))
}
