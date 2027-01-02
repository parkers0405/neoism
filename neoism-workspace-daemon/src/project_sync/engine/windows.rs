//! Only validated handle-relative publication can mutate Git storage.
use super::*;
#[path = "publish.rs"]
mod publish;
use nt::{child, Access, Dirs};
pub(super) use publish::publish_objects;
use std::os::windows::fs::MetadataExt;
use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;

use super::names::{unique, valid};

pub(super) fn pin_checkout(
    root: &Path,
    state: &Path,
) -> Result<(Dirs, Dirs, nt::Volume)> {
    let mut dirs = Dirs::absolute(root).context("Open checkout directory")?;
    let volume = nt::Volume::pin(root, &dirs).context("Pin checkout volume")?;
    let state = Dirs::absolute(state).context("Open sync state directory")?;
    validate(root, &mut dirs, &state).context("Validate checkout and Git metadata")?;
    Ok((dirs, state, volume))
}

pub(super) fn validate(root: &Path, dirs: &mut Dirs, state: &Dirs) -> Result<()> {
    let project = nt::identity(dirs.last())?;
    let storage = nt::identity(state.last())?;
    ensure!(project.0 == storage.0, "State on different volume");
    for item in &state.0 {
        ensure!(nt::identity(item)? != project, "State inside project");
    }
    for item in &dirs.0 {
        ensure!(nt::identity(item)? != storage, "Project inside state");
    }
    dirs.push(".git", false).context("Open .git directory")?;
    for part in ["HEAD", "config"] {
        child(dirs.last(), part, Access::Read)
            .with_context(|| format!("Inspect .git/{part}"))?
            .with_context(|| format!("Missing .git/{part}"))?;
    }
    // Reject linked Git metadata before libgit2 reads it. There are no
    // checkout, object, index or reference writes via libgit2 on Windows.
    for (i, entry) in walkdir::WalkDir::new(root.join(".git"))
        .max_open(4)
        .into_iter()
        .enumerate()
    {
        ensure!(
            i < 150_000
                && entry?.metadata()?.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT
                    == 0,
            "Indirect Git storage"
        );
    }
    Ok(())
}

// Check the journal even when a crash left the index or branch temporarily
// absent. HEAD stays symbolic throughout the transaction.
pub(super) fn check_session(
    root: &Path,
    git: &File,
    state: &File,
    key: &str,
    peer: &str,
) -> Result<()> {
    let head = child(git, "HEAD", Access::Read)?.context("Missing HEAD")?;
    let data = bytes(&head)?;
    let branch = std::str::from_utf8(&data)?
        .trim_end()
        .strip_prefix("ref: ")
        .context("Detached HEAD")?;
    let name = format!(
        "live-{}",
        digest(&serde_json::to_vec(&(peer, key, branch))?)
    );
    undo::inspect(root, state, &name)
}

pub(super) fn state_directory(root: &Path, state: &Path, id: &str) -> Result<PathBuf> {
    undo::enroll(root, state, id)
}

pub(super) fn lock(root: &Path) -> Result<File> {
    let mut dirs = Dirs::absolute(root)?;
    dirs.push(".git", false)?;
    // Unlike a path-based lockfile cleanup this removes exactly the inode
    // we created, including after a crash. Never remove an existing Git lock.
    child(dirs.last(), "index.lock", Access::Lock)?.context("Index busy")
}

pub(super) fn load(path: &Path, blobs: &mut Blobs) -> Result<Option<Manifest>> {
    let dirs = Dirs::absolute(path.parent().context("Missing state directory")?)?;
    child(dirs.last(), "baseline", Access::Read)?
        .map(|mut f| baseline::read(&mut f, blobs))
        .transpose()
}

pub(super) fn save(path: &Path, target: &Manifest, blobs: &Blobs) -> Result<()> {
    let dirs = Dirs::absolute(path.parent().context("Missing state directory")?)?;
    let mut f = child(dirs.last(), "baseline-new", Access::Private)
        .context("Open private staging file")?
        .context("Cannot create baseline")?;
    let result = (|| -> Result<()> {
        baseline::write(&mut f, target, blobs).context("Write staging file")?;
        f.sync_all().context("Flush staging file")?;
        nt::rename(&f, dirs.last(), "baseline", true).context("Publish baseline")
    })();
    if result.is_err() {
        // A failed publication must not strand our newly created staging
        // file and block every retry. Never remove anything by path.
        let _ = nt::remove(&f);
    }
    result
}

fn parent(root: &Path, path: &str, create: bool) -> Result<Option<Dirs>> {
    ensure!(
        valid(path) && root.as_os_str().len() + path.len() + 1 < 240,
        "Unsafe Windows path"
    );
    let mut dirs = Dirs::absolute(root)?;
    if let Some((parent, _)) = path.rsplit_once('/') {
        for name in parent.split('/') {
            if create {
                dirs.push(name, true)?;
            } else if let Some(dir) = child(dirs.last(), name, Access::Directory)? {
                dirs.0.push(dir);
            } else {
                return Ok(None);
            }
            // A directory here produces a type mismatch, also a rejection.
            ensure!(
                child(dirs.last(), ".git", Access::Read)?.is_none(),
                "Nested repository"
            );
        }
    }
    Ok(Some(dirs))
}

fn leaf(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or_default()
}

pub(super) fn mode(root: &Path, path: &str, entry: Option<&Entry>) -> Result<Option<u32>> {
    let Some(dir) = parent(root, path, false)? else { return Ok(None) };
    let Some(file) = child(dir.last(), leaf(path), Access::Read)? else { return Ok(None) };
    nt::ordinary(&file)?;
    // A protected/secret file omitted from the scan isn't an absent file.
    Ok(Some(if entry.context("Protected Windows path")?.executable { 0o755 } else { 0o644 }))
}

pub(super) fn allowed(repo: &Repository, path: &str) -> bool {
    let Some(root) = repo.workdir() else {
        return false;
    };
    let pinned = match parent(root, path, false) {
        Ok(dirs) => dirs,
        Err(_) => return false,
    };
    if let Some(ref dir) = pinned {
        if child(dir.last(), leaf(path), Access::Read).is_err() {
            return false;
        }
    }
    matches!(repo.status_should_ignore(Path::new(path)), Ok(false))
}

fn bytes(file: &File) -> Result<Vec<u8>> {
    let len = file.metadata()?.len();
    ensure!(len <= FILE as u64, "Oversized Windows file");
    let mut data = Vec::new();
    file.take(FILE as u64 + 1).read_to_end(&mut data)?;
    ensure!(data.len() as u64 == len, "File changed during read");
    Ok(data)
}

pub(super) fn scan(repo: &Repository, blobs: &mut Blobs) -> Result<Manifest> {
    let root = repo.workdir().context("No checkout")?;
    let index = repo.index()?;
    let mut result = Manifest::new();
    let mut total = 0;
    let mut walk = walkdir::WalkDir::new(root)
        .min_depth(1)
        .max_open(4)
        .into_iter();
    while let Some(item) = walk.next() {
        let item = item?;
        let path = item
            .path()
            .strip_prefix(root)?
            .to_str()
            .context("Non-Unicode path")?
            .replace('\\', "/");
        if !policy::path(&path) {
            if item.file_type().is_dir() {
                walk.skip_current_dir();
            }
            continue;
        }
        ensure!(
            item.metadata()?.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0,
            "Reparse point"
        );
        if repo.status_should_ignore(Path::new(&path))? {
            if item.file_type().is_dir() {
                walk.skip_current_dir();
            }
            continue;
        }
        if item.file_type().is_dir() {
            continue;
        }
        let dirs = parent(root, &path, false)?.context("Changed parent")?;
        let file =
            child(dirs.last(), leaf(&path), Access::Read)?.context("Missing file")?;
        let data = bytes(&file)?;
        if policy::secret(&data) {
            continue;
        }
        total += data.len();
        ensure!(
            total <= TOTAL && result.len() < COUNT,
            "Project exceeds sync limits"
        );
        let mode = index
            .get_path(Path::new(&path), 0)
            .map_or(0o100644, |e| e.mode);
        ensure!(matches!(mode, 0o100644 | 0o100755), "Unsupported Git entry");
        result.insert(path, insert(blobs, data, mode == 0o100755));
    }
    unique(result.keys())?;
    Ok(result)
}

pub(super) fn apply(
    repo: &Repository,
    dir: &Path,
    hello: &Hello,
    head: Oid,
    before: &Manifest,
    after: &Manifest,
    blobs: &Blobs,
    advance: Option<Oid>,
    link: Option<&mut Link<'_>>,
) -> Result<()> {
    let root = repo.workdir().context("Missing checkout")?;
    let journal = undo::journal(root, dir.parent().context("Missing state")?)?;
    publish(repo, &journal, hello, head, before, after, blobs, advance, link, None)
}

pub(super) fn publish(
    repo: &Repository,
    dir: &Path,
    hello: &Hello,
    head: Oid,
    before: &Manifest,
    after: &Manifest,
    blobs: &Blobs,
    advance: Option<Oid>,
    link: Option<&mut Link<'_>>,
    restore: Option<&undo::Record>,
) -> Result<()> {
    let root = repo.workdir().context("Missing checkout")?;
    let paths: BTreeSet<_> = before
        .keys()
        .chain(after.keys())
        .filter(|p| before.get(*p) != after.get(*p))
        .collect();
    let count = paths.len();
    if let Some(link) = &link { link.wire.observe(Measurement::Applying(count)); }
    let prep = (|| -> Result<_> {
        let handle_budget: usize = paths
            .iter()
            .map(|p| p.matches('/').count() + root.components().count() + 2)
            .sum();
        ensure!(
            paths.len() <= 128 && handle_budget <= 2048 && after.len() <= COUNT,
            "Unsafe Windows plan"
        );
        unique(before.keys().chain(after.keys()))?;
        ensure!(
            after
                .values()
                .all(|e| blobs.get(&e.hash).is_some_and(|v| v.len() == e.len))
                && after.values().map(|e| e.len).sum::<usize>() <= TOTAL,
            "Invalid Windows manifest"
        );
        history::verify(repo, hello, head)?;
        if let Some(record) = restore {
            record.verify(root, hello, head, before)?;
        }
        ensure!(
            scan(repo, &mut Blobs::new())? == *before,
            "Local edits during sync"
        );
        let state = Dirs::absolute(dir)?;
        let mut operations = Vec::new();
        let next_tree = advance.map(|id| repo.find_commit(id)?.tree()).transpose()?;
        for path in &paths {
            ensure!(allowed(repo, path), "Excluded path");
            if let Some(entry) = after.get(*path) {
                let executable = if let Some(tree) = &next_tree {
                    match tree.get_path(Path::new(path)) {
                        Ok(e) => e.filemode() == 0o100755,
                        Err(e) if restore.is_some() && e.code() == git2::ErrorCode::NotFound => false,
                        Err(e) => return Err(e.into()),
                    }
                } else {
                    repo.index()?
                        .get_path(Path::new(path), 0)
                        .is_some_and(|e| e.mode == 0o100755)
                };
                ensure!(
                    entry.executable == executable
                        && !policy::secret(&blobs[&entry.hash]),
                    "Unsupported mode or content"
                );
            }
            let dirs = parent(root, path, true)?.context("Missing destination")?;
            let old = child(dirs.last(), leaf(path), Access::Move)?;
            match (&old, before.get(*path)) {
                (Some(file), Some(entry)) => {
                    nt::ordinary(file)?;
                    ensure!(digest(&bytes(file)?) == entry.hash, "Concurrent edit")
                }
                (None, None) => (),
                _ => bail!("Concurrent creation or deletion"),
            }
            operations.push((dirs, old));
        }
        let journal = if !paths.is_empty() || advance.is_some() || restore.is_some() {
            Some(undo::transaction(state.last(), dir, root, hello, head, advance,
                before, after, blobs, paths.iter().copied().zip(operations.iter().map(|(_, old)| old.as_ref())), restore)?)
        } else { None };
        Ok((state, operations, journal))
    })();
    let mut link = link;
    if let Some(link) = &mut link {
        ensure!(link.exchange(&prep.is_ok())?, "Peer not ready");
    } else {
        ensure!(advance.is_some() || restore.is_some(), "Missing peer");
    }
    let (state, ops, journal) = prep?;
    let Some((old_record, next)) = journal else { return Ok(()) };
    let mut batch = publish::Batch::new(state.last());
    // Swap the durable record first. A failed install rolls it back LAST.
    batch.add(Dirs(vec![state.last().try_clone()?]), "undo", Some(old_record), Some(&next), None)?;
    for ((dirs, old), path) in ops.into_iter().zip(paths) {
        batch.add(
            dirs,
            path,
            old,
            after.get(path).map(|e| blobs[&e.hash].as_ref()),
            restore.and_then(|r| r.modified(path)),
        )?;
    }
    batch.commit(repo, hello, head, advance, after)?;
    if let Some(link) = &link { link.wire.observe(Measurement::Applied(count)); }
    Ok(())
}
