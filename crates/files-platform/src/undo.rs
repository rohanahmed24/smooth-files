//! Guarded filesystem primitives for live Undo/Redo.
//!
//! Identity comes from Win32 volume serial + file index handles (no unstable std API),
//! never from timestamps alone. Every destructive undo opens the actual object with
//! `FILE_FLAG_OPEN_REPARSE_POINT`, verifies identity/metadata/content, and deletes via
//! a handle bound to the validated object.

use std::ffi::c_void;
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};

use windows::core::PCWSTR;
use windows::Win32::Foundation::{CloseHandle, GENERIC_READ, HANDLE};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FileDispositionInfo, GetFileInformationByHandle, MoveFileExW, ReadFile, SetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION, DELETE, FILE_ATTRIBUTE_REPARSE_POINT,
    FILE_DISPOSITION_INFO, FILE_FLAGS_AND_ATTRIBUTES, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_MODE, FILE_SHARE_READ,
    FILE_SHARE_WRITE, MOVE_FILE_FLAGS, OPEN_EXISTING,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HistoryError {
    Missing,
    Modified,
    DestinationExists,
    NotEmpty,
    Unsupported,
    Io(String),
}

impl HistoryError {
    /// Locale key for the short user-facing reason.
    pub fn message_key(&self) -> &'static str {
        match self {
            Self::Missing => "The item is missing",
            Self::Modified => "The item was modified",
            Self::DestinationExists => "The destination already exists",
            Self::NotEmpty => "The folder is not empty",
            Self::Unsupported => "This action can no longer be undone",
            Self::Io(_) => "The file operation failed",
        }
    }
    pub fn detail(&self) -> Option<&str> {
        match self {
            Self::Io(s) => Some(s),
            _ => None,
        }
    }
}

fn wide(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().chain(std::iter::once(0)).collect()
}

struct Handle(HANDLE);
impl Drop for Handle {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

fn windows_error(e: &windows::core::Error) -> HistoryError {
    HistoryError::Io(e.message())
}

fn open_handle(path: &Path, access: u32, share: FILE_SHARE_MODE, flags: FILE_FLAGS_AND_ATTRIBUTES) -> Result<Handle, HistoryError> {
    let w = wide(path);
    let h = unsafe { CreateFileW(PCWSTR(w.as_ptr()), access, share, None, OPEN_EXISTING, flags, None) }.map_err(|e| {
        // ERROR_FILE_NOT_FOUND / ERROR_PATH_NOT_FOUND -> treat as missing.
        if e.code().0 as u32 == 0x80070002 || e.code().0 as u32 == 0x80070003 {
            HistoryError::Missing
        } else {
            windows_error(&e)
        }
    })?;
    Ok(Handle(h))
}

fn info_of(h: &Handle) -> Result<BY_HANDLE_FILE_INFORMATION, HistoryError> {
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    unsafe { GetFileInformationByHandle(h.0, &mut info) }.map_err(|e| windows_error(&e))?;
    Ok(info)
}

fn is_reparse_info(info: &BY_HANDLE_FILE_INFORMATION) -> bool {
    info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0
}

fn index_of(info: &BY_HANDLE_FILE_INFORMATION) -> u64 {
    ((info.nFileIndexHigh as u64) << 32) | info.nFileIndexLow as u64
}

fn size_of(info: &BY_HANDLE_FILE_INFORMATION) -> u64 {
    ((info.nFileSizeHigh as u64) << 32) | info.nFileSizeLow as u64
}

fn modified_of(info: &BY_HANDLE_FILE_INFORMATION) -> u64 {
    ((info.ftLastWriteTime.dwHighDateTime as u64) << 32) | info.ftLastWriteTime.dwLowDateTime as u64
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileStamp {
    pub volume: u32,
    pub index: u64,
    pub len: u64,
    pub modified: u64,
    pub digest: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DirStamp {
    pub volume: u32,
    pub index: u64,
    pub modified: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stamp {
    File(FileStamp),
    Dir(DirStamp),
}

impl Stamp {
    pub fn is_dir(self) -> bool {
        matches!(self, Self::Dir(_))
    }
}

fn fnv1a(buf: &[u8], mut hash: u64) -> u64 {
    for &b in buf {
        hash ^= b as u64;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

fn hash_handle(h: &Handle) -> Result<u64, HistoryError> {
    let mut hash = 0xcbf29ce484222325u64;
    let mut buf = [0u8; 64 * 1024];
    loop {
        let mut got = 0u32;
        unsafe { ReadFile(h.0, Some(&mut buf), Some(&mut got), None) }.map_err(|e| windows_error(&e))?;
        if got == 0 {
            break;
        }
        hash = fnv1a(&buf[..got as usize], hash);
    }
    Ok(hash)
}

fn has_reparse_ancestor(path: &Path) -> bool {
    let mut cur = path.parent();
    while let Some(p) = cur {
        if p.as_os_str().is_empty() {
            break;
        }
        match std::fs::symlink_metadata(p) {
            Ok(meta) => {
                if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
                    return true;
                }
            }
            Err(_) => return false,
        }
        cur = p.parent();
    }
    false
}

pub fn capture(path: &Path) -> Result<Stamp, HistoryError> {
    if has_reparse_ancestor(path) {
        return Err(HistoryError::Unsupported);
    }
    let meta = std::fs::symlink_metadata(path).map_err(|e| match e.kind() {
        io::ErrorKind::NotFound => HistoryError::Missing,
        _ => HistoryError::Io(e.to_string()),
    })?;
    if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
        return Err(HistoryError::Unsupported);
    }
    if meta.is_dir() {
        let h = open_handle(
            path,
            FILE_READ_ATTRIBUTES.0,
            FILE_SHARE_MODE(FILE_SHARE_READ.0 | FILE_SHARE_WRITE.0 | FILE_SHARE_DELETE.0),
            FILE_FLAGS_AND_ATTRIBUTES(FILE_FLAG_BACKUP_SEMANTICS.0 | FILE_FLAG_OPEN_REPARSE_POINT.0),
        )?;
        let info = info_of(&h)?;
        if is_reparse_info(&info) {
            return Err(HistoryError::Unsupported);
        }
        Ok(Stamp::Dir(DirStamp { volume: info.dwVolumeSerialNumber, index: index_of(&info), modified: modified_of(&info) }))
    } else {
        let h = open_handle(path, GENERIC_READ.0, FILE_SHARE_MODE(FILE_SHARE_READ.0 | FILE_SHARE_WRITE.0 | FILE_SHARE_DELETE.0), FILE_FLAGS_AND_ATTRIBUTES(FILE_FLAG_OPEN_REPARSE_POINT.0))?;
        let info = info_of(&h)?;
        if is_reparse_info(&info) || info.dwFileAttributes & windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_DIRECTORY.0 != 0 {
            return Err(HistoryError::Unsupported);
        }
        let digest = hash_handle(&h)?;
        Ok(Stamp::File(FileStamp { volume: info.dwVolumeSerialNumber, index: index_of(&info), len: size_of(&info), modified: modified_of(&info), digest }))
    }
}

pub fn verify(path: &Path, expected: &Stamp) -> Result<(), HistoryError> {
    let actual = match capture(path) {
        Ok(v) => v,
        Err(HistoryError::Missing) => return Err(HistoryError::Missing),
        Err(e) => return Err(e),
    };
    if actual != *expected {
        return Err(if std::fs::symlink_metadata(path).is_err() { HistoryError::Missing } else { HistoryError::Modified });
    }
    Ok(())
}

/// A recursive snapshot for a single path. Leaves hash file content; trees record every descendant.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PathSnapshot {
    Leaf(Stamp),
    Tree { root: DirStamp, entries: Vec<(PathBuf, Stamp)> },
}

fn collect_tree(root: &Path, rel: &Path, out: &mut Vec<(PathBuf, Stamp)>) -> Result<(), HistoryError> {
    let dir = if rel.as_os_str().is_empty() { root.to_path_buf() } else { root.join(rel) };
    let mut children = Vec::new();
    for entry in std::fs::read_dir(&dir).map_err(|e| match e.kind() {
        io::ErrorKind::NotFound => HistoryError::Missing,
        _ => HistoryError::Io(e.to_string()),
    })? {
        let entry = entry.map_err(|e| HistoryError::Io(e.to_string()))?;
        children.push(entry.path());
    }
    children.sort();
    for child in children {
        let name = child.file_name().ok_or(HistoryError::Unsupported)?;
        let next_rel = rel.join(name);
        let stamp = capture(&child)?;
        if matches!(stamp, Stamp::Dir(_)) {
            collect_tree(root, &next_rel, out)?;
        }
        out.push((next_rel, stamp));
    }
    Ok(())
}

pub fn capture_path(root: &Path) -> Result<PathSnapshot, HistoryError> {
    let stamp = capture(root)?;
    match stamp {
        Stamp::File(_) => Ok(PathSnapshot::Leaf(stamp)),
        Stamp::Dir(root_stamp) => {
            let mut entries = Vec::new();
            collect_tree(root, Path::new(""), &mut entries)?;
            Ok(PathSnapshot::Tree { root: root_stamp, entries })
        }
    }
}

pub fn verify_path(root: &Path, expected: &PathSnapshot) -> Result<(), HistoryError> {
    let actual = capture_path(root)?;
    if actual == *expected {
        Ok(())
    } else if std::fs::symlink_metadata(root).is_err() {
        Err(HistoryError::Missing)
    } else {
        Err(HistoryError::Modified)
    }
}

/// Delete one file only after the exact recorded object (identity + timestamps + content) is verified
/// under a handle that denies writes/deletes by other opens. Disposition is set on that same handle.
pub fn remove_file_verified(path: &Path, expected: &FileStamp) -> Result<(), HistoryError> {
    if has_reparse_ancestor(path) {
        return Err(HistoryError::Unsupported);
    }
    let h = open_handle(path, GENERIC_READ.0 | DELETE.0, FILE_SHARE_READ, FILE_FLAGS_AND_ATTRIBUTES(FILE_FLAG_OPEN_REPARSE_POINT.0))?;
    let info = info_of(&h)?;
    if is_reparse_info(&info) {
        return Err(HistoryError::Unsupported);
    }
    let stamp = FileStamp { volume: info.dwVolumeSerialNumber, index: index_of(&info), len: size_of(&info), modified: modified_of(&info), digest: hash_handle(&h)? };
    if stamp != *expected {
        return Err(HistoryError::Modified);
    }
    let disposition = FILE_DISPOSITION_INFO { DeleteFile: true };
    unsafe {
        SetFileInformationByHandle(h.0, FileDispositionInfo, &disposition as *const _ as *const c_void, std::mem::size_of::<FILE_DISPOSITION_INFO>() as u32).map_err(|e| windows_error(&e))?;
    }
    Ok(())
}

/// Delete an empty directory only after verifying identity. When `check_modified` is false,
/// timestamp drift caused by our own child deletions is ignored; identity and emptiness still hold.
pub fn remove_empty_dir_verified(path: &Path, expected: &DirStamp, check_modified: bool) -> Result<(), HistoryError> {
    if has_reparse_ancestor(path) {
        return Err(HistoryError::Unsupported);
    }
    let h = open_handle(
        path,
        DELETE.0 | FILE_READ_ATTRIBUTES.0,
        FILE_SHARE_MODE(FILE_SHARE_READ.0 | FILE_SHARE_WRITE.0),
        FILE_FLAGS_AND_ATTRIBUTES(FILE_FLAG_BACKUP_SEMANTICS.0 | FILE_FLAG_OPEN_REPARSE_POINT.0),
    )?;
    let info = info_of(&h)?;
    if is_reparse_info(&info) {
        return Err(HistoryError::Unsupported);
    }
    if info.dwFileAttributes & windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_DIRECTORY.0 == 0 {
        return Err(HistoryError::Modified);
    }
    if info.dwVolumeSerialNumber != expected.volume || index_of(&info) != expected.index || (check_modified && modified_of(&info) != expected.modified) {
        return Err(HistoryError::Modified);
    }
    let mut entries = std::fs::read_dir(path).map_err(|e| match e.kind() {
        io::ErrorKind::NotFound => HistoryError::Missing,
        _ => HistoryError::Io(e.to_string()),
    })?;
    if entries.next().is_some() {
        return Err(HistoryError::NotEmpty);
    }
    let disposition = FILE_DISPOSITION_INFO { DeleteFile: true };
    unsafe {
        SetFileInformationByHandle(h.0, FileDispositionInfo, &disposition as *const _ as *const c_void, std::mem::size_of::<FILE_DISPOSITION_INFO>() as u32).map_err(|e| windows_error(&e))?;
    }
    Ok(())
}

/// Rename only if the source matches the expected stamp and the destination is strictly absent.
/// `MoveFileExW` without `MOVEFILE_REPLACE_EXISTING` refuses a racing destination atomically.
pub fn rename_verified(from: &Path, to: &Path, expected: &Stamp) -> Result<(), HistoryError> {
    if has_reparse_ancestor(from) || has_reparse_ancestor(to) {
        return Err(HistoryError::Unsupported);
    }
    verify(from, expected)?;
    if std::fs::symlink_metadata(to).is_ok() {
        return Err(HistoryError::DestinationExists);
    }
    let wf = wide(from);
    let wt = wide(to);
    unsafe { MoveFileExW(PCWSTR(wf.as_ptr()), PCWSTR(wt.as_ptr()), MOVE_FILE_FLAGS(0)) }.map_err(|e| {
        let code = e.code().0 as u32;
        if code == 0x800700B7 || code == 0x80070050 {
            HistoryError::DestinationExists
        } else if code == 0x80070002 || code == 0x80070003 {
            HistoryError::Missing
        } else {
            windows_error(&e)
        }
    })
}

/// Create an exact directory path only if it does not already exist.
pub fn create_dir_exact(path: &Path) -> Result<(), HistoryError> {
    if has_reparse_ancestor(path) {
        return Err(HistoryError::Unsupported);
    }
    if std::fs::symlink_metadata(path).is_ok() {
        return Err(HistoryError::DestinationExists);
    }
    let Some(parent) = path.parent() else { return Err(HistoryError::Unsupported) };
    let pmeta = std::fs::symlink_metadata(parent).map_err(|e| match e.kind() {
        io::ErrorKind::NotFound => HistoryError::Missing,
        _ => HistoryError::Io(e.to_string()),
    })?;
    if !pmeta.is_dir() || pmeta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
        return Err(HistoryError::Missing);
    }
    std::fs::create_dir(path).map_err(|e| match e.kind() {
        io::ErrorKind::AlreadyExists => HistoryError::DestinationExists,
        _ => HistoryError::Io(e.to_string()),
    })
}

pub fn ensure_absent(path: &Path) -> Result<(), HistoryError> {
    if has_reparse_ancestor(path) {
        return Err(HistoryError::Unsupported);
    }
    match std::fs::symlink_metadata(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Ok(_) => Err(HistoryError::DestinationExists),
        Err(e) => Err(HistoryError::Io(e.to_string())),
    }
}

pub fn is_reparse(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|m| m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0)
}
