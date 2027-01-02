use super::*;
use anyhow::{bail, Context};
use git2::{Oid, Repository};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io::{Read, Write},
    path::PathBuf,
    sync::Arc,
};

#[cfg(unix)]
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
#[path = "baseline.rs"]
mod baseline;
#[cfg_attr(unix, path = "files.rs")]
#[cfg_attr(windows, path = "windows.rs")]
mod files;
#[path = "history.rs"]
mod history;
#[path = "names.rs"]
mod names;
#[cfg(windows)]
#[path = "nt.rs"]
mod nt;
#[path = "policy.rs"]
mod policy;
#[path = "undo.rs"]
pub(super) mod undo;

const FRAME: usize = 512 * 1024;
const META: usize = 8 * 1024 * 1024;
const FILE: usize = 16 * 1024 * 1024;
const TOTAL: usize = 128 * 1024 * 1024;
const COUNT: usize = 30_000;
type Status = (String, String);
type Manifest = BTreeMap<String, Entry>;
type Blobs = BTreeMap<String, Arc<[u8]>>;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Entry {
    hash: String,
    len: usize,
    executable: bool,
}

fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn insert(blobs: &mut Blobs, data: Vec<u8>, executable: bool) -> Entry {
    let hash = digest(&data);
    let len = data.len();
    blobs.entry(hash.clone()).or_insert_with(|| data.into());
    Entry {
        hash,
        len,
        executable,
    }
}

struct Link<'a> {
    first: bool,
    wire: &'a mut dyn Wire,
}

impl Link<'_> {
    fn send(&mut self, data: &[u8]) -> Result<()> {
        for chunk in data.chunks(FRAME) {
            self.wire.send(chunk.to_vec())?;
        }
        Ok(())
    }

    fn receive(&mut self, len: usize) -> Result<Vec<u8>> {
        let mut data = Vec::with_capacity(len);
        while data.len() < len {
            let frame = self.wire.recv()?;
            ensure!(
                frame.len() == FRAME.min(len - data.len()),
                "Invalid sync frame"
            );
            data.extend(frame);
        }
        Ok(data)
    }

    fn exchange<T: Serialize + DeserializeOwned>(&mut self, value: &T) -> Result<T> {
        let bytes = serde_json::to_vec(value)?;
        ensure!(bytes.len() <= META, "Sync metadata limit");
        let mut other = None;
        for sending in [self.first, !self.first] {
            if sending {
                self.wire
                    .send((bytes.len() as u32).to_be_bytes().to_vec())?;
                self.send(&bytes)?;
            } else {
                let size = self.wire.recv()?;
                ensure!(size.len() == 4, "Invalid sync header");
                let n = u32::from_be_bytes(size.try_into().unwrap()) as usize;
                ensure!((1..=META).contains(&n), "Sync metadata limit");
                other = Some(serde_json::from_slice(&self.receive(n)?)?);
            }
        }
        other.context("Missing sync reply")
    }

    // No hash oracle: serve only objects advertised in this round. Never
    // answer a peer request by reading a path or arbitrary Git object.
    fn transfer<'a>(
        &mut self,
        ours: impl Iterator<Item = &'a Entry>,
        theirs: impl Iterator<Item = &'a Entry>,
        blobs: &mut Blobs,
    ) -> Result<()> {
        let offered: BTreeSet<_> = ours.map(|e| &e.hash).collect();
        let mut need = BTreeMap::new();
        let mut total = 0;
        for e in theirs {
            ensure!(e.len <= FILE && e.hash.len() == 64, "Invalid sync object");
            total += e.len;
            ensure!(total <= TOTAL, "Transfer limit");
            if !blobs.contains_key(&e.hash) {
                need.insert(e.hash.clone(), e.len);
            }
        }
        let requested: BTreeSet<String> =
            self.exchange(&need.keys().cloned().collect())?;
        let mut bytes = need.values().sum::<usize>();
        for key in &requested {
            ensure!(offered.contains(key), "Unadvertised object");
            bytes += blobs.get(key).context("Missing outgoing data")?.len();
        }
        self.wire.observe(Measurement::Payload(bytes));
        for sending in [self.first, !self.first] {
            if sending {
                for key in &requested {
                    let data = blobs.get(key).context("Missing outgoing data")?;
                    self.send(data)?;
                    self.wire.observe(Measurement::Transferred(data.len()));
                }
            } else {
                for (hash, len) in &need {
                    let data = self.receive(*len)?;
                    ensure!(
                        digest(&data) == *hash && !policy::secret(&data),
                        "Rejected sync data"
                    );
                    blobs.insert(hash.clone(), data.into());
                    self.wire.observe(Measurement::Transferred(*len));
                }
            }
        }
        Ok(())
    }
}

#[derive(Serialize, Deserialize)]
struct Hello {
    version: u32,
    key: String,
    branch: String,
    head: String,
    ancestors: Vec<String>,
    #[serde(default)]
    windows: bool,
}

fn paused(reason: &str) -> Status {
    ("paused".into(), reason.into())
}

pub(super) fn run(
    root: &Path,
    key: &str,
    peer: &str,
    state: &Path,
    first: bool,
    wire: &mut dyn Wire,
) -> Result<Status> {
    let mut link = Link { first, wire };
    #[cfg(windows)]
    let _pins = match files::pin_checkout(root, state) {
        Ok(pins) => pins,
        Err(error) => {
            link.wire.local_setup_error(&error);
            link.exchange(&false)?;
            return Ok(paused("Windows requires an ordinary local NTFS checkout and protected sync state on the same volume"));
        }
    };
    #[cfg(windows)]
    if let Err(error) = files::check_session(root, _pins.0.last(), _pins.1.last(), key, peer) {
        link.wire.local_setup_error(&error);
        link.exchange(&false)?;
        return Ok(paused("Check HEAD, legacy live-* state and project-sync/undo-*/pending before retrying. The journal maps old-N originals and new-N replacements to paths"));
    }
    let setup = history::open(root, key);
    let hello = setup.as_ref().ok().map(|(_, h)| h);
    let ready = link.exchange(&hello.is_some())?;
    if !ready || hello.is_none() {
        return Ok(paused(
            "Check origin, branch, repository safety and local staging on both devices",
        ));
    }
    let (repo, hello) = setup?;
    let remote = link.exchange(&hello)?;
    if remote.version != hello.version
        || remote.key != key
        || remote.branch != hello.branch
    {
        return Ok(paused("Repository, branch or sync version differs"));
    }
    let root = repo.workdir().context("No checkout")?;
    let dir = files::state_directory(
        root,
        state,
        &digest(&serde_json::to_vec(&(peer, key, &hello.branch))?),
    )?;
    let _lock = files::lock(root)?;
    #[cfg(windows)]
    let _state_pin = nt::Dirs::absolute(&dir)?;
    #[cfg(windows)]
    let pending = nt::child(_state_pin.last(), "pending", nt::Access::Read)?.is_some();
    #[cfg(unix)]
    let pending = undo::interrupted(&dir)? || undo::interrupted(&undo::directory(root, state)?)?;
    if link.exchange(&pending)? || pending {
        return Ok(paused("Interrupted update. Inspect the journal and originals at project-sync/live-*/pending before resuming"));
    }
    let mut head = Oid::from_str(&hello.head)?;
    let mut advanced = false;
    if hello.head != remote.head {
        let ahead = hello.ancestors.contains(&remote.head);
        if ahead == remote.ancestors.contains(&hello.head) {
            return Ok(paused(
                "Divergent history or fast-forward beyond the linear sync limit",
            ));
        }
        link.wire.observe(Measurement::FastForward);
        let result = history::advance(&repo, &dir, &hello, &remote, ahead, &mut link);
        let ok = link.exchange(&result.is_ok())?;
        if !ok || result.is_err() {
            return Ok(paused(
                "Fast-forward requires safe commits and a clean, unchanged checkout",
            ));
        }
        head = result?;
        advanced = true;
    }

    let mut blobs = Blobs::new();
    link.wire.observe(Measurement::Scanning);
    let scan = files::scan(&repo, &mut blobs);
    if let Ok(manifest) = &scan { link.wire.observe(Measurement::Scanned(manifest.len())); }
    if !link.exchange(&scan.is_ok())? || scan.is_err() {
        return Ok(paused(
            "Unsafe, changing or oversized worktree. Check both devices",
        ));
    }
    let ours = scan?;
    let baseline = dir.join("baseline");
    let base = files::load(&baseline, &mut blobs)?;
    link.wire.observe(Measurement::Baseline(base.is_some()));
    let id = digest(&serde_json::to_vec(&ours)?);
    let prior = base
        .as_ref()
        .map(|m| serde_json::to_vec(m).map(|b| digest(&b)))
        .transpose()?;
    let (their_id, their_prior) = link.exchange(&(id.clone(), prior.clone()))?;
    if id == their_id { link.wire.observe(Measurement::Payload(0)); }
    if id == their_id && prior.as_ref() == Some(&id) && prior == their_prior && !advanced
    {
        link.wire.observe(Measurement::Target(ours.len()));
        link.wire.observe(Measurement::Applying(0));
        link.wire.observe(Measurement::Verifying);
        return Ok((
            "synced".into(),
            format!(
                "{} files unchanged on {}",
                ours.len(),
                hello.branch.trim_start_matches("refs/heads/")
            ),
        ));
    }
    let mut target = ours.clone();
    if id != their_id {
        if prior != their_prior {
            return Ok(paused(
                "Baselines differ after interruption. Match the copies before retrying",
            ));
        }
        let theirs = link.exchange(&ours)?;
        ensure!(
            digest(&serde_json::to_vec(&theirs)?) == their_id,
            "Manifest changed"
        );
        let paths: BTreeSet<_> = ours
            .keys()
            .chain(theirs.keys())
            .chain(base.iter().flat_map(|b| b.keys()))
            .collect();
        let safe = paths.len() <= COUNT && (!(hello.windows || remote.windows) || names::unique(paths.iter().copied()).is_ok()) && paths.iter().all(|p| {
            files::allowed(&repo, p) && (ours.contains_key(*p) || matches!(root.join(p).symlink_metadata(), Err(e) if e.kind() == std::io::ErrorKind::NotFound))
        });
        if !link.exchange(&safe)? || !safe {
            return Ok(paused(
                "Paths are excluded, ignored or unsafe on one device",
            ));
        }
        link.transfer(ours.values(), theirs.values(), &mut blobs)?;
        let tree = repo.find_commit(head)?.tree()?;
        let mut conflicts = Vec::new();
        for path in paths {
            let a = ours.get(path);
            let b = theirs.get(path);
            let old = base.as_ref().and_then(|m| m.get(path));
            if a == b {
                continue;
            }
            let next = if base.is_none() && tree.get_path(Path::new(path)).is_ok() {
                // Initial contact gives no evidence that either copy is disposable.
                None
            } else if a == old {
                Some(b.cloned())
            } else if b == old {
                Some(a.cloned())
            } else {
                match (old, a, b) {
                    (Some(old), Some(a), Some(b)) => {
                        merge(old, a, b, &mut blobs).map(Some)
                    }
                    _ => None,
                }
            };
            match next {
                Some(Some(entry)) => {
                    target.insert(path.clone(), entry);
                }
                Some(None) => {
                    target.remove(path);
                }
                None => conflicts.push(path),
            }
        }
        if !conflicts.is_empty() {
            return Ok((
                "conflict".into(),
                format!(
                    "{} conflicting paths, including {}. Both copies kept",
                    conflicts.len(),
                    conflicts[0]
                ),
            ));
        }
    }
    let plan = digest(&serde_json::to_vec(&target)?);
    ensure!(plan == link.exchange(&plan)?, "Sync plans differ");
    link.wire.observe(Measurement::Target(target.len()));
    let changes = files::apply(
        &repo,
        &dir,
        &hello,
        head,
        &ours,
        &target,
        &blobs,
        None,
        Some(&mut link),
    );
    if changes.is_ok() { link.wire.observe(Measurement::Verifying); }
    if !link.exchange(&changes.is_ok())? || changes.is_err() {
        return Ok(paused("Checkout changed or writes failed. Baseline retained, retry after checking files"));
    }
    if prior.as_ref() != Some(&plan) {
        let saved = files::save(&baseline, &target, &blobs);
        let peer_saved = link.exchange(&saved.is_ok())?;
        saved.context("Could not persist local baseline")?;
        ensure!(peer_saved, "Peer could not persist baseline");
    } else if their_prior.as_ref() != Some(&plan) {
        ensure!(link.exchange(&true)?, "Peer could not persist baseline");
    }
    let suffix = if advanced { ", fast-forwarded" } else { "" };
    Ok((
        "synced".into(),
        format!(
            "{} files on {}{suffix}",
            target.len(),
            hello.branch.trim_start_matches("refs/heads/")
        ),
    ))
}

// Only combine demonstrably disjoint contiguous edits to UTF-8 lines. No
// fuzzy patching or conflict markers written into the user's working files.
fn merge(old: &Entry, a: &Entry, b: &Entry, blobs: &mut Blobs) -> Option<Entry> {
    let lines = |e: &Entry| {
        let data = blobs.get(&e.hash)?;
        if data.len() > 1024 * 1024 || data.contains(&0) {
            return None;
        }
        Some(
            std::str::from_utf8(data)
                .ok()?
                .split_inclusive('\n')
                .collect::<Vec<_>>(),
        )
    };
    let base = lines(old)?;
    let mut edits = vec![];
    for side in [a, b] {
        let text = lines(side)?;
        let start = base.iter().zip(&text).take_while(|(x, y)| x == y).count();
        let tail = base[start..]
            .iter()
            .rev()
            .zip(text[start..].iter().rev())
            .take_while(|(x, y)| x == y)
            .count();
        edits.push((
            start,
            base.len() - tail,
            text[start..text.len() - tail].concat(),
        ));
    }
    edits.sort_by_key(|e| e.0);
    let [left, right] = edits.as_slice() else {
        return None;
    };
    if left.1 > right.0 || left.0 == right.0 {
        return None;
    }
    let result = [
        base[..left.0].concat(),
        left.2.clone(),
        base[left.1..right.0].concat(),
        right.2.clone(),
        base[right.1..].concat(),
    ]
    .concat()
    .into_bytes();
    if policy::secret(&result) {
        return None;
    }
    Some(insert(
        blobs,
        result,
        if a.executable == old.executable {
            b.executable
        } else {
            a.executable
        },
    ))
}
