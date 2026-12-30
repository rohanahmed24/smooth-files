//! Native parallel transfer engine built on Win32 `CopyFile2` / `MoveFileExW`.
//! No COM/UI dependency; callers receive structured receipts for Undo/Transfer UI.
//! Design patterns adapted from RustyFiles `crates/rf-win/src/fastcopy.rs` (MIT); see
//! THIRD-PARTY-NOTICES.md. Implementation and all Rust code here are original.

use smooth_core::files::collision_name;
use std::collections::{BTreeMap, HashSet, VecDeque};
use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use windows::core::PCWSTR;
use windows::Win32::Foundation::CloseHandle;
use windows::Win32::Storage::FileSystem::{
    CopyFile2, CreateFileW, GetDriveTypeW, GetVolumeInformationW, GetVolumePathNameW, MoveFileExW, COPYFILE2_CALLBACK_CHUNK_FINISHED, COPYFILE2_EXTENDED_PARAMETERS, COPYFILE2_MESSAGE,
    COPYFILE2_MESSAGE_ACTION, COPYFILE2_PROGRESS_CANCEL, COPYFILE2_PROGRESS_CONTINUE, COPYFILE_FLAGS, COPY_FILE_FAIL_IF_EXISTS, COPY_FILE_NO_BUFFERING, COPY_FILE_RESTARTABLE,
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAGS_AND_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE, MOVEFILE_REPLACE_EXISTING, OPEN_EXISTING,
};
use windows::Win32::System::IO::DeviceIoControl;

pub const LARGE_FILE_THRESHOLD: u64 = 32 * 1024 * 1024;
pub const HUGE_FILE_THRESHOLD: u64 = 2 * 1024 * 1024 * 1024;
const PROGRESS_INTERVAL_NANOS: u64 = 20_000_000;
const IOCTL_STORAGE_QUERY_PROPERTY: u32 = 0x002D1400;
const STORAGE_DEVICE_SEEK_PENALTY_PROPERTY: u32 = 7;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TransferMode {
    Copy,
    Move,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VerifyMode {
    Off,
    Quick,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Conflict {
    pub src: PathBuf,
    pub dst: PathBuf,
    pub src_dir: PathBuf,
    pub dst_dir: PathBuf,
    pub src_size: u64,
    pub dst_size: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConflictChoice {
    Replace,
    Skip,
    KeepBoth,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct TransferProgress {
    pub files_done: usize,
    pub files_total: usize,
    pub bytes_done: u64,
    pub bytes_total: u64,
    pub bytes_per_sec: f64,
    pub current_item: PathBuf,
}

pub type ProgressFn = Arc<dyn Fn(TransferProgress) + Send + Sync>;

#[derive(Default)]
pub struct TransferControl {
    pause: AtomicBool,
    cancel: AtomicBool,
    limit: AtomicU64,
}

impl TransferControl {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn pause(&self) {
        self.pause.store(true, Ordering::Release);
    }
    pub fn resume(&self) {
        self.pause.store(false, Ordering::Release);
    }
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Release);
    }
    pub fn is_cancelled(&self) -> bool {
        self.cancel.load(Ordering::Acquire)
    }
    pub fn set_speed_limit(&self, bytes_per_sec: Option<u64>) {
        self.limit.store(bytes_per_sec.unwrap_or(0), Ordering::Release);
    }
    fn wait_ready(&self) -> bool {
        loop {
            if self.is_cancelled() {
                return false;
            }
            if !self.pause.load(Ordering::Acquire) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct TransferReceipt {
    pub created: Vec<(PathBuf, PathBuf)>,
    pub moved: Vec<(PathBuf, PathBuf)>,
    pub shell_fallback: Vec<PathBuf>,
    pub fallback_pairs: Vec<(PathBuf, PathBuf)>,
    pub skipped: Vec<PathBuf>,
    pub cancelled: bool,
    /// Top-level source -> actual destination roots resolved by the planner.
    pub roots: Vec<(PathBuf, PathBuf)>,
    /// Pre-existing destinations chosen for replacement (never undo-deletable).
    pub replaced: Vec<PathBuf>,
    /// Directories this execution actually created (not pre-existing merge dirs).
    pub created_dirs: Vec<PathBuf>,
}

#[derive(Clone, Debug)]
pub(crate) enum JobOp {
    Copy { move_source: bool, replace: bool, same_volume: bool },
    MoveWhole,
}

#[derive(Clone, Debug)]
pub(crate) struct Job {
    pub src: PathBuf,
    pub dst: PathBuf,
    pub size: u64,
    pub op: JobOp,
}

#[derive(Clone, Debug)]
pub struct TransferPlan {
    pub mode: TransferMode,
    pub destination: PathBuf,
    pub conflicts: Vec<Conflict>,
    pub(crate) jobs: Vec<Job>,
    pub mkdirs: Vec<PathBuf>,
    pub prune_dirs: Vec<PathBuf>,
    pub shell_fallback: Vec<PathBuf>,
    pub fallback_pairs: Vec<(PathBuf, PathBuf)>,
    pub skipped: Vec<PathBuf>,
    pub roots: Vec<(PathBuf, PathBuf)>,
    pub replaced: Vec<PathBuf>,
    /// True for undo/redo exact-pair plans: a pre-existing directory is a conflict, never merged.
    pub strict_exact: bool,
}

pub struct TransferOptions {
    pub verify: VerifyMode,
    pub threads: Option<usize>,
    pub progress: Option<ProgressFn>,
    pub control: Arc<TransferControl>,
    /// Files larger than this use `COPY_FILE_NO_BUFFERING`; `u64::MAX` disables it.
    pub unbuffered_threshold: u64,
}

impl Default for TransferOptions {
    fn default() -> Self {
        Self { verify: VerifyMode::Off, threads: None, progress: None, control: Arc::new(TransferControl::new()), unbuffered_threshold: u64::MAX }
    }
}

fn wide(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().chain(std::iter::once(0)).collect()
}

use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::MetadataExt;

fn is_reparse(meta: &std::fs::Metadata) -> bool {
    meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0
}

fn reparse_ancestor(path: &Path) -> bool {
    let mut cur = path.parent();
    while let Some(p) = cur {
        if p.as_os_str().is_empty() {
            break;
        }
        match std::fs::symlink_metadata(p) {
            Ok(meta) => {
                if is_reparse(&meta) {
                    return true;
                }
            }
            Err(_) => return false,
        }
        cur = p.parent();
    }
    false
}

fn volume_root(path: &Path) -> Option<Vec<u16>> {
    let w = wide(path);
    let mut buf = vec![0u16; 1024];
    unsafe { GetVolumePathNameW(PCWSTR(w.as_ptr()), &mut buf) }.ok()?;
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    buf.truncate(len);
    buf.push(0);
    Some(buf)
}

fn volume_serial(path: &Path) -> Option<u32> {
    let root = volume_root(path)?;
    let mut serial = 0u32;
    unsafe { GetVolumeInformationW(PCWSTR(root.as_ptr()), None, Some(&mut serial), None, None, None) }.ok()?;
    Some(serial)
}

pub fn same_volume(a: &Path, b: &Path) -> bool {
    matches!((volume_serial(a), volume_serial(b)), (Some(x), Some(y)) if x == y)
}

#[repr(C)]
struct StoragePropertyQuery {
    property_id: u32,
    query_type: u32,
    additional: [u8; 1],
}

#[repr(C)]
struct DeviceSeekPenaltyDescriptor {
    version: u32,
    size: u32,
    incurs_seek_penalty: u8,
}

/// True when the volume reports a seek penalty (HDD) or removable media.
fn slow_volume(path: &Path) -> bool {
    let Some(root) = volume_root(path) else { return true };
    let root_text = String::from_utf16_lossy(&root[..root.len().saturating_sub(1)]);
    let drive = format!("\\\\.\\{}", root_text.trim_end_matches('\\'));
    let device = wide(Path::new(&drive));
    let handle = unsafe {
        CreateFileW(PCWSTR(device.as_ptr()), 0, windows::Win32::Storage::FileSystem::FILE_SHARE_MODE(FILE_SHARE_READ.0 | FILE_SHARE_WRITE.0), None, OPEN_EXISTING, FILE_FLAGS_AND_ATTRIBUTES(0), None)
    };
    let Ok(handle) = handle else { return true };
    if unsafe { GetDriveTypeW(PCWSTR(root.as_ptr())) } == 2 {
        let _ = unsafe { CloseHandle(handle) };
        return true;
    }
    let query = StoragePropertyQuery { property_id: STORAGE_DEVICE_SEEK_PENALTY_PROPERTY, query_type: 0, additional: [0] };
    let mut desc = DeviceSeekPenaltyDescriptor { version: 0, size: 0, incurs_seek_penalty: 0 };
    let mut returned = 0u32;
    let ok = unsafe {
        DeviceIoControl(
            handle,
            IOCTL_STORAGE_QUERY_PROPERTY,
            Some(&query as *const _ as *const c_void),
            std::mem::size_of::<StoragePropertyQuery>() as u32,
            Some(&mut desc as *mut _ as *mut c_void),
            std::mem::size_of::<DeviceSeekPenaltyDescriptor>() as u32,
            Some(&mut returned),
            None,
        )
    };
    let _ = unsafe { CloseHandle(handle) };
    ok.is_err() || desc.incurs_seek_penalty != 0
}

pub fn worker_policy(src_slow: bool, dst_slow: bool, available: usize) -> usize {
    if src_slow || dst_slow || available == 0 {
        1
    } else {
        available.clamp(1, 12)
    }
}

pub fn default_workers(src: &Path, dst: &Path) -> usize {
    let available = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1);
    worker_policy(slow_volume(src), slow_volume(dst), available)
}

/// Production default: cached I/O measured ~5.8x faster than unbuffered on 128 MiB locally.
pub fn copy_flags_for(size: u64) -> u32 {
    copy_flags_for_threshold(size, u64::MAX)
}

fn copy_flags_for_threshold(size: u64, threshold: u64) -> u32 {
    let mut flags = 0u32;
    if size > threshold {
        flags |= COPY_FILE_NO_BUFFERING.0;
    }
    if size >= HUGE_FILE_THRESHOLD {
        flags |= COPY_FILE_RESTARTABLE.0;
    }
    flags
}

/// Public helper used by tests and by `VerifyMode::Quick`.
pub fn verify_quick(src: &Path, dst: &Path) -> bool {
    let (Ok(a), Ok(b)) = (std::fs::metadata(src), std::fs::metadata(dst)) else { return false };
    if a.len() != b.len() {
        return false;
    }
    let (Ok(am), Ok(bm)) = (a.modified(), b.modified()) else { return false };
    am == bm
}

fn path_taken(path: &Path, reserved: &HashSet<PathBuf>) -> bool {
    reserved.contains(path) || std::fs::symlink_metadata(path).is_ok()
}

fn free_sibling(dst: &Path, reserved: &HashSet<PathBuf>) -> Option<PathBuf> {
    let parent = dst.parent()?;
    let name = dst.file_name()?.to_str()?;
    for attempt in 2..=9999 {
        let candidate = parent.join(collision_name(name, false, attempt));
        if !path_taken(&candidate, reserved) {
            return Some(candidate);
        }
    }
    None
}

fn conflict_entry(src: &Path, dst: &Path, src_size: u64) -> Conflict {
    let dst_size = std::fs::symlink_metadata(dst).map(|m| m.len()).unwrap_or(0);
    Conflict {
        src: src.to_path_buf(),
        dst: dst.to_path_buf(),
        src_dir: src.parent().unwrap_or(Path::new("")).to_path_buf(),
        dst_dir: dst.parent().unwrap_or(Path::new("")).to_path_buf(),
        src_size,
        dst_size,
    }
}

/// Pre-plan all work. Reparse points, conflicts and files are classified before any mutation.
pub fn plan(sources: &[PathBuf], destination: &Path, mode: TransferMode, choice: ConflictChoice) -> Result<TransferPlan, String> {
    plan_with(sources, destination, mode, |_| Ok(choice))
}

/// Plan with a per-conflict resolver. The resolver runs before destination reservation and may
/// return an error (for example `"cancelled"`) to abort the whole plan without mutating files.
pub fn plan_with<F>(sources: &[PathBuf], destination: &Path, mode: TransferMode, mut resolve: F) -> Result<TransferPlan, String>
where
    F: FnMut(&Conflict) -> Result<ConflictChoice, String>,
{
    if sources.is_empty() {
        return Err("Nothing was selected".into());
    }
    if !destination.is_absolute() {
        return Err("The destination folder is not available".into());
    }
    let dst_meta = std::fs::symlink_metadata(destination).map_err(|_| "The destination folder is not available".to_string())?;
    if !dst_meta.is_dir() || is_reparse(&dst_meta) {
        return Err("The destination folder is not available".into());
    }
    let mut p = TransferPlan {
        mode,
        destination: destination.to_path_buf(),
        conflicts: Vec::new(),
        jobs: Vec::new(),
        mkdirs: Vec::new(),
        prune_dirs: Vec::new(),
        shell_fallback: Vec::new(),
        fallback_pairs: Vec::new(),
        skipped: Vec::new(),
        roots: Vec::new(),
        replaced: Vec::new(),
        strict_exact: false,
    };
    let mut reserved = HashSet::new();
    let mut seen_sources = HashSet::new();
    for source in sources {
        if !source.is_absolute() {
            return Err("Only full paths can be changed".into());
        }
        if !seen_sources.insert(source.clone()) {
            continue;
        }
        if source == destination || destination.starts_with(source) {
            return Err("A folder cannot be copied or moved into itself".into());
        }
        let same_vol = mode == TransferMode::Move && same_volume(source, destination);
        add_source(&mut p, source, destination, mode, &mut reserved, same_vol, true, &mut resolve, None, true)?;
    }
    // Large files first; small files are interleaved across destination parents.
    let mut large = Vec::new();
    let mut small_by_dir: BTreeMap<PathBuf, VecDeque<Job>> = BTreeMap::new();
    for job in p.jobs.drain(..) {
        if matches!(job.op, JobOp::MoveWhole) || job.size > LARGE_FILE_THRESHOLD {
            large.push(job);
        } else {
            small_by_dir.entry(job.dst.parent().unwrap_or(Path::new("")).to_path_buf()).or_default().push_back(job);
        }
    }
    large.sort_by_key(|a| std::cmp::Reverse(a.size));
    p.jobs.extend(large);
    let keys: Vec<PathBuf> = small_by_dir.keys().cloned().collect();
    loop {
        let mut progressed = false;
        for key in &keys {
            if let Some(q) = small_by_dir.get_mut(key) {
                if let Some(job) = q.pop_front() {
                    p.jobs.push(job);
                    progressed = true;
                }
            }
        }
        if !progressed {
            break;
        }
    }
    p.mkdirs.sort_by(|a, b| a.components().count().cmp(&b.components().count()).then_with(|| a.cmp(b)));
    p.mkdirs.dedup();
    Ok(p)
}

#[allow(clippy::too_many_arguments)]
fn add_source<F>(
    p: &mut TransferPlan,
    src: &Path,
    dst_parent: &Path,
    mode: TransferMode,
    reserved: &mut HashSet<PathBuf>,
    same_vol: bool,
    root: bool,
    resolve: &mut F,
    known_meta: Option<std::fs::Metadata>,
    parent_exists: bool,
) -> Result<(), String>
where
    F: FnMut(&Conflict) -> Result<ConflictChoice, String>,
{
    // Directory enumeration already carries the source metadata on Windows; reuse it instead of
    // issuing a second stat per entry. Top-level sources have no cached metadata.
    let meta = match known_meta {
        Some(meta) => meta,
        None => std::fs::symlink_metadata(src).map_err(|e| format!("Cannot inspect {}: {e}", src.display()))?,
    };
    let Some(name) = src.file_name() else { return Err("The item has no name".into()) };
    let original_dst = dst_parent.join(name);
    // A destination parent that is itself only planned (not present on disk) cannot contain a
    // child of the same name, so skip the per-item destination existence probe in that case.
    let existing_dst = if parent_exists { std::fs::symlink_metadata(&original_dst).ok() } else { None };
    if src == original_dst && mode == TransferMode::Move {
        p.skipped.push(src.to_path_buf());
        return Ok(());
    }
    if is_reparse(&meta) {
        let target = if existing_dst.is_some() {
            let entry = conflict_entry(src, &original_dst, if meta.is_dir() { 0 } else { meta.len() });
            p.conflicts.push(entry.clone());
            let choice = resolve(&entry)?;
            if src == original_dst {
                if choice == ConflictChoice::Skip {
                    p.skipped.push(src.to_path_buf());
                    return Ok(());
                }
                if choice == ConflictChoice::Replace {
                    return Err("Replacing a reparse point with itself is not supported".into());
                }
            }
            match choice {
                ConflictChoice::Skip => {
                    p.skipped.push(src.to_path_buf());
                    return Ok(());
                }
                ConflictChoice::KeepBoth => {
                    let Some(free) = free_sibling(&original_dst, reserved) else { return Err("Could not find a free destination name".into()) };
                    if !reserved.insert(free.clone()) {
                        return Err("Two selected items map to the same destination".into());
                    }
                    free
                }
                ConflictChoice::Replace => {
                    p.replaced.push(original_dst.clone());
                    original_dst.clone()
                }
            }
        } else {
            original_dst.clone()
        };
        if root {
            p.roots.push((src.to_path_buf(), target.clone()));
        }
        p.shell_fallback.push(src.to_path_buf());
        p.fallback_pairs.push((src.to_path_buf(), target));
        return Ok(());
    }
    let (dst, replace) = if let Some(dst_meta) = existing_dst {
        if is_reparse(&dst_meta) {
            let entry = conflict_entry(src, &original_dst, if meta.is_dir() { 0 } else { meta.len() });
            p.conflicts.push(entry.clone());
            let choice = resolve(&entry)?;
            let target = match choice {
                ConflictChoice::Skip => {
                    p.skipped.push(src.to_path_buf());
                    return Ok(());
                }
                ConflictChoice::KeepBoth => {
                    let Some(free) = free_sibling(&original_dst, reserved) else { return Err("Could not find a free destination name".into()) };
                    if !reserved.insert(free.clone()) {
                        return Err("Two selected items map to the same destination".into());
                    }
                    free
                }
                ConflictChoice::Replace => {
                    p.replaced.push(original_dst.clone());
                    original_dst.clone()
                }
            };
            if root {
                p.roots.push((src.to_path_buf(), target.clone()));
            }
            p.shell_fallback.push(src.to_path_buf());
            p.fallback_pairs.push((src.to_path_buf(), target));
            return Ok(());
        }
        let entry = conflict_entry(src, &original_dst, if meta.is_dir() { 0 } else { meta.len() });
        p.conflicts.push(entry.clone());
        let choice = resolve(&entry)?;
        if src == original_dst && mode == TransferMode::Copy && choice == ConflictChoice::Replace {
            return Err("An item cannot be copied onto itself".into());
        }
        match choice {
            ConflictChoice::Skip => {
                p.skipped.push(src.to_path_buf());
                return Ok(());
            }
            ConflictChoice::KeepBoth => {
                let Some(free) = free_sibling(&original_dst, reserved) else { return Err("Could not find a free destination name".into()) };
                (free, false)
            }
            ConflictChoice::Replace => {
                if meta.is_dir() != dst_meta.is_dir() {
                    p.replaced.push(original_dst.clone());
                    if root {
                        p.roots.push((src.to_path_buf(), original_dst.clone()));
                    }
                    p.shell_fallback.push(src.to_path_buf());
                    p.fallback_pairs.push((src.to_path_buf(), original_dst));
                    return Ok(());
                }
                (original_dst.clone(), true)
            }
        }
    } else {
        (original_dst.clone(), false)
    };
    if !reserved.insert(dst.clone()) {
        return Err("Two selected items map to the same destination".into());
    }
    if replace {
        p.replaced.push(original_dst.clone());
    }
    if root {
        p.roots.push((src.to_path_buf(), dst.clone()));
    }
    if meta.is_dir() {
        let dst_exists = replace;
        if mode == TransferMode::Move && !dst_exists && same_vol {
            p.jobs.push(Job { src: src.to_path_buf(), dst: dst.clone(), size: 0, op: JobOp::MoveWhole });
            return Ok(());
        }
        p.mkdirs.push(dst.clone());
        if mode == TransferMode::Move {
            p.prune_dirs.push(src.to_path_buf());
        }
        let mut entries = Vec::new();
        for entry in std::fs::read_dir(src).map_err(|e| format!("Cannot read {}: {e}", src.display()))? {
            let entry = entry.map_err(|e| format!("Cannot read {}: {e}", src.display()))?;
            let path = entry.path();
            let child_meta = entry.metadata().or_else(|_| std::fs::symlink_metadata(&path)).map_err(|e| format!("Cannot inspect {}: {e}", path.display()))?;
            entries.push((path, child_meta));
        }
        entries.sort_by(|a, b| a.0.cmp(&b.0));
        for (entry, child_meta) in entries {
            add_source(p, &entry, &dst, mode, reserved, same_vol, false, resolve, Some(child_meta), dst_exists)?;
        }
    } else {
        let sv = mode == TransferMode::Move && same_vol;
        let op = if sv { JobOp::Copy { move_source: true, replace, same_volume: true } } else { JobOp::Copy { move_source: mode == TransferMode::Move, replace, same_volume: false } };
        p.jobs.push(Job { src: src.to_path_buf(), dst, size: meta.len(), op });
    }
    Ok(())
}

/// Build a strict exact-pair plan for history replay: no overwrite, no conflict prompts,
/// no automatic renaming, and no shell fallback. Every `(src, dst)` is copied/moved verbatim.
pub fn plan_exact_pairs(pairs: &[(PathBuf, PathBuf)], mode: TransferMode) -> Result<TransferPlan, String> {
    if pairs.is_empty() {
        return Err("Nothing to transfer".into());
    }
    let mut p = TransferPlan {
        mode,
        destination: pairs[0].1.parent().unwrap_or(Path::new("")).to_path_buf(),
        conflicts: Vec::new(),
        jobs: Vec::new(),
        mkdirs: Vec::new(),
        prune_dirs: Vec::new(),
        shell_fallback: Vec::new(),
        fallback_pairs: Vec::new(),
        skipped: Vec::new(),
        roots: Vec::new(),
        replaced: Vec::new(),
        strict_exact: true,
    };
    let mut reserved = HashSet::new();
    for (src, dst) in pairs {
        if !src.is_absolute() || !dst.is_absolute() {
            return Err("Only full paths can be changed".into());
        }
        if reparse_ancestor(src) || reparse_ancestor(dst) {
            return Err("Reparse points are not supported by undo".into());
        }
        if !reserved.insert(dst.clone()) {
            return Err("Two items map to the same destination".into());
        }
        let src_meta = match std::fs::symlink_metadata(src) {
            Ok(meta) => meta,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Err("The item is missing".into()),
            Err(e) => return Err(format!("Cannot inspect {}: {e}", src.display())),
        };
        if is_reparse(&src_meta) {
            return Err("Reparse points are not supported by undo".into());
        }
        if src == dst || dst.starts_with(src) || src.starts_with(dst) {
            return Err("A folder cannot be reused inside itself".into());
        }
        let parent = dst.parent().ok_or_else(|| "The item has no parent folder".to_string())?;
        let pmeta = match std::fs::symlink_metadata(parent) {
            Ok(meta) => meta,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Err("The destination folder is not available".into()),
            Err(e) => return Err(format!("Cannot inspect {}: {e}", parent.display())),
        };
        if !pmeta.is_dir() || is_reparse(&pmeta) {
            return Err("The destination folder is not available".into());
        }
        match std::fs::symlink_metadata(dst) {
            Ok(_) => return Err("The destination already exists".into()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(format!("Cannot inspect {}: {e}", dst.display())),
        }
        let same_vol = mode == TransferMode::Move && same_volume(src, dst);
        p.roots.push((src.clone(), dst.clone()));
        add_exact(&mut p, src, dst, mode, same_vol)?;
    }
    p.jobs.sort_by_key(|j| std::cmp::Reverse(j.size));
    p.mkdirs.sort_by(|a, b| a.components().count().cmp(&b.components().count()).then_with(|| a.cmp(b)));
    p.mkdirs.dedup();
    Ok(p)
}

fn add_exact(p: &mut TransferPlan, src: &Path, dst: &Path, mode: TransferMode, same_vol: bool) -> Result<(), String> {
    if reparse_ancestor(src) || reparse_ancestor(dst) {
        return Err("Reparse points are not supported by undo".into());
    }
    let meta = match std::fs::symlink_metadata(src) {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Err("The item is missing".into()),
        Err(e) => return Err(format!("Cannot inspect {}: {e}", src.display())),
    };
    if is_reparse(&meta) {
        return Err("Reparse points are not supported by undo".into());
    }
    if meta.is_dir() {
        if mode == TransferMode::Move && same_vol {
            p.jobs.push(Job { src: src.to_path_buf(), dst: dst.to_path_buf(), size: 0, op: JobOp::MoveWhole });
            return Ok(());
        }
        p.mkdirs.push(dst.to_path_buf());
        if mode == TransferMode::Move {
            p.prune_dirs.push(src.to_path_buf());
        }
        let mut entries = Vec::new();
        for entry in std::fs::read_dir(src).map_err(|e| format!("Cannot read {}: {e}", src.display()))? {
            entries.push(entry.map_err(|e| format!("Cannot read {}: {e}", src.display()))?.path());
        }
        entries.sort();
        for child in entries {
            let Some(name) = child.file_name() else { continue };
            add_exact(p, &child, &dst.join(name), mode, same_vol)?;
        }
    } else {
        p.jobs.push(Job { src: src.to_path_buf(), dst: dst.to_path_buf(), size: meta.len(), op: JobOp::Copy { move_source: mode == TransferMode::Move, replace: false, same_volume: same_vol } });
    }
    Ok(())
}

struct Shared {
    bytes_done: AtomicU64,
    files_done: AtomicUsize,
    bytes_total: u64,
    files_total: usize,
    start: Instant,
    progress: Option<ProgressFn>,
    last_emit_nanos: AtomicU64,
}

impl Shared {
    fn now_nanos(&self) -> u64 {
        self.start.elapsed().as_nanos().min(u64::MAX as u128) as u64
    }

    fn emit_now(&self, current: &Path) {
        if let Some(cb) = &self.progress {
            let bytes_done = self.bytes_done.load(Ordering::Relaxed);
            let secs = self.start.elapsed().as_secs_f64().max(0.001);
            cb(TransferProgress {
                files_done: self.files_done.load(Ordering::Relaxed),
                files_total: self.files_total,
                bytes_done,
                bytes_total: self.bytes_total,
                bytes_per_sec: bytes_done as f64 / secs,
                current_item: current.to_path_buf(),
            });
        }
    }

    fn emit(&self, current: &Path) {
        if self.progress.is_none() {
            return;
        }
        let now = self.now_nanos();
        let last = self.last_emit_nanos.load(Ordering::Relaxed);
        if last != 0 && now.saturating_sub(last) < PROGRESS_INTERVAL_NANOS {
            return;
        }
        if self.last_emit_nanos.compare_exchange(last, now.max(1), Ordering::AcqRel, Ordering::Relaxed).is_err() {
            return;
        }
        self.emit_now(current);
    }

    fn emit_force(&self, current: &Path) {
        if self.progress.is_none() {
            return;
        }
        self.last_emit_nanos.store(self.now_nanos().max(1), Ordering::Relaxed);
        self.emit_now(current);
    }
}

struct CopyCtx<'a> {
    control: &'a TransferControl,
    shared: &'a Shared,
    item: &'a Path,
    size: u64,
    last: u64,
}

fn throttle(control: &TransferControl, shared: &Shared) {
    let limit = control.limit.load(Ordering::Acquire);
    if limit == 0 {
        return;
    }
    loop {
        if control.is_cancelled() {
            return;
        }
        if !control.wait_ready() {
            return;
        }
        let bytes = shared.bytes_done.load(Ordering::Relaxed);
        let target = Duration::from_secs_f64(bytes as f64 / limit as f64);
        let elapsed = shared.start.elapsed();
        if elapsed >= target {
            return;
        }
        let remaining = target - elapsed;
        std::thread::sleep(remaining.min(Duration::from_millis(4)));
    }
}

unsafe extern "system" fn copy_progress(message: *const COPYFILE2_MESSAGE, context: *const c_void) -> COPYFILE2_MESSAGE_ACTION {
    if message.is_null() || context.is_null() {
        return COPYFILE2_PROGRESS_CONTINUE;
    }
    let ctx = unsafe { &mut *(context as *mut CopyCtx<'_>) };
    if !ctx.control.wait_ready() {
        return COPYFILE2_PROGRESS_CANCEL;
    }
    if unsafe { (*message).Type } == COPYFILE2_CALLBACK_CHUNK_FINISHED {
        let info = unsafe { (*message).Info.ChunkFinished };
        let total = info.uliTotalBytesTransferred.min(ctx.size);
        if total > ctx.last {
            let delta = total - ctx.last;
            ctx.last = total;
            ctx.shared.bytes_done.fetch_add(delta, Ordering::Relaxed);
            ctx.shared.emit(ctx.item);
            throttle(ctx.control, ctx.shared);
        }
    }
    if ctx.control.is_cancelled() {
        COPYFILE2_PROGRESS_CANCEL
    } else {
        COPYFILE2_PROGRESS_CONTINUE
    }
}

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

fn staging_path(dst: &Path) -> PathBuf {
    let parent = dst.parent().unwrap_or(Path::new("."));
    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    parent.join(format!(".sfs-tmp-{}-{}-{}.tmp", std::process::id(), seq, nanos))
}

fn is_fallback_error(err: &windows::core::Error) -> bool {
    let raw = err.code().0 as u32 & 0xFFFF;
    matches!(raw, 5 | 32 | 33) // access denied / sharing / lock violation
}

fn copy_one(job: &Job, options: &TransferOptions, shared: &Shared) -> Result<(bool, bool), String> {
    let control = &options.control;
    if !control.wait_ready() {
        return Err("cancelled".into());
    }
    let src_w = wide(&job.src);
    let dst_w = wide(&job.dst);
    let initial_flags = copy_flags_for_threshold(job.size, options.unbuffered_threshold) | COPY_FILE_FAIL_IF_EXISTS.0;

    if !job.op_replace() {
        let mut flags = initial_flags;
        let mut ctx = CopyCtx { control, shared, item: &job.src, size: job.size, last: 0 };
        let mut params = COPYFILE2_EXTENDED_PARAMETERS {
            dwSize: std::mem::size_of::<COPYFILE2_EXTENDED_PARAMETERS>() as u32,
            dwCopyFlags: COPYFILE_FLAGS(flags),
            pfCancel: std::ptr::null_mut(),
            pProgressRoutine: Some(copy_progress),
            pvCallbackContext: &mut ctx as *mut CopyCtx<'_> as *mut c_void,
        };
        let mut result = unsafe { CopyFile2(PCWSTR(src_w.as_ptr()), PCWSTR(dst_w.as_ptr()), Some(&params as *const _)) };
        if let Err(e) = &result {
            let raw = e.code().0 as u32 & 0xFFFF;
            if flags & COPY_FILE_NO_BUFFERING.0 != 0 && matches!(raw, 87 | 1 | 50) {
                if ctx.last > 0 {
                    shared.bytes_done.fetch_sub(ctx.last, Ordering::Relaxed);
                }
                flags &= !COPY_FILE_NO_BUFFERING.0;
                params.dwCopyFlags = COPYFILE_FLAGS(flags);
                ctx.last = 0;
                result = unsafe { CopyFile2(PCWSTR(src_w.as_ptr()), PCWSTR(dst_w.as_ptr()), Some(&params as *const _)) };
            }
        }
        match result {
            Ok(()) => {
                if job.size > ctx.last {
                    shared.bytes_done.fetch_add(job.size - ctx.last, Ordering::Relaxed);
                    shared.emit(&job.src);
                }
                if control.is_cancelled() {
                    let _ = std::fs::remove_file(&job.dst);
                    return Err("cancelled".into());
                }
                if options.verify == VerifyMode::Quick && !verify_quick(&job.src, &job.dst) {
                    let _ = std::fs::remove_file(&job.dst);
                    return Err(format!("Verification failed for {}", job.src.display()));
                }
                return Ok((false, true));
            }
            Err(e) => {
                if ctx.last > 0 {
                    shared.bytes_done.fetch_sub(ctx.last, Ordering::Relaxed);
                }
                let raw = e.code().0 as u32 & 0xFFFF;
                if raw == 80 || raw == 183 {
                    return Err(format!("Destination already exists: {}", job.dst.display()));
                }
                if raw == 123 {
                    return Err(format!("Cannot copy {}: {e}", job.src.display()));
                }
                if is_fallback_error(&e) {
                    return Ok((true, false));
                }
                return Err(format!("Cannot copy {}: {e}", job.src.display()));
            }
        }
    }

    // Replace existing destination: copy into an owned same-directory staging file first so
    // the original survives cancellation, verification failure, or a failed publish.
    let mut stage = None;
    for _ in 0..8 {
        let s = staging_path(&job.dst);
        if std::fs::symlink_metadata(&s).is_ok() {
            continue;
        }
        let sw = wide(&s);
        let mut flags = initial_flags;
        let mut ctx = CopyCtx { control, shared, item: &job.src, size: job.size, last: 0 };
        let mut params = COPYFILE2_EXTENDED_PARAMETERS {
            dwSize: std::mem::size_of::<COPYFILE2_EXTENDED_PARAMETERS>() as u32,
            dwCopyFlags: COPYFILE_FLAGS(flags),
            pfCancel: std::ptr::null_mut(),
            pProgressRoutine: Some(copy_progress),
            pvCallbackContext: &mut ctx as *mut CopyCtx<'_> as *mut c_void,
        };
        let mut result = unsafe { CopyFile2(PCWSTR(src_w.as_ptr()), PCWSTR(sw.as_ptr()), Some(&params as *const _)) };
        if let Err(e) = &result {
            let raw = e.code().0 as u32 & 0xFFFF;
            if flags & COPY_FILE_NO_BUFFERING.0 != 0 && matches!(raw, 87 | 1 | 50) {
                let _ = std::fs::remove_file(&s);
                if ctx.last > 0 {
                    shared.bytes_done.fetch_sub(ctx.last, Ordering::Relaxed);
                }
                flags &= !COPY_FILE_NO_BUFFERING.0;
                params.dwCopyFlags = COPYFILE_FLAGS(flags);
                ctx.last = 0;
                result = unsafe { CopyFile2(PCWSTR(src_w.as_ptr()), PCWSTR(sw.as_ptr()), Some(&params as *const _)) };
            }
        }
        match result {
            Ok(()) => {
                if job.size > ctx.last {
                    shared.bytes_done.fetch_add(job.size - ctx.last, Ordering::Relaxed);
                    shared.emit(&job.src);
                }
                stage = Some(s);
                break;
            }
            Err(e) => {
                let raw = e.code().0 as u32 & 0xFFFF;
                if raw == 80 || raw == 183 {
                    continue;
                }
                if ctx.last > 0 {
                    shared.bytes_done.fetch_sub(ctx.last, Ordering::Relaxed);
                }
                let _ = std::fs::remove_file(&s);
                if raw == 123 {
                    return Err(format!("Cannot copy {}: {e}", job.src.display()));
                }
                if is_fallback_error(&e) {
                    return Ok((true, false));
                }
                return Err(format!("Cannot copy {}: {e}", job.src.display()));
            }
        }
    }
    let Some(stage) = stage else { return Err("Could not allocate a staging file".into()) };
    if control.is_cancelled() || !control.wait_ready() {
        let _ = std::fs::remove_file(&stage);
        return Err("cancelled".into());
    }
    if options.verify == VerifyMode::Quick && !verify_quick(&job.src, &stage) {
        let _ = std::fs::remove_file(&stage);
        return Err(format!("Verification failed for {}", job.src.display()));
    }
    let stage_w = wide(&stage);
    if let Err(e) = unsafe { MoveFileExW(PCWSTR(stage_w.as_ptr()), PCWSTR(dst_w.as_ptr()), MOVEFILE_REPLACE_EXISTING) } {
        let _ = std::fs::remove_file(&stage);
        return Err(format!("Cannot publish {}: {e}", job.dst.display()));
    }
    Ok((false, true))
}

impl Job {
    fn op_replace(&self) -> bool {
        matches!(self.op, JobOp::Copy { replace: true, .. })
    }
    fn op_move(&self) -> bool {
        matches!(self.op, JobOp::Copy { move_source: true, .. } | JobOp::MoveWhole)
    }
    fn op_same_volume(&self) -> bool {
        matches!(self.op, JobOp::Copy { same_volume: true, .. } | JobOp::MoveWhole)
    }
}

pub fn execute(plan: &TransferPlan, options: &TransferOptions) -> Result<TransferReceipt, String> {
    let mut created_dirs: Vec<PathBuf> = Vec::new();
    for d in &plan.mkdirs {
        match std::fs::symlink_metadata(d) {
            Ok(meta) => {
                if !meta.is_dir() || is_reparse(&meta) {
                    return Err(format!("Cannot create {}: not a folder", d.display()));
                }
                if plan.strict_exact && !created_dirs.contains(d) {
                    return Err("The destination already exists".into());
                }
                continue;
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(format!("Cannot inspect {}: {e}", d.display())),
        }
        let mut missing: Vec<PathBuf> = vec![d.clone()];
        let mut cur = d.parent();
        while let Some(p) = cur {
            match std::fs::symlink_metadata(p) {
                Ok(meta) => {
                    if !meta.is_dir() || is_reparse(&meta) {
                        return Err(format!("Cannot create {}: a parent is not a folder", d.display()));
                    }
                    break;
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    missing.push(p.to_path_buf());
                    cur = p.parent();
                }
                Err(e) => return Err(format!("Cannot inspect {}: {e}", p.display())),
            }
        }
        missing.reverse();
        for dir in missing {
            match std::fs::create_dir(&dir) {
                Ok(()) => {
                    if !created_dirs.contains(&dir) {
                        created_dirs.push(dir);
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    let meta = std::fs::symlink_metadata(&dir).map_err(|e| format!("Cannot create {}: {e}", dir.display()))?;
                    if !meta.is_dir() || is_reparse(&meta) {
                        return Err(format!("Cannot create {}: not a folder", dir.display()));
                    }
                    if plan.strict_exact {
                        return Err("The destination already exists".into());
                    }
                }
                Err(e) => return Err(format!("Cannot create {}: {e}", dir.display())),
            }
        }
    }
    let threads =
        options.threads.unwrap_or_else(|| default_workers(plan.jobs.first().map(|j| j.src.as_path()).unwrap_or(&plan.destination), &plan.destination)).clamp(1, 32).min(plan.jobs.len().max(1));
    let total_bytes = plan.jobs.iter().map(|j| j.size).sum();
    let shared = Arc::new(Shared {
        bytes_done: AtomicU64::new(0),
        files_done: AtomicUsize::new(0),
        bytes_total: total_bytes,
        files_total: plan.jobs.len(),
        start: Instant::now(),
        progress: options.progress.clone(),
        last_emit_nanos: AtomicU64::new(0),
    });
    let next = AtomicUsize::new(0);
    let failed = AtomicBool::new(false);
    let cancelled = AtomicBool::new(false);
    let result_err: Mutex<Option<String>> = Mutex::new(None);
    let receipt_m = Mutex::new(TransferReceipt::default());
    std::thread::scope(|scope| {
        let handles: Vec<_> = (0..threads)
            .map(|_| {
                scope.spawn(|| {
                    let mut local = TransferReceipt::default();
                    let fail = |msg: String| {
                        *result_err.lock().unwrap() = Some(msg);
                        failed.store(true, Ordering::Release);
                    };
                    loop {
                        if options.control.is_cancelled() {
                            cancelled.store(true, Ordering::Release);
                            break;
                        }
                        if failed.load(Ordering::Acquire) {
                            break;
                        }
                        let idx = next.fetch_add(1, Ordering::Relaxed);
                        let Some(job) = plan.jobs.get(idx) else { break };
                        if !options.control.wait_ready() {
                            cancelled.store(true, Ordering::Release);
                            break;
                        }
                        let mut done_files = 1usize;
                        match &job.op {
                            JobOp::MoveWhole => {
                                let sw = wide(&job.src);
                                let dw = wide(&job.dst);
                                if let Err(e) = unsafe { MoveFileExW(PCWSTR(sw.as_ptr()), PCWSTR(dw.as_ptr()), windows::Win32::Storage::FileSystem::MOVE_FILE_FLAGS(0)) } {
                                    if is_fallback_error(&e) {
                                        local.shell_fallback.push(job.src.clone());
                                        local.fallback_pairs.push((job.src.clone(), job.dst.clone()));
                                        done_files = 0;
                                    } else {
                                        fail(format!("Cannot move {}: {e}", job.src.display()));
                                        break;
                                    }
                                } else {
                                    local.moved.push((job.src.clone(), job.dst.clone()));
                                }
                            }
                            JobOp::Copy { move_source, replace, same_volume } if *same_volume && *move_source => {
                                let sw = wide(&job.src);
                                let dw = wide(&job.dst);
                                let flags = if *replace { MOVEFILE_REPLACE_EXISTING } else { windows::Win32::Storage::FileSystem::MOVE_FILE_FLAGS(0) };
                                if let Err(e) = unsafe { MoveFileExW(PCWSTR(sw.as_ptr()), PCWSTR(dw.as_ptr()), flags) } {
                                    if is_fallback_error(&e) {
                                        local.shell_fallback.push(job.src.clone());
                                        local.fallback_pairs.push((job.src.clone(), job.dst.clone()));
                                        done_files = 0;
                                    } else {
                                        fail(format!("Cannot move {}: {e}", job.src.display()));
                                        break;
                                    }
                                } else {
                                    shared.bytes_done.fetch_add(job.size, Ordering::Relaxed);
                                    local.moved.push((job.src.clone(), job.dst.clone()));
                                }
                            }
                            JobOp::Copy { move_source, .. } => match copy_one(job, options, &shared) {
                                Ok((fallback, copied)) => {
                                    if fallback {
                                        local.shell_fallback.push(job.src.clone());
                                        local.fallback_pairs.push((job.src.clone(), job.dst.clone()));
                                        done_files = 0;
                                    } else if copied {
                                        if *move_source {
                                            if let Err(e) = std::fs::remove_file(&job.src) {
                                                fail(format!("Copied but could not remove {}: {e}", job.src.display()));
                                                break;
                                            }
                                            local.moved.push((job.src.clone(), job.dst.clone()));
                                        } else {
                                            local.created.push((job.src.clone(), job.dst.clone()));
                                        }
                                    }
                                }
                                Err(e) if e == "cancelled" => {
                                    cancelled.store(true, Ordering::Release);
                                    break;
                                }
                                Err(e) => {
                                    fail(e);
                                    break;
                                }
                            },
                        }
                        if done_files > 0 {
                            shared.files_done.fetch_add(done_files, Ordering::Relaxed);
                        }
                        shared.emit(&job.dst);
                    }
                    local
                })
            })
            .collect();
        for handle in handles {
            match handle.join() {
                Ok(local) => {
                    let mut r = receipt_m.lock().unwrap();
                    r.created.extend(local.created);
                    r.moved.extend(local.moved);
                    r.shell_fallback.extend(local.shell_fallback);
                    r.fallback_pairs.extend(local.fallback_pairs);
                }
                Err(_) => {
                    failed.store(true, Ordering::Release);
                    let mut err = result_err.lock().unwrap();
                    if err.is_none() {
                        *err = Some("A transfer worker stopped unexpectedly".into());
                    }
                }
            }
        }
    });
    shared.emit_force(plan.jobs.last().map(|j| j.dst.as_path()).unwrap_or(&plan.destination));
    let mut r = receipt_m.lock().unwrap().clone();
    r.skipped = plan.skipped.clone();
    r.shell_fallback.extend(plan.shell_fallback.clone());
    r.fallback_pairs.extend(plan.fallback_pairs.clone());
    r.roots = plan.roots.clone();
    r.replaced = plan.replaced.clone();
    r.created_dirs = created_dirs;
    r.cancelled = cancelled.load(Ordering::Acquire) || options.control.is_cancelled();
    if r.cancelled {
        return Err("cancelled".into());
    }
    if let Some(err) = result_err.lock().unwrap().clone() {
        return Err(err);
    }
    let mut prune: Vec<&PathBuf> = plan.prune_dirs.iter().collect();
    prune.sort_by_key(|p| std::cmp::Reverse(p.components().count()));
    for d in prune {
        let _ = std::fs::remove_dir(d);
    }
    Ok(r)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    static NEXT: AtomicU64 = AtomicU64::new(0);

    struct Temp(PathBuf);
    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn temp() -> Temp {
        let base = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().parent().unwrap().join("target").join("v02-phase2-verification").join("fastcopy").join("tests");
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let dir = base.join(format!("{}-{}-{}", std::process::id(), stamp, n));
        std::fs::create_dir_all(&dir).unwrap();
        Temp(dir)
    }

    fn opts(choice: ConflictChoice, mode: TransferMode, verify: VerifyMode) -> TransferOptions {
        let _ = (choice, mode);
        TransferOptions { verify, ..Default::default() }
    }

    fn copy_all(sources: &[PathBuf], dest: &Path, mode: TransferMode, choice: ConflictChoice, verify: VerifyMode) -> TransferReceipt {
        let p = plan(sources, dest, mode, choice).unwrap();
        execute(&p, &opts(choice, mode, verify)).unwrap()
    }

    #[test]
    fn flags_and_worker_policy() {
        assert_eq!(copy_flags_for(1), 0);
        assert_eq!(copy_flags_for(LARGE_FILE_THRESHOLD + 1) & COPY_FILE_NO_BUFFERING.0, 0);
        assert_ne!(copy_flags_for_threshold(LARGE_FILE_THRESHOLD + 1, LARGE_FILE_THRESHOLD) & COPY_FILE_NO_BUFFERING.0, 0);
        assert_eq!(copy_flags_for(HUGE_FILE_THRESHOLD - 1) & COPY_FILE_RESTARTABLE.0, 0);
        assert_ne!(copy_flags_for(HUGE_FILE_THRESHOLD) & COPY_FILE_RESTARTABLE.0, 0);
        assert_eq!(worker_policy(false, false, 16), 12);
        assert_eq!(worker_policy(true, false, 16), 1);
        assert_eq!(worker_policy(false, true, 16), 1);
        assert_eq!(worker_policy(false, false, 1), 1);
    }

    #[test]
    fn same_volume_file_and_directory_move() {
        let t = temp();
        let dest = t.0.join("dest");
        std::fs::create_dir(&dest).unwrap();
        let f = t.0.join("a.txt");
        std::fs::write(&f, b"move me").unwrap();
        let r = copy_all(std::slice::from_ref(&f), &dest, TransferMode::Move, ConflictChoice::Skip, VerifyMode::Off);
        assert!(!f.exists());
        assert_eq!(std::fs::read(dest.join("a.txt")).unwrap(), b"move me");
        assert_eq!(r.moved.len(), 1);
        let d = t.0.join("folder");
        std::fs::create_dir(&d).unwrap();
        std::fs::write(d.join("b.txt"), b"dir move").unwrap();
        let r2 = copy_all(std::slice::from_ref(&d), &dest, TransferMode::Move, ConflictChoice::Skip, VerifyMode::Off);
        assert!(!d.exists());
        assert_eq!(std::fs::read(dest.join("folder").join("b.txt")).unwrap(), b"dir move");
        assert!(r2.moved.iter().any(|(s, _)| s == &d));
    }

    #[test]
    fn multi_folder_small_file_copy_and_round_robin() {
        let t = temp();
        let dest = t.0.join("dest");
        std::fs::create_dir(&dest).unwrap();
        for folder in ["one", "two", "three"] {
            let d = t.0.join(folder);
            std::fs::create_dir(&d).unwrap();
            for i in 0..6 {
                std::fs::write(d.join(format!("{i}.txt")), format!("{folder}-{i}")).unwrap();
            }
        }
        let srcs: Vec<PathBuf> = ["one", "two", "three"].into_iter().map(|folder| t.0.join(folder)).collect();
        let p = plan(&srcs, &dest, TransferMode::Copy, ConflictChoice::Skip).unwrap();
        assert_eq!(p.jobs.len(), 18);
        let parents: Vec<PathBuf> = p.jobs.iter().take(3).map(|j| j.dst.parent().unwrap().to_path_buf()).collect();
        assert_eq!(parents.len(), 3);
        assert_eq!(parents.iter().collect::<HashSet<_>>().len(), 3);
        let r = execute(&p, &TransferOptions { threads: Some(4), ..Default::default() }).unwrap();
        assert_eq!(r.created.len(), 18);
        for folder in ["one", "two", "three"] {
            for i in 0..6 {
                let src = t.0.join(folder).join(format!("{i}.txt"));
                let dst = dest.join(folder).join(format!("{i}.txt"));
                assert_eq!(std::fs::read(src).unwrap(), std::fs::read(dst).unwrap());
            }
        }
    }

    #[test]
    fn conflict_choices_replace_skip_keep_both() {
        for choice in [ConflictChoice::Replace, ConflictChoice::Skip, ConflictChoice::KeepBoth] {
            let t = temp();
            let dest = t.0.join("dest");
            std::fs::create_dir(&dest).unwrap();
            let src = t.0.join("a.txt");
            std::fs::write(&src, b"new").unwrap();
            std::fs::write(dest.join("a.txt"), b"old").unwrap();
            let p = plan(&[src], &dest, TransferMode::Copy, choice).unwrap();
            assert_eq!(p.conflicts.len(), 1);
            let r = execute(&p, &Default::default()).unwrap();
            match choice {
                ConflictChoice::Replace => {
                    assert_eq!(std::fs::read(dest.join("a.txt")).unwrap(), b"new");
                    assert_eq!(r.created.len(), 1);
                }
                ConflictChoice::Skip => {
                    assert_eq!(std::fs::read(dest.join("a.txt")).unwrap(), b"old");
                    assert_eq!(r.skipped.len(), 1);
                }
                ConflictChoice::KeepBoth => {
                    assert_eq!(std::fs::read(dest.join("a.txt")).unwrap(), b"old");
                    assert_eq!(std::fs::read(dest.join("a (2).txt")).unwrap(), b"new");
                }
            }
        }
    }

    #[test]
    fn atomic_replace_preserves_original_when_cancelled_mid_transfer() {
        let t = temp();
        let dest = t.0.join("dest");
        std::fs::create_dir(&dest).unwrap();
        let src = t.0.join("big.bin");
        let data = vec![0x5Au8; 12 * 1024 * 1024];
        std::fs::write(&src, &data).unwrap();
        let original = b"original-destination";
        std::fs::write(dest.join("big.bin"), original).unwrap();
        let p = plan(std::slice::from_ref(&src), &dest, TransferMode::Copy, ConflictChoice::Replace).unwrap();
        let control = Arc::new(TransferControl::new());
        let c2 = control.clone();
        let progress: ProgressFn = Arc::new(move |pr| {
            if pr.bytes_done > 0 {
                c2.cancel();
            }
        });
        let res = execute(&p, &TransferOptions { progress: Some(progress), control: control.clone(), ..Default::default() });
        assert!(res.is_err());
        assert_eq!(std::fs::read(dest.join("big.bin")).unwrap(), original);
        assert_eq!(std::fs::metadata(&src).unwrap().len(), data.len() as u64);
        let residue: Vec<_> = std::fs::read_dir(&dest).unwrap().flatten().filter(|e| e.file_name().to_string_lossy().starts_with(".sfs-tmp-")).collect();
        assert!(residue.is_empty(), "staging temp left behind");
    }

    #[test]
    fn pause_resume_and_cancel_while_paused() {
        let t = temp();
        let dest = t.0.join("dest");
        std::fs::create_dir(&dest).unwrap();
        let src = t.0.join("x.bin");
        std::fs::write(&src, vec![7u8; 1024 * 1024]).unwrap();
        let p = plan(std::slice::from_ref(&src), &dest, TransferMode::Copy, ConflictChoice::Skip).unwrap();
        let control = Arc::new(TransferControl::new());
        control.pause();
        let c2 = control.clone();
        let p2 = p.clone();
        let dest2 = dest.clone();
        let h = std::thread::spawn(move || execute(&p2, &TransferOptions { threads: Some(1), control: c2, ..Default::default() }));
        std::thread::sleep(Duration::from_millis(80));
        assert!(!dest2.join("x.bin").exists());
        control.resume();
        let r = h.join().unwrap().unwrap();
        assert_eq!(r.created.len(), 1);
        assert!(dest.join("x.bin").exists());

        let dest3 = t.0.join("dest2");
        std::fs::create_dir(&dest3).unwrap();
        let p3 = plan(&[src], &dest3, TransferMode::Copy, ConflictChoice::Skip).unwrap();
        let control3 = Arc::new(TransferControl::new());
        control3.pause();
        let c4 = control3.clone();
        let p4 = p3.clone();
        let h2 = std::thread::spawn(move || execute(&p4, &TransferOptions { threads: Some(1), control: c4, ..Default::default() }));
        std::thread::sleep(Duration::from_millis(50));
        control3.cancel();
        let res = h2.join().unwrap();
        assert!(res.is_err());
        assert!(!dest3.join("x.bin").exists());
    }

    #[test]
    fn quick_verify_checks_size_and_mtime() {
        let t = temp();
        let dest = t.0.join("dest");
        std::fs::create_dir(&dest).unwrap();
        let src = t.0.join("v.txt");
        std::fs::write(&src, b"verify").unwrap();
        copy_all(std::slice::from_ref(&src), &dest, TransferMode::Copy, ConflictChoice::Skip, VerifyMode::Quick);
        assert!(verify_quick(&src, &dest.join("v.txt")));
        let bad = t.0.join("bad.txt");
        std::fs::write(&bad, b"different-length").unwrap();
        assert!(!verify_quick(&src, &bad));
    }

    #[test]
    fn junction_is_routed_to_shell_fallback_without_following() {
        let t = temp();
        let target = t.0.join("target");
        let link = t.0.join("link");
        let dest = t.0.join("dest");
        std::fs::create_dir(&target).unwrap();
        std::fs::create_dir(&dest).unwrap();
        std::fs::write(target.join("inside.txt"), b"secret").unwrap();
        let status = std::process::Command::new("cmd").args(["/C", "mklink", "/J", link.to_str().unwrap(), target.to_str().unwrap()]).status().unwrap();
        if !status.success() {
            return; // environment cannot create junctions; keep test non-flaky
        }
        let p = plan(std::slice::from_ref(&link), &dest, TransferMode::Copy, ConflictChoice::Skip).unwrap();
        assert!(p.jobs.is_empty());
        assert!(p.shell_fallback.contains(&link));
        let r = execute(&p, &Default::default()).unwrap();
        assert!(r.shell_fallback.contains(&link));
        assert!(!dest.join("link").exists());
        let _ = std::fs::remove_dir(&link); // remove link only; Temp Drop cleans target
    }

    #[test]
    fn fresh_direct_copy_refuses_race_destination() {
        let t = temp();
        let dest = t.0.join("dest");
        std::fs::create_dir(&dest).unwrap();
        let src = t.0.join("race.txt");
        std::fs::write(&src, b"new-data").unwrap();
        let p = plan(std::slice::from_ref(&src), &dest, TransferMode::Copy, ConflictChoice::Skip).unwrap();
        let sentinel = dest.join("race.txt");
        std::fs::write(&sentinel, b"sentinel").unwrap();
        let res = execute(&p, &Default::default());
        assert!(res.is_err(), "race destination must not be overwritten");
        assert_eq!(std::fs::read(&sentinel).unwrap(), b"sentinel");
        let residue: Vec<_> = std::fs::read_dir(&dest).unwrap().flatten().filter(|e| e.file_name().to_string_lossy().starts_with(".sfs-tmp-")).collect();
        assert!(residue.is_empty());
    }

    #[test]
    fn fresh_direct_copy_quick_verify_succeeds() {
        let t = temp();
        let dest = t.0.join("dest");
        std::fs::create_dir(&dest).unwrap();
        let src = t.0.join("direct.txt");
        std::fs::write(&src, b"direct quick verify").unwrap();
        let r = copy_all(std::slice::from_ref(&src), &dest, TransferMode::Copy, ConflictChoice::Skip, VerifyMode::Quick);
        assert_eq!(r.created, vec![(src.clone(), dest.join("direct.txt"))]);
        assert_eq!(std::fs::read(dest.join("direct.txt")).unwrap(), b"direct quick verify");
    }
}
