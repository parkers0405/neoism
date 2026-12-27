use std::path::PathBuf;

// Even default config construction can update the registry. Isolate implicit
// readers too, without changing the process environment during parallel tests.
struct NotesHome(PathBuf);

impl Drop for NotesHome {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub(crate) fn notes_vaults_dir() -> PathBuf {
    thread_local! {
        static HOME: NotesHome = NotesHome(std::env::temp_dir()
            .join(format!("neoism-notes-home-{}", uuid::Uuid::new_v4())));
    }
    HOME.with(|home| home.0.clone())
}

#[test]
fn parallel_vault_readers_have_independent_defaults() {
    let vault = crate::vaults::default_notes_vault().unwrap();
    std::fs::create_dir_all(&vault.path).unwrap();
    crate::vaults::rename_notes_vault(vault.path, "Personal Notes").unwrap();
    let other = std::thread::spawn(crate::vaults::default_notes_vault)
        .join()
        .unwrap()
        .unwrap();
    assert_eq!(other.name, crate::config::DEFAULT_NOTES_WORKSPACE);
    assert_eq!(
        crate::vaults::default_notes_vault().unwrap().name,
        "Personal Notes"
    );
}
