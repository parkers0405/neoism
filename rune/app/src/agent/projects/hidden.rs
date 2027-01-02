//! Device-local switcher exclusions, independent of session recovery and portable settings.
use super::project_key;
use std::{collections::BTreeMap, fs, io, path::{Path, PathBuf}};

// Host identity -> normalized path -> original spelling for Add project.
type Entries = BTreeMap<String, BTreeMap<String, String>>;

pub(crate) struct HiddenProjects {
    file: Option<PathBuf>,
    entries: Entries,
}

fn read(path: &Path) -> io::Result<Entries> {
    match fs::read(path) {
        Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Entries::new()),
        Err(e) => Err(e),
    }
}

impl Default for HiddenProjects {
    fn default() -> Self {
        let isolated = cfg!(test) || (std::env::var_os("NEOISM_RUNE_OFFLINE").is_some()
            && std::env::var_os("NEOISM_STATE_HOME").is_none());
        let file = (!isolated).then(|| crate::config::state_dir().join("hidden-projects-v1.json"));
        let entries = file.as_ref().and_then(|p| read(p).ok()).unwrap_or_default();
        Self { file, entries }
    }
}

impl HiddenProjects {
    pub(super) fn is_empty(&self) -> bool { self.entries.is_empty() }

    pub(in crate::agent) fn contains(&self, host: &str, path: &str) -> bool {
        self.entries.get(host).is_some_and(|paths| paths.contains_key(&project_key(path)))
    }

    pub(in crate::agent) fn paths(&self, host: &str) -> impl Iterator<Item = &String> {
        self.entries.get(host).into_iter().flat_map(|paths| paths.values())
    }

    pub(super) fn set(&mut self, host: &str, path: &str, hidden: bool) -> io::Result<()> {
        let update = |entries: &mut Entries| {
            if hidden {
                entries.entry(host.into()).or_default().insert(project_key(path), path.into());
            } else if let Some(paths) = entries.get_mut(host) {
                paths.remove(&project_key(path));
                if paths.is_empty() { entries.remove(host); }
            }
        };
        let Some(file) = &self.file else { update(&mut self.entries); return Ok(()) };
        let dir = file.parent().unwrap();
        fs::create_dir_all(dir)?;
        // Merge only this choice, even when another window has written since startup.
        let lock = fs::File::options().create(true).truncate(false).read(true).write(true).open(file.with_extension("lock"))?;
        lock.try_lock()?;
        let mut entries = read(file)?;
        update(&mut entries);
        let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
        serde_json::to_writer(&mut tmp, &entries)?;
        tmp.persist(file).map_err(|e| e.error)?;
        self.entries = entries;
        Ok(())
    }
}