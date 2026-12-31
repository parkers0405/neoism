//! Async handlers for [`FilesClientMessage`].
//!
//! Workspace root is resolved from `NEOISM_WORKSPACE_ROOT`, falling back to
//! the daemon's current working directory. Every incoming path is treated as
//! workspace-relative and validated against traversal:
//!
//! * absolute paths are rejected,
//! * any `..` component is rejected,
//! * Windows-style prefixes / root-dir components (e.g. `\`) are rejected.
//!
//! Rejections produce a `FilesServerMessage::Error` instead of touching the
//! filesystem.

use std::path::{Component, Path, PathBuf};

use futures::{stream, StreamExt};
use neoism_protocol::files::{
    DirEntry, FileLocationDescriptor, FileLocationKind, FilesClientMessage,
    FilesServerMessage, TreeEntry,
};
use tokio::fs;
use walkdir::WalkDir;

/// Resolve the workspace root from `NEOISM_WORKSPACE_ROOT` or CWD.
pub fn workspace_root() -> PathBuf {
    if let Ok(root) = std::env::var("NEOISM_WORKSPACE_ROOT") {
        if !root.is_empty() {
            return PathBuf::from(root);
        }
    }
    let cwd = std::env::current_dir()
        .unwrap_or_else(|_| dirs::home_dir().unwrap_or_else(|| PathBuf::from(".")));
    desktop_default_root(cwd, dirs::home_dir(), cfg!(target_os = "macos"))
}

// Finder/launchd's cwd is launch machinery, not an explicit project choice.
// An explicit NEOISM_WORKSPACE_ROOT above always wins, including `/`.
fn desktop_default_root(cwd: PathBuf, home: Option<PathBuf>, macos: bool) -> PathBuf {
    if macos && (cwd == Path::new("/") || cwd.to_string_lossy().to_ascii_lowercase().contains(".app/contents")) {
        return home.unwrap_or(cwd);
    }
    cwd
}

#[cfg(test)]
mod desktop_default_tests {
    use super::*;
    #[test]
    fn finder_default_is_home_but_project_and_other_platform_roots_survive() {
        let home = Some(PathBuf::from("/Users/person"));
        for cwd in ["/", "/Applications/Neoism.app/Contents/MacOS"] {
            assert_eq!(desktop_default_root(cwd.into(), home.clone(), true), PathBuf::from("/Users/person"));
        }
        assert_eq!(desktop_default_root("/project".into(), home.clone(), true), PathBuf::from("/project"));
        assert_eq!(desktop_default_root("/".into(), home, false), PathBuf::from("/"));
    }
}

/// Validate `path` is a safe workspace-relative path and return its
/// fully-resolved absolute form rooted under `root`.
///
/// Returns `Err(reason)` if the path is absolute, contains `..`, or contains
/// any other non-normal component (root dir, prefix). The empty string maps
/// to `root` itself (useful for listing the workspace root).
pub fn resolve_path(root: &Path, path: &str) -> Result<PathBuf, String> {
    let candidate = Path::new(path);
    if candidate.is_absolute() {
        // Tolerate an absolute path that already sits INSIDE `root`. Some
        // clients (the web file tree) hand back absolute tree paths, and a
        // root/subdir mismatch otherwise surfaced as "absolute paths not
        // allowed" file-open failures. This stays confined to `root` — a
        // path with any `..` component, or one outside the root, is still
        // rejected, so it grants no traversal the relative form wouldn't.
        let has_parent = candidate
            .components()
            .any(|c| matches!(c, Component::ParentDir));
        if !has_parent && candidate.starts_with(root) {
            return Ok(candidate.to_path_buf());
        }
        return Err(format!("absolute paths are not allowed: {path}"));
    }
    for component in candidate.components() {
        match component {
            Component::Normal(_) | Component::CurDir => {}
            Component::ParentDir => {
                return Err(format!("path traversal (`..`) is not allowed: {path}"));
            }
            Component::Prefix(_) | Component::RootDir => {
                return Err(format!("invalid path component in: {path}"));
            }
        }
    }
    Ok(root.join(candidate))
}

/// Produce the exact lexical path a recursively expanded native HOST tree
/// uses, without leaking canonicalize()'s symlink target/verbatim prefix into
/// document IDs. Incoming Windows wire paths may contain `/`; rebuilding one
/// component at a time yields the same separators as the host's tree joins.
fn listing_identity_path(root: &Path, path: &str) -> Result<PathBuf, String> {
    let lexical = resolve_path(root, path)?;
    Ok(lexical
        .strip_prefix(root)
        .map(|relative| {
            relative
                .components()
                .fold(root.to_path_buf(), |mut path, part| {
                    path.push(part.as_os_str());
                    path
                })
        })
        .unwrap_or(lexical))
}

/// Resolve an existing path and reject symlink escapes as well as lexical
/// traversal. Read/list/stat calls use this stricter form so a symlink inside
/// a shared workspace cannot expose an arbitrary host image or document.
pub fn resolve_existing_path(root: &Path, path: &str) -> Result<PathBuf, String> {
    let candidate = resolve_path(root, path)?;
    let canonical_root = root
        .canonicalize()
        .map_err(|e| format!("canonicalize workspace root: {e}"))?;
    let canonical = candidate
        .canonicalize()
        .map_err(|e| format!("canonicalize {path}: {e}"))?;
    if !canonical.starts_with(&canonical_root) {
        return Err(format!("path escapes workspace through a symlink: {path}"));
    }
    Ok(canonical)
}

fn err(msg: impl Into<String>) -> Vec<FilesServerMessage> {
    vec![FilesServerMessage::Error {
        message: msg.into(),
    }]
}

/// Dispatch a single client files message.
pub async fn handle(msg: FilesClientMessage) -> Vec<FilesServerMessage> {
    let root = workspace_root();
    handle_with_root(&root, msg).await
}

/// Dispatch a single client files message against an explicit workspace root.
/// Production entry point: renames must share the CRDT document/disk gate.
pub async fn handle_with_hub(
    root: &Path,
    msg: FilesClientMessage,
    hub: &crate::crdt::sync::CrdtSyncHub,
) -> Vec<FilesServerMessage> {
    if let FilesClientMessage::Rename { from, to } = msg {
        let src = match listing_identity_path(root, &from) {
            Ok(path) => path,
            Err(error) => return err(error),
        };
        let dst = match listing_identity_path(root, &to) {
            Ok(path) => path,
            Err(error) => return err(error),
        };
        let hub = hub.clone();
        return match tokio::task::spawn_blocking(move || hub.guarded_rename(&src, &dst)).await {
            Ok(Ok(())) => vec![FilesServerMessage::Renamed { from, to }],
            Ok(Err(error)) => err(format!("rename {from} -> {to}: {error}")),
            Err(error) => err(format!("rename worker failed: {error}")),
        };
    }
    handle_with_root(root, msg).await
}

/// Files-only dispatch for callers without an authoritative document hub.
pub async fn handle_with_root(
    root: &Path,
    msg: FilesClientMessage,
) -> Vec<FilesServerMessage> {
    match msg {
        FilesClientMessage::ListBrowserLocations => {
            vec![FilesServerMessage::BrowserLocations {
                locations: browser_locations(root),
            }]
        }
        FilesClientMessage::BrowserListDir { path } => browser_list_dir(root, path).await,
        FilesClientMessage::BrowserStat { path } => browser_stat(root, path).await,
        FilesClientMessage::BrowserReadFile { path } => {
            browser_read_file(root, path).await
        }
        FilesClientMessage::ListDir { path } => list_dir(root, path).await,
        FilesClientMessage::Stat { path } => stat(root, path).await,
        FilesClientMessage::ReadFile { path } => read_file(root, path).await,
        FilesClientMessage::WriteFile { path, bytes } => {
            write_file(root, path, bytes).await
        }
        FilesClientMessage::WalkTree { path, max_depth } => {
            walk_tree(root, path, max_depth).await
        }
        FilesClientMessage::CreateFile { dir, name } => {
            create_file(root, dir, name).await
        }
        FilesClientMessage::CreateDir { dir, name } => create_dir(root, dir, name).await,
        FilesClientMessage::Rename { from, to } => rename(root, from, to).await,
        FilesClientMessage::Delete { path } => delete(root, path).await,
        FilesClientMessage::DeleteSkill { path, original } => match delete_skill(root, &path, &original).await {
            Ok(()) => vec![FilesServerMessage::Deleted { path, was_dir: false }],
            Err(e) => err(e.to_string()),
        },
        FilesClientMessage::ReadShellHistory { max_entries } => {
            read_shell_history(max_entries.unwrap_or(500) as usize).await
        }
    }
}

fn canonical_location(
    kind: FileLocationKind,
    label: &str,
    path: Option<PathBuf>,
) -> Option<FileLocationDescriptor> {
    let path = path?.canonicalize().ok()?;
    if !path.is_dir() {
        return None;
    }
    Some(FileLocationDescriptor {
        kind,
        label: label.to_string(),
        path: path.to_string_lossy().into_owned(),
    })
}

fn browser_locations(root: &Path) -> Vec<FileLocationDescriptor> {
    browser_locations_from([
        (
            FileLocationKind::Workspace,
            "Workspace",
            Some(root.to_path_buf()),
        ),
        (FileLocationKind::Home, "Home", dirs::home_dir()),
        (
            FileLocationKind::Documents,
            "Documents",
            dirs::document_dir(),
        ),
        (
            FileLocationKind::Downloads,
            "Downloads",
            dirs::download_dir(),
        ),
        (FileLocationKind::Pictures, "Pictures", dirs::picture_dir()),
    ])
}

fn browser_locations_from<const N: usize>(
    candidates: [(FileLocationKind, &str, Option<PathBuf>); N],
) -> Vec<FileLocationDescriptor> {
    let mut locations = Vec::new();
    for location in candidates
        .into_iter()
        .filter_map(|(kind, label, path)| canonical_location(kind, label, path))
    {
        locations.push(location);
    }
    locations
}

fn resolve_browser_path(root: &Path, requested: &str) -> Result<PathBuf, String> {
    let roots = browser_locations(root)
        .into_iter()
        .map(|location| PathBuf::from(location.path))
        .collect::<Vec<_>>();
    resolve_browser_path_against(requested, &roots)
}

fn resolve_browser_path_against(
    requested: &str,
    allowed_roots: &[PathBuf],
) -> Result<PathBuf, String> {
    let requested_path = Path::new(requested);
    if !requested_path.is_absolute()
        || requested_path
            .components()
            .any(|component| matches!(component, Component::ParentDir))
    {
        return Err("Invalid picker path".into());
    }
    let canonical = requested_path
        .canonicalize()
        .map_err(|_| "That location is unavailable".to_string())?;
    if allowed_roots.iter().any(|root| canonical.starts_with(root)) {
        Ok(canonical)
    } else {
        Err("That location is outside the allowed picker roots".into())
    }
}

async fn browser_list_dir(root: &Path, path: String) -> Vec<FilesServerMessage> {
    let resolved = match resolve_browser_path(root, &path) {
        Ok(path) if path.is_dir() => path,
        Ok(_) => return err("That location is not a folder"),
        Err(error) => return err(error),
    };
    let mut read = match fs::read_dir(&resolved).await {
        Ok(read) => read,
        Err(_) => return err("Could not open that folder"),
    };
    let mut entries = Vec::new();
    while let Ok(Some(entry)) = read.next_entry().await {
        let Ok(metadata) = entry.metadata().await else {
            continue;
        };
        entries.push(DirEntry {
            host_path: Some(entry.path().to_string_lossy().into_owned()),
            name: entry.file_name().to_string_lossy().into_owned(),
            is_dir: metadata.is_dir(),
            size: metadata.is_file().then(|| metadata.len()),
            icon: None,
        });
    }
    entries.sort_by(|a, b| a.name.cmp(&b.name));
    vec![FilesServerMessage::DirListing { path, entries }]
}

async fn browser_stat(root: &Path, path: String) -> Vec<FilesServerMessage> {
    let resolved = match resolve_browser_path(root, &path) {
        Ok(path) => path,
        Err(error) => return err(error),
    };
    match fs::metadata(&resolved).await {
        Ok(metadata) => vec![FilesServerMessage::Stat {
            path,
            entry: DirEntry {
                host_path: Some(resolved.to_string_lossy().into_owned()),
                name: resolved
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned(),
                is_dir: metadata.is_dir(),
                size: metadata.is_file().then(|| metadata.len()),
                icon: None,
            },
        }],
        Err(_) => err("Could not inspect that file"),
    }
}

async fn browser_read_file(root: &Path, path: String) -> Vec<FilesServerMessage> {
    let resolved = match resolve_browser_path(root, &path) {
        Ok(path) if path.is_file() => path,
        Ok(_) => return err("That selection is not a file"),
        Err(error) => return err(error),
    };
    match fs::read(&resolved).await {
        Ok(bytes) => vec![FilesServerMessage::FileContent { path, bytes }],
        Err(_) => err("Could not read that file"),
    }
}

/// Read the daemon user's shell history for the web composer's
/// ArrowUp recall — desktop parity, where the composer loads
/// `~/.zsh_history` directly. Zsh extended-format lines
/// (`: <ts>:<dur>;cmd`) are stripped to the bare command. On Windows
/// the PowerShell PSReadLine history (plain lines) is read instead.
async fn read_shell_history(max_entries: usize) -> Vec<FilesServerMessage> {
    let result = tokio::task::spawn_blocking(move || {
        let home = std::env::var_os("HOME")
            .map(std::path::PathBuf::from)
            .or_else(dirs::home_dir)?;
        #[cfg_attr(not(windows), allow(unused_mut))]
        let mut candidates = vec![
            std::env::var_os("HISTFILE").map(std::path::PathBuf::from),
            std::env::var_os("ZDOTDIR").filter(|dir| !dir.is_empty())
                .map(|dir| std::path::PathBuf::from(dir).join(".zsh_history")),
            Some(home.join(".zsh_history")),
            Some(home.join(".bash_history")),
        ];
        #[cfg(windows)]
        candidates.push(dirs::data_dir().map(|appdata| {
            appdata
                .join("Microsoft")
                .join("Windows")
                .join("PowerShell")
                .join("PSReadLine")
                .join("ConsoleHost_history.txt")
        }));
        for path in candidates.into_iter().flatten() {
            let Ok(bytes) = std::fs::read(&path) else {
                continue;
            };
            let text = String::from_utf8_lossy(&bytes);
            let mut entries: Vec<String> = Vec::new();
            for line in text.lines() {
                // Zsh extended history: `: 1700000000:0;the command`.
                let command = if let Some(rest) = line.strip_prefix(": ") {
                    match rest.split_once(';') {
                        Some((_meta, cmd)) => cmd,
                        None => continue,
                    }
                } else {
                    line
                };
                // Bash stores continuations with a trailing `\`; on Windows
                // a trailing backslash is a real path char (PSReadLine
                // continues with a backtick), so don't strip it there.
                #[cfg(not(windows))]
                let command = command.trim_end_matches('\\');
                let command = command.trim();
                if command.is_empty() {
                    continue;
                }
                // Collapse consecutive duplicates like shells do.
                if entries.last().map(String::as_str) != Some(command) {
                    entries.push(command.to_string());
                }
            }
            let start = entries.len().saturating_sub(max_entries.max(1));
            return Some(entries.split_off(start));
        }
        None
    })
    .await;
    match result {
        Ok(Some(entries)) => vec![FilesServerMessage::ShellHistory { entries }],
        Ok(None) => vec![FilesServerMessage::ShellHistory {
            entries: Vec::new(),
        }],
        Err(e) => err(format!("shell history read failed: {e}")),
    }
}

fn join_rel(dir: &str, name: &str) -> String {
    if dir.is_empty() {
        name.to_string()
    } else if dir.ends_with('/') {
        format!("{dir}{name}")
    } else {
        format!("{dir}/{name}")
    }
}

fn validate_name(name: &str) -> Result<(), String> {
    if name.is_empty() {
        return Err("name cannot be empty".into());
    }
    if name.contains('\0') {
        return Err("name contains nul byte".into());
    }
    Ok(())
}

async fn create_file(root: &Path, dir: String, name: String) -> Vec<FilesServerMessage> {
    if let Err(e) = validate_name(&name) {
        return err(e);
    }
    let rel = join_rel(&dir, &name);
    let resolved = match resolve_path(root, &rel) {
        Ok(p) => p,
        Err(e) => return err(e),
    };
    if let Some(parent) = resolved.parent() {
        if !parent.as_os_str().is_empty() {
            if let Err(e) = fs::create_dir_all(parent).await {
                return err(format!("create_dir_all {rel}: {e}"));
            }
        }
    }
    match fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&resolved)
        .await
    {
        Ok(_) => vec![FilesServerMessage::FileCreated {
            path: rel,
            is_dir: false,
        }],
        Err(e) => err(format!("create_file {rel}: {e}")),
    }
}

async fn create_dir(root: &Path, dir: String, name: String) -> Vec<FilesServerMessage> {
    if let Err(e) = validate_name(&name) {
        return err(e);
    }
    let rel = join_rel(&dir, &name);
    let resolved = match resolve_path(root, &rel) {
        Ok(p) => p,
        Err(e) => return err(e),
    };
    match fs::create_dir_all(&resolved).await {
        Ok(()) => vec![FilesServerMessage::FileCreated {
            path: rel,
            is_dir: true,
        }],
        Err(e) => err(format!("create_dir {rel}: {e}")),
    }
}

async fn rename(root: &Path, from: String, to: String) -> Vec<FilesServerMessage> {
    let src = match resolve_path(root, &from) {
        Ok(p) => p,
        Err(e) => return err(e),
    };
    let dst = match resolve_path(root, &to) {
        Ok(p) => p,
        Err(e) => return err(e),
    };
    if let Some(parent) = dst.parent() {
        if !parent.as_os_str().is_empty() {
            if let Err(e) = fs::create_dir_all(parent).await {
                return err(format!("create_dir_all {to}: {e}"));
            }
        }
    }
    match fs::rename(&src, &dst).await {
        Ok(()) => vec![FilesServerMessage::Renamed { from, to }],
        Err(e) => err(format!("rename {from} -> {to}: {e}")),
    }
}

async fn delete_skill(root: &Path, rel: &str, original: &str) -> std::io::Result<()> {
    use std::io::Error;
    let mut parts = rel.split('/');
    if !matches!(parts.next(), Some(".neoism" | ".agents" | ".agent"))
        || parts.next() != Some("skills")
        || !parts.next().is_some_and(|s| !matches!(s, "" | "." | "..") && !s.contains(['\\', ':']))
        || parts.next() != Some("SKILL.md") || parts.next().is_some()
    {
        return Err(Error::other("Outside workspace skills folders."));
    }
    let path = fs::canonicalize(root).await?.join(rel);
    if fs::canonicalize(&path).await? != path || !fs::symlink_metadata(&path).await?.is_file() {
        return Err(Error::other("Cannot delete a linked skill or directory."));
    }
    if fs::read_to_string(&path).await? != original {
        return Err(Error::other("The skill changed on disk. Reopen it before deleting."));
    }
    fs::remove_file(path).await
}

#[tokio::test]
async fn delete_skill_only_removes_unchanged_document() -> std::io::Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let rel = ".agents/skills/review/SKILL.md";
    let path = root.join(rel);
    let notes = path.with_file_name("notes.md");
    fs::create_dir_all(path.parent().unwrap()).await?;
    fs::write(&notes, "keep").await?;
    fs::write(&path, "current").await?;
    assert!(delete_skill(root, rel, "old").await.is_err());
    assert!(delete_skill(root, ".agents/skills/review/notes.md", "keep").await.is_err());
    delete_skill(root, rel, "current").await?;
    assert!(!path.exists());
    #[cfg(unix)] {
        std::os::unix::fs::symlink(&notes, &path)?;
        assert!(delete_skill(root, rel, "keep").await.is_err());
        fs::remove_file(&path).await?;
    }
    fs::create_dir(&path).await?;
    assert!(delete_skill(root, rel, "").await.is_err());
    assert!(path.is_dir());
    assert_eq!(fs::read_to_string(notes).await?, "keep");
    Ok(())
}

async fn delete(root: &Path, rel: String) -> Vec<FilesServerMessage> {
    let resolved = match resolve_path(root, &rel) {
        Ok(p) => p,
        Err(e) => return err(e),
    };
    let was_dir = match fs::metadata(&resolved).await {
        Ok(md) => md.is_dir(),
        Err(e) => return err(format!("delete {rel}: {e}")),
    };
    let result = if was_dir {
        fs::remove_dir_all(&resolved).await
    } else {
        fs::remove_file(&resolved).await
    };
    match result {
        Ok(()) => vec![FilesServerMessage::Deleted { path: rel, was_dir }],
        Err(e) => err(format!("delete {rel}: {e}")),
    }
}

/// Materialize only an explicitly advertised, absent vault on a valid first
/// top-level create. Do not turn arbitrary missing workspace roots into writable
/// directories, or create anything for reads, writes, or invalid child paths.
pub(crate) async fn create_uncreated_notes_root(
    root: Option<&str>,
    message: &FilesClientMessage,
    advertised_roots: impl IntoIterator<Item = PathBuf>,
) -> Result<Option<PathBuf>, String> {
    let (FilesClientMessage::CreateFile { dir, name }
    | FilesClientMessage::CreateDir { dir, name }) = message
    else {
        return Ok(None);
    };
    let Some(root) = root.map(Path::new) else {
        return Ok(None);
    };
    if !dir.is_empty()
        || !root.is_absolute()
        || !matches!(root.try_exists(), Ok(false))
        || !advertised_roots
            .into_iter()
            .any(|advertised| advertised == root)
    {
        return Ok(None);
    }
    validate_name(name)?;
    if name.contains(['/', '\\'])
        || !matches!(
            Path::new(name).components().next(),
            Some(Component::Normal(_))
        )
        || Path::new(name).components().count() != 1
        || root
            .components()
            .any(|part| matches!(part, Component::ParentDir))
    {
        return Err("first notes creation requires a single child name".into());
    }
    resolve_path(root, name)?;

    // Resolve the existing ancestor before creating the missing suffix. In
    // particular, try_exists alone would mistake a dangling symlink for an
    // absent vault. Never follow one while materializing the vault.
    let mut ancestor = root;
    let mut suffix = Vec::new();
    loop {
        match std::fs::symlink_metadata(ancestor) {
            Ok(metadata) => {
                if !metadata.is_dir() && !metadata.file_type().is_symlink() {
                    return Err("notes vault ancestor is not a directory".into());
                }
                break;
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                suffix.push(ancestor.file_name().ok_or("invalid notes vault root")?);
                ancestor = ancestor.parent().ok_or("invalid notes vault parent")?;
            }
            Err(error) => return Err(format!("resolve notes vault: {error}")),
        }
    }
    let mut canonical = crate::path::canonicalize(ancestor)
        .map_err(|error| format!("resolve notes vault ancestor: {error}"))?;
    if !canonical.is_dir() {
        return Err("notes vault ancestor is not a directory".into());
    }
    for component in suffix.into_iter().rev() {
        canonical.push(component);
        // create_dir (not create_dir_all) refuses a symlink inserted into the
        // missing suffix. Concurrent legitimate first creates remain valid.
        match fs::create_dir(&canonical).await {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                let metadata = std::fs::symlink_metadata(&canonical)
                    .map_err(|error| format!("stat notes vault: {error}"))?;
                if !metadata.is_dir() || metadata.file_type().is_symlink() {
                    return Err("notes vault creation encountered a non-directory".into());
                }
            }
            Err(error) => return Err(format!("create notes vault: {error}")),
        }
    }
    crate::path::canonicalize(&canonical)
        .map(Some)
        .map_err(|error| format!("resolve created notes vault: {error}"))
}

/// A newly advertised default vault is deliberately created only on first
/// note creation. Browsing that exact root should show the empty notes state.
/// Arbitrary missing roots, nested reads and writes retain normal validation.
pub(crate) fn uncreated_notes_listing(
    root: Option<&str>,
    message: &FilesClientMessage,
    advertised_roots: impl IntoIterator<Item = PathBuf>,
) -> Option<FilesServerMessage> {
    let FilesClientMessage::ListDir { path } = message else {
        return None;
    };
    let root = Path::new(root?);
    // Notes tree requests use the absolute root to route replies to the right
    // sidebar. Permit that exact path, but never an absent child or traversal.
    if !path.is_empty() && (!Path::new(path).is_absolute() || Path::new(path) != root) {
        return None;
    }
    if !root.is_absolute() || !matches!(root.try_exists(), Ok(false)) {
        return None;
    }
    advertised_roots
        .into_iter()
        .any(|advertised| advertised == root)
        .then(|| FilesServerMessage::DirListing {
            path: path.clone(),
            entries: Vec::new(),
        })
}

async fn list_dir(root: &Path, rel: String) -> Vec<FilesServerMessage> {
    let resolved = match resolve_existing_path(root, &rel) {
        Ok(p) => p,
        Err(e) => return err(e),
    };

    let mut read_dir = match fs::read_dir(&resolved).await {
        Ok(rd) => rd,
        Err(e) => return err(format!("read_dir {rel}: {e}")),
    };

    let mut raw_entries = Vec::new();
    loop {
        match read_dir.next_entry().await {
            Ok(Some(entry)) => raw_entries.push(entry),
            Ok(None) => break,
            Err(e) => return err(format!("read_dir {rel}: {e}")),
        }
    }

    // Metadata used to be awaited serially for every child. A directory with
    // hundreds of entries therefore multiplied filesystem latency before a
    // joined client could paint even one row. Keep the wire contract (file
    // sizes are still populated), but resolve a bounded batch concurrently.
    const METADATA_CONCURRENCY: usize = 32;
    // Keep the advertised workspace root spelling, not canonicalize()'s
    // Windows verbatim prefix or a symlink target. This is the same path the
    // host tab uses for CRDT/presence; canonicalize above only authorizes I/O.
    let lexical_dir =
        listing_identity_path(root, &rel).expect("validated directory path");
    let lexical_dir = &lexical_dir;
    let mut entries = stream::iter(raw_entries)
        .map(|entry| async move {
            let name = entry.file_name().to_string_lossy().into_owned();
            let (is_dir, size) = match entry.metadata().await {
                Ok(md) => {
                    let is_dir = md.is_dir();
                    let size = md.is_file().then(|| md.len());
                    (is_dir, size)
                }
                Err(_) => (false, None),
            };
            // Markdown page icon, read HERE because the browser client
            // has no filesystem to read frontmatter from.
            let icon = if is_dir {
                None
            } else {
                markdown_frontmatter_icon(&entry.path()).await
            };
            DirEntry {
                host_path: Some(lexical_dir.join(&name).to_string_lossy().into_owned()),
                name,
                is_dir,
                size,
                icon,
            }
        })
        .buffer_unordered(METADATA_CONCURRENCY)
        .collect::<Vec<_>>()
        .await;

    entries.sort_by(|a, b| a.name.cmp(&b.name));
    vec![FilesServerMessage::DirListing { path: rel, entries }]
}

async fn stat(root: &Path, rel: String) -> Vec<FilesServerMessage> {
    let resolved = match resolve_existing_path(root, &rel) {
        Ok(p) => p,
        Err(e) => return err(e),
    };

    match fs::metadata(&resolved).await {
        Ok(md) => {
            let name = Path::new(&rel)
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .filter(|name| !name.is_empty())
                .unwrap_or_else(|| ".".into());
            let is_dir = md.is_dir();
            let size = if md.is_file() { Some(md.len()) } else { None };
            vec![FilesServerMessage::Stat {
                path: rel.clone(),
                entry: DirEntry {
                    host_path: listing_identity_path(root, &rel)
                        .ok()
                        .map(|path| path.to_string_lossy().into_owned()),
                    name,
                    is_dir,
                    size,
                    icon: None,
                },
            }]
        }
        Err(e) => err(format!("stat {rel}: {e}")),
    }
}

async fn read_file(root: &Path, rel: String) -> Vec<FilesServerMessage> {
    let resolved = match resolve_existing_path(root, &rel) {
        Ok(p) => p,
        Err(e) => return err(e),
    };
    match fs::read(&resolved).await {
        Ok(bytes) => vec![FilesServerMessage::FileContent { path: rel, bytes }],
        Err(e) => err(format!("read_file {rel}: {e}")),
    }
}

async fn write_file(root: &Path, rel: String, bytes: Vec<u8>) -> Vec<FilesServerMessage> {
    let resolved = match resolve_path(root, &rel) {
        Ok(p) => p,
        Err(e) => return err(e),
    };
    // Ensure the parent directory exists so we can create new files under
    // sub-paths without the caller doing it manually.
    if let Some(parent) = resolved.parent() {
        if !parent.as_os_str().is_empty() {
            if let Err(e) = fs::create_dir_all(parent).await {
                return err(format!("create_dir_all {rel}: {e}"));
            }
        }
    }
    let len = bytes.len();
    match fs::write(&resolved, &bytes).await {
        Ok(()) => vec![FilesServerMessage::FileWritten {
            path: rel,
            bytes_written: len,
        }],
        Err(e) => err(format!("write_file {rel}: {e}")),
    }
}

async fn walk_tree(
    root: &Path,
    rel: String,
    max_depth: Option<u32>,
) -> Vec<FilesServerMessage> {
    let resolved = match resolve_existing_path(root, &rel) {
        Ok(p) => p,
        Err(e) => return err(e),
    };

    let resolved_for_blocking = resolved.clone();
    let depth_cap = max_depth;
    let rel_for_blocking = rel.clone();

    // walkdir is sync; run it on the blocking pool so we don't stall the
    // tokio reactor on large trees.
    let result = tokio::task::spawn_blocking(move || {
        let mut walker = WalkDir::new(&resolved_for_blocking).min_depth(1);
        if let Some(d) = depth_cap {
            walker = walker.max_depth(d as usize);
        }
        let mut entries = Vec::new();
        for entry in walker {
            let entry = match entry {
                Ok(e) => e,
                Err(e) => return Err(format!("walk_tree {rel_for_blocking}: {e}")),
            };
            let rel_path = match entry.path().strip_prefix(&resolved_for_blocking) {
                Ok(p) => p.to_string_lossy().into_owned(),
                Err(_) => continue,
            };
            entries.push(TreeEntry {
                path: rel_path,
                is_dir: entry.file_type().is_dir(),
                depth: entry.depth() as u32,
            });
        }
        Ok(entries)
    })
    .await;

    match result {
        Ok(Ok(entries)) => vec![FilesServerMessage::TreeListing { path: rel, entries }],
        Ok(Err(e)) => err(e),
        Err(e) => err(format!("walk_tree {rel}: join error: {e}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn advertised_uncreated_notes_root_is_empty_without_creating_it() {
        let temporary = tempfile::tempdir().unwrap();
        let notes = temporary.path().join("Default");
        let root = notes.to_str();
        let list = FilesClientMessage::ListDir {
            path: String::new(),
        };
        let reply = uncreated_notes_listing(root, &list, [notes.clone()]);
        assert!(
            matches!(reply, Some(FilesServerMessage::DirListing { entries, .. }) if entries.is_empty())
        );
        assert!(!notes.exists(), "browsing must retain lazy vault creation");
        assert!(uncreated_notes_listing(root, &list, []).is_none());
        let absolute = FilesClientMessage::ListDir {
            path: notes.to_string_lossy().into_owned(),
        };
        assert!(matches!(
            uncreated_notes_listing(root, &absolute, [notes.clone()]),
            Some(FilesServerMessage::DirListing { path, entries })
                if Some(path.as_str()) == root && entries.is_empty()
        ));
        assert!(uncreated_notes_listing(root, &absolute, []).is_none());
        let unknown_root = temporary.path().join("Unknown");
        let unknown = FilesClientMessage::ListDir {
            path: unknown_root.to_string_lossy().into_owned(),
        };
        assert!(uncreated_notes_listing(unknown_root.to_str(), &unknown, [notes.clone()]).is_none());
        let absolute_child = FilesClientMessage::ListDir {
            path: notes.join("child").to_string_lossy().into_owned(),
        };
        assert!(uncreated_notes_listing(root, &absolute_child, [notes.clone()]).is_none());
        assert!(!notes.exists(), "absolute browsing must not create the vault");
        assert!(!unknown_root.exists());
        assert!(uncreated_notes_listing(
            root,
            &FilesClientMessage::ListDir {
                path: "child".into()
            },
            [notes.clone()]
        )
        .is_none());
        assert!(uncreated_notes_listing(
            root,
            &FilesClientMessage::WriteFile {
                path: "note.md".into(),
                bytes: vec![]
            },
            [notes.clone()]
        )
        .is_none());
        std::fs::write(&notes, "not a directory").unwrap();
        assert!(uncreated_notes_listing(root, &list, [notes.clone()]).is_none());
    }

    #[test]
    fn rejects_absolute_paths() {
        let root = PathBuf::from("/tmp/root");
        assert!(resolve_path(&root, "/etc/passwd").is_err());
    }

    #[test]
    fn rejects_parent_dir() {
        let root = PathBuf::from("/tmp/root");
        assert!(resolve_path(&root, "../etc/passwd").is_err());
        assert!(resolve_path(&root, "foo/../../bar").is_err());
    }

    #[test]
    fn accepts_normal_paths() {
        let root = PathBuf::from("/tmp/root");
        assert_eq!(
            resolve_path(&root, "src/lib.rs").unwrap(),
            PathBuf::from("/tmp/root/src/lib.rs")
        );
        // Empty path => root.
        assert_eq!(resolve_path(&root, "").unwrap(), PathBuf::from("/tmp/root"));
        // CurDir components are permitted.
        assert_eq!(
            resolve_path(&root, "./src").unwrap(),
            PathBuf::from("/tmp/root/./src")
        );
    }

    #[cfg(unix)]
    #[test]
    fn existing_path_rejects_symlink_escape() {
        use std::os::unix::fs::symlink;
        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(outside.path().join("secret.png"), b"secret").unwrap();
        symlink(outside.path(), root.path().join("pictures")).unwrap();
        assert!(resolve_existing_path(root.path(), "pictures/secret.png").is_err());
    }

    #[test]
    fn browser_locations_are_absolute_canonical_and_omit_missing_dirs() {
        let root = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let missing = home.path().join("Documents");
        let locations = browser_locations_from([
            (
                FileLocationKind::Workspace,
                "Workspace",
                Some(root.path().into()),
            ),
            (FileLocationKind::Home, "Home", Some(home.path().into())),
            (FileLocationKind::Documents, "Documents", Some(missing)),
        ]);
        assert_eq!(locations.len(), 2);
        assert!(locations
            .iter()
            .all(|location| Path::new(&location.path).is_absolute()));
        assert!(!locations
            .iter()
            .any(|location| location.label == "Documents"));
    }

    #[tokio::test]
    async fn advertised_home_and_documents_navigation_succeeds() {
        let home = tempfile::tempdir().unwrap();
        let documents = home.path().join("Documents");
        std::fs::create_dir(&documents).unwrap();
        std::fs::write(documents.join("photo.png"), b"png").unwrap();
        let roots = vec![
            home.path().canonicalize().unwrap(),
            documents.canonicalize().unwrap(),
        ];
        let resolved =
            resolve_browser_path_against(documents.to_str().unwrap(), &roots).unwrap();
        assert_eq!(resolved, documents.canonicalize().unwrap());
    }

    #[cfg(unix)]
    #[test]
    fn browser_allowed_roots_reject_outside_and_symlink_escapes() {
        use std::os::unix::fs::symlink;
        let allowed = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(outside.path().join("secret.png"), b"secret").unwrap();
        symlink(outside.path(), allowed.path().join("escape")).unwrap();
        let roots = vec![allowed.path().canonicalize().unwrap()];
        assert!(
            resolve_browser_path_against(outside.path().to_str().unwrap(), &roots)
                .is_err()
        );
        assert!(resolve_browser_path_against(
            allowed.path().join("escape/secret.png").to_str().unwrap(),
            &roots
        )
        .is_err());
        assert!(resolve_browser_path_against("Documents", &roots).is_err());
    }

    #[tokio::test]
    async fn stat_reports_real_file_metadata() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("notes").join("today.md");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, b"hello").unwrap();

        let out = stat(dir.path(), "notes/today.md".into()).await;
        match &out[..] {
            [FilesServerMessage::Stat { path, entry }] => {
                assert_eq!(path, "notes/today.md");
                assert_eq!(entry.name, "today.md");
                assert!(!entry.is_dir);
                assert_eq!(entry.size, Some(5));
            }
            other => panic!("unexpected stat response: {other:?}"),
        }
    }

    #[tokio::test]
    async fn stat_reports_directories_without_size() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("src")).unwrap();

        let out = stat(dir.path(), "src".into()).await;
        match &out[..] {
            [FilesServerMessage::Stat { path, entry }] => {
                assert_eq!(path, "src");
                assert_eq!(entry.name, "src");
                assert!(entry.is_dir);
                assert_eq!(entry.size, None);
            }
            other => panic!("unexpected stat response: {other:?}"),
        }
    }
}

/// The `icon:` value from a markdown file's YAML frontmatter, or `None`.
///
/// Mirrors `notes_sidebar::note_frontmatter_icon`,
/// which reads the file directly — fine on the desktop, a silent `None`
/// in a wasm client with no filesystem. Serving it from here is what lets
/// web notes rows and tabs show the same emoji the desktop does.
///
/// Only the first KB is read, and only the leading frontmatter block is
/// scanned, so this stays cheap enough to run per directory entry.
async fn markdown_frontmatter_icon(path: &Path) -> Option<String> {
    if path.extension().and_then(|ext| ext.to_str()) != Some("md") {
        return None;
    }
    let mut file = fs::File::open(path).await.ok()?;
    let mut buffer = vec![0u8; 1024];
    let read = {
        use tokio::io::AsyncReadExt;
        file.read(&mut buffer).await.ok()?
    };
    let head = String::from_utf8_lossy(&buffer[..read]).into_owned();
    let mut lines = head.lines();
    if lines.next().map(str::trim) != Some("---") {
        return None;
    }
    for line in lines.take(32) {
        if line.trim() == "---" {
            return None;
        }
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        if key.trim() != "icon" {
            continue;
        }
        let icon = value.trim().trim_matches(&['"', '\''][..]).trim();
        return (!icon.is_empty()).then(|| icon.to_string());
    }
    None
}

#[cfg(test)]
mod frontmatter_icon_tests {
    use super::*;

    #[tokio::test]
    async fn reads_icon_from_frontmatter() {
        let dir = tempfile::tempdir().unwrap();
        let note = dir.path().join("TASKS.md");
        tokio::fs::write(&note, "---\nicon: \u{1f525}\ncover: creation\n---\n# T\n")
            .await
            .unwrap();
        assert_eq!(
            markdown_frontmatter_icon(&note).await.as_deref(),
            Some("\u{1f525}")
        );
    }

    #[tokio::test]
    async fn non_markdown_and_iconless_files_are_none() {
        let dir = tempfile::tempdir().unwrap();
        let txt = dir.path().join("a.txt");
        tokio::fs::write(&txt, "---\nicon: x\n---\n").await.unwrap();
        assert!(markdown_frontmatter_icon(&txt).await.is_none());

        let plain = dir.path().join("b.md");
        tokio::fs::write(&plain, "# just a heading\n")
            .await
            .unwrap();
        assert!(markdown_frontmatter_icon(&plain).await.is_none());
    }
}
