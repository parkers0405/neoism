use super::*;
use std::{ffi::c_void, fs::OpenOptions, mem::{offset_of, size_of}, os::windows::{ffi::OsStrExt, fs::{MetadataExt, OpenOptionsExt}, io::{AsRawHandle, FromRawHandle}}, path::Prefix};
use windows_sys::Win32::{Foundation::{ERROR_NO_MORE_FILES, HANDLE}, Storage::FileSystem::{
    FileFullDirectoryInfo, GetFileInformationByHandle, GetFileInformationByHandleEx, GetFileType, BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_DEVICE,
    FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS,
    FILE_FLAG_OPEN_REPARSE_POINT, FILE_FULL_DIR_INFO, FILE_READ_ATTRIBUTES, FILE_READ_DATA,
    FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_TYPE_DISK,
}};

fn volume_prefix(path: &Path) -> Option<&OsStr> {
    let mut parts = path.components();
    let Component::Prefix(prefix) = parts.next()? else { return None; };
    let local = match prefix.kind() {
        Prefix::Disk(_) | Prefix::VerbatimDisk(_) => true,
        Prefix::Verbatim(name) => name.to_str().is_some_and(|name| {
            name.strip_prefix("Volume{").and_then(|name| name.strip_suffix('}'))
                .is_some_and(|id| uuid::Uuid::parse_str(id).is_ok())
        }),
        _ => false,
    };
    (local && parts.next() == Some(Component::RootDir)).then(|| prefix.as_os_str())
}

pub(super) fn is_volume_root(path: &Path) -> bool {
    volume_prefix(path).is_some() && path.components().count() == 2
}

pub(super) fn is_same_file(file: &File, path: &Path) -> io::Result<bool> {
    fn identity(file: &File) -> io::Result<(u32, u32, u32)> {
        let mut info = std::mem::MaybeUninit::<BY_HANDLE_FILE_INFORMATION>::uninit();
        if unsafe { GetFileInformationByHandle(file.as_raw_handle(), info.as_mut_ptr()) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let info = unsafe { info.assume_init() };
        Ok((info.dwVolumeSerialNumber, info.nFileIndexHigh, info.nFileIndexLow))
    }
    let other = match OpenOptions::new().access_mode(FILE_READ_ATTRIBUTES).open(path) {
        Ok(other) => other,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(err) => return Err(err),
    };
    Ok(identity(file)? == identity(&other)?)
}

pub(super) fn open(root: &Path, relative: &Path, directory: bool) -> io::Result<File> {
    let prefix = volume_prefix(root).ok_or_else(denied)?;
    let mut volume = prefix.to_os_string();
    volume.push("\\");
    let mut file = OpenOptions::new().read(true).share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT).open(volume)?;
    check_type(&file, true)?;
    let mut names = root.components().chain(relative.components()).filter_map(|part| match part {
        Component::Normal(name) => Some(name),
        _ => None,
    }).peekable();
    while let Some(name) = names.next() {
        let is_dir = directory || names.peek().is_some();
        file = open_child(&file, name, is_dir)?;
        check_type(&file, is_dir)?;
    }
    Ok(file)
}

fn check_type(file: &File, dir: bool) -> io::Result<()> {
    if unsafe { GetFileType(file.as_raw_handle()) } != FILE_TYPE_DISK { return Err(denied()); }
    let attrs = file.metadata()?.file_attributes();
    if attrs & (FILE_ATTRIBUTE_REPARSE_POINT | FILE_ATTRIBUTE_DEVICE) != 0
        || (attrs & FILE_ATTRIBUTE_DIRECTORY != 0) != dir
    {
        return Err(denied());
    }
    Ok(())
}

// Win32 CreateFileW does not accept a parent handle. The native NT open is the
// Windows equivalent of openat; passing one validated component prevents the
// kernel from resolving any pathname between the parent and the opened child.
#[repr(C)]
struct UnicodeString { len: u16, capacity: u16, data: *const u16 }
#[repr(C)]
struct ObjectAttributes {
    len: u32,
    root: HANDLE,
    name: *const UnicodeString,
    flags: u32,
    security: *const c_void,
    security_qos: *const c_void,
}
#[repr(C)]
struct IoStatus { status_or_pointer: usize, information: usize }

#[link(name = "ntdll")]
unsafe extern "system" {
    fn NtCreateFile(handle: *mut HANDLE, access: u32, attributes: *const ObjectAttributes,
        status: *mut IoStatus, allocation_size: *const i64, file_attributes: u32,
        share_access: u32, disposition: u32, options: u32, ea_buffer: *const c_void, ea_len: u32) -> i32;
    fn RtlNtStatusToDosError(status: i32) -> u32;
}

fn open_child(parent: &File, name: &OsStr, dir: bool) -> io::Result<File> {
    const OBJ_CASE_INSENSITIVE: u32 = 0x40;
    const OBJ_DONT_REPARSE: u32 = 0x1000;
    const FILE_OPEN: u32 = 1;
    const FILE_DIRECTORY_FILE: u32 = 1;
    const FILE_SYNCHRONOUS_IO_NONALERT: u32 = 0x20;
    const FILE_NON_DIRECTORY_FILE: u32 = 0x40;
    const FILE_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    const SYNCHRONIZE: u32 = 0x0010_0000;
    let wide = name.encode_wide().collect::<Vec<_>>();
    let len = u16::try_from(wide.len() * 2).map_err(|_| denied())?;
    let name = UnicodeString { len, capacity: len, data: wide.as_ptr() };
    let attrs = ObjectAttributes {
        len: size_of::<ObjectAttributes>() as u32, root: parent.as_raw_handle(), name: &name,
        flags: OBJ_CASE_INSENSITIVE | OBJ_DONT_REPARSE, security: std::ptr::null(), security_qos: std::ptr::null(),
    };
    let mut status = IoStatus { status_or_pointer: 0, information: 0 };
    let mut handle = std::ptr::null_mut();
    let options = FILE_OPEN_REPARSE_POINT | FILE_SYNCHRONOUS_IO_NONALERT
        | if dir { FILE_DIRECTORY_FILE } else { FILE_NON_DIRECTORY_FILE };
    let result = unsafe { NtCreateFile(&mut handle, FILE_READ_DATA | FILE_READ_ATTRIBUTES | SYNCHRONIZE,
        &attrs, &mut status, std::ptr::null(), 0, FILE_SHARE_READ | FILE_SHARE_WRITE,
        FILE_OPEN, options, std::ptr::null(), 0) };
    if result < 0 { return Err(io::Error::from_raw_os_error(unsafe { RtlNtStatusToDosError(result) } as i32)); }
    Ok(unsafe { File::from_raw_handle(handle) })
}

pub(super) fn list(file: File, entries: &mut Listing) -> io::Result<()> {
    // Use a bounded, aligned buffer and enumerate the same validated handle.
    const NAME: usize = offset_of!(FILE_FULL_DIR_INFO, FileName);
    let mut buffer = [0u64; 2048];
    loop {
        let bytes = unsafe { std::slice::from_raw_parts_mut(buffer.as_mut_ptr().cast::<u8>(), size_of::<[u64; 2048]>()) };
        bytes.fill(0);
        let ok = unsafe { GetFileInformationByHandleEx(file.as_raw_handle(), FileFullDirectoryInfo, bytes.as_mut_ptr().cast(), bytes.len() as u32) };
        if ok == 0 {
            let err = io::Error::last_os_error();
            return if err.raw_os_error() == Some(ERROR_NO_MORE_FILES as i32) { Ok(()) } else { Err(err) };
        }
        let mut offset = 0;
        loop {
            entries.scan()?;
            let record = bytes.get(offset..).filter(|r| r.len() >= size_of::<FILE_FULL_DIR_INFO>()).ok_or_else(denied)?;
            let info = unsafe { record.as_ptr().cast::<FILE_FULL_DIR_INFO>().read_unaligned() };
            let length = info.FileNameLength as usize;
            let span = if info.NextEntryOffset == 0 { record.len() } else { info.NextEntryOffset as usize };
            if length % 2 != 0 || length > span.saturating_sub(NAME) || span > record.len() { return Err(denied()); }
            if info.FileAttributes & (FILE_ATTRIBUTE_REPARSE_POINT | FILE_ATTRIBUTE_DEVICE) == 0 {
                let name = record[NAME..NAME + length].chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect::<Vec<_>>();
                if let Ok(name) = String::from_utf16(&name) {
                    if !matches!(name.as_str(), "." | "..") && valid_component(OsStr::new(&name)) {
                        let dir = info.FileAttributes & FILE_ATTRIBUTE_DIRECTORY != 0;
                        entries.push(&name, dir, if dir { None } else { u64::try_from(info.EndOfFile).ok() })?;
                    }
                }
            }
            if info.NextEntryOffset == 0 { break; }
            if span < NAME { return Err(denied()); }
            offset += span;
        }
    }
}