//! Local checkout history, independent of peer baselines. No journal data
//! enters the transfer blob map. One durable, bounded image per checkout.
use super::*;
#[cfg(unix)]
use std::os::fd::AsRawFd;
#[cfg(windows)]
#[path = "undo_windows.rs"]
mod windows;
#[cfg(windows)]
use windows::checkout;
#[cfg(windows)]
pub(in super::super) use windows::restore;
#[cfg(windows)]
pub(super) use windows::{enroll, inspect, journal, transaction};

type Image = Option<(Entry, u32)>;

#[derive(Serialize, Deserialize, PartialEq)]
struct Change {
    original: Image,
    expected: Image,
}

#[derive(Serialize, Deserialize, PartialEq)]
pub(super) struct Record {
    root: PathBuf,
    checkout: (u64, u64, u64),
    key: String,
    branch: String,
    original_head: String,
    expected_head: String,
    files: BTreeMap<String, Change>,
    #[cfg(windows)]
    times: BTreeMap<String, std::time::SystemTime>,
}

#[cfg(unix)]
fn checkout(root: &Path) -> Result<(u64, u64, u64)> {
    let dir = root.symlink_metadata()?;
    let git = root.join(".git").symlink_metadata()?;
    ensure!(dir.is_dir() && git.is_dir() && dir.dev() == git.dev());
    Ok((dir.dev(), dir.ino(), git.ino()))
}

fn id(root: &Path) -> String {
    digest(&[b"undo-v1\0", root.as_os_str().as_encoded_bytes()].concat())
}

#[cfg(unix)]
pub(super) fn directory(root: &Path, state: &Path) -> Result<PathBuf> {
    files::state_directory(root, state, &id(&root.canonicalize()?))
}

// A dangling link is not evidence that a previous update finished.
#[cfg(unix)]
fn exists(path: &Path) -> Result<bool> {
    match path.symlink_metadata() {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
    }
}

#[cfg(unix)]
pub(super) fn interrupted(dir: &Path) -> Result<bool> {
    if exists(&dir.join("pending"))? {
        return Ok(true);
    }
    let previous = dir.join("previous");
    if exists(&previous)? {
        ensure!(
            previous.symlink_metadata()?.is_dir(),
            "Indirect recovery directory"
        );
        ensure!(
            !exists(&previous.join("enrolled"))? || exists(&dir.join("undo"))?,
            "Missing project journal at {}",
            dir.display()
        );
    }
    Ok(false)
}

impl Record {
    #[cfg(unix)]
    fn load(dir: &Path, blobs: &mut Blobs) -> Result<Self> {
        let mut input = files::open(&dir.join("undo"))?;
        let meta = input.metadata()?;
        ensure!(
            meta.nlink() == 1
                && meta.mode() & 0o077 == 0
                && meta.uid() == unsafe { libc::geteuid() }
        );
        Self::read(&mut input, dir, blobs)
    }

    fn read(input: &mut File, dir: &Path, blobs: &mut Blobs) -> Result<Self> {
        let mut header = [0; 4];
        let mut checksum = [0; 32];
        input.read_exact(&mut header)?;
        input.read_exact(&mut checksum)?;
        let len = u32::from_be_bytes(header) as usize;
        ensure!(len <= META, "Oversized project journal");
        let mut json = vec![0; len];
        input.read_exact(&mut json)?;
        ensure!(
            Sha256::digest(&json)[..] == checksum,
            "Damaged project journal"
        );
        let record: Self = serde_json::from_slice(&json)?;
        ensure!(record.files.len() <= COUNT && record.root.is_absolute());
        let prefix = if cfg!(windows) { "undo" } else { "live" };
        ensure!(
            dir.file_name() == Some(format!("{prefix}-{}", id(&record.root)).as_ref()),
            "Misplaced project journal"
        );
        let mut total = 0;
        for (path, change) in &record.files {
            ensure!(policy::path(path), "Excluded journal path");
            for (entry, mode) in
                [&change.original, &change.expected].into_iter().flatten()
            {
                ensure!(
                    entry.len <= FILE
                        && entry.hash.len() == 64
                        && *mode <= 0o777
                        && entry.executable == (mode & 0o100 != 0)
                );
            }
            if let Some((entry, _)) = &change.original {
                total += entry.len;
                ensure!(total <= TOTAL, "Oversized project journal");
                let mut data = vec![0; entry.len];
                input.read_exact(&mut data)?;
                ensure!(
                    digest(&data) == entry.hash && !policy::secret(&data),
                    "Invalid before-image"
                );
                blobs.insert(entry.hash.clone(), data.into());
            }
        }
        ensure!(
            input.read(&mut [0])? == 0,
            "Unexpected project journal data"
        );
        Ok(record)
    }

    #[cfg(unix)]
    fn stage(&self, dir: &Path, blobs: &Blobs) -> Result<tempfile::NamedTempFile> {
        let mut out = tempfile::NamedTempFile::new_in(dir)?;
        self.write(&mut out, blobs)?;
        out.as_file().sync_all()?;
        Ok(out)
    }

    fn write(&self, out: &mut impl Write, blobs: &Blobs) -> Result<()> {
        let json = serde_json::to_vec(self)?;
        ensure!(
            json.len() <= META && self.files.len() <= COUNT,
            "Project journal limit"
        );
        out.write_all(&(json.len() as u32).to_be_bytes())?;
        out.write_all(&Sha256::digest(&json))?;
        out.write_all(&json)?;
        let mut total = 0;
        for change in self.files.values() {
            if let Some((entry, _)) = &change.original {
                let data = blobs.get(&entry.hash).context("Missing before-image")?;
                total += data.len();
                ensure!(
                    total <= TOTAL
                        && data.len() == entry.len
                        && digest(data) == entry.hash
                        && !policy::secret(data),
                    "Unsafe or oversized before-image"
                );
                out.write_all(data)?;
            }
        }
        Ok(())
    }

    fn identity(&self, root: &Path, hello: &Hello, head: Oid) -> Result<()> {
        ensure!(
            root == self.root
                && checkout(root)? == self.checkout
                && hello.key == self.key
                && hello.branch == self.branch
                && head.to_string() == self.expected_head,
            "Checkout, branch or HEAD changed since project sync"
        );
        Ok(())
    }

    pub(super) fn verify(
        &self,
        root: &Path,
        hello: &Hello,
        head: Oid,
        current: &Manifest,
    ) -> Result<()> {
        self.identity(root, hello, head)?;
        for (path, change) in &self.files {
            #[cfg(unix)]
            let mode = files::mode(root, path)?;
            #[cfg(windows)]
            let mode = files::mode(root, path, current.get(path))?;
            ensure!(
                current.get(path) == change.expected.as_ref().map(|e| &e.0)
                    && mode == change.expected.as_ref().map(|e| e.1),
                "Local change since project sync: {path}"
            );
        }
        Ok(())
    }

    #[cfg(unix)]
    pub(super) fn original_mode(&self, path: &str) -> Result<u32> {
        self.files
            .get(path)
            .and_then(|c| c.original.as_ref())
            .map(|e| e.1)
            .context("Missing original mode")
    }

    #[cfg(unix)]
    pub(super) fn needs_restore(&self, path: &str) -> bool {
        self.files
            .get(path)
            .is_some_and(|change| change.original != change.expected)
    }

    fn new(root: PathBuf, hello: &Hello, head: Oid) -> Result<Self> {
        Ok(Self {
            checkout: checkout(&root)?,
            root,
            key: hello.key.clone(),
            branch: hello.branch.clone(),
            original_head: head.to_string(),
            expected_head: head.to_string(),
            files: BTreeMap::new(),
            #[cfg(windows)]
            times: BTreeMap::new(),
        })
    }

    fn update(&mut self, path: &str, current: Image, next: Image) -> Result<()> {
        let change = self.files.entry(path.to_owned()).or_insert_with(|| Change {
            original: current.clone(),
            expected: current.clone(),
        });
        // Never absorb a local edit into the chain of reversible peer writes.
        ensure!(
            change.expected == current,
            "Local change since project sync: {path}"
        );
        change.expected = next;
        Ok(())
    }
}

#[cfg(unix)]
pub(super) fn prepare(
    dir: &Path,
    root: &Path,
    hello: &Hello,
    head: Oid,
    advance: Option<Oid>,
    before: &Manifest,
    after: &Manifest,
    blobs: &Blobs,
    modes: &BTreeMap<&String, Option<u32>>,
    staged: &BTreeMap<&String, u32>,
) -> Result<tempfile::NamedTempFile> {
    ensure!(!interrupted(dir)?, "Interrupted project update");
    let mut local = blobs.clone();
    let mut record = if exists(&dir.join("undo"))? {
        let record = Record::load(dir, &mut local)?;
        record.identity(root, hello, head)?;
        record
    } else {
        Record::new(root.canonicalize()?, hello, head)?
    };
    for (&path, &mode) in modes {
        record.update(
            path,
            before.get(path).cloned().zip(mode),
            after.get(path).cloned().zip(staged.get(path).copied()),
        )?;
    }
    record.expected_head = advance.unwrap_or(head).to_string();
    record.stage(dir, &local)
}

#[cfg(unix)]
fn restore_checkout(state: &Path, dir: &Path) -> Result<()> {
    let mut blobs = Blobs::new();
    let record = Record::load(dir, &mut blobs)?;
    let root = &record.root;
    ensure!(
        root.canonicalize()?.as_os_str() == root.as_os_str()
            && root.parent().is_some()
            && !state.starts_with(root)
            && !root.starts_with(state)
            && checkout(root)? == record.checkout,
        "Project moved or replaced"
    );
    let _lock = files::lock(root)?;
    replay(dir, record, blobs)
}

fn replay(dir: &Path, record: Record, mut blobs: Blobs) -> Result<()> {
    let root = &record.root;
    let (repo, hello) = history::open(root, &record.key)?;
    #[cfg(windows)]
    let _lock = files::lock(root)?;
    let head = Oid::from_str(&hello.head)?;
    let current = files::scan(&repo, &mut blobs)?;
    record.verify(root, &hello, head, &current)?;
    let mut target = current.clone();
    for (path, change) in &record.files {
        ensure!(files::allowed(&repo, path), "Unsafe restore path: {path}");
        match &change.original {
            Some((entry, _)) => {
                target.insert(path.clone(), entry.clone());
            }
            None => {
                target.remove(path);
            }
        }
    }
    let original = Oid::from_str(&record.original_head)?;
    let rewind = (original != head).then_some(original);
    if rewind.is_some() {
        #[cfg(unix)]
        history::check_storage(&repo)?;
        ensure!(
            repo.graph_descendant_of(head, original)?,
            "Unexpected Git history"
        );
    }
    files::publish(
        &repo,
        dir,
        &hello,
        head,
        &current,
        &target,
        &blobs,
        rewind,
        None,
        Some(&record),
    )
    .with_context(|| format!("Restoring {}", root.display()))
}

#[cfg(unix)]
pub(in super::super) fn restore(state: &Path) -> Result<()> {
    if !exists(state)? {
        return Ok(());
    }
    let meta = state.symlink_metadata()?;
    ensure!(
        meta.is_dir()
            && meta.mode() & 0o022 == 0
            && meta.uid() == unsafe { libc::geteuid() },
        "Unsafe project state"
    );
    let state = state.canonicalize()?;
    let mut journals = Vec::new();
    let mut baselines = Vec::new();
    for entry in fs::read_dir(&state)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(id) = name.to_str().and_then(|s| s.strip_prefix("live-")) else {
            continue;
        };
        ensure!(
            id.len() == 64 && id.bytes().all(|b| b.is_ascii_hexdigit()),
            "Unexpected project state name"
        );
        let dir = entry.path();
        let pin = File::options()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
            .open(&dir)?;
        let meta = pin.metadata()?;
        ensure!(
            meta.uid() == unsafe { libc::geteuid() } && meta.mode() & 0o077 == 0,
            "Unsafe project state"
        );
        ensure!(
            !interrupted(&dir)?,
            "Interrupted project update; inspect {}/pending before Unsync",
            dir.display()
        );
        if exists(&dir.join("undo"))? {
            journals.push(dir);
        } else if exists(&dir.join("baseline"))? {
            baselines.push(dir);
        }
    }
    // Invalidate *all* peer baselines, including send-only sessions. A
    // subsequent enrollment must not interpret recovery as a local edit.
    for dir in baselines {
        let pin = File::options()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
            .open(dir)?;
        if unsafe { libc::unlinkat(pin.as_raw_fd(), c"baseline".as_ptr(), 0) } < 0 {
            let err = std::io::Error::last_os_error();
            if err.kind() != std::io::ErrorKind::NotFound {
                return Err(err.into());
            }
        } else {
            pin.sync_all()?;
        }
    }
    for dir in journals {
        if let Err(error) = restore_checkout(&state, &dir) {
            bail!("Unsync conflict; inspect {}: {error:#}", dir.display());
        }
    }
    Ok(())
}
