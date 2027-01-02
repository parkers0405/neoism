//! All mutable destinations are pinned handles. Worktree first, ref last.
//! A failed swap restores by handle, never by blindly replacing a path.
use super::*;
use std::io::{Seek, SeekFrom};

fn required(dir: &File, name: &str, access: Access) -> Result<File> {
    child(dir, name, access)?.context("Required file absent")
}

fn git_dir(repo: &Repository) -> Result<Dirs> {
    let mut dirs = Dirs::absolute(repo.workdir().context("Missing checkout")?)?;
    dirs.push(".git", false)?;
    Ok(dirs)
}

pub(in super::super) fn publish_objects(
    repo: &Repository,
    dir: &Path,
    objects: &BTreeMap<Oid, Vec<u8>>,
) -> Result<()> {
    let state = Dirs::absolute(dir)?;
    let mut store = git_dir(repo)?;
    store.push("objects", false)?;
    let odb = repo.odb()?;
    for (id, encoded) in objects {
        let hex = id.to_string();
        if !odb.exists(*id) {
            let mut fanout = Dirs(vec![store.last().try_clone()?]);
            fanout.push(&hex[..2], true)?;
            let mut file =
                required(state.last(), &format!("object-{hex}"), Access::Private)?;
            let result = (|| -> Result<()> {
                file.write_all(encoded)?;
                file.sync_all()?;
                nt::rename(&file, fanout.last(), &hex[2..], false)
            })();
            if let Err(e) = result {
                nt::remove(&file)?;
                return Err(e);
            }
        }
        let found = odb.read(*id)?;
        ensure!(
            Oid::hash_object(found.kind(), found.data())? == *id,
            "Object mismatch"
        );
    }
    Ok(())
}

struct Swap {
    path: String,
    parent: Dirs,
    original: Option<File>,
    replacement: Option<File>,
    moved: bool,
    installed: bool,
}

pub(super) struct Batch<'a> {
    state: &'a File,
    swaps: Vec<Swap>,
    pins: Vec<File>,
    preserve: bool,
}

impl Drop for Batch<'_> {
    fn drop(&mut self) {
        if self.preserve {
            return;
        }
        for item in &self.swaps {
            if !item.installed {
                if let Some(file) = &item.replacement {
                    let _ = nt::remove(file);
                }
            }
        }
    }
}

impl<'a> Batch<'a> {
    pub(super) fn new(state: &'a File) -> Self {
        Self {
            state,
            swaps: Vec::new(),
            pins: Vec::new(),
            preserve: false,
        }
    }

    pub(super) fn add(
        &mut self,
        parent: Dirs,
        path: &str,
        original: Option<File>,
        data: Option<&[u8]>,
        modified: Option<std::time::SystemTime>,
    ) -> Result<()> {
        let replacement = if let Some(data) = data {
            let mut file = required(
                self.state,
                &format!("new-{}", self.swaps.len()),
                Access::Private,
            )?;
            let write = (|| -> std::io::Result<()> {
                file.write_all(data)?;
                if let Some(time) = modified { file.set_modified(time)?; }
                file.sync_all()
            })();
            if let Err(error) = write {
                nt::remove(&file)?;
                return Err(error.into());
            }
            Some(file)
        } else {
            None
        };
        self.swaps.push(Swap {
            path: path.into(),
            parent,
            original,
            replacement,
            moved: false,
            installed: false,
        });
        Ok(())
    }

    fn git(
        &mut self,
        repo: &Repository,
        hello: &Hello,
        head: Oid,
        next: Oid,
    ) -> Result<()> {
        let git = git_dir(repo)?;
        let dir = git.last();
        let branch = &hello.branch;
        ensure!(
            branch.starts_with("refs/heads/")
                && git2::Reference::is_valid_name(branch)
                && branch.split('/').all(names::component),
            "Invalid ref path"
        );
        let mut refs = git_dir(repo)?;
        for part in branch.rsplit_once('/').context("Branch path")?.0.split('/') {
            refs.push(part, true)?;
        }
        for name in ["HEAD.lock", "packed-refs.lock"] {
            self.pins.push(required(dir, name, Access::Lock)?);
        }
        self.pins.push(required(
            refs.last(),
            &format!("{}.lock", leaf(branch)),
            Access::Lock,
        )?);
        let symbolic = required(dir, "HEAD", Access::Read)?;
        ensure!(
            std::str::from_utf8(&bytes(&symbolic)?)?.trim_end()
                == format!("ref: {branch}"),
            "HEAD moved"
        );
        self.pins.push(symbolic);
        self.pins.push(required(dir, "config", Access::Read)?);
        if let Some(packed) = child(dir, "packed-refs", Access::Read)? {
            self.pins.push(packed);
        }

        // Hold shared read pins across libgit2's staging/branch check. Upgrade
        // only after checking the same bytes are still behind each handle.
        let snapshot = required(dir, "index", Access::Read)?;
        let saved = bytes(&snapshot)?;
        let current = child(refs.last(), leaf(branch), Access::Read)?;
        history::verify(repo, hello, head)?;
        let index = history::image::index(repo, next)?;
        drop(snapshot);
        let old_index = required(dir, "index", Access::Move)?;
        ensure!(bytes(&old_index)? == saved, "Staging changed");
        let packed_only = current.is_none();
        drop(current);
        let old_ref = child(refs.last(), leaf(branch), Access::Move)?;
        ensure!(old_ref.is_none() == packed_only, "Reference changed");
        if let Some(file) = &old_ref {
            ensure!(
                std::str::from_utf8(&bytes(file)?)?.trim_end() == head.to_string(),
                "Branch advanced"
            );
        }
        self.add(git, ".git/index", Some(old_index), Some(&index), None)?;
        self.add(
            refs,
            &format!(".git/{branch}"),
            old_ref,
            Some(format!("{next}\n").as_bytes()),
            None,
        )
    }

    fn install(&mut self) -> Result<()> {
        for (i, swap) in self.swaps.iter_mut().enumerate() {
            if let Some(file) = &swap.original {
                nt::rename(file, self.state, &format!("old-{i}"), false)?;
                swap.moved = true;
            }
            if let Some(file) = &swap.replacement {
                nt::rename(file, swap.parent.last(), leaf(&swap.path), false)?;
                swap.installed = true;
            }
        }
        Ok(())
    }

    fn rollback(&mut self) -> bool {
        let mut restored = true;
        for (i, swap) in self.swaps.iter_mut().enumerate().rev() {
            if let Some(file) = swap.replacement.as_ref().filter(|_| swap.installed) {
                if nt::rename(file, self.state, &format!("new-{i}"), false).is_err() {
                    restored = false;
                    continue;
                }
                swap.installed = false;
            }
            if let Some(old) = swap.original.as_ref().filter(|_| swap.moved) {
                if nt::rename(old, swap.parent.last(), leaf(&swap.path), false).is_err() {
                    restored = false;
                }
            }
        }
        restored
    }

    pub(super) fn commit(
        mut self,
        repo: &Repository,
        hello: &Hello,
        head: Oid,
        advance: Option<Oid>,
        after: &Manifest,
    ) -> Result<()> {
        if let Some(next) = advance {
            self.git(repo, hello, head, next)?;
        } else {
            history::verify(repo, hello, head)?;
        }
        let mut rows = Vec::new();
        for (i, item) in self.swaps.iter().enumerate() {
            let hash = |f: &File| -> Result<String> {
                (&*f).seek(SeekFrom::Start(0))?;
                let limit = if i == 0 { TOTAL + META + 36 } else { FILE };
                let mut hasher = Sha256::new();
                let n = std::io::copy(&mut f.take(limit as u64 + 1), &mut hasher)?;
                ensure!(n <= limit as u64 && n == f.metadata()?.len(), "Invalid swap size");
                Ok(format!("{:x}", hasher.finalize()))
            };
            rows.push((
                if i == 0 { "state:undo" } else { &item.path },
                item.original.as_ref().map(hash).transpose()?,
                item.replacement.as_ref().map(hash).transpose()?,
            ));
        }
        let mut journal = required(self.state, "pending", Access::Private)?;
        serde_json::to_writer(
            &mut journal,
            &serde_json::json!({"branch":hello.branch,"from":head.to_string(),"to":advance.map(|id|id.to_string()),"paths":rows}),
        )?;
        journal.sync_all()?;
        self.preserve = true;
        if let Err(error) = self.install() {
            if self.rollback() {
                self.preserve = false;
                nt::remove(&journal)?;
            }
            return Err(error);
        }
        for swap in &mut self.swaps {
            swap.replacement.take();
        }
        history::verify(repo, hello, advance.unwrap_or(head))?;
        ensure!(
            scan(repo, &mut Blobs::new())? == *after,
            "Concurrent edit; originals retained"
        );
        for swap in &self.swaps {
            if let Some(old) = &swap.original {
                nt::remove(old)?;
            }
        }
        nt::remove(&journal)
    }
}
