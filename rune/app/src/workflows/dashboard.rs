//! Discover candidate directories only. Agent owns parsing, exclusions,
//! duplicate IDs, persisted activation state and revision pins in every project.
use super::{Catalog, Diagnostic, Reply, scoped_request};

pub(super) async fn append(catalog: &mut Catalog, roots: Vec<String>, base: (url::Url, Option<String>)) {
    #[cfg(unix)]
    if !roots.is_empty() {
        let projects = tokio::task::spawn_blocking(move || local::candidates(roots)).await.unwrap_or_default();
        for root in projects {
            match scoped_request(base.clone(), Some(&root), None, None).await {
                Ok(Reply::Catalog(mut project)) => {
                    catalog.diagnostics.append(&mut project.diagnostics);
                    for mut row in project.workflows {
                        if catalog.workflows.len() >= 2048 { return; }
                        row.project = Some(root.clone());
                        catalog.workflows.push(row);
                    }
                }
                Err(message) => catalog.diagnostics.push(Diagnostic { source_path: root, message }),
                _ => unreachable!(),
            }
        }
    }
    #[cfg(not(unix))]
    let _ = (catalog, roots, base);
}

#[cfg(unix)]
mod local {
    use std::{collections::HashSet, ffi::CString, fs::File,
        os::{fd::{AsRawFd, FromRawFd}, unix::fs::MetadataExt}, path::{Component, Path}};

    // Pin each component, including the project root, so replacing a checked
    // directory with a symlink can't redirect the next open or enumeration.
    fn child(parent: &File, name: &str, directory: bool) -> Option<File> {
        if name.is_empty() || matches!(name, "." | "..") || name.contains('/') {
            return None;
        }
        let name = CString::new(name).ok()?;
        let mut flags = libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK | libc::O_NOCTTY;
        if directory {
            flags |= libc::O_DIRECTORY;
        }
        // SAFETY: both arguments live through openat; only a new owned fd is wrapped.
        let fd = unsafe { libc::openat(parent.as_raw_fd(), name.as_ptr(), flags) };
        (fd >= 0).then(|| unsafe { File::from_raw_fd(fd) })
    }

    fn workspace(root: &Path) -> Option<File> {
        if !root.is_absolute() || root.parent().is_none() || root.as_os_str().len() > 4096 {
            return None;
        }
        let mut dir = File::open("/").ok()?;
        for part in root.components().skip(1) {
            let Component::Normal(name) = part else { return None };
            dir = child(&dir, name.to_str()?, true)?;
        }
        Some(dir)
    }

    pub(super) fn candidates(roots: Vec<String>) -> Vec<String> {
        let mut seen = HashSet::new();
        roots.into_iter().take(512).filter(|root| {
            let Some(dir) = workspace(Path::new(root)) else { return false };
            let Ok(meta) = dir.metadata() else { return false };
            seen.insert((meta.dev(), meta.ino())) && [".neoism", ".agent"].iter().any(|config| {
                let Some(base) = child(&dir, config, true) else { return false };
                ["workflow", "workflows"].iter().any(|name| child(&base, name, true).is_some())
            })
        }).collect()
    }

    #[test]
    fn candidates_are_unique_and_do_not_follow_links() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let dir = root.join(".agent/workflow");
        std::fs::create_dir_all(&dir).unwrap();
        let linked = root.join("alias");
        std::os::unix::fs::symlink(&root, &linked).unwrap();
        let project = root.to_str().unwrap().to_owned();
        assert_eq!(candidates(vec![linked.display().to_string(), project.clone(), project.clone()]), vec![project]);
    }
}