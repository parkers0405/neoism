//! Exact partial edits. No client patch, fuzzy application, or whole-file fallback.
use git2::{DiffOptions, Patch, Repository};
use neoism_protocol::git::GitChangeBlock;
use std::{
    fs,
    io::{Read, Write},
    path::{Component, Path, PathBuf},
};

const LIMIT: usize = 2 * 1024 * 1024;
type Result<T> = std::result::Result<T, String>;
fn error(e: impl std::fmt::Display) -> String {
    e.to_string()
}

struct Lock(PathBuf, bool);
impl Drop for Lock {
    fn drop(&mut self) {
        if self.1 {
            let _ = fs::remove_file(&self.0);
        }
    }
}

fn literal(root: &Path, path: &str) -> Result<PathBuf> {
    if path.is_empty()
        || path.contains(['\0', '\\'])
        || !Path::new(path)
            .components()
            .all(|c| matches!(c, Component::Normal(_)))
    {
        return Err("expected a literal repository-relative file path".into());
    }
    let mut full = root.to_path_buf();
    for part in Path::new(path).components() {
        if part
            .as_os_str()
            .to_string_lossy()
            .trim_end_matches(['.', ' '])
            .eq_ignore_ascii_case(".git")
        {
            return Err("Git metadata is not a file selection".into());
        }
        full.push(part);
        match fs::symlink_metadata(&full) {
            Ok(m) if m.file_type().is_symlink() => {
                return Err("symlink paths are unsupported".into())
            }
            Ok(_) => (),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
            Err(e) => return Err(error(e)),
        }
    }
    Ok(full)
}
fn read_work(path: &Path) -> Result<Option<Vec<u8>>> {
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let mut file = match options.open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(error(e)),
    };
    let meta = file.metadata().map_err(error)?;
    if !meta.is_file() || meta.len() > LIMIT as u64 {
        return Err("unsupported file type or file exceeds 2 MiB".into());
    }
    let mut bytes = Vec::new();
    Read::by_ref(&mut file)
        .take((LIMIT + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(error)?;
    text(&bytes)?;
    Ok(Some(bytes))
}
fn text(bytes: &[u8]) -> Result<()> {
    if bytes.len() > LIMIT || bytes.contains(&0) || std::str::from_utf8(bytes).is_err() {
        return Err("partial edits require UTF-8 text <=2 MiB".into());
    }
    Ok(())
}
fn lines(bytes: &[u8]) -> Vec<&[u8]> {
    bytes.split_inclusive(|b| *b == b'\n').collect()
}
fn display(bytes: &[u8]) -> String {
    let bytes = bytes.strip_suffix(b"\n").unwrap_or(bytes);
    String::from_utf8_lossy(bytes.strip_suffix(b"\r").unwrap_or(bytes)).into_owned()
}

/// Compute maximal Add/Remove runs with the same three-context presentation as
/// the cards. EOF markers never terminate or contribute to a run.
fn blocks(old: &[u8], new: &[u8]) -> Result<Vec<GitChangeBlock>> {
    let mut opts = DiffOptions::new();
    opts.context_lines(3).interhunk_lines(0);
    let patch = Patch::from_buffers(
        old,
        Some(Path::new("file")),
        new,
        Some(Path::new("file")),
        Some(&mut opts),
    )
    .map_err(error)?;
    let mut result = Vec::new();
    for h in 0..patch.num_hunks() {
        let (hunk, count) = patch.hunk(h).map_err(error)?;
        let mut a = if hunk.old_lines() == 0 {
            hunk.old_start()
        } else {
            hunk.old_start().saturating_sub(1)
        } as usize;
        let mut b = if hunk.new_lines() == 0 {
            hunk.new_start()
        } else {
            hunk.new_start().saturating_sub(1)
        } as usize;
        let mut run: Option<GitChangeBlock> = None;
        for l in 0..count {
            let line = patch.line_in_hunk(h, l).map_err(error)?;
            match line.origin() {
                '-' | '+' => {
                    let run = run.get_or_insert_with(|| GitChangeBlock {
                        old_start: a,
                        new_start: b,
                        old_lines: vec![],
                        new_lines: vec![],
                    });
                    if line.origin() == '-' {
                        run.old_lines.push(display(line.content()));
                        a += 1;
                    } else {
                        run.new_lines.push(display(line.content()));
                        b += 1;
                    }
                }
                ' ' => {
                    if let Some(run) = run.take() {
                        result.push(run);
                    }
                    a += 1;
                    b += 1;
                }
                '=' | '<' | '>' => (),
                _ => return Err("unsupported diff metadata".into()),
            }
        }
        if let Some(run) = run {
            result.push(run);
        }
    }
    Ok(result)
}
fn splice(
    source: &[u8],
    start: usize,
    count: usize,
    replacement: &[&[u8]],
) -> Result<Vec<u8>> {
    let source = lines(source);
    let end = start.checked_add(count).ok_or("invalid range")?;
    if end > source.len() {
        return Err("invalid range".into());
    }
    let mut out = Vec::new();
    for line in source[..start]
        .iter()
        .chain(replacement.iter())
        .chain(source[end..].iter())
    {
        out.extend_from_slice(line);
    }
    text(&out)?;
    Ok(out)
}
fn git(root: &Path, args: &[&str]) -> Result<Vec<u8>> {
    let out = crate::process::background_command("git")
        .arg("-C")
        .arg(root)
        .env("GIT_LITERAL_PATHSPECS", "1")
        .env_remove("GIT_INDEX_FILE")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .args(args)
        .output()
        .map_err(error)?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).into_owned());
    }
    Ok(out.stdout)
}
fn conversions(root: &Path, path: &str) -> Result<()> {
    let attrs = git(
        root,
        &[
            "check-attr",
            "-z",
            "filter",
            "text",
            "eol",
            "working-tree-encoding",
            "ident",
            "diff",
            "--",
            path,
        ],
    )?;
    for fields in attrs.split(|b| *b == 0).collect::<Vec<_>>().chunks(3) {
        if fields.len() == 3 && fields[2] != b"unspecified" {
            return Err("partial edits refuse attributed files (filters/newline conversion/diff drivers)".into());
        }
    }
    for key in ["core.autocrlf", "core.safecrlf"] {
        if let Ok(value) = git(root, &["config", "--get", key]) {
            if value != b"false\n" {
                return Err("partial edits refuse automatic newline conversion".into());
            }
        }
    }
    Ok(())
}
fn blob(repo: &Repository, id: git2::Oid) -> Result<Vec<u8>> {
    let blob = repo.find_blob(id).map_err(error)?;
    text(blob.content())?;
    Ok(blob.content().to_vec())
}
fn head(repo: &Repository) -> Result<Option<git2::Oid>> {
    match repo.head() {
        Ok(h) => Ok(Some(h.peel_to_commit().map_err(error)?.id())),
        Err(e)
            if matches!(
                e.code(),
                git2::ErrorCode::UnbornBranch | git2::ErrorCode::NotFound
            ) =>
        {
            Ok(None)
        }
        Err(e) => Err(error(e)),
    }
}

fn index_snapshot(path: &Path) -> Result<Option<Vec<u8>>> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() && !meta.file_type().is_symlink() => {
            fs::read(path).map(Some).map_err(error)
        }
        Ok(_) => Err("unsupported index file type".into()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(error(e)),
    }
}

// Generate a valid empty index without releasing the real index.lock or touching
// the real index. The UUID path must not exist when read-tree opens it.
fn empty_index(root: &Path, git_dir: &Path) -> Result<Vec<u8>> {
    let alt = Lock(
        git_dir.join(format!("neoism-block-index-{}", uuid::Uuid::new_v4())),
        true,
    );
    let out = crate::process::background_command("git")
        .arg("-C")
        .arg(root)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env("GIT_INDEX_FILE", &alt.0)
        .args(["read-tree", "--empty"])
        .output()
        .map_err(error)?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).into_owned());
    }
    fs::read(&alt.0).map_err(error)
}

fn new_entry(path: &str, full: &Path) -> Result<git2::IndexEntry> {
    let meta = fs::symlink_metadata(full).map_err(error)?;
    if !meta.is_file() || meta.file_type().is_symlink() {
        return Err("untracked selection is not a regular file".into());
    }
    #[cfg(unix)]
    let mode = {
        use std::os::unix::fs::PermissionsExt;
        if meta.permissions().mode() & 0o111 != 0 {
            0o100755
        } else {
            0o100644
        }
    };
    #[cfg(not(unix))]
    let mode = 0o100644;
    Ok(git2::IndexEntry {
        ctime: git2::IndexTime::new(0, 0),
        mtime: git2::IndexTime::new(0, 0),
        dev: 0,
        ino: 0,
        mode,
        uid: 0,
        gid: 0,
        file_size: 0,
        id: git2::Oid::zero(),
        flags: 0,
        flags_extended: 0,
        path: path.as_bytes().to_vec(),
    })
}

/// Stage or restore a single exact HEAD→worktree selection. The same selection
/// must independently be a complete index→worktree run (only old_start may
/// shift). This rejects already-staged and overlapping mixed changes.
/// Raw blob slices, never normalized request text, supply replacement bytes.
pub fn apply_change_block(
    root: &Path,
    path: &str,
    block: &GitChangeBlock,
    restore: bool,
) -> Result<()> {
    let scope = root.canonicalize().map_err(error)?;
    let repo = Repository::discover(&scope).map_err(error)?;
    let repo_root = repo
        .workdir()
        .ok_or("bare repository")?
        .canonicalize()
        .map_err(error)?;
    let root = repo_root.as_path();
    let full = literal(root, path)?;
    if !full.starts_with(&scope) {
        return Err("change block path is outside the declared workspace".into());
    }
    conversions(root, path)?;
    let index_path = repo.path().join("index");
    let lock_path = repo.path().join("index.lock");
    // Git's exclusive index lock serializes both operations with index writers.
    let mut lock_file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&lock_path)
        .map_err(|e| format!("cannot lock index: {e}"))?;
    let mut lock = Lock(lock_path, true);
    let index_bytes = index_snapshot(&index_path)?;
    let initial_bytes = match &index_bytes {
        Some(bytes) => {
            lock_file
                .set_permissions(fs::metadata(&index_path).map_err(error)?.permissions())
                .map_err(error)?;
            bytes.clone()
        }
        None => empty_index(root, repo.path())?,
    };
    lock_file.write_all(&initial_bytes).map_err(error)?;
    drop(lock_file);
    let mut index = git2::Index::open(&lock.0).map_err(error)?;
    if index.has_conflicts() {
        return Err("resolve index conflicts first".into());
    }
    let indexed = index.get_path(Path::new(path), 0);
    let untracked = indexed.is_none();
    if untracked && restore {
        return Err("restore refuses untracked files".into());
    }
    let mut entry = match indexed {
        Some(entry) => entry,
        None => new_entry(path, &full)?,
    };
    if !matches!(entry.mode, 0o100644 | 0o100755) {
        return Err("unsupported index mode".into());
    }
    if entry.flags & 0x8000 != 0 || entry.flags_extended != 0 {
        return Err(
            "assume-unchanged, skip-worktree, and intent-to-add entries are unsupported"
                .into(),
        );
    }
    let base = if untracked {
        vec![]
    } else {
        blob(&repo, entry.id)?
    };
    text(&base)?;
    let head_id = head(&repo)?;
    let old = if let Some(oid) = head_id {
        let tree = repo
            .find_commit(oid)
            .map_err(error)?
            .tree()
            .map_err(error)?;
        match tree.get_path(Path::new(path)) {
            Ok(e) if matches!(e.filemode(), 0o100644 | 0o100755) => {
                if untracked {
                    return Err("selection overlaps a staged deletion".into());
                }
                if e.filemode() as u32 != entry.mode {
                    return Err("selection has an unsupported staged mode change".into());
                }
                blob(&repo, e.id())?
            }
            Ok(_) => return Err("unsupported HEAD mode".into()),
            Err(e) if e.code() == git2::ErrorCode::NotFound => vec![],
            Err(e) => return Err(error(e)),
        }
    } else {
        vec![]
    };
    text(&old)?;
    let work = read_work(&full)?;
    let working = work.as_deref().unwrap_or_default();
    if untracked
        && (work.is_none()
            || block.old_start != 0
            || block.new_start != 0
            || !block.old_lines.is_empty()
            || block.new_lines.len() != lines(working).len())
    {
        return Err("untracked staging requires the entire exact addition block".into());
    }
    if !blocks(&old, working)?.iter().any(|b| b == block) {
        return Err("stale selection: not an exact HEAD-to-worktree change block".into());
    }
    let candidates: Vec<_> = blocks(&base, working)?
        .into_iter()
        .filter(|b| {
            b.new_start == block.new_start
                && b.old_lines == block.old_lines
                && b.new_lines == block.new_lines
        })
        .collect();
    if candidates.len() != 1 {
        return Err("selection is staged-only or overlaps staged changes".into());
    }
    let selected = &candidates[0];
    // Normalization hides CRLF/EOF differences; a staged byte-level change in
    // the selected old range is still overlap, not permission to overwrite it.
    let head_lines = lines(&old);
    let index_lines = lines(&base);
    if head_lines[block.old_start..block.old_start + block.old_lines.len()]
        != index_lines[selected.old_start..selected.old_start + selected.old_lines.len()]
    {
        return Err("selection overlaps staged newline/content changes".into());
    }
    let target = if restore {
        let raw = lines(&base);
        splice(
            working,
            selected.new_start,
            selected.new_lines.len(),
            &raw[selected.old_start..selected.old_start + selected.old_lines.len()],
        )?
    } else {
        let raw = lines(working);
        splice(
            &base,
            selected.old_start,
            selected.old_lines.len(),
            &raw[selected.new_start..selected.new_start + selected.new_lines.len()],
        )?
    };
    // Prepare before revalidation; never mutate using request-provided bytes.
    let target_oid = if restore {
        None
    } else {
        Some(repo.blob(&target).map_err(error)?)
    };
    if literal(root, path)? != full
        || read_work(&full)? != work
        || index_snapshot(&index_path)? != index_bytes
        || head(&repo)? != head_id
    {
        return Err(
            "repository changed during partial operation; refresh and retry".into(),
        );
    }
    conversions(root, path)?;
    if restore {
        // Exclusive same-directory temporary + atomic replacement keeps readers
        // from observing partially written text. Keep original executable bits.
        let temp = Lock(
            full.with_file_name(format!(".neoism-block-{}", uuid::Uuid::new_v4())),
            true,
        );
        let mut f = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp.0)
            .map_err(error)?;
        if let Ok(meta) = fs::metadata(&full) {
            f.set_permissions(meta.permissions()).map_err(error)?;
        }
        #[cfg(unix)]
        if work.is_none() {
            use std::os::unix::fs::PermissionsExt;
            f.set_permissions(fs::Permissions::from_mode(entry.mode & 0o777))
                .map_err(error)?;
        }
        f.write_all(&target).map_err(error)?;
        f.sync_all().map_err(error)?;
        drop(f);
        if read_work(&full)? != work
            || index_snapshot(&index_path)? != index_bytes
            || head(&repo)? != head_id
        {
            return Err("repository changed before restore".into());
        }
        literal(root, path)?;
        fs::rename(&temp.0, &full).map_err(error)?;
    } else {
        entry.id = target_oid.unwrap();
        entry.file_size = target.len() as u32;
        // Zero stat cache: never incorrectly report a partially staged file clean.
        entry.mtime = git2::IndexTime::new(0, 0);
        entry.ctime = git2::IndexTime::new(0, 0);
        if work.is_none() && target.is_empty() {
            index.remove_path(Path::new(path)).map_err(error)?;
        } else {
            index.add(&entry).map_err(error)?;
        }
        index.write().map_err(error)?;
        if read_work(&full)? != work
            || index_snapshot(&index_path)? != index_bytes
            || head(&repo)? != head_id
        {
            return Err("repository changed before stage".into());
        }
        if untracked && new_entry(path, &literal(root, path)?)?.mode != entry.mode {
            return Err("file mode changed before stage".into());
        }
        fs::rename(&lock.0, &index_path).map_err(error)?;
        lock.1 = false;
    }
    Ok(())
}
