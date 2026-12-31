use super::*;
use std::{fs, io::{self, Write}, path::PathBuf, sync::mpsc};

pub(super) type Job = (Step, mpsc::Receiver<Result<Option<String>, String>>);

fn personal_path(home: &Path, path: &Path) -> bool {
    let Some(dir) = path.parent() else { return false };
    path.file_name().is_some_and(|n| n == "SKILL.md") && dir.file_name().is_some()
        && dir.parent().and_then(|root| root.strip_prefix(home).ok()).is_some_and(|root|
            [".config/neoism/skills", ".config/neoism/skill", ".neoism/skills", ".agents/skills", ".agent/skills"]
                .iter().any(|allowed| root == Path::new(allowed)))
}

impl App {
    pub(crate) fn personal_skill(&self, source: &str) -> bool {
        self.server.link.current.as_ref().is_none_or(|s| s.is_local())
            && dirs::home_dir().is_some_and(|home| personal_path(&home, Path::new(source)))
    }

    pub(crate) fn poll_personal_skill(&mut self) -> bool {
        let parked = self.chat_navigation.skills.as_deref_mut().and_then(|p| p.skill_form.as_mut());
        let background = parked.as_ref().is_some_and(|f| f.local_io.is_some());
        let Some(form) = (if background { parked } else {
            self.composer.picker.as_mut().and_then(|p| p.skill_form.as_mut())
        }) else { return false };
        let Some((step, job)) = &form.local_io else { return false };
        let deleting = matches!(step, Step::Delete);
        let result = match job.try_recv() {
            Err(mpsc::TryRecvError::Empty) => return false,
            Err(_) => Err("Could not access personal skill.".into()),
            Ok(result) => result,
        };
        form.local_io = None;
        if self.cwd != form.root {
            if background { self.chat_navigation.skills = None; } else { self.cancel_skill_form(); }
            return true;
        }
        match result {
            Ok(Some(source)) => form.error = form.load(&form.path.clone(), &source).err(),
            Ok(None) if background => self.reload_parked_skills(),
            Ok(None) => self.load_skills_page(),
            Err(error) if deleting => form.delete_error = Some(error),
            Err(error) => form.error = Some(error),
        }
        true
    }
}

impl Form {
    pub(super) fn start_personal_io(&mut self, wake: Option<rune::Waker>, step: Step) {
        let path = PathBuf::from(&self.path);
        let deleting = matches!(step, Step::Delete);
        let save = matches!(step, Step::Write);
        let Some(home) = dirs::home_dir().filter(|home| personal_path(home, &path)) else {
            let error = Some("Outside personal skills folders.".into());
            if deleting { self.delete_error = error; } else { self.error = error; }
            return;
        };
        let original = self.original.clone();
        let output = if save { std::mem::take(&mut self.output) } else { Vec::new() };
        let files: Vec<_> = self.files.items.iter().filter(|_| save).filter_map(|f| Some((f.path.clone(), f.bytes.clone()?))).collect();
        let (tx, rx) = mpsc::channel();
        self.local_io = Some((step, rx));
        if !deleting { self.error = None; }
        std::thread::spawn(move || {
            let result = if deleting {
                delete_personal(&home, &path, original.as_deref().unwrap()).map(|_| None)
            } else if save {
                save_personal(&home, &path, original.as_deref().unwrap(), &output, files).map(|_| None)
            } else { read_personal(&home, &path).map(Some) };
            if tx.send(result.map_err(|e| e.to_string())).is_ok() && let Some(wake) = wake { wake(); }
        });
    }
}

fn delete_personal(home: &Path, path: &Path, original: &str) -> io::Result<()> {
    if !personal_path(home, path) || read_personal(home, path)? != original {
        return Err(io::Error::other("The skill changed on disk. Reopen it before deleting."));
    }
    fs::remove_file(path)
}

#[test]
fn delete_personal_keeps_bundle_and_rejects_changed_or_linked_files() -> io::Result<()> {
    let home = tempfile::tempdir()?;
    let dir = home.path().join(".config/neoism/skills/review");
    fs::create_dir_all(dir.join("references"))?;
    let notes = dir.join("references/notes.md");
    let path = dir.join("SKILL.md");
    fs::write(&notes, "keep")?;
    fs::write(&path, "current")?;
    assert!(delete_personal(home.path(), &notes, "keep").is_err());
    assert!(delete_personal(home.path(), &path, "old").is_err());
    delete_personal(home.path(), &path, "current")?;
    assert!(!path.exists());
    #[cfg(unix)] {
        std::os::unix::fs::symlink(&notes, &path)?;
        assert!(delete_personal(home.path(), &path, "keep").is_err());
        assert!(path.is_symlink());
    }
    assert_eq!(fs::read_to_string(notes)?, "keep");
    Ok(())
}

fn read_personal(home: &Path, path: &Path) -> io::Result<String> {
    let expected = home.canonicalize()?.join(path.strip_prefix(home).map_err(io::Error::other)?);
    if path.canonicalize()? != expected || !path.is_file() {
        return Err(io::Error::other("Cannot edit a linked personal skill."));
    }
    fs::read_to_string(path)
}

fn save_personal(home: &Path, path: &Path, original: &str, output: &[u8], files: Vec<(String, Vec<u8>)>) -> io::Result<()> {
    if read_personal(home, path)? != original {
        return Err(io::Error::other("The skill changed on disk. Reopen it before saving."));
    }
    let dir = path.parent().unwrap();
    let mut doc = tempfile::NamedTempFile::new_in(dir)?;
    doc.write_all(output)?;
    doc.as_file().set_permissions(path.metadata()?.permissions())?;
    let mut added = Vec::new();
    let result = (|| -> io::Result<()> {
        for (relative, bytes) in files {
            let (folder, name) = relative.split_once('/').ok_or_else(|| io::Error::other("Invalid attachment"))?;
            if !matches!(folder, "references" | "assets" | "scripts") || Path::new(name).file_name() != Some(name.as_ref()) {
                return Err(io::Error::other("Invalid attachment path."));
            }
            let folder = dir.join(folder);
            if !folder.exists() { fs::create_dir(&folder)?; }
            if folder.is_symlink() { return Err(io::Error::other("Cannot attach files through a link.")); }
            let target = folder.join(name);
            let mut file = fs::File::create_new(&target)?;
            added.push(target);
            file.write_all(&bytes)?;
        }
        doc.persist(path)?;
        Ok(())
    })();
    if result.is_err() { for file in added { let _ = fs::remove_file(file); } }
    result
}

#[test]
fn personal_skill_saves_in_place() -> io::Result<()> {
    let tmp = tempfile::tempdir()?;
    let home = tmp.path();
    let dir = home.join(".config/neoism/skills/neoism-release");
    fs::create_dir_all(&dir)?;
    let path = dir.join("SKILL.md");
    assert!(personal_path(home, &path));
    assert!(!personal_path(home, &dir.join("../SKILL.md")));
    fs::write(&path, "original")?;
    save_personal(home, &path, "original", b"updated", vec![("references/notes.md".into(), b"notes".to_vec())])?;
    assert_eq!(fs::read(dir.join("references/notes.md"))?, b"notes");
    assert!(save_personal(home, &path, "original", b"stale", vec![]).is_err());
    assert_eq!(read_personal(home, &path)?, "updated");
    Ok(())
}