use super::*;

// Reuse the connection; reopening Turso on every heartbeat churns WAL files.
pub(super) static CACHE: tokio::sync::Mutex<Option<Store>> =
    tokio::sync::Mutex::const_new(None);

pub(super) struct Store {
    path: PathBuf,
    conn: turso::Connection,
    _database: turso::Database,
}

pub(super) async fn open<'a>(
    cache: &'a mut Option<Store>,
    root: &Path,
) -> Result<&'a Store> {
    let dir = root.join("portable-settings");
    let path = dir.join("preferences.db");
    if cache.as_ref().is_none_or(|db| db.path != path) {
        fs::create_dir_all(root)?;
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
        if let Err(e) = builder.create(&dir) {
            if e.kind() != std::io::ErrorKind::AlreadyExists {
                return Err(e.into());
            }
        }
        let meta = dir.symlink_metadata()?;
        ensure!(meta.is_dir(), "Unsafe settings directory");
        #[cfg(unix)]
        ensure!(
            std::os::unix::fs::PermissionsExt::mode(&meta.permissions()) & 0o077 == 0,
            "Settings directory is not private"
        );
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            ensure!(
                meta.file_attributes() & 0x400 == 0,
                "Indirect settings directory"
            );
            crate::windows_acl::harden_owner_only(&dir)?;
        }
        protect(&dir)?;
        let database = turso::Builder::new_local(
            path.to_str().context("Invalid settings directory")?,
        )
        .build()
        .await?;
        let conn = database.connect()?;
        conn.execute("CREATE TABLE IF NOT EXISTS portable_v1 (id INTEGER PRIMARY KEY, state TEXT NOT NULL)",()).await?;
        protect(&dir)?;
        *cache = Some(Store {
            path,
            conn,
            _database: database,
        });
    }
    cache.as_ref().context("Missing preferences store")
}

fn protect(dir: &Path) -> Result<()> {
    for file in ["preferences.db", "preferences.db-wal", "preferences.db-shm"] {
        let path = dir.join(file);
        match path.symlink_metadata() {
            Ok(m) => {
                ensure!(m.is_file(), "Indirect settings database");
                #[cfg(unix)]
                {
                    use std::os::unix::fs::{MetadataExt, PermissionsExt};
                    ensure!(m.nlink() == 1, "Linked settings database");
                    if m.mode() & 0o077 != 0 {
                        fs::set_permissions(&path, fs::Permissions::from_mode(0o600))?;
                    }
                }
                #[cfg(windows)]
                {
                    use std::os::windows::fs::MetadataExt;
                    ensure!(
                        m.file_attributes() & 0x400 == 0,
                        "Indirect settings database"
                    );
                    crate::windows_acl::harden_owner_only(&path)?;
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
            Err(e) => return Err(e.into()),
        }
    }
    Ok(())
}

impl Store {
    pub(super) async fn read(&self) -> Result<Option<State>> {
        let mut rows = self
            .conn
            .query("SELECT state FROM portable_v1 WHERE id=1", ())
            .await?;
        let Some(row) = rows.next().await? else {
            return Ok(None);
        };
        let text: String = row.get(0)?;
        let state: State = serde_json::from_str(&text)?;
        state.data.encode()?;
        ensure!(
            uuid::Uuid::parse_str(&state.origin)?.simple().to_string() == state.origin
                && state
                    .pending
                    .iter()
                    .chain(&state.observed)
                    .chain(&state.before)
                    .all(|(key, value)| key.valid(value)),
            "Invalid local settings state"
        );
        Ok(Some(state))
    }

    pub(super) async fn clear(&self) -> Result<()> {
        self.conn.execute("DELETE FROM portable_v1 WHERE id=1", ()).await?;
        ensure!(self.read().await?.is_none(), "Could not clear preferences history");
        Ok(())
    }

    // A single atomic row includes the full causal frontier and the intent
    // to apply. There is never a committed revision without its recovery data.
    pub(super) async fn write(&self, state: &State) -> Result<()> {
        self.conn
            .execute(
                "INSERT OR REPLACE INTO portable_v1(id,state) VALUES(1,?1)",
                [serde_json::to_string(state)?],
            )
            .await?;
        Ok(())
    }
}
