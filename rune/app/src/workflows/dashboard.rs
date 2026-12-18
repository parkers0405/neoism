//! Discovery only. Project paths aren't daemon workspace IDs. Never register a
//! workspace or attach the current workspace's credentials to another project.
use super::Catalog;

pub(super) async fn append(
    catalog: &mut Catalog,
    roots: Vec<String>,
) {
    // The trusted local workflow catalog also requires Unix.
    #[cfg(unix)]
    if !roots.is_empty() {
        if let Ok(rows) = tokio::task::spawn_blocking(move || local::index(roots)).await {
            catalog.workflows.extend(rows);
        }
    }
    #[cfg(not(unix))]
    let _ = (catalog, roots);
}

#[cfg(unix)]
mod local {
    use super::super::{Definition, Model, Schedule, Workflow};
    use serde::Deserialize;
    use std::{
        collections::{BTreeMap, HashSet},
        ffi::{CStr, CString},
        fs::File,
        io::Read,
        os::{fd::{AsRawFd, FromRawFd, IntoRawFd}, unix::fs::MetadataExt},
        path::{Component, Path},
    };

    const MAX_SOURCE: usize = 128 * 1024;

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

    fn markdown_names(dir: &File) -> Vec<String> {
        let Ok(copy) = dir.try_clone() else { return Vec::new() };
        let mut names = Vec::new();
        // SAFETY: fdopendir takes ownership only on success. This private stream
        // is closed once; copy each name before readdir invalidates the entry.
        unsafe {
            let stream = libc::fdopendir(copy.as_raw_fd());
            if stream.is_null() { return names; }
            let _ = copy.into_raw_fd();
            for _ in 0..1024 {
                let entry = libc::readdir(stream);
                if entry.is_null() { break; }
                if (*entry).d_type != libc::DT_REG && (*entry).d_type != libc::DT_UNKNOWN { continue; }
                let Ok(name) = CStr::from_ptr((*entry).d_name.as_ptr()).to_str() else { continue };
                if Path::new(name).extension().is_some_and(|ext| ext == "md") {
                    names.push(name.to_owned());
                }
            }
            libc::closedir(stream);
        }
        names.sort_unstable();
        names
    }

    pub(super) fn index(roots: Vec<String>) -> Vec<Workflow> {
        let mut rows = Vec::new();
        let mut seen = HashSet::new();
        let mut remaining = 16 * 1024 * 1024usize;
        for root in roots.into_iter().take(512) {
            let path = Path::new(&root);
            let Some(dir) = workspace(path) else { continue };
            let Ok(meta) = dir.metadata() else { continue };
            if !seen.insert((meta.dev(), meta.ino())) { continue; }
            let mut project = BTreeMap::new();
            let mut count = 0;
            'configs: for config in [".neoism", ".agent"] {
                let Some(base) = child(&dir, config, true) else { continue };
                if !base.metadata().is_ok_and(|m| m.dev() == meta.dev()) { continue; }
                for folder in ["workflow", "workflows"] {
                    let Some(sources) = child(&base, folder, true) else { continue };
                    if !sources.metadata().is_ok_and(|m| m.dev() == meta.dev()) { continue; }
                    for name in markdown_names(&sources) {
                        if count >= 256 || remaining == 0 { break 'configs; }
                        count += 1;
                        let Some(file) = child(&sources, &name, false) else { continue };
                        let Ok(md) = file.metadata() else { continue };
                        if !md.is_file() || md.nlink() != 1 || md.dev() != meta.dev()
                            || md.len() > MAX_SOURCE.min(remaining) as u64 { continue; }
                        let mut raw = String::new();
                        remaining -= md.len() as usize;
                        if file.take(md.len() + 1).read_to_string(&mut raw).is_err()
                            || raw.len() as u64 != md.len() { continue; }
                        let source = path.join(config).join(folder).join(name);
                        let Some(row) = parse(&raw, &root, &source) else { continue };
                        // IDs are unique within a project, not across projects.
                        project.entry(row.definition.id.clone())
                            .and_modify(|row| *row = None).or_insert(Some(row));
                    }
                }
            }
            rows.extend(project.into_values().flatten().take(2048 - rows.len()));
            if remaining == 0 || rows.len() == 2048 { break; }
        }
        rows
    }

    #[derive(Deserialize)]
    struct Header {
        id: String,
        name: String,
        #[serde(default)]
        active: bool,
        action: Option<serde::de::IgnoredAny>,
        agent: Option<String>,
        skill: Option<String>,
        model: Option<Model>,
        directory: Option<String>,
        #[serde(with = "ScheduleHeader")]
        schedule: Schedule,
    }

    // Markdown may omit defaults that are always present on the wire.
    #[derive(Deserialize)]
    #[serde(remote = "Schedule", rename_all = "camelCase")]
    struct ScheduleHeader {
        #[serde(default = "once")]
        frequency: String,
        #[serde(default = "one")]
        interval: u32,
        #[serde(default = "utc")]
        timezone: String,
        cron: Option<String>,
        at: Option<String>,
        date: Option<String>,
        time: Option<String>,
        weekdays: Option<Vec<String>>,
        month_day: Option<u32>,
        minute: Option<u32>,
    }

    fn once() -> String { "once".into() }
    fn one() -> u32 { 1 }
    fn utc() -> String { "UTC".into() }

    fn parse(raw: &str, root: &str, source: &Path) -> Option<Workflow> {
        let mut lines = raw.lines();
        if lines.next()?.trim_end() != "---" { return None; }
        let mut yaml = String::new();
        loop {
            let line = lines.next()?;
            if line.trim_end() == "---" { break; }
            yaml.push_str(line);
            yaml.push('\n');
        }
        let h: Header = serde_yaml_ng::from_str(&yaml).ok()?;
        let prompt = lines.collect::<Vec<_>>().join("\n");
        if h.action.is_some() || h.name.trim().is_empty() || prompt.trim().is_empty()
            || h.id.is_empty() || !h.id.bytes().enumerate().all(|(i, b)| {
                b.is_ascii_lowercase() || b.is_ascii_digit() || (i > 0 && matches!(b, b'-' | b'_' | b'.'))
            }) { return None; }
        Some(Workflow {
            project: Some(root.to_owned()),
            last: None,
            definition: Definition {
                conversation: None,
                id: h.id, name: h.name, prompt: prompt.trim().to_owned(), schedule: h.schedule,
                directory: h.directory, agent: h.agent, skill: h.skill, model: h.model,
            },
            source_path: source.to_str()?.to_owned(),
            // Only the trusted reload knows persisted activation and revision.
            active: h.active,
            activation_id: None,
            can_activate: false,
            source_hash: None,
            source_origin: None,
        })
    }

    #[test]
    fn indexes_only_direct_unlinked_prompts_per_project() {
        use std::{fs, os::unix::fs::symlink};
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let dir = root.join(".neoism/workflows");
        fs::create_dir_all(&dir).unwrap();
        let markdown = "---\nid: check\nname: Check\nschedule: {frequency: daily}\n---\nReview\n";
        fs::write(dir.join("check.md"), markdown).unwrap();
        fs::write(root.join("outside.md"), markdown.replace("check", "outside")).unwrap();
        symlink(root.join("outside.md"), dir.join("linked.md")).unwrap();
        fs::write(root.join("other.md"), markdown.replace("check", "hard")).unwrap();
        fs::hard_link(root.join("other.md"), dir.join("hard.md")).unwrap();
        symlink(&dir, root.join(".neoism/workflow")).unwrap();
        fs::write(dir.join("action.md"), markdown.replace("id: check", "id: other\naction: {}")).unwrap();
        let project = root.to_str().unwrap().to_owned();
        let rows = index(vec![project.clone(), project.clone()]);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].project.as_ref(), Some(&project));
        assert_eq!(rows[0].definition.prompt, "Review");
        assert_eq!(rows[0].definition.schedule.interval, 1);
        assert!(!rows[0].can_activate);
        assert!(rows[0].source_hash.is_none());
    }
}