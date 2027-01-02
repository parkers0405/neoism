//! Local NTFS only. Every name below a volume handle is one component.
//! Keep ancestors open without delete sharing for the lifetime of the operation.
use super::*;
use std::{
    ffi::c_void,
    io,
    mem::{offset_of, size_of},
    os::windows::{
        fs::OpenOptionsExt,
        io::{AsRawHandle, FromRawHandle},
    },
    ptr::{null, null_mut},
};
use windows_sys::Win32::{
    Foundation::{LocalFree, HANDLE},
    Security::Authorization::ConvertStringSecurityDescriptorToSecurityDescriptorW,
    Storage::FileSystem::*,
};

#[repr(C)]
struct Unicode {
    length: u16,
    maximum: u16,
    buffer: *mut u16,
}

#[repr(C)]
struct Attributes {
    length: u32,
    root: HANDLE,
    name: *mut Unicode,
    attributes: u32,
    security: *mut c_void,
    qos: *mut c_void,
}

#[repr(C)]
struct Rename {
    replace: u32,
    root: HANDLE,
    length: u32,
    name: [u16; 256],
}

// These synchronous, root-relative operations are not exposed by std or
// Win32 RenameInfo (which requires a null RootDirectory). IO_STATUS_BLOCK
// contains one pointer-sized union and one ULONG_PTR.
#[link(name = "ntdll")]
extern "system" {
    fn NtCreateFile(
        out: *mut HANDLE,
        access: u32,
        attributes: *mut Attributes,
        status: *mut [usize; 2],
        size: *const i64,
        attrs: u32,
        share: u32,
        disposition: u32,
        options: u32,
        ea: *const c_void,
        len: u32,
    ) -> i32;
    fn NtSetInformationFile(
        file: HANDLE,
        status: *mut [usize; 2],
        info: *const Rename,
        size: u32,
        class: u32,
    ) -> i32;
    fn NtQueryInformationFile(
        file: HANDLE,
        status: *mut [usize; 2],
        info: *mut c_void,
        size: u32,
        class: u32,
    ) -> i32;
    fn RtlNtStatusToDosError(status: i32) -> u32;
}

fn check(status: i32) -> io::Result<()> {
    if status == 0 {
        return Ok(());
    }
    Err(io::Error::from_raw_os_error(
        unsafe { RtlNtStatusToDosError(status) } as i32,
    ))
}

use super::names::component;

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Access {
    Directory,
    MakeDir,
    Read,
    Move,
    Lock,
    Private,
}

fn info(file: &File) -> Result<BY_HANDLE_FILE_INFORMATION> {
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    ensure!(
        unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } != 0,
        "Cannot inspect file handle"
    );
    ensure!(
        info.dwFileAttributes
            & (FILE_ATTRIBUTE_REPARSE_POINT
                | FILE_ATTRIBUTE_OFFLINE
                | FILE_ATTRIBUTE_DEVICE)
            == 0,
        "Reparse or offline item"
    );
    Ok(info)
}

pub(super) fn identity(file: &File) -> Result<(u32, u32, u32)> {
    let meta = info(file)?;
    Ok((
        meta.dwVolumeSerialNumber,
        meta.nFileIndexHigh,
        meta.nFileIndexLow,
    ))
}

// Enumerate the pinned directory, not a second resolution of the drive path.
pub(super) fn children(dir: &File) -> Result<Vec<String>> {
    let mut result = Vec::new();
    let mut class = FileIdBothDirectoryRestartInfo;
    loop {
        let mut data = [0u64; 1024];
        if unsafe {
            GetFileInformationByHandleEx(dir.as_raw_handle(), class,
                data.as_mut_ptr().cast(), size_of::<[u64; 1024]>() as u32)
        } == 0 {
            let err = io::Error::last_os_error();
            if err.raw_os_error() == Some(windows_sys::Win32::Foundation::ERROR_NO_MORE_FILES as i32) {
                return Ok(result);
            }
            return Err(err.into());
        }
        class = FileIdBothDirectoryInfo;
        let mut offset = 0;
        loop {
            let start = offset + offset_of!(FILE_ID_BOTH_DIR_INFO, FileName);
            ensure!(start <= std::mem::size_of_val(&data));
            let ptr = unsafe { data.as_ptr().cast::<u8>().add(offset) };
            let field = |at| unsafe { ptr.add(at).cast::<u32>().read_unaligned() as usize };
            let len = field(offset_of!(FILE_ID_BOTH_DIR_INFO, FileNameLength));
            let next = field(offset_of!(FILE_ID_BOTH_DIR_INFO, NextEntryOffset));
            ensure!(len > 0 && len % 2 == 0 && start + len <= std::mem::size_of_val(&data));
            let name = unsafe { std::slice::from_raw_parts(
                data.as_ptr().cast::<u16>().add(start / 2), len / 2) };
            let name = String::from_utf16(name)?;
            if !matches!(name.as_str(), "." | "..") {
                ensure!(result.len() < COUNT, "Too many sync state entries");
                result.push(name);
            }
            if next == 0 { break; }
            ensure!(next % 8 == 0 && offset + next >= start + len);
            offset += next;
        }
    }
}

// Never silently strip read-only, encrypted, compressed or special attributes.
pub(super) fn ordinary(file: &File) -> Result<()> {
    ensure!(info(file)?.dwFileAttributes & !(FILE_ATTRIBUTE_NORMAL | FILE_ATTRIBUTE_ARCHIVE) == 0,
        "Unsupported Windows file attributes");
    Ok(())
}

fn regular(file: &File) -> Result<()> {
    let meta = info(file)?;
    ensure!(
        meta.nNumberOfLinks == 1 && meta.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY == 0,
        "Not an independent file"
    );
    let mut streams = [0u64; 128];
    ensure!(
        unsafe {
            GetFileInformationByHandleEx(
                file.as_raw_handle(),
                FileStreamInfo,
                streams.as_mut_ptr().cast(),
                size_of::<[u64; 128]>() as u32,
            )
        } != 0,
        "Cannot inspect alternate streams"
    );
    // FILE_STREAM_INFO, aligned and large enough for the unnamed stream.
    let first = unsafe { &*streams.as_ptr().cast::<FILE_STREAM_INFO>() };
    ensure!(
        first.NextEntryOffset == 0 && first.StreamNameLength == 14,
        "Alternate streams unsupported"
    );
    let name = unsafe {
        std::slice::from_raw_parts(
            streams
                .as_ptr()
                .cast::<u8>()
                .add(offset_of!(FILE_STREAM_INFO, StreamName))
                .cast::<u16>(),
            7,
        )
    };
    ensure!(
        name.iter().copied().eq("::$DATA".encode_utf16()),
        "Unexpected stream"
    );
    Ok(())
}

pub(super) fn child(parent: &File, name: &str, mode: Access) -> Result<Option<File>> {
    ensure!(component(name), "Invalid Windows path component");
    let mut buffer: Vec<_> = name.encode_utf16().collect();
    let length = (buffer.len() * 2) as u16;
    let mut string = Unicode {
        length,
        maximum: length,
        buffer: buffer.as_mut_ptr(),
    };
    let mut attrs = Attributes {
        length: size_of::<Attributes>() as u32,
        root: parent.as_raw_handle(),
        name: &mut string,
        attributes: 0x1000 | 0x40, // OBJ_DONT_REPARSE | OBJ_CASE_INSENSITIVE
        security: null_mut(),
        qos: null_mut(),
    };
    let dir = matches!(mode, Access::Directory | Access::MakeDir);
    let mut flags = 0x00200000 | 0x20 | if dir { 1 } else { 0x40 }; // OPEN_REPARSE_POINT, SYNCHRONOUS_IO_NONALERT, DIRECTORY/NON_DIRECTORY
    let mut access = FILE_GENERIC_READ;
    if dir {
        access |= FILE_TRAVERSE;
    }
    if matches!(mode, Access::Move | Access::Lock | Access::Private) {
        access |= DELETE;
    }
    if mode == Access::Private {
        access |= FILE_GENERIC_WRITE;
    }
    if mode == Access::Lock {
        flags |= 0x1000;
    } // FILE_DELETE_ON_CLOSE
    let disposition = if matches!(mode, Access::MakeDir | Access::Lock | Access::Private)
    {
        2
    } else {
        1
    }; // FILE_CREATE, never overwrite
    if mode == Access::Private {
        let dacl: Vec<u16> = "D:P(A;;FA;;;OW)(A;;FA;;;SY)\0".encode_utf16().collect();
        ensure!(
            unsafe {
                ConvertStringSecurityDescriptorToSecurityDescriptorW(
                    dacl.as_ptr(),
                    1,
                    &mut attrs.security,
                    null_mut(),
                )
            } != 0,
            "Cannot secure recovery files"
        );
    }
    let mut handle = null_mut();
    let mut iosb = [0; 2];
    // NTFS opens the destination directory for write access during a
    // handle-relative rename. Allow that open while continuing to deny
    // deletion/replacement of the pinned ancestors and writes to files.
    let share = if dir {
        FILE_SHARE_READ | FILE_SHARE_WRITE
    } else {
        FILE_SHARE_READ
    };
    let status = unsafe {
        NtCreateFile(
            &mut handle,
            access,
            &mut attrs,
            &mut iosb,
            null(),
            0,
            share,
            disposition,
            flags,
            null(),
            0,
        )
    };
    if !attrs.security.is_null() {
        unsafe {
            LocalFree(attrs.security);
        }
    }
    if status as u32 == 0xc0000034 && disposition == 1 {
        return Ok(None);
    } // STATUS_OBJECT_NAME_NOT_FOUND
    check(status)?;
    let file = unsafe { File::from_raw_handle(handle) };
    if dir {
        info(&file)?;
    } else {
        regular(&file)?;
    }
    // Detect pre-existing case aliases and DOS short names by the actual
    // on-disk long name, not the normalized spelling supplied by the caller.
    let mut data = [0u32; 1024];
    // FileNormalizedNameInformation resolves the long name, unlike FileNameInfo.
    check(unsafe {
        NtQueryInformationFile(handle, &mut iosb, data.as_mut_ptr().cast(), 4096, 48)
    })?;
    let len = data[0] as usize;
    ensure!(len <= 4092 && len % 2 == 0, "Invalid Windows file name");
    let path =
        unsafe { std::slice::from_raw_parts(data[1..].as_ptr().cast::<u16>(), len / 2) };
    let leaf = path
        .rsplit(|c| *c == b'\\' as u16)
        .next()
        .unwrap_or_default();
    ensure!(
        leaf.iter().copied().eq(name.encode_utf16()),
        "Windows path alias"
    );
    Ok(Some(file))
}

pub(super) fn rename(
    file: &File,
    parent: &File,
    name: &str,
    replace_state: bool,
) -> Result<()> {
    ensure!(
        component(name) && (!replace_state || name == "baseline"),
        "Invalid publication target"
    );
    let mut record = Rename {
        replace: u32::from(replace_state),
        root: parent.as_raw_handle(),
        length: (name.len() * 2) as u32,
        name: [0; 256],
    };
    for (out, c) in record.name.iter_mut().zip(name.encode_utf16()) {
        *out = c;
    }
    let mut iosb = [0; 2];
    check(unsafe {
        NtSetInformationFile(
            file.as_raw_handle(),
            &mut iosb,
            &record,
            size_of::<Rename>() as u32,
            10,
        )
    })?;
    Ok(())
}

pub(super) fn remove(file: &File) -> Result<()> {
    let disposition = FILE_DISPOSITION_INFO { DeleteFile: true };
    ensure!(
        unsafe {
            SetFileInformationByHandle(
                file.as_raw_handle(),
                FileDispositionInfo,
                (&disposition as *const FILE_DISPOSITION_INFO).cast(),
                size_of::<FILE_DISPOSITION_INFO>() as u32,
            )
        } != 0,
        "Cannot retire sync file"
    );
    Ok(())
}

pub(super) struct Dirs(pub Vec<File>);

// Reconciliation is synchronous on one blocking thread. Never resolve a drive
// letter twice within a round, even if its mapping changes under the process.
thread_local! {
    static VOLUME: std::cell::RefCell<Option<(u8, File)>> = const { std::cell::RefCell::new(None) };
}

pub(super) struct Volume;

impl Volume {
    pub(super) fn pin(root: &Path, dirs: &Dirs) -> Result<Self> {
        let path = dunce::simplified(root).to_str().context("Invalid root")?;
        let drive = path.as_bytes()[0].to_ascii_uppercase();
        VOLUME.with_borrow_mut(|slot| {
            ensure!(slot.is_none(), "Nested Windows reconciliation");
            *slot = Some((drive, dirs.0[0].try_clone()?));
            Ok(Self)
        })
    }
}

impl Drop for Volume {
    fn drop(&mut self) {
        VOLUME.with_borrow_mut(|slot| *slot = None);
    }
}

impl Dirs {
    pub(super) fn last(&self) -> &File {
        self.0.last().expect("volume pinned")
    }
    pub(super) fn absolute(path: &Path) -> Result<Self> {
        let path = dunce::simplified(path);
        let raw = path
            .to_str()
            .context("Non-Unicode checkout")?
            .replace('/', "\\");
        ensure!(
            raw.len() < 240
                && raw.as_bytes().first().is_some_and(u8::is_ascii_alphabetic)
                && raw.get(1..3) == Some(":\\"),
            "Local drive required"
        );
        let pinned = VOLUME.with_borrow(|slot| -> Result<Option<File>> {
            let Some((drive, file)) = slot else {
                return Ok(None);
            };
            ensure!(
                *drive == raw.as_bytes()[0].to_ascii_uppercase(),
                "Wrong volume"
            );
            Ok(Some(file.try_clone()?))
        })?;
        let handle = match pinned {
            Some(file) => file,
            None => Self::volume(&raw[..3]).context("Open local NTFS volume")?,
        };
        let mut dirs = Self(vec![handle]);
        for name in raw[3..].trim_end_matches('\\').split('\\') {
            dirs.push(name, false)
                .with_context(|| format!("Open directory component {name:?}"))?;
        }
        Ok(dirs)
    }

    fn volume(volume: &str) -> Result<File> {
        let wide: Vec<_> = volume.encode_utf16().chain([0]).collect();
        ensure!(
            unsafe { GetDriveTypeW(wide.as_ptr()) } == 3,
            "Fixed volume required"
        );
        let handle = File::options()
            .read(true)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(volume)?;
        let mut fs = [0u16; 32];
        ensure!(
            unsafe {
                GetVolumeInformationByHandleW(
                    handle.as_raw_handle(),
                    null_mut(),
                    0,
                    null_mut(),
                    null_mut(),
                    null_mut(),
                    fs.as_mut_ptr(),
                    32,
                )
            } != 0
                && fs[..5] == [78, 84, 70, 83, 0],
            "NTFS required"
        );
        Ok(handle)
    }
    pub(super) fn push(&mut self, name: &str, create: bool) -> Result<()> {
        let dir = match child(self.last(), name, Access::Directory)? {
            Some(f) => f,
            None if create => child(self.last(), name, Access::MakeDir)?
                .context("Missing created directory")?,
            None => bail!("Missing directory"),
        };
        self.0.push(dir);
        Ok(())
    }
}
