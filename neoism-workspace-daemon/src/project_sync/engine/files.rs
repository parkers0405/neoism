use super::*;
use std::{
    ffi::CString,
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::fs::DirBuilderExt,
    },
};

pub(super) fn state_directory(root: &Path, state: &Path, id: &str) -> Result<PathBuf> {
    let root = root.canonicalize()?;
    ensure!(
        state.is_absolute()
            && !state.starts_with(&root)
            && !state
                .components()
                .any(|c| c == std::path::Component::ParentDir),
        "State must be outside checkout"
    );
    let ancestor = state
        .ancestors()
        .find(|p| p.exists())
        .context("Missing state parent")?;
    ensure!(
        !ancestor.canonicalize()?.starts_with(&root),
        "Unsafe state parent"
    );
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(state)?;
    let dir = state.canonicalize()?.join(format!("live-{id}"));
    ensure!(!dir.starts_with(&root), "Unsafe sync directory");
    if !dir.try_exists()? {
        fs::DirBuilder::new().mode(0o700).create(&dir)?;
    }
    let meta = dir.symlink_metadata()?;
    ensure!(
        meta.is_dir() && meta.mode() & 0o077 == 0 && meta.dev() == root.metadata()?.dev(),
        "Private sync state on same volume required"
    );
    Ok(dir)
}

pub(super) fn lock(root: &Path) -> Result<File> {
    let file = File::open(root.join(".git"))?;
    file.try_lock().context("Another sync is active")?;
    Ok(file)
}

fn open(path: &Path) -> Result<File> {
    let f = File::options()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    ensure!(f.metadata()?.is_file(), "Not a regular file");
    Ok(f)
}

pub(super) fn load(path: &Path, blobs: &mut Blobs) -> Result<Option<Manifest>> {
    if !path.try_exists()? {
        return Ok(None);
    }
    let mut input = open(path)?;
    baseline::read(&mut input, blobs).map(Some)
}

pub(super) fn save(path: &Path, target: &Manifest, blobs: &Blobs) -> Result<()> {
    let dir = path.parent().context("Missing state parent")?;
    let mut file = tempfile::NamedTempFile::new_in(dir)?;
    baseline::write(&mut file, target, blobs)?;
    file.as_file().sync_all()?;
    file.persist(path)?;
    File::open(dir)?.sync_all()?;
    Ok(())
}

// Resolve all working paths relative to pinned directories, never following a
// link. A peer may not cross a nested repository, even via an untracked path.
fn parent(root: &Path, path: &str, create: bool) -> Result<(File, CString)> {
    ensure!(policy::path(path), "Excluded path");
    let mut dir = File::options()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(root)?;
    let git = root.join(".git").symlink_metadata()?;
    let mut parts = path.split('/').peekable();
    while let Some(part) = parts.next() {
        let name = CString::new(part)?;
        if parts.peek().is_none() {
            return Ok((dir, name));
        }
        let fd = dir.as_raw_fd();
        if create && unsafe { libc::mkdirat(fd, name.as_ptr(), 0o755) } < 0 {
            let e = std::io::Error::last_os_error();
            if e.kind() != std::io::ErrorKind::AlreadyExists {
                return Err(e.into());
            }
        }
        let next = unsafe {
            libc::openat(
                fd,
                name.as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            )
        };
        if next < 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        dir = unsafe { File::from_raw_fd(next) };
        let opened = dir.metadata()?;
        ensure!(
            opened.dev() == git.dev() && opened.ino() != git.ino(),
            "Unsafe directory alias"
        );
        let mut stat = std::mem::MaybeUninit::uninit();
        let rc = unsafe {
            libc::fstatat(
                next,
                c".git".as_ptr(),
                stat.as_mut_ptr(),
                libc::AT_SYMLINK_NOFOLLOW,
            )
        };
        ensure!(
            rc < 0
                && std::io::Error::last_os_error().kind() == std::io::ErrorKind::NotFound,
            "Nested checkout"
        );
    }
    bail!("Empty path")
}

pub(super) fn allowed(repo: &Repository, path: &str) -> bool {
    if !policy::path(path) {
        return false;
    }
    let Some(root) = repo.workdir() else {
        return false;
    };
    let mut check = root.to_owned();
    for part in path.split('/') {
        check.push(part);
        match check.symlink_metadata() {
            Ok(m)
                if m.is_dir()
                    && check != root.join(path)
                    && !check.join(".git").try_exists().unwrap_or(true) =>
            {
                ()
            }
            Ok(m) if m.is_file() && m.nlink() == 1 && check == root.join(path) => (),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => break,
            _ => return false,
        }
    }
    matches!(repo.status_should_ignore(Path::new(path)), Ok(false))
}

fn read_regular(file: File) -> Result<(Vec<u8>, bool)> {
    let meta = file.metadata()?;
    ensure!(
        meta.is_file() && meta.nlink() == 1 && meta.len() <= FILE as u64,
        "Unsafe file"
    );
    let mut data = Vec::new();
    (&file).take(FILE as u64 + 1).read_to_end(&mut data)?;
    ensure!(
        data.len() as u64 == meta.len()
            && file.metadata()?.modified()? == meta.modified()?,
        "File changed"
    );
    Ok((data, meta.mode() & 0o100 != 0))
}

pub(super) fn scan(repo: &Repository, blobs: &mut Blobs) -> Result<Manifest> {
    let root = repo.workdir().context("No checkout")?;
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
            .context("Non UTF-8 path")?;
        if !policy::path(path) || repo.status_should_ignore(Path::new(path))? {
            if item.file_type().is_dir() {
                walk.skip_current_dir();
            }
            continue;
        }
        if item.file_type().is_dir() {
            if item.path().join(".git").try_exists()? {
                walk.skip_current_dir();
            }
            continue;
        }
        if !item.file_type().is_file() {
            continue;
        }
        let (dir, name) = parent(root, path, false)?;
        let fd = unsafe {
            libc::openat(
                dir.as_raw_fd(),
                name.as_ptr(),
                libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK,
            )
        };
        ensure!(fd >= 0, "File changed during scan");
        let (data, executable) = read_regular(unsafe { File::from_raw_fd(fd) })?;
        if policy::secret(&data) {
            continue;
        }
        total += data.len();
        ensure!(
            total <= TOTAL && result.len() < COUNT,
            "Project exceeds sync limits"
        );
        result.insert(path.to_owned(), insert(blobs, data, executable));
    }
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
    let paths: BTreeSet<_> = before
        .keys()
        .chain(after.keys())
        .filter(|p| before.get(*p) != after.get(*p))
        .collect();
    let prep = (|| -> Result<_> {
        ensure!(
            after.len() <= COUNT
                && after
                    .values()
                    .all(|e| blobs.get(&e.hash).is_some_and(|d| d.len() == e.len))
                && after.values().map(|e| e.len).sum::<usize>() <= TOTAL,
            "Invalid manifest"
        );
        let mut folded = BTreeSet::new();
        for p in after.keys() {
            ensure!(folded.insert(p.to_lowercase()), "Case alias");
        }
        let stage = tempfile::tempdir_in(dir)?;
        for (i, path) in paths.iter().enumerate() {
            ensure!(allowed(repo, path), "Excluded path");
            if let Some(entry) = after.get(*path) {
                let data = &blobs[&entry.hash];
                ensure!(!policy::secret(data), "Excluded content");
                let mut output = File::options()
                    .create_new(true)
                    .write(true)
                    .mode(if entry.executable { 0o755 } else { 0o644 })
                    .open(stage.path().join(i.to_string()))?;
                output.write_all(data)?;
                output.sync_all()?;
            }
        }
        let guard = history::index_lock(repo)?;
        history::verify(repo, hello, head)?;
        ensure!(
            scan(repo, &mut Blobs::new())? == *before,
            "Local changes during sync"
        );
        Ok((guard, stage))
    })();
    if let Some(link) = link {
        ensure!(link.exchange(&prep.is_ok())?, "Peer changed during sync");
    }
    let (_index, stage) = prep?;
    if paths.is_empty() && advance.is_none() {
        return Ok(());
    }
    let pending = dir.join("pending");
    fs::DirBuilder::new().mode(0o700).create(&pending)?;
    let backup = File::open(&pending)?;
    let mut journal = File::create_new(pending.join("paths.json"))?;
    journal.write_all(&serde_json::to_vec(&paths)?)?;
    journal.sync_all()?;
    backup.sync_all()?;
    File::open(dir)?.sync_all()?;
    let source = File::open(stage.path())?;
    for (i, path) in paths.iter().enumerate() {
        let slot = CString::new(i.to_string())?;
        let (parent, name) = parent(root, path, after.contains_key(*path))?;
        let fd = parent.as_raw_fd();
        if let Some(entry) = before.get(*path) {
            // Move the actual inode to a private recovery area before checking
            // it. A competing save can never be overwritten by the link below.
            let mut stat = std::mem::MaybeUninit::uninit();
            ensure!(
                unsafe {
                    libc::fstatat(
                        fd,
                        name.as_ptr(),
                        stat.as_mut_ptr(),
                        libc::AT_SYMLINK_NOFOLLOW,
                    )
                } == 0,
                "File moved"
            );
            let meta = unsafe { stat.assume_init() };
            ensure!(
                meta.st_mode & libc::S_IFMT == libc::S_IFREG && meta.st_nlink == 1,
                "File type changed"
            );
            let rc = unsafe {
                libc::renameat(fd, name.as_ptr(), backup.as_raw_fd(), slot.as_ptr())
            };
            ensure!(rc == 0, "Cannot preserve original");
            backup.sync_all()?;
            let (bytes, x) = read_regular(open(&pending.join(i.to_string()))?)?;
            if digest(&bytes) != entry.hash || x != entry.executable {
                unsafe {
                    libc::linkat(backup.as_raw_fd(), slot.as_ptr(), fd, name.as_ptr(), 0);
                }
                bail!("Concurrent edit preserved");
            }
        }
        if after.contains_key(*path) {
            let rc = unsafe {
                libc::linkat(source.as_raw_fd(), slot.as_ptr(), fd, name.as_ptr(), 0)
            };
            ensure!(rc == 0, "Concurrent file creation");
            fs::remove_file(stage.path().join(i.to_string()))?;
        }
        parent.sync_all()?;
    }
    ensure!(scan(repo, &mut Blobs::new())? == *after, "Concurrent save");
    history::verify(repo, hello, head)?;
    if let Some(next) = advance {
        history::finish(repo, hello, head, next, &pending)?;
    }
    // Keep the previous update's originals for recovery, even if an editor
    // still has the displaced inode open. Never follow paths from a manifest.
    let previous = dir.join("previous");
    if previous.try_exists()? {
        fs::remove_dir_all(&previous)?;
    }
    fs::rename(pending, previous)?;
    File::open(dir)?.sync_all()?;
    Ok(())
}
