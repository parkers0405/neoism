// Extensions to the 2.1 surface added here:
//   - InstalledIndex::install_record / remove_record / is_installed / get
//   - InstalledIndex::load / save now perform real I/O (atomic via temp+rename).

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::install_runner::InstallError;
use crate::paths;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct InstalledEntry {
    pub id: String,
    pub version: String,
    pub install_kind: String,
    pub bin_path: Option<PathBuf>,
    /// Epoch milliseconds at install completion.
    pub installed_at: i64,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct InstalledIndex {
    pub entries: BTreeMap<String, InstalledEntry>,
    #[serde(default)]
    pub disabled_builtins: BTreeSet<String>,
}

impl InstalledIndex {
    /// Load the index from `paths::installed_record_path()`. Returns an
    /// empty index if the file is missing or empty.
    pub fn load() -> Result<Self, InstallError> {
        Self::load_from(&paths::installed_record_path())
    }

    /// Persist the index atomically to `paths::installed_record_path()`.
    pub fn save(&self) -> Result<(), InstallError> {
        self.save_to(&paths::installed_record_path())
    }

    pub fn load_from(path: &Path) -> Result<Self, InstallError> {
        match std::fs::read(path) {
            Ok(bytes) if bytes.is_empty() => Ok(Self::default()),
            Ok(bytes) => serde_json::from_slice(&bytes)
                .map_err(|e| InstallError::ParseManifest(e.to_string())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(InstallError::Io(e)),
        }
    }

    pub fn save_to(&self, path: &Path) -> Result<(), InstallError> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let serialised = serde_json::to_vec_pretty(self)
            .map_err(|e| InstallError::ParseManifest(e.to_string()))?;
        write_atomic(path, &serialised)
    }

    pub fn install_record(&mut self, entry: InstalledEntry) {
        self.disabled_builtins.remove(&entry.id);
        self.entries.insert(entry.id.clone(), entry);
    }

    pub fn remove_record(&mut self, id: &str) -> Option<InstalledEntry> {
        self.entries.remove(id)
    }

    pub fn is_installed(&self, id: &str) -> bool {
        self.entries.contains_key(id)
    }

    pub fn get(&self, id: &str) -> Option<&InstalledEntry> {
        self.entries.get(id)
    }

    pub fn disable_builtin(&mut self, id: &str) {
        self.entries.remove(id);
        self.disabled_builtins.insert(id.to_string());
    }

    pub fn enable_builtin(&mut self, id: &str) {
        self.disabled_builtins.remove(id);
    }

    pub fn is_builtin_disabled(&self, id: &str) -> bool {
        self.disabled_builtins.contains(id)
    }
}

/// Atomic write: write to a sibling temp file, then rename over the target.
pub(crate) fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), InstallError> {
    let parent = path.parent().ok_or_else(|| {
        InstallError::ParseManifest(format!("path has no parent: {}", path.display()))
    })?;
    std::fs::create_dir_all(parent)?;
    let file_name = path.file_name().and_then(|s| s.to_str()).unwrap_or("file");
    let tmp_name = format!(".{}.tmp.{}", file_name, std::process::id());
    let tmp_path = parent.join(tmp_name);
    std::fs::write(&tmp_path, bytes)?;
    if let Err(e) = std::fs::rename(&tmp_path, path) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(InstallError::Io(e));
    }
    Ok(())
}
