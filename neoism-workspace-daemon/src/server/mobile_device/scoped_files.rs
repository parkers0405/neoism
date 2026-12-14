//! Read-only Explorer dispatch. Filesystem operations are relative to opened
//! directory handles; resolving a pathname and checking it before opening is
//! insufficient when a local process can swap a component for a symlink.

use neoism_protocol::files::{DirEntry, FileLocationDescriptor, FileLocationKind, FilesServerMessage};
use serde::{Deserialize, Serialize};
use std::{ffi::OsStr, fs::{self, File}, io::{self, Read}, path::{Component, Path}, time::Duration};
use tokio::sync::Semaphore;

#[cfg(windows)]
mod windows;
#[cfg(windows)]
use windows as platform;

const MAX_PATH_BYTES: usize = 4096;
const MAX_FILE_BYTES: u64 = 256 * 1024;
const MAX_DIR_ENTRIES: usize = 2048;
const MAX_DIR_NAME_BYTES: usize = 128 * 1024;
static FILE_WORKERS: Semaphore = Semaphore::const_new(8);

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum FileScope {
    Directory { path: String },
    System { path: String },
}

impl FileScope {
    pub(super) fn workspace_default(root: &Path) -> Option<Self> {
        let scope = Self::Directory { path: root.to_str()?.to_owned() }.validate()?;
        // A daemon launched at a volume root must not silently share the system.
        if Path::new(scope.path()).parent().is_none() { return None; }
        Some(scope)
    }
    pub(super) fn path(&self) -> &str {
        match self { Self::Directory { path } | Self::System { path } => path }
    }

    pub(super) fn validate(mut self) -> Option<Self> {
        if !self.valid_stored() { return None; }
        let canonical = fs::canonicalize(self.path()).ok()?;
        match &mut self {
            Self::Directory { path } | Self::System { path } => *path = canonical.to_str()?.to_owned(),
        }
        // Validate the name and ensure it can be reached without following links.
        if !self.valid_stored() { return None; }
        platform::open(Path::new(self.path()), Path::new(""), true).ok()?;
        Some(self)
    }

    pub(super) fn valid_stored(&self) -> bool {
        let path = Path::new(self.path());
        self.path().len() <= MAX_PATH_BYTES && !self.path().contains('\0')
            && path.is_absolute() && path.components().all(|part| match part {
                Component::Normal(name) => valid_component(name),
                Component::Prefix(_) | Component::RootDir => true,
                _ => false,
            }) && (!matches!(self, Self::System { .. }) || platform::is_volume_root(path))
    }

    pub(super) fn locations(&self) -> FilesServerMessage {
        FilesServerMessage::BrowserLocations { locations: vec![FileLocationDescriptor {
            kind: FileLocationKind::Workspace,
            label: "Workspace".into(),
            path: self.path().into(),
        }] }
    }
}

// Match only these existing wire variants. In particular do not deserialize
// write payloads, browser-absolute requests, recursion, or shell history.
pub(super) enum Request {
    ListDir { path: String },
    ReadFile { path: String },
    Unsupported,
}

impl<'de> Deserialize<'de> for Request {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        use serde::de::{Error, IgnoredAny, MapAccess, Visitor};
        #[derive(Deserialize)]
        struct PathBody { path: String }

        struct FileRequest;
        impl<'de> Visitor<'de> for FileRequest {
            type Value = Request;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a Files request")
            }

            fn visit_str<E: Error>(self, _: &str) -> Result<Request, E> {
                Ok(Request::Unsupported)
            }

            fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Request, M::Error> {
                let variant = map.next_key::<String>()?.ok_or_else(|| Error::custom("missing Files request"))?;
                let request = match variant.as_str() {
                    "ListDir" => Request::ListDir { path: map.next_value::<PathBody>()?.path },
                    "ReadFile" => Request::ReadFile { path: map.next_value::<PathBody>()?.path },
                    _ => {
                        map.next_value::<IgnoredAny>()?;
                        Request::Unsupported
                    }
                };
                if map.next_key::<IgnoredAny>()?.is_some() { return Err(Error::custom("multiple Files requests")); }
                Ok(request)
            }
        }
        deserializer.deserialize_any(FileRequest)
    }
}

fn valid_component(name: &OsStr) -> bool {
    #[cfg(windows)]
    {
        let name = name.to_string_lossy();
        !matches!(name.as_ref(), "." | "..") && !name.contains([':', '\0', '/', '\\'])
    }
    #[cfg(not(windows))]
    { !name.as_encoded_bytes().contains(&0) }
}

fn denied() -> io::Error { io::ErrorKind::PermissionDenied.into() }

fn error(message: &str) -> FilesServerMessage {
    FilesServerMessage::Error { message: message.into() }
}

pub(super) async fn dispatch(scope: FileScope, request: Request) -> FilesServerMessage {
    if matches!(request, Request::Unsupported) { return error("Not allowed on mobile files"); }
    let Ok(permit) = FILE_WORKERS.try_acquire() else { return error("Mobile file service is busy"); };
    let job = tokio::task::spawn_blocking(move || {
        // A stuck filesystem must continue to count against the worker budget
        // even after the session is revoked or the response times out.
        let _permit = permit;
        match execute(&scope, request) {
            Ok(reply) => reply,
            Err(err) if err.kind() == io::ErrorKind::FileTooLarge => error("Directory exceeds mobile listing limit"),
            Err(_) => error("Path unavailable within the mobile file scope"),
        }
    });
    match tokio::time::timeout(Duration::from_secs(5), job).await {
        Ok(Ok(reply)) => reply,
        _ => error("Mobile file request did not complete"),
    }
}

fn execute(scope: &FileScope, request: Request) -> io::Result<FilesServerMessage> {
    let (path, directory) = match request {
        Request::ListDir { path } => (path, true),
        Request::ReadFile { path } => (path, false),
        Request::Unsupported => return Ok(error("Not allowed on mobile files")),
    };
    let relative = Path::new(&path);
    if path.len() > MAX_PATH_BYTES
        || (!directory && !relative.components().any(|part| matches!(part, Component::Normal(_))))
        || !relative.components().all(|part| match part {
        Component::CurDir => true,
        Component::Normal(name) => valid_component(name),
        _ => false,
    }) {
        return Err(denied());
    }
    let file = platform::open(Path::new(scope.path()), relative, directory)?;
    if directory {
        let mut entries = Listing::default();
        platform::list(file, &mut entries)?;
        entries.items.sort_unstable_by(|a, b| b.is_dir.cmp(&a.is_dir).then_with(|| a.name.cmp(&b.name)));
        Ok(FilesServerMessage::DirListing { path, entries: entries.items })
    } else {
        if file.metadata()?.len() > MAX_FILE_BYTES { return Ok(error("File exceeds mobile read limit")); }
        if platform::is_same_file(&file, &crate::daemon_token::daemon_token_path())?
            || std::env::var_os("NEOISM_MOBILE_TLS_KEY").is_some_and(|path| {
                // Fail closed on a comparison error for an explicitly configured key.
                platform::is_same_file(&file, Path::new(&path)).unwrap_or(true)
            }) {
            return Err(denied());
        }
        let mut bytes = Vec::new();
        file.take(MAX_FILE_BYTES + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > MAX_FILE_BYTES { return Ok(error("File exceeds mobile read limit")); }
        if contains_private_material(&bytes) { return Err(denied()); }
        Ok(FilesServerMessage::FileContent { path, bytes })
    }
}

fn contains_private_material(bytes: &[u8]) -> bool {
    // Also suppress cleartext copies of environment-provided application keys
    // and provisioned TLS private keys, not just their original filenames.
    [crate::daemon_token::DAEMON_TOKEN_ENV, "NEOISM_MOBILE_OPERATOR_KEY", "NEOISM_AGENT_SIGNING_KEY"]
        .into_iter().filter_map(std::env::var_os).any(|secret| {
            let secret = secret.as_encoded_bytes();
            !secret.is_empty() && bytes.windows(secret.len()).any(|window| window == secret)
        }) || bytes.split(|&b| b == b'\n').any(|line| {
            line.strip_prefix(b"-----BEGIN ").is_some_and(|header| {
                header.strip_suffix(b"\r").unwrap_or(header).ends_with(b"PRIVATE KEY-----")
            })
        })
}

#[derive(Default)]
struct Listing {
    items: Vec<DirEntry>,
    scanned: usize,
    name_bytes: usize,
}

impl Listing {
    fn scan(&mut self) -> io::Result<()> {
        self.scanned += 1;
        // Count even entries we don't return so hidden special files and links
        // cannot make the server enumerate an unbounded directory.
        if self.scanned > MAX_DIR_ENTRIES + 2 {
            return Err(io::ErrorKind::FileTooLarge.into());
        }
        Ok(())
    }

    fn push(&mut self, name: &str, is_dir: bool, size: Option<u64>) -> io::Result<()> {
        self.name_bytes += name.len();
        if self.items.len() >= MAX_DIR_ENTRIES || self.name_bytes > MAX_DIR_NAME_BYTES {
            return Err(io::ErrorKind::FileTooLarge.into());
        }
        self.items.push(DirEntry { name: name.into(), is_dir, size, host_path: None, icon: None });
        Ok(())
    }
}

#[cfg(unix)]
mod platform {
    use super::*;
    use std::{ffi::{CStr, CString}, os::{fd::{AsRawFd, FromRawFd, IntoRawFd}, unix::{ffi::OsStrExt, fs::MetadataExt}}};

    pub(super) fn is_volume_root(path: &Path) -> bool { path == Path::new("/") }

    pub(super) fn is_same_file(file: &File, path: &Path) -> io::Result<bool> {
        let other = match fs::metadata(path) {
            Ok(info) => info,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(err) => return Err(err),
        };
        let info = file.metadata()?;
        Ok(info.dev() == other.dev() && info.ino() == other.ino())
    }

    fn check_filesystem(file: &File) -> io::Result<()> {
        #[cfg(target_os = "linux")]
        {
            let mut info = std::mem::MaybeUninit::<libc::statfs>::uninit();
            if unsafe { libc::fstatfs(file.as_raw_fd(), info.as_mut_ptr()) } != 0 {
                return Err(io::Error::last_os_error());
            }
            if unsafe { info.assume_init() }.f_type as u64 == libc::PROC_SUPER_MAGIC as u64 {
                return Err(denied());
            }
        }
        #[cfg(not(target_os = "linux"))]
        let _ = file;
        Ok(())
    }

    fn stat(parent: libc::c_int, name: &CStr) -> io::Result<libc::stat> {
        let mut info = std::mem::MaybeUninit::uninit();
        // fstatat does not open the target, and never follows the final link.
        if unsafe { libc::fstatat(parent, name.as_ptr(), info.as_mut_ptr(), libc::AT_SYMLINK_NOFOLLOW) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(unsafe { info.assume_init() })
    }

    pub(super) fn open(root: &Path, relative: &Path, directory: bool) -> io::Result<File> {
        let mut file = File::open("/")?;
        check_filesystem(&file)?;
        let mut names = root.components().chain(relative.components()).filter_map(|part| match part {
            Component::Normal(name) => Some(name),
            _ => None, // Both paths were validated before reaching this function.
        }).peekable();
        while let Some(name) = names.next() {
            let name = CString::new(name.as_bytes())?;
            let directory = directory || names.peek().is_some();
            let mut flags = libc::O_RDONLY | libc::O_CLOEXEC | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_NOCTTY;
            if directory {
                flags |= libc::O_DIRECTORY;
            } else if stat(file.as_raw_fd(), &name)?.st_mode & libc::S_IFMT != libc::S_IFREG {
                return Err(denied());
            }
            let fd = unsafe { libc::openat(file.as_raw_fd(), name.as_ptr(), flags) };
            if fd < 0 { return Err(io::Error::last_os_error()); }
            file = unsafe { File::from_raw_fd(fd) };
            check_filesystem(&file)?;
        }
        let meta = file.metadata()?;
        if if directory { meta.is_dir() } else { meta.is_file() } { Ok(file) } else { Err(denied()) }
    }

    struct Directory(*mut libc::DIR);

    impl Drop for Directory {
        fn drop(&mut self) { unsafe { libc::closedir(self.0); } }
    }

    pub(super) fn list(file: File, entries: &mut Listing) -> io::Result<()> {
        let dir = unsafe { libc::fdopendir(file.as_raw_fd()) };
        if dir.is_null() { return Err(io::Error::last_os_error()); }
        let fd = file.into_raw_fd(); // fdopendir now owns the descriptor.
        let dir = Directory(dir);
        loop {
            let entry = unsafe { libc::readdir(dir.0) };
            if entry.is_null() { return Ok(()); }
            entries.scan()?;
            let name = unsafe { CStr::from_ptr((*entry).d_name.as_ptr()) };
            let Ok(text) = name.to_str() else { continue; };
            if matches!(text, "." | "..") { continue; }
            let info = match stat(fd, name) {
                Ok(info) => info,
                Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
                Err(err) => return Err(err),
            };
            match info.st_mode & libc::S_IFMT {
                libc::S_IFDIR => entries.push(text, true, None)?,
                libc::S_IFREG => entries.push(text, false, u64::try_from(info.st_size).ok())?,
                _ => {}
            }
        }
    }
}

#[cfg(all(test, any(unix, windows)))]
mod tests {
    #[test]
    fn implicit_workspace_never_grants_a_volume_root() {
        let dir = tempfile::tempdir().unwrap();
        assert!(super::FileScope::workspace_default(dir.path()).is_some());
        assert!(super::FileScope::workspace_default(dir.path().ancestors().last().unwrap()).is_none());
        assert!(super::FileScope::workspace_default(std::path::Path::new("relative")).is_none());
    }
    use super::*;

    fn directory(path: &Path) -> FileScope {
        FileScope::Directory { path: path.to_str().unwrap().into() }.validate().unwrap()
    }

    fn read(scope: &FileScope, path: &str) -> io::Result<FilesServerMessage> {
        execute(scope, Request::ReadFile { path: path.into() })
    }

    #[test]
    fn caps_file_bytes_and_directory_entries() {
        let temp = tempfile::tempdir().unwrap();
        let scope = directory(temp.path());
        let file = File::create(temp.path().join("file")).unwrap();
        file.set_len(MAX_FILE_BYTES).unwrap();
        assert!(matches!(read(&scope, "file"), Ok(FilesServerMessage::FileContent { bytes, .. }) if bytes.len() as u64 == MAX_FILE_BYTES));
        file.set_len(MAX_FILE_BYTES + 1).unwrap();
        assert!(matches!(read(&scope, "file"), Ok(FilesServerMessage::Error { .. })));
        for i in 0..MAX_DIR_ENTRIES - 1 { fs::write(temp.path().join(i.to_string()), []).unwrap(); }
        assert!(matches!(execute(&scope, Request::ListDir { path: ".".into() }), Ok(FilesServerMessage::DirListing { entries, .. }) if entries.len() == MAX_DIR_ENTRIES));
        fs::write(temp.path().join("one-too-many"), []).unwrap();
        assert!(execute(&scope, Request::ListDir { path: ".".into() }).is_err());
    }

    #[test]
    fn refuses_key_material_and_identifies_hard_links() {
        let temp = tempfile::tempdir().unwrap();
        let original = temp.path().join("key.pem");
        let alias = temp.path().join("alias");
        fs::write(&original, b"-----BEGIN PRIVATE KEY-----\nexample\n-----END PRIVATE KEY-----\n").unwrap();
        fs::hard_link(&original, &alias).unwrap();
        assert!(platform::is_same_file(&File::open(&alias).unwrap(), &original).unwrap());
        assert!(read(&directory(temp.path()), "alias").is_err());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn system_cannot_list_or_read_procfs() {
        let scope = FileScope::System { path: "/".into() }.validate().unwrap();
        assert!(execute(&scope, Request::ListDir { path: "proc".into() }).is_err());
        assert!(read(&scope, "proc/version").is_err());
        assert!(FileScope::Directory { path: "/proc".into() }.validate().is_none());
    }

    #[cfg(unix)]
    #[test]
    fn refuses_symlinks_special_files_and_root_replacement() {
        use std::{ffi::CString, os::unix::{ffi::OsStrExt, fs::symlink}};
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("share");
        let outside = temp.path().join("outside");
        fs::create_dir(&root).unwrap();
        fs::create_dir(&outside).unwrap();
        fs::write(outside.join("file"), b"private").unwrap();
        symlink(&outside, root.join("jump")).unwrap();
        symlink(outside.join("file"), root.join("link")).unwrap();
        let pipe = CString::new(root.join("pipe").as_os_str().as_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(pipe.as_ptr(), 0o600) }, 0);
        let scope = directory(&root);
        assert!(matches!(execute(&scope, Request::ListDir { path: "".into() }), Ok(FilesServerMessage::DirListing { entries, .. }) if entries.is_empty()));
        for path in ["pipe", "link", "jump/file", "../outside/file", outside.join("file").to_str().unwrap()] {
            assert!(read(&scope, path).is_err(), "unexpectedly opened {path}");
        }
        assert!(execute(&scope, Request::ListDir { path: "jump".into() }).is_err());
        fs::rename(&root, temp.path().join("moved")).unwrap();
        symlink(&outside, &root).unwrap();
        assert!(read(&scope, "file").is_err());
    }

    #[test]
    fn system_requires_a_volume_root() {
        #[cfg(unix)]
        let valid = "/";
        #[cfg(windows)]
        let valid = r"C:\";
        assert!((FileScope::System { path: valid.into() }).valid_stored());
        for invalid in ["", "relative", "/tmp", r"C:\Windows", "C:"] {
            assert!(!(FileScope::System { path: invalid.into() }).valid_stored(), "accepted {invalid}");
        }
    }
}

#[cfg(not(any(unix, windows)))]
mod platform {
    use super::*;
    pub(super) fn is_volume_root(_: &Path) -> bool { false }
    pub(super) fn is_same_file(_: &File, _: &Path) -> io::Result<bool> { Err(denied()) }
    pub(super) fn open(_: &Path, _: &Path, _: bool) -> io::Result<File> { Err(denied()) }
    pub(super) fn list(_: File, _: &mut Listing) -> io::Result<()> { Err(denied()) }
}