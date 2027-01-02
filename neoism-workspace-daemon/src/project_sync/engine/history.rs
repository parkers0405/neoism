use super::*;
use git2::ObjectType;
use git2::{Index, IndexEntry, IndexTime};

#[cfg(windows)]
#[path = "image.rs"]
pub(super) mod image;

const COMMITS: usize = 32;

fn identity(repo: &Repository, key: &str) -> Result<(String, Oid)> {
    let git = repo.path();
    let config = git.join("config");
    ensure!(
        config.symlink_metadata()?.is_file() && config.metadata()?.len() <= 262144,
        "Unsafe config"
    );
    let text = fs::read_to_string(config)?;
    ensure!(
        crate::agent::catalog_git::from_config(&text).as_deref() == Some(key),
        "Origin changed"
    );
    ensure!(
        repo.state() == git2::RepositoryState::Clean,
        "Git operation in progress"
    );
    let head = repo.head()?;
    ensure!(head.is_branch(), "Named local branch required");
    let branch = head.name().context("Invalid branch")?;
    ensure!(
        branch.starts_with("refs/heads/")
            && branch.len() < 512
            && !policy::secret(branch.as_bytes()),
        "Unsafe branch"
    );
    Ok((branch.to_owned(), head.target().context("No local commit")?))
}

pub(super) fn verify(repo: &Repository, hello: &Hello, head: Oid) -> Result<()> {
    ensure!(
        identity(repo, &hello.key)? == (hello.branch.clone(), head),
        "Branch changed"
    );
    let mut index = repo.index()?;
    index.read(true)?;
    ensure!(
        index.path() == Some(repo.path().join("index").as_path())
            && !index.has_conflicts(),
        "Nonstandard index"
    );
    ensure!(
        index
            .iter()
            .all(|e| e.flags & 0xc000 == 0 && e.flags_extended == 0),
        "Special index flags"
    );
    let tree = repo.find_commit(head)?.tree()?;
    ensure!(
        repo.diff_tree_to_index(Some(&tree), Some(&index), None)?
            .deltas()
            .len()
            == 0,
        "Staged changes"
    );
    Ok(())
}

pub(super) fn open(root: &Path, key: &str) -> Result<(Repository, Hello)> {
    let root = root.canonicalize()?;
    #[cfg(windows)]
    let root = dunce::simplified(&root).to_owned();
    let git = root.join(".git");
    ensure!(
        git.symlink_metadata()?.is_dir(),
        "Standalone checkout required"
    );
    for component in [
        "HEAD",
        "index",
        "config",
        "objects",
        "refs",
        "logs",
        "packed-refs",
    ] {
        if let Ok(meta) = git.join(component).symlink_metadata() {
            ensure!(!meta.is_symlink(), "Indirect Git metadata");
        }
    }
    for name in [
        "commondir",
        "objects/info/alternates",
        "config.worktree",
        "index.lock",
        "shallow",
    ] {
        ensure!(
            !git.join(name).try_exists()?,
            "Unsupported repository layout"
        );
    }
    let repo = Repository::open(&root)?;
    ensure!(
        repo.workdir() == Some(root.as_path()) && repo.path() == git,
        "Wrong checkout"
    );
    let (branch, head) = identity(&repo, key)?;
    let mut hello = Hello {
        version: 1,
        key: key.into(),
        branch,
        head: head.to_string(),
        ancestors: vec![],
        windows: cfg!(windows),
    };
    verify(&repo, &hello, head)?;
    let mut id = head;
    for _ in 0..COMMITS {
        let commit = repo.find_commit(id)?;
        if commit.parent_count() != 1 {
            break;
        }
        id = commit.parent_id(0)?;
        hello.ancestors.push(id.to_string());
    }
    Ok((repo, hello))
}

#[cfg(unix)]
pub(super) struct IndexLock(PathBuf);
#[cfg(unix)]
impl Drop for IndexLock {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

#[cfg(unix)]
pub(super) fn index_lock(repo: &Repository) -> Result<IndexLock> {
    let path = repo.path().join("index.lock");
    File::create_new(&path)?;
    Ok(IndexLock(path))
}

#[derive(Serialize, Deserialize)]
struct Commit {
    raw: String,
    edits: BTreeMap<String, Option<Entry>>,
}

fn check_commit(raw: &str, parent: Oid) -> Result<()> {
    ensure!(
        raw.len() <= 65536 && !raw.contains('\0') && !policy::secret(raw.as_bytes()),
        "Sensitive commit"
    );
    let header = raw.split_once("\n\n").context("Invalid commit")?.0;
    let fields: Vec<_> = header.lines().collect();
    ensure!(
        fields.len() == 4
            && fields[0].starts_with("tree ")
            && fields[1] == format!("parent {parent}")
            && fields[2].starts_with("author ")
            && fields[3].starts_with("committer "),
        "Simple linear commits only"
    );
    Ok(())
}

fn export(
    repo: &Repository,
    checkout: &Repository,
    mut id: Oid,
    stop: Oid,
    blobs: &mut Blobs,
) -> Result<Vec<Commit>> {
    let mut commits = Vec::new();
    let mut total = 0;
    let mut count = 0;
    while id != stop {
        ensure!(commits.len() < COMMITS, "History too long");
        let commit = repo.find_commit(id)?;
        ensure!(commit.parent_count() == 1, "Nonlinear history");
        let parent = commit.parent(0)?;
        let raw = std::str::from_utf8(repo.odb()?.read(id)?.data())?.to_owned();
        check_commit(&raw, parent.id())?;
        let mut edits = BTreeMap::new();
        for delta in repo
            .diff_tree_to_tree(Some(&parent.tree()?), Some(&commit.tree()?), None)?
            .deltas()
        {
            count += 1;
            let file = delta.new_file();
            let path = file
                .path()
                .and_then(Path::to_str)
                .context("Unsupported Git path")?;
            ensure!(
                count <= COUNT && files::allowed(checkout, path),
                "Excluded commit path"
            );
            let mut entry = None;
            for side in [delta.old_file(), file] {
                if side.id().is_zero() {
                    entry = None;
                    continue;
                }
                let mode: i32 = side.mode().into();
                ensure!(matches!(mode, 0o100644 | 0o100755), "Unsupported Git mode");
                let (len, kind) = repo.odb()?.read_header(side.id())?;
                ensure!(
                    kind == ObjectType::Blob && len <= FILE,
                    "Invalid commit object"
                );
                total += len;
                ensure!(total <= TOTAL, "Commit data limit");
                let blob = repo.find_blob(side.id())?;
                ensure!(!policy::secret(blob.content()), "Excluded commit data");
                entry = Some(insert(blobs, blob.content().to_vec(), mode == 0o100755));
            }
            edits.insert(path.into(), entry);
        }
        commits.push(Commit { raw, edits });
        id = parent.id();
    }
    commits.reverse();
    Ok(commits)
}

#[cfg(unix)]
pub(super) fn check_storage(repo: &Repository) -> Result<()> {
    // No alternates, linked worktrees, external object directories or indirect
    // reflog/ref/object destinations. Never use git checkout, fetch or hooks.
    for name in ["refs", "logs", "objects"] {
        let dir = repo.path().join(name);
        if !dir.try_exists()? {
            continue;
        }
        for (i, item) in walkdir::WalkDir::new(dir)
            .max_open(4)
            .into_iter()
            .enumerate()
        {
            let item = item?;
            ensure!(
                i < 150_000
                    && (item.file_type().is_dir()
                        || item.file_type().is_file() && item.metadata()?.nlink() == 1),
                "Unsafe Git storage"
            );
        }
    }
    Ok(())
}

fn rebuild(
    repo: &Repository,
    start: Oid,
    commits: &[Commit],
    blobs: &Blobs,
) -> Result<Oid> {
    #[cfg(unix)]
    check_storage(repo)?;
    let mut index = Index::new()?;
    index.read_tree(&repo.find_commit(start)?.tree()?)?;
    let mut parent = start;
    let odb = repo.odb()?;
    for commit in commits {
        check_commit(&commit.raw, parent)?;
        for (path, edit) in &commit.edits {
            if let Some(e) = edit {
                let bytes = blobs.get(&e.hash).context("Missing commit blob")?;
                ensure!(
                    e.len == bytes.len() && !policy::secret(bytes),
                    "Invalid blob"
                );
                let id = odb.write(ObjectType::Blob, bytes)?;
                index.add(&IndexEntry {
                    ctime: IndexTime::new(0, 0),
                    mtime: IndexTime::new(0, 0),
                    dev: 0,
                    ino: 0,
                    mode: if e.executable { 0o100755 } else { 0o100644 },
                    uid: 0,
                    gid: 0,
                    file_size: e.len as u32,
                    id,
                    flags: 0,
                    flags_extended: 0,
                    path: path.as_bytes().to_owned(),
                })?;
            } else {
                index.remove_path(Path::new(path))?;
            }
        }
        let tree = index.write_tree_to(repo)?;
        ensure!(
            commit.raw.starts_with(&format!("tree {tree}\n")),
            "Unexpected Git tree"
        );
        parent = odb.write(ObjectType::Commit, commit.raw.as_bytes())?;
        ensure!(
            repo.find_commit(parent)?.tree_id() == tree,
            "Invalid commit"
        );
    }
    Ok(parent)
}

fn entries(commits: &[Commit]) -> impl Iterator<Item = &Entry> {
    commits.iter().flat_map(|c| c.edits.values().flatten())
}

pub(super) fn advance(
    repo: &Repository,
    dir: &Path,
    hello: &Hello,
    remote: &Hello,
    ahead: bool,
    link: &mut Link<'_>,
) -> Result<Oid> {
    let local = Oid::from_str(&hello.head)?;
    let other = Oid::from_str(&remote.head)?;
    let mut blobs = Blobs::new();
    let outgoing = if ahead {
        export(repo, repo, local, other, &mut blobs)
    } else {
        Ok(Vec::new())
    };
    ensure!(
        link.exchange(&outgoing.is_ok())? && outgoing.is_ok(),
        "Commit not transferable"
    );
    let outgoing = outgoing?;
    let incoming = link.exchange(&outgoing)?;
    let paths = || incoming.iter().flat_map(|c| c.edits.keys());
    let safe = incoming.is_empty() == ahead
        && incoming.len() <= COMMITS
        && paths().take(COUNT + 1).count() <= COUNT
        && (!(hello.windows || remote.windows) || names::unique(paths()).is_ok())
        && paths().all(|path| files::allowed(repo, path));
    ensure!(link.exchange(&safe)? && safe, "Unsafe Git changes");
    link.transfer(entries(&outgoing), entries(&incoming), &mut blobs)?;
    if ahead {
        verify(repo, hello, local)?;
        return Ok(local);
    }
    receive(repo, dir, hello, local, other, incoming, blobs)
}

fn receive(
    repo: &Repository,
    dir: &Path,
    hello: &Hello,
    local: Oid,
    other: Oid,
    incoming: Vec<Commit>,
    mut blobs: Blobs,
) -> Result<Oid> {
    #[cfg(windows)]
    let memory = image::quarantine(repo)?;
    #[cfg(windows)]
    let stage = &memory;
    #[cfg(unix)]
    let stage = repo;
    ensure!(
        rebuild(stage, local, &incoming, &blobs)? == other,
        "Fast-forward verification failed"
    );
    // Recompute every actual diff locally; index insertion can implicitly remove
    // colliding files. Do not trust the sender's description of the changes.
    let validated = export(stage, repo, other, local, &mut Blobs::new())?;
    ensure!(
        serde_json::to_vec(&validated)? == serde_json::to_vec(&incoming)?,
        "Unexpected Git delta"
    );
    let before = files::scan(repo, &mut blobs)?;
    let mut after = before.clone();
    let old_tree = repo.find_commit(local)?.tree()?;
    for c in &incoming {
        for (path, entry) in &c.edits {
            if let Some(e) = entry {
                after.insert(path.clone(), e.clone());
            } else {
                after.remove(path);
            }
        }
    }
    for path in incoming.iter().flat_map(|c| c.edits.keys()) {
        let existing = before.get(path);
        ensure!(
            existing.is_some()
                || matches!(repo.workdir().context("Missing checkout")?.join(path).symlink_metadata(), Err(e) if e.kind() == std::io::ErrorKind::NotFound),
            "Protected file collision"
        );
        if existing == after.get(path) {
            continue;
        }
        match (old_tree.get_path(Path::new(path)), existing) {
            (Ok(old), Some(e)) => ensure!(
                old.id() == Oid::hash_object(ObjectType::Blob, &blobs[&e.hash])?
                    && (old.filemode() == 0o100755) == e.executable,
                "Local edits"
            ),
            (Err(e), None) if e.code() == git2::ErrorCode::NotFound => (),
            _ => bail!("Working tree collision"),
        }
    }
    #[cfg(windows)]
    {
        verify(repo, hello, local)?;
        let objects = image::objects(stage, &incoming, other, local)?;
        files::publish_objects(repo, dir, &objects)?;
    }
    files::apply(
        repo,
        dir,
        hello,
        local,
        &before,
        &after,
        &blobs,
        Some(other),
        None,
    )?;
    Ok(other)
}

#[cfg(unix)]
pub(super) fn finish(
    repo: &Repository,
    hello: &Hello,
    head: Oid,
    next: Oid,
    pending: &Path,
    restoring: bool,
) -> Result<()> {
    let path = repo.path().join("index");
    let mut old = files::open(&path)?;
    ensure!(old.metadata()?.nlink() == 1, "Indirect Git index");
    let mut copy = File::create_new(pending.join("old-index"))?;
    std::io::copy(&mut old, &mut copy)?;
    copy.sync_all()?;
    let temp = pending.join("next-index");
    let mut index = Index::open(&temp)?;
    index.read_tree(&repo.find_commit(next)?.tree()?)?;
    index.write()?;
    File::open(&temp)?.sync_all()?;
    File::open(pending)?.sync_all()?;
    verify(repo, hello, head)?;
    repo.reference_matching(
        &hello.branch,
        next,
        true,
        head,
        if restoring { "Neoism: undo verified peer fast-forward" } else { "Neoism: verified peer fast-forward" },
    )?;
    fs::rename(temp, path)?;
    File::open(repo.path())?.sync_all()?;
    Ok(())
}
