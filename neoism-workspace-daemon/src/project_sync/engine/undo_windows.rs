//! The peer receipt distinguishes a verified send-only session from an older
//! Windows writer, which deleted its originals after each successful batch.
use super::*;
use nt::{child, Access, Dirs};

const IDLE: &[u8] = b"neoism:idle:v1";
const RECEIPT: &str = "peer-v1";

pub(super) fn checkout(root: &Path) -> Result<(u64, u64, u64)> {
    let mut dirs = Dirs::absolute(root)?;
    let (volume, high, low) = nt::identity(dirs.last())?;
    dirs.push(".git", false)?;
    let (git_volume, git_high, git_low) = nt::identity(dirs.last())?;
    ensure!(volume == git_volume, "Wrong Git volume");
    Ok((
        volume.into(),
        (u64::from(high) << 32) | u64::from(low),
        (u64::from(git_high) << 32) | u64::from(git_low),
    ))
}

fn create(dir: &File, name: &str, data: &[u8]) -> Result<()> {
    let mut file =
        child(dir, name, Access::Private)?.context("Missing private state file")?;
    file.write_all(data)?;
    file.sync_all()?;
    Ok(())
}

fn small(file: &mut File) -> Result<Vec<u8>> {
    let mut data = Vec::new();
    file.take(128).read_to_end(&mut data)?;
    Ok(data)
}

fn idle(file: &mut File) -> Result<bool> {
    if file.metadata()?.len() != IDLE.len() as u64 {
        return Ok(false);
    }
    ensure!(small(file)? == IDLE, "Corrupt journal marker");
    Ok(true)
}

fn receipt(dir: &File) -> Result<String> {
    let mut file = child(dir, RECEIPT, Access::Read)?.context(
        "Legacy or missing Windows project journal; inspect local changes manually",
    )?;
    Ok(String::from_utf8(small(&mut file)?)?)
}

pub(in super::super) fn journal(root: &Path, state: &Path) -> Result<PathBuf> {
    Ok(state.join(format!("undo-{}", id(&dunce::canonicalize(root)?))))
}

pub(in super::super) fn inspect(root: &Path, state: &File, peer: &str) -> Result<()> {
    let name = format!("undo-{}", id(&dunce::canonicalize(root)?));
    let existing = child(state, peer, Access::Directory)?;
    if let Some(dir) = &existing {
        ensure!(receipt(dir)? == name, "Peer checkout changed");
        ensure!(
            nt::children(dir)?
                .iter()
                .all(|s| s == RECEIPT || s == "baseline"),
            "Interrupted Windows session"
        );
    }
    if let Some(dir) = child(state, &name, Access::Directory)? {
        ready(&dir)?;
    } else {
        ensure!(existing.is_none(), "Missing checkout history");
    }
    Ok(())
}

pub(in super::super) fn enroll(
    root: &Path,
    state: &Path,
    peer_id: &str,
) -> Result<PathBuf> {
    let parent = Dirs::absolute(state)?;
    let peer = format!("live-{peer_id}");
    let path = journal(root, state)?;
    let name = path
        .file_name()
        .and_then(|s| s.to_str())
        .context("Missing checkout name")?;
    let existing = child(parent.last(), &peer, Access::Directory)?;
    if let Some(dir) = &existing {
        ensure!(receipt(dir)? == name, "Peer checkout changed");
    }
    let dir = match child(parent.last(), name, Access::Directory)? {
        Some(dir) => dir,
        None => {
            ensure!(existing.is_none(), "Missing checkout history");
            let dir = child(parent.last(), name, Access::MakeDir)?
                .context("Cannot create history")?;
            create(&dir, "undo", IDLE)?;
            dir
        }
    };
    ready(&dir)?;
    if existing.is_none() {
        let dir = child(parent.last(), &peer, Access::MakeDir)?
            .context("Cannot create peer state")?;
        create(&dir, RECEIPT, name.as_bytes())?;
    }
    Ok(state.join(peer))
}

fn ready(dir: &File) -> Result<()> {
    ensure!(nt::children(dir)? == ["undo"],
        "Missing or interrupted Windows journal; inspect undo-*/pending and old-N/new-N slots");
    child(dir, "undo", Access::Read)?.context("Missing checkout journal")?;
    Ok(())
}

impl Record {
    pub(in super::super) fn modified(&self, path: &str) -> Option<std::time::SystemTime> {
        self.times.get(path).copied()
    }
}

fn image(entry: Option<&Entry>) -> Image {
    entry.map(|e| (e.clone(), if e.executable { 0o755 } else { 0o644 }))
}

pub(in super::super) fn transaction<'a>(
    state: &File,
    dir: &Path,
    root: &Path,
    hello: &Hello,
    head: Oid,
    advance: Option<Oid>,
    before: &Manifest,
    after: &Manifest,
    blobs: &Blobs,
    changes: impl Iterator<Item = (&'a String, Option<&'a File>)>,
    restore: Option<&Record>,
) -> Result<(File, Vec<u8>)> {
    ready(state)?;
    let mut old =
        child(state, "undo", Access::Move)?.context("Missing checkout history")?;
    let mut local = blobs.clone();
    let mut record = if idle(&mut old)? {
        ensure!(restore.is_none(), "Checkout history disappeared");
        Record::new(dunce::canonicalize(root)?, hello, head)?
    } else {
        Record::read(&mut old, dir, &mut local)?
    };
    record.identity(root, hello, head)?;
    if let Some(expected) = restore {
        ensure!(&record == expected, "Journal changed during restore");
        return Ok((old, IDLE.to_vec()));
    }
    for (path, file) in changes {
        if !record.files.contains_key(path) {
            if let Some(file) = file {
                record
                    .times
                    .insert(path.clone(), file.metadata()?.modified()?);
            }
        }
        record.update(path, image(before.get(path)), image(after.get(path)))?;
    }
    // A sequence of individually small publications must still be reversible
    // in one bounded handle batch. Don't accept the update that exceeds it.
    names::unique(record.files.keys())?;
    let budget: usize = record
        .files
        .keys()
        .map(|p| p.matches('/').count() + root.components().count() + 2)
        .sum();
    ensure!(
        record.files.len() <= 128 && budget <= 2048,
        "Windows recovery handle limit"
    );
    record.expected_head = advance.unwrap_or(head).to_string();
    let mut next = Vec::new();
    record.write(&mut next, &local)?;
    Ok((old, next))
}

pub(in super::super::super) fn restore(state: &Path) -> Result<()> {
    match state.symlink_metadata() {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        other => ensure!(other?.is_dir(), "Unsafe Windows state"),
    }
    let parent = Dirs::absolute(state)?;
    let _volume = nt::Volume::pin(state, &parent)?;
    let mut journals = BTreeSet::new();
    let mut peers = Vec::new();
    for name in nt::children(parent.last())? {
        let Some(hash) = name
            .strip_prefix("live-")
            .or_else(|| name.strip_prefix("undo-"))
        else {
            continue;
        };
        ensure!(
            hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit()),
            "Bad state name"
        );
        let dir = child(parent.last(), &name, Access::Directory)?
            .context("Missing Windows state")?;
        if name.starts_with("undo-") {
            ready(&dir).with_context(|| format!("Check {name}"))?;
            // Preflight before unlinking even a send-only peer's baseline.
            // Reopen and revalidate for replay rather than holding every
            // checkout's before-images in memory at once.
            let mut file =
                child(&dir, "undo", Access::Read)?.context("Missing journal")?;
            if !idle(&mut file)? {
                Record::read(&mut file, &state.join(&name), &mut Blobs::new())
                    .with_context(|| format!("Damaged checkout history in {name}"))?;
            }
            journals.insert(name);
        } else {
            let target = receipt(&dir)
                .with_context(|| format!("Unverified project participation in {name}"))?;
            ensure!(
                nt::children(&dir)?
                    .iter()
                    .all(|s| s == RECEIPT || s == "baseline"),
                "Interrupted Windows session: {name}"
            );
            peers.push((name, target));
        }
    }
    ensure!(
        peers.iter().all(|(_, target)| journals.contains(target)),
        "Missing Windows checkout history"
    );
    // Invalidating all peer baselines first is idempotent if a later restore
    // fails. Completed checkouts have an idle record, never an absent one.
    for (name, _) in peers {
        let dir =
            child(parent.last(), &name, Access::Directory)?.context("Missing peer")?;
        if let Some(file) = child(&dir, "baseline", Access::Move)? {
            nt::remove(&file)?;
        }
    }
    for name in journals {
        let dir =
            child(parent.last(), &name, Access::Directory)?.context("Missing history")?;
        let mut input = child(&dir, "undo", Access::Read)?.context("Missing journal")?;
        if idle(&mut input)? {
            continue;
        }
        let mut blobs = Blobs::new();
        let path = state.join(&name);
        let record = Record::read(&mut input, &path, &mut blobs)?;
        drop(input);
        let mut pins = Dirs::absolute(&record.root)?;
        files::validate(&record.root, &mut pins, &parent)?;
        ensure!(
            checkout(&record.root)? == record.checkout,
            "Windows checkout replaced"
        );
        replay(&path, record, blobs)
            .with_context(|| format!("Unsync conflict; inspect {name}"))?;
    }
    Ok(())
}
