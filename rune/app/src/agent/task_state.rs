//! Local reply checkbox overrides. Never modify the message or send these to a host.
use crate::{app::App, servers::Selection};
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, fs, io, path::{Path, PathBuf}};

pub(crate) fn host(app: &App) -> String {
    identity(app.server.link.current.as_ref(), cfg!(target_os = "ios"))
}

fn identity(current: Option<&Selection>, phone: bool) -> String {
    let local = if phone { "phone" } else { "desktop" };
    let Some(server) = current.filter(|s| !s.is_local()) else { return local.into(); };
    // Mobile selection IDs embed the URL. Use only the origin and public CA pin,
    // shared by chat and workspace links, never URL credentials or device tokens.
    if crate::device_pair::is_session(&server.endpoint)
        && let Ok(url) = url::Url::parse(&server.endpoint)
    {
        let key = format!("{}#{}", url.origin().ascii_serialization(), url.fragment().unwrap_or_default());
        return format!("paired:{:x}", Sha256::digest(key.as_bytes()));
    }
    // Registry IDs survive ephemeral tunnel ports and reconnects.
    if !server.id.is_empty() { return format!("server:{:x}", Sha256::digest(server.id.as_bytes())); }
    if server.endpoint.is_empty() { return local.into(); }
    let endpoint = url::Url::parse(&server.endpoint).map(|url| {
        format!("{}{}", url.origin().ascii_serialization(), url.path())
    }).unwrap_or_else(|_| server.endpoint.clone());
    format!("endpoint:{:x}", Sha256::digest(endpoint.as_bytes()))
}

type Markers = BTreeMap<usize, bool>;
type Tasks = BTreeMap<String, BTreeMap<String, BTreeMap<String, Markers>>>;

pub(crate) struct Store {
    path: Option<PathBuf>,
    tasks: Tasks,
}

impl Default for Store {
    fn default() -> Self {
        if cfg!(test) || std::env::var_os("NEOISM_RUNE_OFFLINE").is_some() {
            return Self { path: None, tasks: Tasks::new() };
        }
        Self::load(crate::config::state_dir().join("reply-tasks-v1.json"))
    }
}

impl Store {
    fn load(path: PathBuf) -> Self {
        let tasks = read(&path).unwrap_or_default();
        Self { path: Some(path), tasks }
    }

    pub(crate) fn get(&self, host: &str, session: &str, message: &str) -> Option<&Markers> {
        self.tasks.get(host)?.get(session)?.get(message)
    }

    pub(crate) fn set(&mut self, host: &str, session: &str, message: &str, offset: usize, checked: bool) {
        let update = |tasks: &mut Tasks| {
            tasks.entry(host.into()).or_default().entry(session.into()).or_default()
                .entry(message.into()).or_default().insert(offset, checked);
        };
        update(&mut self.tasks);
        if let Some(path) = &self.path {
            match save(path, update) {
                Ok(tasks) => self.tasks = tasks,
                Err(error) => tracing::warn!("Could not persist reply task: {error}"),
            }
        }
    }
}

fn read(path: &Path) -> io::Result<Tasks> {
    match fs::read(path) {
        Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Tasks::new()),
        Err(e) => Err(e),
    }
}

fn save(path: &Path, update: impl FnOnce(&mut Tasks)) -> io::Result<Tasks> {
    let dir = path.parent().unwrap();
    fs::create_dir_all(dir)?;
    // Other windows may have older snapshots. Merge only this marker under a
    // separate lock, since replacing the data file changes its inode.
    let lock = fs::File::options().create(true).truncate(false).read(true).write(true)
        .open(path.with_extension("lock"))?;
    lock.lock()?;
    let mut tasks = read(path)?;
    update(&mut tasks);
    let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
    serde_json::to_writer(&mut tmp, &tasks)?;
    tmp.as_file().sync_all()?;
    tmp.persist(path).map_err(|e| e.error)?;
    #[cfg(unix)]
    fs::File::open(dir)?.sync_all()?;
    Ok(tasks)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_and_paired_hosts_ignore_credentials() {
        let mut server = Selection {
            endpoint: "wss://one.test/mobile-device/session#pin".into(),
            auth_token: Some("secret".into()), ..Default::default()
        };
        let paired = identity(Some(&server), true);
        assert_ne!(identity(None, false), identity(None, true));
        assert_ne!(paired, identity(None, true));
        assert!(!paired.contains("secret"));
        server.auth_token = None;
        server.endpoint = "wss://one.test/mobile-device/workspace?token=other#pin".into();
        assert_eq!(paired, identity(Some(&server), true));
        server.endpoint = "wss://two.test/mobile-device/session#pin".into();
        assert_ne!(paired, identity(Some(&server), true));
        assert!(Store::default().path.is_none());
    }

    #[test]
    fn stale_windows_merge_by_host_session_message_and_byte_offset() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested/tasks.json");
        let mut a = Store::load(path.clone());
        let mut b = Store::load(path.clone());
        a.set("one", "s", "m", 7, true);
        b.set("two", "s", "m", 7, true);
        b.set("one", "s", "m", 14, true);
        a.set("one", "s", "m", 7, false);
        let restored = Store::load(path);
        assert_eq!(restored.get("one", "s", "m"), Some(&Markers::from([(7, false), (14, true)])));
        assert_eq!(restored.get("two", "s", "m"), Some(&Markers::from([(7, true)])));
        assert!(restored.get("one", "other", "m").is_none());
        assert!(restored.get("one", "s", "other").is_none());
    }

    #[test]
    fn unreadable_snapshot_is_not_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tasks.json");
        fs::write(&path, b"{").unwrap();
        let mut store = Store::load(path.clone());
        store.set("one", "s", "m", 0, true);
        assert_eq!(store.get("one", "s", "m").unwrap().get(&0), Some(&true));
        assert_eq!(fs::read(path).unwrap(), b"{");
    }
}